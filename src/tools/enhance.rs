//! Amelioration automatique d'une image et mise en page "beautify".

use image::{imageops::FilterType, DynamicImage, Rgba, RgbaImage};
use serde_json::{json, Value};

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Multiplicateurs par preset : correction, CLAHE, normalise, temperature,
/// saturation, nettete, denoise, contraste.
type Preset = [f64; 8];

const PRESETS: [(&str, Preset); 6] = [
    ("auto", [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]),
    (
        "portrait",
        [0.8, 0.7, 1.2, 0.6, 0.5, 1.5, 0.7, 0.8],
    ),
    (
        "landscape",
        [1.0, 1.3, 1.0, 1.4, 1.5, 0.5, 1.3, 1.2],
    ),
    (
        "low-light",
        [1.8, 1.5, 1.0, 0.8, 1.2, 2.0, 1.5, 1.5],
    ),
    ("food", [0.8, 1.1, 1.3, 1.3, 1.2, 0.5, 1.1, 1.0]),
    (
        "document",
        [1.5, 2.0, 1.0, 0.0, 2.0, 2.0, 2.0, 1.5],
    ),
];

/// Convertit une couleur hexadecimale en RGBA.
fn hex_to_rgba(hex: &str, alpha: u8) -> Rgba<u8> {
    let cleaned = hex.trim_start_matches('#');
    let parse = |start: usize| -> u8 {
        u8::from_str_radix(cleaned.get(start..start + 2).unwrap_or("00"), 16).unwrap_or(0)
    };
    Rgba([parse(0), parse(2), parse(4), alpha])
}

/// Mesures de ton et de couleur d'une image.
struct Analysis {
    exposure: f64,
    contrast: f64,
    white_balance: f64,
    saturation: f64,
    sharpness: f64,
    noise: f64,
    red_blue_gap: f64,
    backlit: bool,
}

/// Analyse l'image comme le fait l'amont.
fn analyze(image: &DynamicImage) -> Analysis {
    let rgb = image.to_rgb8();
    let mut total = 0.0f64;
    let mut sum_squares = 0.0f64;
    let mut count = 0.0f64;
    let mut channel_sum = [0.0f64; 3];
    let mut chroma_sum = 0.0f64;
    let mut histogram = [0u64; 256];
    for pixel in rgb.pixels() {
        let luma = 0.2126 * pixel.0[0] as f64 + 0.7152 * pixel.0[1] as f64 + 0.0722 * pixel.0[2] as f64;
        total += luma;
        sum_squares += luma * luma;
        count += 1.0;
        histogram[luma as usize % 256] += 1;
        for channel in 0..3 {
            channel_sum[channel] += pixel.0[channel] as f64;
        }
        let max = pixel.0[0].max(pixel.0[1]).max(pixel.0[2]);
        let min = pixel.0[0].min(pixel.0[1]).min(pixel.0[2]);
        chroma_sum += (max - min) as f64;
    }
    if count == 0.0 {
        return Analysis {
            exposure: 50.0,
            contrast: 50.0,
            white_balance: 50.0,
            saturation: 20.0,
            sharpness: 50.0,
            noise: 50.0,
            red_blue_gap: 0.0,
            backlit: false,
        };
    }
    let mean = total / count;
    let variance = (sum_squares / count - mean * mean).max(0.0);
    let deviation = variance.sqrt();
    let red = channel_sum[0] / count;
    let green = channel_sum[1] / count;
    let blue = channel_sum[2] / count;
    let spread = red.max(green).max(blue) - red.min(green).min(blue);
    let chroma = chroma_sum / count;
    // Entropie de l'histogramme : une image bruitsee a une entropie haute.
    let entropy: f64 = histogram
        .iter()
        .filter(|value| **value > 0)
        .map(|value| {
            let probability = *value as f64 / count;
            -probability * probability.log2()
        })
        .sum();
    // Les zones sombres et claires comptent pour le dos du contre-jour.
    let shadows = histogram[..64].iter().sum::<u64>() as f64 / count;
    let highlights = histogram[192..].iter().sum::<u64>() as f64 / count;
    let backlit = shadows >= 0.15 && highlights >= 0.25;
    Analysis {
        exposure: (mean / 255.0 * 100.0).round(),
        contrast: (deviation / 1.2).round(),
        white_balance: (50.0 - spread * 0.8).round(),
        saturation: (20.0 + chroma * 0.75).round(),
        sharpness: (deviation * 0.8 + 10.0).round(),
        noise: (100.0 - (entropy - 5.0) * 20.0).round(),
        red_blue_gap: red - blue,
        backlit,
    }
}

