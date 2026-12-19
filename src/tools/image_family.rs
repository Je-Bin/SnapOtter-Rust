//! Famille image : recadrage, rotation, niveaux de gris, compression.
//!
//! Les comportements sont repris de packages/image-engine de l'amont
//! (crop.ts, rotate.ts, grayscale.ts) et des routes correspondantes, avec les
//! memes messages d'erreur.

use std::io::Cursor;

use image::{DynamicImage, ImageFormat, ImageReader};
use serde_json::{json, Value};

use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolErrorKind, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Decode une image en memoire.
fn decode(data: &[u8]) -> Result<DynamicImage, ToolError> {
    ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| ToolError::invalid(format!("Cannot read image: {e}")))?
        .decode()
        .map_err(|e| ToolError::invalid(format!("Cannot decode image: {e}")))
}

/// Format de sortie : celui de l'entree, comme inputOutputFormat en amont.
fn output_format(data: &[u8]) -> ImageFormat {
    ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.format())
        .unwrap_or(ImageFormat::Png)
}

/// Extension et type MIME associes a un format.
pub fn format_info(format: ImageFormat) -> (&'static str, &'static str) {
    match format {
        ImageFormat::Png => ("png", "image/png"),
        ImageFormat::Jpeg => ("jpg", "image/jpeg"),
        ImageFormat::WebP => ("webp", "image/webp"),
        ImageFormat::Gif => ("gif", "image/gif"),
        ImageFormat::Tiff => ("tiff", "image/tiff"),
        ImageFormat::Bmp => ("bmp", "image/bmp"),
        _ => ("bin", "application/octet-stream"),
    }
}

/// Remplace l'extension d'un nom de fichier.
pub fn replace_extension(filename: &str, extension: &str) -> String {
    let base = filename
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| filename.to_string());
    format!("{base}.{extension}")
}

/// Encode une image. La qualite JPEG par defaut est 80, comme sharp.
pub fn encode(
    img: &DynamicImage,
    format: ImageFormat,
    quality: Option<u8>,
) -> Result<Vec<u8>, ToolError> {
    let mut out: Vec<u8> = Vec::new();
    let cursor = Cursor::new(&mut out);
    match format {
        ImageFormat::Jpeg => {
            let quality = quality.unwrap_or(80).clamp(1, 100);
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(cursor, quality);
            encoder
                .encode_image(&img.to_rgb8())
                .map_err(|e| ToolError::failed(format!("Cannot encode image: {e}")))?;
        }
        _ => {
            let mut cursor = cursor;
            img.write_to(&mut cursor, format)
                .map_err(|e| ToolError::failed(format!("Cannot encode image: {e}")))?;
        }
    }
    Ok(out)
}

/// Erreur d'entree de l'outil, avec son code (comme ToolInputError en amont).
fn input_error(code: &str, message: impl Into<String>) -> ToolError {
    ToolError {
        kind: ToolErrorKind::InvalidInput,
        message: message.into(),
        path: None,
        code: Some(code.to_string()),
        details: None,
    }
}

/// Outil crop : decoupe une zone de l'image.
pub struct Crop;

impl ToolHandler for Crop {
    fn id(&self) -> &'static str {
        "crop"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let fields = [
            Field::number_bounded("left", 0.0, f64::MAX),
            Field::number_bounded("top", 0.0, f64::MAX),
            Field::number("width"),
            Field::number("height"),
            Field::enumeration("unit", &["px", "percent"], None),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let unit = settings.get("unit").and_then(|v| v.as_str()).unwrap_or("px");
        let left = settings.get("left").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let top = settings.get("top").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let width = settings.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let height = settings.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0);

        let img = decode(&input.data)?;
        let (img_width, img_height) = (img.width() as f64, img.height() as f64);

        let (left, top, width, height) = if unit == "percent" {
            (
                ((left / 100.0) * img_width).round(),
                ((top / 100.0) * img_height).round(),
                ((width / 100.0) * img_width).round(),
                ((height / 100.0) * img_height).round(),
            )
        } else {
            (left.round(), top.round(), width.round(), height.round())
        };

        if width <= 0.0 || height <= 0.0 {
            return Err(input_error(
                "INVALID_SETTINGS",
                "Crop width and height must be greater than 0",
            ));
        }
        if left < 0.0 || top < 0.0 {
            return Err(input_error(
                "INVALID_SETTINGS",
                "Crop left and top must be non-negative",
            ));
        }
        if left + width > img_width {
            return Err(input_error(
                "INVALID_SETTINGS",
                format!(
                    "Crop region exceeds image width: left({}) + width({}) > {}",
                    left as i64, width as i64, img_width as i64
                ),
            ));
        }
        if top + height > img_height {
            return Err(input_error(
                "INVALID_SETTINGS",
                format!(
                    "Crop region exceeds image height: top({}) + height({}) > {}",
                    top as i64, height as i64, img_height as i64
                ),
            ));
        }

        let output = img.crop_imm(left as u32, top as u32, width as u32, height as u32);
        let format = output_format(&input.data);
        let data = encode(&output, format, None)?;
        let (extension, content_type) = format_info(format);

