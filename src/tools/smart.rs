//! Recadrage intelligent et redimensionnement "content-aware".

use serde_json::{json, Value};

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Plafond de pixels pour le recadrage (64 MP).
const MAX_CROP_PIXELS: f64 = 67_108_864.0;
/// Plafond de pixels pour le redimensionnement content-aware (25 MP).
const MAX_CONTENT_AWARE_PIXELS: f64 = 25_000_000.0;

/// Outil smart-crop : recadre sur la partie interessante de l'image.
pub struct SmartCrop;

impl ToolHandler for SmartCrop {
    fn id(&self) -> &'static str {
        "smart-crop"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "mode",
                &["subject", "face", "trim", "attention", "content"],
                Some("subject"),
            ),
            Field::enumeration("strategy", &["attention", "entropy"], Some("attention")),
            Field::number_bounded_optional("width", 1.0, 16383.0),
            Field::number_bounded_optional("height", 1.0, 16383.0),
            Field::number_bounded_default("padding", 0.0, 50.0, 0.0),
            Field::number_bounded_default("sensitivity", 0.0, 1.0, 0.5),
            Field::number_bounded_default("threshold", 0.0, 255.0, 30.0),
            Field::boolean("padToSquare", false),
            Field::hex_color("padColor", "#ffffff"),
            Field::number_bounded_optional("targetSize", 1.0, 8192.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let raw_mode = settings
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("subject")
            .to_string();
        // L'amont ramene "attention" sur "subject" et "content" sur "trim".
        let mode = match raw_mode.as_str() {
            "attention" => "subject",
            "content" => "trim",
            other => other,
        }
        .to_string();
        let strategy = settings
            .get("strategy")
            .and_then(|v| v.as_str())
            .unwrap_or("attention")
            .to_string();
        let padding = settings.get("padding").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let width = settings.get("width").and_then(|v| v.as_f64());
        let height = settings.get("height").and_then(|v| v.as_f64());
        let threshold = settings.get("threshold").and_then(|v| v.as_f64()).unwrap_or(30.0);
        let pad_to_square = settings.get("padToSquare").and_then(|v| v.as_bool()).unwrap_or(false);
        let target_size = settings.get("targetSize").and_then(|v| v.as_f64());

        if mode == "face" {
            // La detection de visages vient d'un pack MediaPipe qui n'est pas
            // installe : l'amont repond 501 dans ce cas.
            return Err(ToolError::unsupported(
                "Face Detection is not installed (needed for this tool)",
            ));
        }

        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let image = super::image_ops2::decode(&input.data).map_err(|_| {
            ToolError::invalid_with_code(
                "IMAGE_UNDECODABLE",
                "Cannot determine image dimensions for smart crop",
            )
        })?;
        let source_width = image.width();
        let source_height = image.height();
        if source_width == 0 || source_height == 0 {
            return Err(ToolError::invalid_with_code(
                "IMAGE_UNDECODABLE",
                "Cannot determine image dimensions for smart crop",
            ));
        }

        let dir = super::procs::workdir(ctx, "smartcrop");
        let in_path = dir.join("in.png");
        let mut buffer = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut buffer), image::ImageFormat::Png)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        std::fs::write(&in_path, &buffer).map_err(|e| ToolError::failed(e.to_string()))?;

        if mode == "trim" {
            if source_width < 3 || source_height < 3 {
                return Err(ToolError::invalid_with_code(
                    "INVALID_SETTINGS",
                    format!(
                        "The image is too small to trim ({source_width} x {source_height} pixels). Both sides have to be at least 3 pixels."
                    ),
                ));
            }
            // ImageMagick rogne l'image et dit ou se trouve la zone utile.
            let binary = super::image_ops2::magick_binary().ok_or_else(|| {
                super::procs::missing("ImageMagick", "to trim an image")
            })?;
            let mut command = std::process::Command::new(&binary);
            if binary == "magick" {
                command.arg("convert");
            }
            let output = command
                .arg(&in_path)
                .arg("-fuzz")
                .arg(format!("{}%", threshold / 255.0 * 100.0))
                .arg("-trim")
                .arg("-format")
                .arg("%@")
                .arg("info:")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .output()
                .map_err(|e| ToolError::failed(format!("ImageMagick: {e}")))?;
            let info = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let parts: Vec<&str> = info.split(['+', 'x']).collect();
            if parts.len() < 3 {
                return Err(ToolError::failed("Could not trim the image"));
            }
            let trimmed_width: i64 = parts[0].parse().unwrap_or(0);
            let trimmed_height: i64 = parts[1].parse().unwrap_or(0);
            let offset_x: i64 = parts[2].parse().unwrap_or(0);
            let offset_y: i64 = parts[3].parse().unwrap_or(0);
            // La marge du reglage de padding est appliquee de chaque cote.
            let margin_x = (trimmed_width as f64 * padding / 200.0).round() as i64;
            let margin_y = (trimmed_height as f64 * padding / 200.0).round() as i64;
            let left = (offset_x - margin_x).max(0);
            let top = (offset_y - margin_y).max(0);
            let right = (offset_x + trimmed_width + margin_x).min(source_width as i64);
            let bottom = (offset_y + trimmed_height + margin_y).min(source_height as i64);
            let region_width = (right - left).max(1) as u32;
            let region_height = (bottom - top).max(1) as u32;
            let cropped = image::imageops::crop_imm(
                &image.to_rgba8(),
                left as u32,
                top as u32,
                region_width,
                region_height,
            )
            .to_image();

            let result: image::DynamicImage = if pad_to_square || target_size.is_some() {
                let target = target_size.unwrap_or(region_width.max(region_height) as f64) as u32;
                if target as f64 * target as f64 > MAX_CROP_PIXELS {
                    return Err(ToolError::invalid_with_code(
                        "RESULT_TOO_LARGE",
                        format!(
                            "The trimmed image is too large to pad to a square ({target} x {target} pixels). Set targetSize to 8192 or less."
                        ),
                    ));
                }
                pad_square(&image::DynamicImage::ImageRgba8(cropped), target)
            } else {
                image::DynamicImage::ImageRgba8(cropped)
            };
            // La sortie garde le format de l entree, comme l amont.
            let (format, extension, content_type) =
                format_de_sortie(&input.data);
            let data = super::image_ops2::encode(
                &image::DynamicImage::ImageRgba8(result.to_rgba8()),
                format,
                None,
            )?;
            return Ok(ToolOutcome::File(ToolOutput {
                filename: format!("{base}_smartcrop.{extension}"),
                content_type: content_type.to_string(),
                data,
                warnings: Vec::new(),
                result: Value::Null,
                extra_files: Vec::new(),
            }));
        }

        // Mode "subject" : le recadrage suit la zone la plus interessante.
        // La cible par defaut est 1080 x 1080, comme l amont, et
        // l agrandissement est autorise.
        let target_width = width.unwrap_or(1080.0);
        let target_height = height.unwrap_or(1080.0);
        if target_width * target_height > MAX_CROP_PIXELS {
            return Err(ToolError::invalid_at(
                "width",
                format!(
                    "Crop size {target_width} x {target_height} is over the 67108864 pixel limit"
                ),
            ));
        }
        let scale = 1.0 + padding / 100.0;
        let resize_width = (target_width * scale).round() as u32;
        let resize_height = (target_height * scale).round() as u32;
        if resize_width as f64 * resize_height as f64 > MAX_CROP_PIXELS {
            return Err(ToolError::invalid_at(
                "width",
                format!(
                    "With {padding}% padding the crop is resized to {resize_width} x {resize_height}, over the 67108864 pixel limit"
                ),
            ));
        }
        // La couverture ne doit pas depasser le plafond de pixels.
        let cover_scale = (resize_width as f64 / source_width as f64)
            .max(resize_height as f64 / source_height as f64);
        let cover_width = (source_width as f64 * cover_scale).round() as u64;
        let cover_height = (source_height as f64 * cover_scale).round() as u64;
        if cover_width as f64 * cover_height as f64 > MAX_CROP_PIXELS {
            return Err(ToolError::invalid_with_code(
                "RESULT_TOO_LARGE",
                format!(
                    "Covering {resize_width} x {resize_height} from a {source_width} x {source_height} image scales it to {cover_width} x {cover_height}, over the 67108864 pixel limit"
                ),
            ));
        }

        // libvips (le moteur de sharp) choisit la zone a garder.
        let crop = match strategy.as_str() {
            "entropy" => "entropy",
            _ => "attention",
        };
        // L'intermediaire est en PNG : un JPEG perdrait de l'information
        // avant l'extraction, alors que l'amont travaille en pixels bruts.
        let resized_path = dir.join("resized.png");
        let output = super::procs::run(
            "vips",
            &[
                "thumbnail".to_string(),
                in_path.to_string_lossy().to_string(),
                resized_path.to_string_lossy().to_string(),
                resize_width.to_string(),
                "--height".to_string(),
                resize_height.to_string(),
                "--crop".to_string(),
                crop.to_string(),
            ],
            None,
        )?;
        if output.status != 0 {
            return Err(ToolError::failed(format!(
                "Smart crop failed: {}",
                output.error_line()
            )));
        }
        let left = ((resize_width as i64 - target_width as i64) / 2).max(0);
        let top = ((resize_height as i64 - target_height as i64) / 2).max(0);
        let final_path = dir.join("out.png");
        let output = super::procs::run(
            "vips",
            &[
                // L'action s'appelle extract_area depuis libvips 8.10 ;
                // "extract" n'existe pas et l'appel echoue. Les
                // coordonnees sont positionnelles : l'option "--left"
                // n'existe pas.
                "extract_area".to_string(),
                resized_path.to_string_lossy().to_string(),
                final_path.to_string_lossy().to_string(),
                left.to_string(),
                top.to_string(),
                target_width.round().to_string(),
                target_height.round().to_string(),
            ],
            None,
        )?;
        if output.status != 0 {
            return Err(ToolError::failed(format!(
                "Smart crop failed: {}",
                output.error_line()
            )));
        }
        // vips ecrit un PNG : il est reencode dans le format de l entree,
        // que l amont conserve.
        let extrait = image::open(&final_path)
            .map_err(|e| ToolError::failed(format!("Smart crop failed: {e}")))?;
        let (format, extension, content_type) = format_de_sortie(&input.data);
        let data = super::image_ops2::encode(&extrait, format, None)?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}_smartcrop.{extension}"),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Le format de sortie, l extension et le type MIME, comme l amont :