/// L'analyse d'une image, sous forme JSON (route d'analyse).
pub fn analyze_json(image: &DynamicImage) -> Value {
    let analysis = analyze(image);
    json!({
        "exposure": analysis.exposure,
        "contrast": analysis.contrast,
        "whiteBalance": analysis.white_balance,
        "saturation": analysis.saturation,
        "sharpness": analysis.sharpness,
        "noise": analysis.noise,
        "backlit": analysis.backlit,
    })
}

/// Outil image-enhancement : corrige lumiere, contraste, couleurs, nettete.
pub struct ImageEnhancement;

impl ToolHandler for ImageEnhancement {
    fn id(&self) -> &'static str {
        "image-enhancement"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "mode",
                &["auto", "portrait", "landscape", "low-light", "food", "document"],
                Some("auto"),
            ),
            Field::number_bounded_default("intensity", 0.0, 100.0, 50.0),
            Field::boolean("deepEnhance", false),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let mode = settings
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("auto")
            .to_string();
        let intensity = settings.get("intensity").and_then(|v| v.as_f64()).unwrap_or(50.0);
        let deep_enhance = settings
            .get("deepEnhance")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let analysis = analyze(&image);
        let preset = PRESETS
            .iter()
            .find(|(name, _)| *name == mode)
            .map(|(_, values)| *values)
            .unwrap_or([1.0; 8]);
        let scale = intensity / 50.0;
        let enabled = |name: &str| -> bool {
            ctx.settings
                .get("corrections")
                .and_then(|v| v.get(name))
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
        };

        // Corrections calculees comme en amont.
        let mut brightness = if analysis.exposure < 40.0 {
            ((40.0 - analysis.exposure) * 0.8).clamp(0.0, 60.0)
        } else if analysis.exposure > 60.0 {
            ((60.0 - analysis.exposure) * 0.6).clamp(-60.0, 0.0)
        } else {
            0.0
        };
        if analysis.backlit && mode != "document" {
            brightness = brightness
                .max((analysis.exposure * 100.0).clamp(10.0, 40.0).min(40.0));
        }
        let contrast = if analysis.contrast < 40.0 {
            (40.0 - analysis.contrast) * 0.6
        } else if analysis.contrast > 60.0 {
            (60.0 - analysis.contrast) * 0.6
        } else {
            0.0
        };
        let excess = (analysis.red_blue_gap.abs() - 12.5).max(0.0);
        let temperature = -(excess * 0.4).round().min(60.0);
        let saturation = if analysis.saturation < 40.0 {
            ((40.0 - analysis.saturation) * 0.6).clamp(0.0, 30.0)
        } else if analysis.saturation > 60.0 {
            ((60.0 - analysis.saturation) * 0.4).clamp(-20.0, 0.0)
        } else {
            0.0
        };
        let sharpness = if analysis.sharpness < 40.0 {
            (40.0 - analysis.sharpness).clamp(0.0, 50.0)
        } else {
            0.0
        };
        let denoise = if analysis.noise < 25.0 {
            5.0
        } else if analysis.noise < 35.0 {
            3.0
        } else {
            0.0
        };

        let brightness_adj = brightness * preset[0] * scale;
        let contrast_adj = contrast * preset[7] * scale;
        let temperature_adj = temperature * preset[3] * scale;
        let saturation_adj = saturation * preset[4] * scale;
        let sharpness_adj = sharpness * preset[5] * scale;
        let denoise_adj = denoise * preset[6] * scale;

        // Application avec ImageMagick : meme ordre que l'amont.
        let binary = super::image_ops2::magick_binary().ok_or_else(|| {
            super::procs::missing("ImageMagick", "to enhance an image")
        })?;
        let dir = super::procs::workdir(ctx, "enhance");
        let in_path = dir.join("in.png");
        let out_path = dir.join("out.png");
        let mut buffer = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut buffer), image::ImageFormat::Png)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        std::fs::write(&in_path, &buffer).map_err(|e| ToolError::failed(e.to_string()))?;

        let mut args: Vec<String> = vec![in_path.to_string_lossy().to_string()];
        if brightness_adj.abs() > 1.0 {
            let gamma = (1.0 + brightness_adj.abs() / 100.0).clamp(1.0, 3.0);
            args.push("-gamma".to_string());
            args.push(format!("{gamma:.3}"));
        }
        if contrast_adj.abs() > 1.0 {
            let factor = (1.0 + contrast_adj / 100.0).clamp(0.2, 3.0);
            args.push("-sigmoidal-contrast".to_string());
            args.push(format!("{factor:.3}x50%"));
        }
        if temperature_adj.abs() > 2.0 {
            let t = temperature_adj / 100.0;
            args.push("-channel".to_string());
            args.push("R".to_string());
            args.push("-evaluate".to_string());
            args.push("multiply".to_string());
            args.push(format!("{:.4}", 1.0 + t * 0.15));
            args.push("-channel".to_string());
            args.push("B".to_string());
            args.push("-evaluate".to_string());
            args.push("multiply".to_string());
            args.push(format!("{:.4}", 1.0 - t * 0.15));
            args.push("+channel".to_string());
        }
        if saturation_adj.abs() > 2.0 {
            let factor = (100.0 + saturation_adj).clamp(20.0, 300.0);
            args.push("-modulate".to_string());
            args.push(format!("100,{factor:.2},100"));
        }
        if sharpness_adj > 2.0 {
            let sigma = 0.5 + sharpness_adj / 100.0 * 4.0;
            args.push("-sharpen".to_string());
            args.push(format!("{sigma:.3}x1.0"));
        }
        if denoise_adj >= 2.0 {
            args.push("-median".to_string());
            args.push(if denoise_adj >= 4.0 { "5" } else { "3" }.to_string());
        }
        args.push(out_path.to_string_lossy().to_string());

        let mut command = std::process::Command::new(&binary);
        if binary == "magick" {
            command.arg("convert");
        }
        command.args(&args);
        let output = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|e| ToolError::failed(format!("ImageMagick: {e}")))?;
        let data = std::fs::read(&out_path).ok();
        if !output.status.success() || data.is_none() {
            return Err(ToolError::unprocessable(
                "Processing failed",
                String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .last()
                    .unwrap_or("")
                    .trim(),
            ));
        }

        // Le format et le nom de fichier restent ceux de l'entree.
        let format = super::image_ops2::detect_format(&input.data);
        let (encoded, extension, content_type) = match format {
            image::ImageFormat::Jpeg => (image::ImageFormat::Jpeg, "jpg", "image/jpeg"),
            image::ImageFormat::WebP => (image::ImageFormat::WebP, "webp", "image/webp"),
            image::ImageFormat::Gif => (image::ImageFormat::Gif, "gif", "image/gif"),
            _ => (image::ImageFormat::Png, "png", "image/png"),
        };
        let result_image = image::load_from_memory(&data.unwrap_or_default())
            .map_err(|e| ToolError::failed(e.to_string()))?;
        let out = super::image_ops2::encode(&result_image, encoded, Some(95))?;
        let name = super::image_ops2::base_name_pub(&input.filename);
        // La passe profonde (SCUNet) demande un pack qui n'est pas installe.
        let mut result = Value::Null;
        if deep_enhance {
            result = json!({ "deepEnhanceSkipped": "unavailable" });
        }
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{name}.{extension}"),
            content_type: content_type.to_string(),
            data: out,
            warnings: Vec::new(),
            result,
            extra_files: Vec::new(),
        }))
    }
}