        Ok(ToolOutcome::File(ToolOutput {
            filename: replace_extension(&input.filename, extension),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            extra_files: Vec::new(),
            result: Value::Null,
        }))
    }
}

/// Rotation d'un angle quelconque, avec couleur de fond.
///
/// Comme libvips, le canevas est agrandi pour contenir l'image tournee :
/// 64x64 a 45 degres donnent 91x91. Les coins non couverts prennent la
/// couleur de fond.
fn rotate_arbitrary(img: &DynamicImage, degrees: f64, background: [u8; 4]) -> DynamicImage {
    let (width, height) = (img.width(), img.height());
    let source = img.to_rgba8();
    let radians = degrees.to_radians();
    let (sin, cos) = radians.sin_cos();
    // Taille du canevas tourne (comme libvips) : la diagonale projetee.
    let new_width = ((width as f64 * cos.abs()) + (height as f64 * sin.abs())).round() as u32;
    let new_height = ((width as f64 * sin.abs()) + (height as f64 * cos.abs())).round() as u32;
    let mut target = image::RgbaImage::new(new_width.max(1), new_height.max(1));
    let center_x = new_width as f64 / 2.0;
    let center_y = new_height as f64 / 2.0;
    let source_center_x = width as f64 / 2.0;
    let source_center_y = height as f64 / 2.0;

    for (x, y, pixel) in target.enumerate_pixels_mut() {
        let dx = x as f64 + 0.5 - center_x;
        let dy = y as f64 + 0.5 - center_y;
        // Rotation inverse pour retrouver le point source (sens identique a
        // sharp, verifie par le harnais de parite).
        let src_x = cos * dx + sin * dy + source_center_x - 0.5;
        let src_y = -sin * dx + cos * dy + source_center_y - 0.5;
        if src_x < 0.0 || src_y < 0.0 || src_x > width as f64 - 1.0 || src_y > height as f64 - 1.0 {
            *pixel = image::Rgba(background);
            continue;
        }
        let x0 = src_x.floor() as u32;
        let y0 = src_y.floor() as u32;
        let x1 = (x0 + 1).min(width - 1);
        let y1 = (y0 + 1).min(height - 1);
        let fx = (src_x - x0 as f64) as f32;
        let fy = (src_y - y0 as f64) as f32;
        let p00 = source.get_pixel(x0, y0).0;
        let p01 = source.get_pixel(x0, y1).0;
        let p10 = source.get_pixel(x1, y0).0;
        let p11 = source.get_pixel(x1, y1).0;
        let mut out = [0u8; 4];
        for c in 0..4 {
            let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
            let bottom = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
            out[c] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
        }
        *pixel = image::Rgba(out);
    }
    // Sans alpha ni fond transparent, le resultat reste en RGB comme sharp.
    if !img.color().has_alpha() && background[3] == 255 {
        return DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(target).to_rgb8());
    }
    DynamicImage::ImageRgba8(target)
}

/// Applique la rotation et les miroirs a une image.
///
/// L'amont tourne par sharp (libvips) : on passe par le meme moteur, pour
/// un rendu identique. Les angles multiples de 90 sont un simple
/// permutation de pixels, comme chez sharp.
fn turn(
    image: &DynamicImage,
    bytes: &[u8],
    extension: &str,
    normalized: f64,
    horizontal: bool,
    vertical: bool,
) -> DynamicImage {
    let mut output = image.clone();
    if normalized != 0.0 {
        if normalized % 90.0 == 0.0 {
            output = match normalized as u32 {
                90 => output.rotate90(),
                180 => output.rotate180(),
                270 => output.rotate270(),
                _ => output,
            };
        } else {
            let rotated = super::vips::rotate(bytes, extension, normalized)
                .ok()
                .and_then(|png| decode(&png).ok());
            match rotated {
                Some(turned) => output = turned,
                None => {
                    let background = [0, 0, 0, 255];
                    output = rotate_arbitrary(&output, normalized, background);
                }
            }
        }
    }
    if horizontal {
        output = output.fliph();
    }
    if vertical {
        output = output.flipv();
    }
    output
}

/// Outil rotate : rotation et miroir.
pub struct Rotate;