/// la sortie garde le format de l entree (le PNG pour ce que l amont ne
/// reecrit pas).
fn format_de_sortie(source: &[u8]) -> (image::ImageFormat, &'static str, &'static str) {
    match super::image_ops2::detect_format(source) {
        image::ImageFormat::Jpeg => (image::ImageFormat::Jpeg, "jpg", "image/jpeg"),
        image::ImageFormat::WebP => (image::ImageFormat::WebP, "webp", "image/webp"),
        _ => (image::ImageFormat::Png, "png", "image/png"),
    }
}

/// Complete une image en carre, avec la couleur de remplissage.
fn pad_square(image: &image::DynamicImage, target: u32) -> image::DynamicImage {
    let background = image::Rgba([255, 255, 255, 255]);
    let mut canvas = image::RgbaImage::from_pixel(target, target, background);
    let resized = image.resize(
        target,
        target,
        image::imageops::FilterType::Lanczos3,
    );
    let width = resized.width().min(target);
    let height = resized.height().min(target);
    let offset_x = (target - width) / 2;
    let offset_y = (target - height) / 2;
    let cropped = image::imageops::crop_imm(
        &resized.to_rgba8(),
        0,
        0,
        width,
        height,
    )
    .to_image();
    image::imageops::overlay(&mut canvas, &cropped, offset_x as i64, offset_y as i64);
    image::DynamicImage::ImageRgba8(canvas)
}