/// Dimensions des presets sociaux.
const SOCIAL_PRESETS: [(&str, u32, u32); 6] = [
    ("twitter", 1600, 900),
    ("linkedin", 1200, 627),
    ("instagram-square", 1080, 1080),
    ("instagram-story", 1080, 1920),
    ("facebook", 1200, 630),
    ("producthunt", 1270, 760),
];

/// Ombre portee : flou, decalage vertical, opacite.
fn shadow_preset(name: &str) -> (f64, f64, f64) {
    match name {
        "none" => (0.0, 0.0, 0.0),
        "medium" => (40.0, 10.0, 35.0),
        "dramatic" => (80.0, 20.0, 50.0),
        _ => (20.0, 4.0, 20.0),
    }
}

/// Flou en boite, suffisant pour une ombre.
fn box_blur(image: &RgbaImage, radius: u32) -> RgbaImage {
    if radius == 0 {
        return image.clone();
    }
    let (width, height) = (image.width(), image.height());
    let source: Vec<u8> = image.as_raw().clone();
    let mut target = RgbaImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0u32; 4];
            let mut count = 0u32;
            for dy in -(radius as i64)..=(radius as i64) {
                for dx in -(radius as i64)..=(radius as i64) {
                    let sx = x as i64 + dx;
                    let sy = y as i64 + dy;
                    if sx < 0 || sy < 0 || sx >= width as i64 || sy >= height as i64 {
                        continue;
                    }
                    let index = ((sy as usize) * width as usize + sx as usize) * 4;
                    for channel in 0..4 {
                        sum[channel] += source[index + channel] as u32;
                    }
                    count += 1;
                }
            }
            let pixel = Rgba([
                (sum[0] / count.max(1)) as u8,
                (sum[1] / count.max(1)) as u8,
                (sum[2] / count.max(1)) as u8,
                (sum[3] / count.max(1)) as u8,
            ]);
            target.put_pixel(x, y, pixel);
        }
    }
    target
}