impl ToolHandler for Rotate {
    fn id(&self) -> &'static str {
        "rotate"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let fields = [
            Field {
                name: "angle",
                kind: FieldKind::Number {
                    min: None,
                    max: None,
                    integer: false,
                    positive: false,
                    default: Some(0.0),
                },
                required: false,
            },
            Field::boolean("horizontal", false),
            // L'instance en service ne connait pas l'option transparent : le
            // reglage est ignore et le fond reste noir.
            Field::boolean("vertical", false),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let angle = settings.get("angle").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let horizontal = settings.get("horizontal").and_then(|v| v.as_bool()).unwrap_or(false);
        let vertical = settings.get("vertical").and_then(|v| v.as_bool()).unwrap_or(false);

        let img = decode(&input.data)?;
        let format = output_format(&input.data);
        let alpha_format = matches!(
            format,
            ImageFormat::Png | ImageFormat::WebP | ImageFormat::Tiff
        );

        let normalized = ((angle % 360.0) + 360.0) % 360.0;
        let extension = input
            .filename
            .rsplit_once('.')
            .map(|(_, ext)| ext)
            .unwrap_or("png");

        // L'amont traite les animations image par image : l'animation est
        // conservee.
        if let Some(loaded) = super::animated::read(&input.data) {
            let mut frames = Vec::with_capacity(loaded.animation.frames.len());
            for (delay, frame) in &loaded.animation.frames {
                let mut png = Vec::new();
                frame
                    .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                let turned = turn(frame, &png, "png", normalized, horizontal, vertical);
                frames.push((*delay, turned));
            }
            let data = super::animated::write(&super::animated::Loaded {
                animation: super::animated::Animation {
                    frames,
                    repeat: loaded.animation.repeat,
                },
                webp: loaded.webp,
            })?;
            let (extension, content_type) = if loaded.webp {
                ("webp", "image/webp")
            } else {
                ("gif", "image/gif")
            };
            return Ok(ToolOutcome::File(ToolOutput {
                filename: replace_extension(&input.filename, extension),
                content_type: content_type.to_string(),
                data,
                warnings: Vec::new(),
                extra_files: Vec::new(),
                result: Value::Null,
            }));
        }

        let _ = alpha_format;
        let output = turn(&img, &input.data, extension, normalized, horizontal, vertical);

        let data = encode(&output, format, None)?;
        let (extension, content_type) = format_info(format);

        Ok(ToolOutcome::File(ToolOutput {
            filename: replace_extension(&input.filename, extension),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            extra_files: Vec::new(),
            result: Value::Null,
        }))
    }
}

/// Outil grayscale : passage en niveaux de gris.
pub struct Grayscale;

impl ToolHandler for Grayscale {
    fn id(&self) -> &'static str {
        "grayscale"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let img = decode(&input.data)?;
        let format = output_format(&input.data);

        // Luminance Rec.709, comme sharp (la crate image utilise Rec.601).
        let rgb = img.to_rgb8();
        let mut luma = image::GrayImage::new(rgb.width(), rgb.height());
        for (source, target) in rgb.pixels().zip(luma.pixels_mut()) {
            let [r, g, b] = source.0;
            let value = (0.2126f32 * r as f32 + 0.7152f32 * g as f32 + 0.0722f32 * b as f32)
                .round()
                .clamp(0.0, 255.0) as u8;
            *target = image::Luma([value]);
        }
        let output = DynamicImage::ImageLuma8(luma);

        let data = encode(&output, format, None)?;
        let (extension, content_type) = format_info(format);

        Ok(ToolOutcome::File(ToolOutput {
            filename: replace_extension(&input.filename, extension),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            extra_files: Vec::new(),
            result: Value::Null,
        }))
    }
}

/// Outil compress : recompression avec un niveau de qualite.
pub struct Compress;

impl ToolHandler for Compress {
    fn id(&self) -> &'static str {
        "compress"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let fields = [
            Field::enumeration("mode", &["quality", "targetSize", "minSize"], Some("quality")),
            Field {
                name: "quality",
                kind: FieldKind::Number {
                    min: Some(1.0),
                    max: Some(100.0),
                    integer: true,
                    positive: false,
                    default: None,
                },
                required: false,
            },
            Field::number_optional("targetSizeKb"),
            Field::number_optional("minSizeKb"),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let mode = settings.get("mode").and_then(|v| v.as_str()).unwrap_or("quality");
        let quality = settings.get("quality").and_then(|v| v.as_f64()).map(|v| v as u8);
        let target_size_kb = settings.get("targetSizeKb").and_then(|v| v.as_f64()).map(|v| v as u64);
        if mode == "targetSize" && !settings.contains_key("targetSizeKb") {
            return Err(ToolError::invalid_at(
                "targetSizeKb",
                "targetSizeKb is required when mode is targetSize",
            ));
        }
        if mode == "minSize" && !settings.contains_key("minSizeKb") {
            return Err(ToolError::invalid_at(
                "minSizeKb",
                "minSizeKb is required when mode is minSize",
            ));
        }

        let img = decode(&input.data)?;
        let format = output_format(&input.data);

        // Mode taille cible : on descend la qualite tant que le fichier
        // depasse la cible, comme le fait l'amont.
        let mut result = Value::Null;
        let data = if mode == "targetSize" {
            let target_kb = target_size_kb.unwrap_or(0);
            let target_bytes = (target_kb as u64) * 1024;
            let mut quality = quality.unwrap_or(90);
            let mut encoded = encode(&img, format, Some(quality))?;
            while encoded.len() as u64 > target_bytes && quality > 20 {
                quality = quality.saturating_sub(10).max(10);
                encoded = encode(&img, format, Some(quality))?;
            }
            result = json!({ "targetKb": target_kb });
            encoded
        } else {
            encode(&img, format, quality)?
        };
        let (extension, content_type) = format_info(format);

        Ok(ToolOutcome::File(ToolOutput {
            filename: replace_extension(&input.filename, extension),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            extra_files: Vec::new(),
            result,
        }))
    }
}