/// Outil content-aware-resize : redimensionne en preservant le contenu
/// (le moteur est caire, comme l'amont).
pub struct ContentAwareResize;

impl ToolHandler for ContentAwareResize {
    fn id(&self) -> &'static str {
        "content-aware-resize"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::number_bounded_optional("width", 1.0, 16383.0),
            Field::number_bounded_optional("height", 1.0, 16383.0),
            Field::boolean("protectFaces", false),
            Field::number_bounded_default("blurRadius", 0.0, 20.0, 4.0),
            Field::number_bounded_default("sobelThreshold", 1.0, 20.0, 2.0),
            Field::boolean("square", false),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let width = settings.get("width").and_then(|v| v.as_f64());
        let height = settings.get("height").and_then(|v| v.as_f64());
        let protect_faces = settings
            .get("protectFaces")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let blur_radius = settings.get("blurRadius").and_then(|v| v.as_f64()).unwrap_or(4.0);
        let sobel = settings.get("sobelThreshold").and_then(|v| v.as_f64()).unwrap_or(2.0);
        let square = settings.get("square").and_then(|v| v.as_bool()).unwrap_or(false);

        if !square && width.is_none() && height.is_none() {
            return Err(ToolError::invalid(
                "Either width, height, or square mode must be specified",
            ));
        }

        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let image = super::image_ops2::decode(&input.data).map_err(|_| {
            ToolError::invalid_with_code(
                "IMAGE_UNDECODABLE",
                "This image can't be decoded. The file may be corrupt or use an unsupported encoding.",
            )
        })?;
        let source_width = image.width();
        let source_height = image.height();