/// Applique des coins arrondis.
fn round_corners(image: &mut RgbaImage, radius: u32) {
    if radius == 0 {
        return;
    }
    let (width, height) = (image.width(), image.height());
    let radius = radius.min(width / 2).min(height / 2);
    for y in 0..height {
        for x in 0..width {
            let dx = if x < radius {
                radius - x
            } else if x >= width - radius {
                x - (width - radius - 1)
            } else {
                0
            };
            let dy = if y < radius {
                radius - y
            } else if y >= height - radius {
                y - (height - radius - 1)
            } else {
                0
            };
            if dx > 0 && dy > 0 {
                let distance = ((dx * dx + dy * dy) as f64).sqrt();
                if distance > radius as f64 {
                    image.put_pixel(x, y, Rgba([0, 0, 0, 0]));
                }
            }
        }
    }
}

/// Degrade lineaire ou radial.
fn gradient(width: u32, height: u32, stops: &[(Rgba<u8>, f64)], angle: f64, radial: bool) -> RgbaImage {
    let mut canvas = RgbaImage::new(width, height);
    let radians = (angle - 90.0).to_radians();
    for y in 0..height {
        for x in 0..width {
            let ratio = if radial {
                let dx = (x as f64 - width as f64 / 2.0) / (width as f64 / 2.0);
                let dy = (y as f64 - height as f64 / 2.0) / (height as f64 / 2.0);
                (dx * dx + dy * dy).sqrt().clamp(0.0, 1.0)
            } else {
                let projection = ((x as f64 / width.max(1) as f64 - 0.5) * radians.cos()
                    + (y as f64 / height.max(1) as f64 - 0.5) * radians.sin())
                    + 0.5;
                projection.clamp(0.0, 1.0)
            };
            let mut color: [u8; 4] = stops.first().map(|(c, _)| c.0).unwrap_or([0u8, 0, 0, 255]);
            for window in stops.windows(2) {
                let (start_color, start_position) = window[0];
                let (end_color, end_position) = window[1];
                if ratio >= start_position && ratio <= end_position {
                    let span = (end_position - start_position).max(f64::EPSILON);
                    let t = ((ratio - start_position) / span).clamp(0.0, 1.0);
                    color = [
                        (start_color.0[0] as f64 + (end_color.0[0] as f64 - start_color.0[0] as f64) * t) as u8,
                        (start_color.0[1] as f64 + (end_color.0[1] as f64 - start_color.0[1] as f64) * t) as u8,
                        (start_color.0[2] as f64 + (end_color.0[2] as f64 - start_color.0[2] as f64) * t) as u8,
                        (start_color.0[3] as f64 + (end_color.0[3] as f64 - start_color.0[3] as f64) * t) as u8,
                    ];
                    break;
                }
            }
            canvas.put_pixel(x, y, Rgba(color));
        }
    }
    canvas
}

/// Flou gaussien : trois passes de filtre box, comme le fait libvips.
fn gauss_blur(image: &RgbaImage, sigma: f64) -> RgbaImage {
    let radius = (sigma * 3.0).round().max(1.0) as u32;
    let mut result = image.clone();
    for _ in 0..3 {
        result = box_blur(&result, radius);
    }
    result
}
/// Outil beautify : met en page une image (fond, marge, ombre, filigrane).
pub struct Beautify;

impl ToolHandler for Beautify {
    fn id(&self) -> &'static str {
        "beautify"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "backgroundType",
                &["solid", "linear-gradient", "radial-gradient", "image", "transparent"],
                Some("linear-gradient"),
            ),
            Field::hex_color("backgroundColor", "#667eea"),
            Field::number_bounded_default("gradientAngle", 0.0, 360.0, 135.0),
            Field::number_bounded_default("padding", 0.0, 256.0, 64.0),
            Field::number_bounded_default("borderRadius", 0.0, 64.0, 12.0),
            Field::enumeration(
                "shadowPreset",
                &["none", "subtle", "medium", "dramatic", "custom"],
                Some("subtle"),
            ),
            Field::number_bounded_default("shadowBlur", 0.0, 100.0, 20.0),
            Field::number_bounded_default("shadowOffsetX", -50.0, 50.0, 0.0),
            Field::number_bounded_default("shadowOffsetY", -50.0, 50.0, 10.0),
            Field::hex_color("shadowColor", "#000000"),
            Field::number_bounded_default("shadowOpacity", 0.0, 100.0, 30.0),
            Field::text("watermarkText", None),
            Field::enumeration(
                "watermarkPosition",
                &["top-left", "top-right", "bottom-left", "center", "bottom-right"],
                Some("bottom-right"),
            ),
            Field::number_bounded_default("watermarkOpacity", 0.0, 100.0, 50.0),
            Field::enumeration("outputFormat", &["png", "jpeg", "webp"], Some("png")),
            Field::enumeration(
                "socialPreset",
                &["none", "twitter", "linkedin", "instagram-square", "instagram-story", "facebook", "producthunt"],
                Some("none"),
            ),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let background_type = settings
            .get("backgroundType")
            .and_then(|v| v.as_str())
            .unwrap_or("linear-gradient")
            .to_string();
        let background_color = settings
            .get("backgroundColor")
            .and_then(|v| v.as_str())
            .unwrap_or("#667eea")
            .to_string();
        let angle = settings.get("gradientAngle").and_then(|v| v.as_f64()).unwrap_or(135.0);
        let padding = settings.get("padding").and_then(|v| v.as_f64()).unwrap_or(64.0) as u32;
        let border_radius = settings
            .get("borderRadius")
            .and_then(|v| v.as_f64())
            .unwrap_or(12.0) as u32;
        let shadow_name = settings
            .get("shadowPreset")
            .and_then(|v| v.as_str())
            .unwrap_or("subtle")
            .to_string();
        let (mut shadow_blur, mut shadow_offset_y, mut shadow_opacity) =
            shadow_preset(&shadow_name);
        if shadow_name == "custom" {
            shadow_blur = settings.get("shadowBlur").and_then(|v| v.as_f64()).unwrap_or(20.0);
            shadow_offset_y = settings
                .get("shadowOffsetY")
                .and_then(|v| v.as_f64())
                .unwrap_or(10.0);
            shadow_opacity = settings
                .get("shadowOpacity")
                .and_then(|v| v.as_f64())
                .unwrap_or(30.0);
        }
        let shadow_offset_x = settings
            .get("shadowOffsetX")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as i64;
        let shadow_color = settings
            .get("shadowColor")
            .and_then(|v| v.as_str())
            .unwrap_or("#000000")
            .to_string();
        let watermark_text = settings
            .get("watermarkText")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let watermark_position = settings
            .get("watermarkPosition")
            .and_then(|v| v.as_str())
            .unwrap_or("bottom-right")
            .to_string();
        let watermark_opacity = settings
            .get("watermarkOpacity")
            .and_then(|v| v.as_f64())
            .unwrap_or(50.0);
        let output_format = settings
            .get("outputFormat")
            .and_then(|v| v.as_str())
            .unwrap_or("png")
            .to_string();
        let social_preset = settings
            .get("socialPreset")
            .and_then(|v| v.as_str())
            .unwrap_or("none")
            .to_string();

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let mut picture = image.to_rgba8();
        round_corners(&mut picture, border_radius);

        // Les degrades de l'amont par defaut.
        let stops: Vec<(Rgba<u8>, f64)> = match ctx.settings.get("gradientStops").and_then(|v| v.as_array()) {
            Some(list) if list.len() >= 2 => list
                .iter()
                .filter_map(|item| {
                    Some((
                        hex_to_rgba(item.get("color")?.as_str()?, 255),
                        item.get("position")?.as_f64()? / 100.0,
                    ))
                })
                .collect(),
            _ => vec![
                (hex_to_rgba("#667eea", 255), 0.0),
                (hex_to_rgba("#764ba2", 255), 1.0),
            ],
        };

        // Fond.
        let background = match background_type.as_str() {
            "transparent" => RgbaImage::from_pixel(picture.width(), picture.height(), Rgba([0, 0, 0, 0])),
            "image" => {
                // L'image de fond arrive dans le champ "backgroundImage".
                let mut found = None;
                for other in &ctx.inputs {
                    if other.field == "backgroundImage" {
                        found = Some(other.data.clone());
                    }
                }
                match found.and_then(|data| image::load_from_memory(&data).ok()) {
                    Some(background_image) => {
                        let resized = background_image.resize(
                            picture.width(),
                            picture.height(),
                            FilterType::Lanczos3,
                        );
                        resized.to_rgba8()
                    }
                    None => RgbaImage::from_pixel(
                        picture.width(),
                        picture.height(),
                        hex_to_rgba(&background_color, 255),
                    ),
                }
            }
            "linear-gradient" => gradient(
                picture.width(),
                picture.height(),
                &stops,
                angle,
                false,
            ),
            "radial-gradient" => gradient(
                picture.width(),
                picture.height(),
                &stops,
                angle,
                true,
            ),
            _ => RgbaImage::from_pixel(
                picture.width(),
                picture.height(),
                hex_to_rgba(&background_color, 255),
            ),
        };

        // Ombre : la silhouette est etendue, floutee, puis posee sous
        // l image. La toile fait la taille de l image etendue plus deux
        // fois la marge ; l image elle-meme est centree dessus.
        let spread = (shadow_blur * 2.0).ceil() as u32;
        let mut canvas_width = picture.width() + 2 * spread + 2 * padding;
        let mut canvas_height = picture.height() + 2 * spread + 2 * padding;
        let mut canvas = RgbaImage::new(canvas_width, canvas_height);
        if background_type != "transparent" {
            image::imageops::overlay(&mut canvas, &background, 0, 0);
        }
        if shadow_opacity > 0.0 && shadow_blur > 0.0 {
            let mut silhouette = RgbaImage::from_pixel(
                picture.width(),
                picture.height(),
                hex_to_rgba(&shadow_color, shadow_opacity as u8),
            );
            for (x, y, pixel) in picture.enumerate_pixels() {
                if pixel.0[3] == 0 {
                    silhouette.put_pixel(x, y, Rgba([0, 0, 0, 0]));
                }
            }
            // La silhouette est etendue avant d etre floutee : le flou
            // deborde alors de chaque cote.
            let mut extended = RgbaImage::from_pixel(
                picture.width() + 2 * spread,
                picture.height() + 2 * spread,
                Rgba([0, 0, 0, 0]),
            );
            image::imageops::overlay(&mut extended, &silhouette, spread as i64, spread as i64);
            let blurred = gauss_blur(&extended, shadow_blur.max(0.3));
            image::imageops::overlay(
                &mut canvas,
                &blurred,
                padding as i64 + shadow_offset_x,
                padding as i64 + shadow_offset_y as i64,
            );
        }
        image::imageops::overlay(
            &mut canvas,
            &picture,
            (padding + spread) as i64,
            (padding + spread) as i64,
        );

        // Filigrane.
        if !watermark_text.trim().is_empty() {
            draw_watermark(
                &mut canvas,
                &watermark_text,
                &watermark_position,
                watermark_opacity,
            )?;
        }

        // Preset social : l'image est reduite au format, sur le fond dominant.
        if social_preset != "none" {
            if let Some((_, target_width, target_height)) =
                SOCIAL_PRESETS.iter().find(|(name, _, _)| *name == social_preset)
            {
                let dominant = stops.last().map(|(color, _)| color.0).unwrap_or([
                    102, 126, 234, 255,
                ]);
                let mut framed = RgbaImage::from_pixel(
                    *target_width,
                    *target_height,
                    Rgba(dominant),
                );
                let scaled = DynamicImage::ImageRgba8(picture.clone()).resize(
                    *target_width,
                    *target_height,
                    FilterType::Lanczos3,
                );
                let offset_x = (*target_width as i64 - scaled.width() as i64) / 2;
                let offset_y = (*target_height as i64 - scaled.height() as i64) / 2;
                image::imageops::overlay(&mut framed, &scaled, offset_x, offset_y);
                canvas = framed;
                canvas_width = *target_width;
                canvas_height = *target_height;
            }
        }

        let needs_alpha = shadow_opacity > 0.0 && shadow_blur > 0.0
            || border_radius > 0
            || background_type == "transparent";
        let (encoded, extension, content_type) = if needs_alpha && output_format == "jpeg" {
            (image::ImageFormat::Png, "png", "image/png")
        } else {
            match output_format.as_str() {
                "jpeg" => (image::ImageFormat::Jpeg, "jpg", "image/jpeg"),
                "webp" => (image::ImageFormat::WebP, "webp", "image/webp"),
                _ => (image::ImageFormat::Png, "png", "image/png"),
            }
        };
        let data = super::image_ops2::encode(
            &DynamicImage::ImageRgba8(canvas),
            encoded,
            Some(90),
        )?;
        let name = super::image_ops2::base_name_pub(&input.filename);
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{name}.{extension}"),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Dessine le filigrane en bas a droite (et les autres positions).
fn draw_watermark(
    canvas: &mut RgbaImage,
    text: &str,
    position: &str,
    opacity: f64,
) -> Result<(), ToolError> {
    let binary = super::image_ops2::magick_binary().ok_or_else(|| {
        super::procs::missing("ImageMagick", "to draw the watermark")
    })?;
    let font_size = ((canvas.width().min(canvas.height()) as f64 * 0.03).round() as u32).max(12);
    let (x, y, anchor) = match position {
        "top-left" => (font_size as f64, font_size as f64 * 2.0, "start"),
        "top-right" => (
            canvas.width() as f64 - font_size as f64,
            font_size as f64 * 2.0,
            "end",
        ),
        "bottom-left" => (
            font_size as f64,
            canvas.height() as f64 - font_size as f64,
            "start",
        ),
        "center" => (
            canvas.width() as f64 / 2.0,
            canvas.height() as f64 / 2.0,
            "middle",
        ),
        _ => (
            canvas.width() as f64 - font_size as f64,
            canvas.height() as f64 - font_size as f64,
            "end",
        ),
    };
    let dir = std::env::temp_dir().join(format!("snapotter-wm-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&dir);
    let in_path = dir.join("in.png");
    let out_path = dir.join("out.png");
    let mut buffer = Vec::new();
    DynamicImage::ImageRgba8(canvas.clone())
        .write_to(&mut std::io::Cursor::new(&mut buffer), image::ImageFormat::Png)
        .map_err(|e| ToolError::failed(e.to_string()))?;
    std::fs::write(&in_path, &buffer).map_err(|e| ToolError::failed(e.to_string()))?;
    let mut command = std::process::Command::new(&binary);
    if binary == "magick" {
        command.arg("convert");
    }
    command
        .arg(&in_path)
        .arg("-font")
        .arg("DejaVu-Sans")
        .arg("-pointsize")
        .arg(font_size.to_string())
        .arg("-fill")
        .arg(format!("rgba(255,255,255,{opacity:.2})"))
        .arg("-gravity")
        .arg("Northwest")
        .arg("-draw")
        .arg(format!("text {x},{y} '{}'", text.replace('\'', "\\'")))
        .arg(&out_path);
    let output = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| ToolError::failed(format!("ImageMagick: {e}")))?;
    let data = std::fs::read(&out_path).ok();
    let _ = std::fs::remove_dir_all(&dir);
    if let Some(data) = data {
        if let Ok(updated) = image::load_from_memory(&data) {
            *canvas = updated.to_rgba8();
        }
    }
    Ok(())
}