        let mut target_width = width.unwrap_or(source_width as f64);
        let mut target_height = height.unwrap_or(source_height as f64);
        if square {
            let shortest = width
                .unwrap_or(source_width as f64)
                .min(height.unwrap_or(source_height as f64))
                .min(source_width as f64)
                .min(source_height as f64);
            target_width = shortest;
            target_height = shortest;
        }
        if target_width * target_height > MAX_CONTENT_AWARE_PIXELS {
            return Err(ToolError::invalid_at(
                "width",
                format!(
                    "Target size {target_width} x {target_height} is over the 25000000 pixel limit"
                ),
            ));
        }

        let dir = super::procs::workdir(ctx, "seam");
        // caire lit l image telle quelle : un intermediaire JPEG perdrait de
        // l'information avant la decoupe, et le resultat differe de l amont.
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image.to_rgba8())
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        let in_path = dir.join("in.png");
        let out_path = dir.join("out.png");
        std::fs::write(&in_path, &png).map_err(|e| ToolError::failed(e.to_string()))?;

        let mut args: Vec<String> = vec![
            "-in".to_string(),
            in_path.to_string_lossy().to_string(),
            "-out".to_string(),
            out_path.to_string_lossy().to_string(),
            "-preview=false".to_string(),
        ];
        if square {
            let shortest = source_width.min(source_height) as f64;
            let mut caire_target = shortest.min(target_width).round() as u32;
            if protect_faces && caire_target < 2 {
                caire_target = 2;
            }
            args.push("-square".to_string());
            args.push("-width".to_string());
            args.push(caire_target.to_string());
            args.push("-height".to_string());
            args.push(caire_target.to_string());
        } else {
            let enlarges = target_width > source_width as f64 || target_height > source_height as f64;
            let floor = |side: Option<f64>| -> Option<u32> {
                let side = side?;
                let value = side.round() as u32;
                if (enlarges || (protect_faces && target_width < 2.0 && target_height < 2.0))
                    && value < 2
                {
                    Some(2)
                } else {
                    Some(value)
                }
            };
            if let Some(value) = floor(width) {
                args.push("-width".to_string());
                args.push(value.to_string());
            }
            if let Some(value) = floor(height) {
                args.push("-height".to_string());
                args.push(value.to_string());
            }
        }
        if protect_faces {
            args.push("-face".to_string());
        }
        args.push("-blur".to_string());
        args.push(blur_radius.round().to_string());
        args.push("-sobel".to_string());
        args.push(sobel.round().to_string());

        let output = super::procs::run("caire", &args, None)?;
        if output.status != 0 {
            let stderr = output.error_line();
            if protect_faces && stderr.contains("without face deformation") {
                return Err(ToolError::invalid_with_code(
                    "INVALID_SETTINGS",
                    format!(
                        "Protect faces can't resize this image to {target_width} x {target_height} without distorting a face. Turn off Protect faces or choose a larger size."
                    ),
                ));
            }
            return Err(ToolError::unprocessable(
                "Content-aware resize failed",
                stderr,
            ));
        }
        let data = std::fs::read(&out_path)
            .map_err(|e| ToolError::failed(format!("Content-aware resize failed: {e}")))?;
        let result = image::load_from_memory(&data)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}_seam.png"),
            content_type: "image/png".to_string(),
            data,
            warnings: Vec::new(),
            result: json!({
                "width": result.width(),
                "height": result.height(),
            }),
            extra_files: Vec::new(),
        }))
    }
}
