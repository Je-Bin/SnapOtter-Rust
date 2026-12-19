//! Amelioration automatique d'une image et mise en page "beautify".

use std::io::Cursor;

use image::{imageops::FilterType, DynamicImage, ImageFormat, Rgba, RgbaImage};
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

/// La longueur maximale du cote sur lequel la tone et la chroma sont
/// mesurees, comme l amont.
const TONE_SAMPLE_EDGE: u32 = 256;

/// Part de l image en ombre pour qu elle soit jugee contre-jour.
const BACKLIT_SHADOW_SHARE: f64 = 0.15;
/// Part de l image en hautes lumieres pour qu elle soit jugee contre-jour.
const BACKLIT_HIGHLIGHT_SHARE: f64 = 0.25;
/// Ecart de lumiere minimal entre la zone claire et le reste.
const BACKLIT_LIGHT_LEAD: f64 = 20.0;
/// Ecart rouge-bleu sous lequel l equilibre des blancs est laisse tel quel.
const WB_DEAD_ZONE: f64 = 12.5;
/// Chroma moyen sous lequel une photo est jugee neutre.
const NEUTRAL_CHROMA: f64 = 6.0;
/// Chroma maximal d une teinte.
const TINT_MAX_CHROMA: f64 = 15.0;
/// Marge de teinte au-dessus de la dispersion des canaux.
const TINT_MARGIN: f64 = 3.0;

/// Les notes de qualite d une image, comme l amont.
struct Scores {
    exposure: f64,
    contrast: f64,
    white_balance: f64,
    saturation: f64,
    sharpness: f64,
    noise: f64,
}

/// Mesures de ton et de couleur d une image.
struct Analysis {
    scores: Scores,
    red_blue_gap: f64,
    backlit: bool,
    neutral: bool,
    /// Part de l image en ombre.
    shadows: f64,
}

/// La luminance ponderee BT.601, comme l amont.
fn luma(pixel: &[u8; 3]) -> f64 {
    0.299 * pixel[0] as f64 + 0.587 * pixel[1] as f64 + 0.114 * pixel[2] as f64
}

/// La distribution des tons, mesuree sur une vignette.
struct Tones {
    shadows: f64,
    highlights: f64,
    top_lead: f64,
    border_lead: f64,
}

/// La vignette sur laquelle la tone et la chroma sont mesurees.
fn sample_thumbnail(image: &DynamicImage) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    if width.max(height) <= TONE_SAMPLE_EDGE {
        return image.clone();
    }
    image.thumbnail(TONE_SAMPLE_EDGE, TONE_SAMPLE_EDGE)
}

/// La distribution des tons : part des ombres, part des hautes lumieres, et
/// ou se trouve la lumiere.
fn measure_tones(sample: &DynamicImage) -> Tones {
    let grey = sample.to_luma8();
    let (width, height) = (grey.width() as usize, grey.height() as usize);
    if width == 0 || height == 0 {
        return Tones { shadows: 0.0, highlights: 0.0, top_lead: 0.0, border_lead: 0.0 };
    }
    let mut sums = [0.0f64; 4];
    let mut counts = [0u64; 4];
    let mut shadows = 0u64;
    let mut highlights = 0u64;
    for y in 0..height {
        let band = if y < height / 3 {
            Some(0)
        } else if y >= (height * 2) / 3 {
            Some(1)
        } else {
            None
        };
        let mid_row = y >= height / 4 && y < (height * 3) / 4;
        for x in 0..width {
            let value = grey.get_pixel(x as u32, y as u32)[0];
            if value < 64 {
                shadows += 1;
            } else if value >= 192 {
                highlights += 1;
            }
            if let Some(index) = band {
                sums[index] += value as f64;
                counts[index] += 1;
            }
            let ring = if mid_row && x >= width / 4 && x < (width * 3) / 4 {
                2
            } else {
                3
            };
            sums[ring] += value as f64;
            counts[ring] += 1;
        }
    }
    let mean = |index: usize| {
        if counts[index] > 0 {
            sums[index] / counts[index] as f64
        } else {
            0.0
        }
    };
    let total = (width * height).max(1) as f64;
    Tones {
        shadows: shadows as f64 / total,
        highlights: highlights as f64 / total,
        top_lead: mean(0) - mean(1),
        border_lead: mean(3) - mean(2),
    }
}

/// Le chroma moyen par pixel : l ecart max-min des canaux.
fn measure_chroma(sample: &DynamicImage) -> f64 {
    let rgb = sample.to_rgb8();
    let mut sum = 0.0f64;
    let mut count = 0.0f64;
    for pixel in rgb.pixels() {
        let max = pixel.0[0].max(pixel.0[1]).max(pixel.0[2]);
        let min = pixel.0[0].min(pixel.0[1]).min(pixel.0[2]);
        sum += (max - min) as f64;
        count += 1.0;
    }
    if count > 0.0 {
        sum / count
    } else {
        0.0
    }
}

/// Borne une valeur entre deux bornes.
fn clamp(value: f64, low: f64, high: f64) -> f64 {
    value.max(low).min(high)
}

/// Analyse l'image comme le fait l amont.
fn analyze(image: &DynamicImage) -> Analysis {
    let rgb = image.to_rgb8();
    let pixels = (rgb.width() as f64) * (rgb.height() as f64);
    if pixels == 0.0 {
        return Analysis {
            scores: Scores {
                exposure: 50.0,
                contrast: 50.0,
                white_balance: 50.0,
                saturation: 20.0,
                sharpness: 50.0,
                noise: 50.0,
            },
            red_blue_gap: 0.0,
            backlit: false,
            neutral: true,
            shadows: 0.0,
        };
    }
    let mut sums = [0.0f64; 3];
    let mut squares = [0.0f64; 3];
    let mut histogram = [0u64; 256];
    for pixel in rgb.pixels() {
        for channel in 0..3 {
            let value = pixel.0[channel] as f64;
            sums[channel] += value;
            squares[channel] += value * value;
        }
        histogram[luma(&pixel.0).round().clamp(0.0, 255.0) as usize] += 1;
    }
    let mut means = [0.0f64; 3];
    let mut stdevs = [0.0f64; 3];
    for channel in 0..3 {
        means[channel] = sums[channel] / pixels;
        let variance = (squares[channel] / pixels - means[channel] * means[channel]).max(0.0);
        stdevs[channel] = variance.sqrt();
    }
    let mean_lum = 0.299 * means[0] + 0.587 * means[1] + 0.114 * means[2];
    let stdev_lum = 0.299 * stdevs[0] + 0.587 * stdevs[1] + 0.114 * stdevs[2];
    let entropy: f64 = histogram
        .iter()
        .filter(|value| **value > 0)
        .map(|value| {
            let probability = *value as f64 / pixels;
            -probability * probability.log2()
        })
        .sum();

    let sample = sample_thumbnail(image);
    let chroma = measure_chroma(&sample);
    let tones = measure_tones(&sample);
    let spread = means[0].max(means[1]).max(means[2]) - means[0].min(means[1]).min(means[2]);
    let neutral = chroma < NEUTRAL_CHROMA || (chroma < TINT_MAX_CHROMA && chroma - spread < TINT_MARGIN);
    let backlit = tones.shadows >= BACKLIT_SHADOW_SHARE
        && tones.highlights >= BACKLIT_HIGHLIGHT_SHARE
        && tones.top_lead.max(tones.border_lead) >= BACKLIT_LIGHT_LEAD;

    let scores = Scores {
        exposure: clamp((mean_lum / 255.0 * 100.0).round(), 0.0, 100.0),
        contrast: clamp((stdev_lum / 1.2).round(), 0.0, 100.0),
        white_balance: clamp((50.0 - spread * 0.8).round(), 0.0, 100.0),
        saturation: clamp((20.0 + chroma * 0.75).round(), 0.0, 100.0),
        sharpness: clamp((stdev_lum * 0.8 + 10.0).round(), 0.0, 100.0),
        noise: clamp((100.0 - (entropy - 5.0) * 20.0).round(), 0.0, 100.0),
    };
    Analysis {
        scores,
        red_blue_gap: means[0] - means[2],
        backlit,
        neutral,
        shadows: tones.shadows,
    }
}

/// Une correction nulle dans la zone [lo, hi], et proportionnelle au-dehors.
fn dead_zone_correction(score: f64, low: f64, high: f64, factor: f64) -> f64 {
    if score >= low && score <= high {
        return 0.0;
    }
    if score < low {
        return clamp(((low - score) * factor).round(), 0.0, 60.0);
    }
    clamp(((high - score) * factor).round(), -60.0, 0.0)
}

/// La correction d equilibre des blancs, sur l axe rouge-bleu.
fn white_balance_correction(red_blue_gap: f64) -> f64 {
    let excess = red_blue_gap.abs() - WB_DEAD_ZONE;
    if excess <= 0.0 {
        return 0.0;
    }
    let magnitude = clamp((excess * 0.4).round(), 0.0, 60.0);
    if red_blue_gap > 0.0 {
        -magnitude
    } else {
        magnitude
    }
}

/// Les corrections calculees, comme l amont.
fn compute_corrections(analysis: &Analysis) -> Value {
    let scores = &analysis.scores;
    let mean_based = dead_zone_correction(scores.exposure, 40.0, 60.0, 0.8);
    let brightness = if analysis.backlit {
        mean_based.max(clamp((analysis.shadows * 100.0).round(), 10.0, 40.0))
    } else {
        mean_based
    };
    let contrast = dead_zone_correction(scores.contrast, 40.0, 60.0, 0.6);
    let temperature = white_balance_correction(analysis.red_blue_gap);
    let saturation = if scores.saturation < 40.0 && !analysis.neutral {
        clamp(((40.0 - scores.saturation) * 0.6).round(), 0.0, 30.0)
    } else if scores.saturation > 60.0 {
        clamp(((60.0 - scores.saturation) * 0.4).round(), -20.0, 0.0)
    } else {
        0.0
    };
    let sharpness = if scores.sharpness < 40.0 {
        clamp(((40.0 - scores.sharpness) * 1.0).round(), 0.0, 50.0)
    } else {
        0.0
    };
    let denoise = if scores.noise < 25.0 {
        5.0
    } else if scores.noise < 35.0 {
        3.0
    } else {
        0.0
    };
    let mut corrections = json!({
        "brightness": brightness,
        "contrast": contrast,
        "temperature": temperature,
        "saturation": saturation,
        "sharpness": sharpness,
        "denoise": denoise,
    });
    if analysis.backlit {
        corrections["backlit"] = json!(true);
    }
    corrections
}

/// Les problemes detectes, comme l amont.
fn detect_issues(analysis: &Analysis) -> Vec<&'static str> {
    let scores = &analysis.scores;
    let mut issues = Vec::new();
    if scores.exposure < 35.0 {
        issues.push("underexposed");
    }
    if scores.exposure > 70.0 && !analysis.backlit {
        issues.push("overexposed");
    }
    if scores.contrast < 35.0 {
        issues.push("low-contrast");
    }
    if scores.white_balance < 35.0 {
        issues.push("color-cast");
    }
    if scores.saturation < 30.0 && !analysis.neutral {
        issues.push("desaturated");
    }
    if scores.sharpness < 35.0 {
        issues.push("soft-focus");
    }
    if scores.noise < 30.0 {
        issues.push("noisy");
    }
    issues
}

/// Le mode d amelioration suggere, comme l amont.
fn suggest_mode(analysis: &Analysis) -> &'static str {
    let scores = &analysis.scores;
    if scores.exposure < 30.0 {
        return "low-light";
    }
    if scores.contrast > 60.0 && scores.saturation < 30.0 {
        return "document";
    }
    "auto"
}

/// L analyse d une image, sous forme JSON (route d analyse).
///
/// Le schema est celui de l amont : les notes, les corrections, les
/// problemes detectes et le mode suggere. Le front le consomme tel quel.
pub fn analyze_json(image: &DynamicImage) -> Value {
    let analysis = analyze(image);
    let scores = &analysis.scores;
    json!({
        "scores": {
            "exposure": scores.exposure,
            "contrast": scores.contrast,
            "whiteBalance": scores.white_balance,
            "saturation": scores.saturation,
            "sharpness": scores.sharpness,
            "noise": scores.noise,
        },
        "corrections": compute_corrections(&analysis),
        "issues": detect_issues(&analysis),
        "suggestedMode": suggest_mode(&analysis),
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

        // Les corrections calculees comme en amont, puis multiplies par le
        // preset du mode et par l intensite.
        let corrections = compute_corrections(&analysis);
        let brightness = corrections["brightness"].as_f64().unwrap_or(0.0);
        let contrast = corrections["contrast"].as_f64().unwrap_or(0.0);
        let temperature = corrections["temperature"].as_f64().unwrap_or(0.0);
        let saturation = corrections["saturation"].as_f64().unwrap_or(0.0);
        let sharpness = corrections["sharpness"].as_f64().unwrap_or(0.0);
        let denoise = corrections["denoise"].as_f64().unwrap_or(0.0);

        let brightness_adj = brightness * preset[0] * scale;
        let contrast_adj = contrast * preset[1] * scale;
        let temperature_adj = temperature * preset[2] * scale;
        let saturation_adj = saturation * preset[3] * scale;
        let sharpness_adj = sharpness * preset[4] * scale;
        let denoise_adj = denoise * preset[5] * scale;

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
///
/// L'amont rend un masque SVG (librsvg) et le compose en "dest-in" sur
/// l'image. Le port fait de meme avec rsvg-convert : le masque est alors
/// identique pixel par pixel, anticrenelage compris. Le repli manuel sert
/// quand rsvg-convert est absent.
fn round_corners(image: &mut RgbaImage, radius: u32) {
    if radius == 0 {
        return;
    }
    if round_corners_svg(image, radius) {
        return;
    }
    round_corners_manual(image, radius);
}

/// Coins arrondis : masque SVG rendu par librsvg, comme l'amont.
fn round_corners_svg(image: &mut RgbaImage, radius: u32) -> bool {
    let (width, height) = (image.width(), image.height());
    let limit = (width.min(height) / 2) as f64;
    let radius = (radius as f64).min(limit);
    let Some(binary) = super::procs::which("rsvg-convert") else {
        return false;
    };
    let dir = std::env::temp_dir().join(format!("snapotter-mask-{}", uuid::Uuid::new_v4()));
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let svg_path = dir.join("mask.svg");
    let png_path = dir.join("mask.png");
    let svg = format!(
        "<svg width=\"{width}\" height=\"{height}\"><rect x=\"0\" y=\"0\" width=\"{width}\" \
         height=\"{height}\" rx=\"{radius}\" ry=\"{radius}\" fill=\"white\"/></svg>"
    );
    if std::fs::write(&svg_path, svg.as_bytes()).is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        return false;
    }
    let rendered = std::process::Command::new(binary)
        .arg("-o")
        .arg(&png_path)
        .arg(&svg_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    let mask = std::fs::read(&png_path).ok();
    let _ = std::fs::remove_dir_all(&dir);
    if !rendered {
        return false;
    }
    let Some(mask) = mask else {
        return false;
    };
    let Ok(decoded) = super::image_ops2::decode(&mask) else {
        return false;
    };
    let mask = decoded.to_rgba8();
    if mask.width() != width || mask.height() != height {
        return false;
    }
    // Composition "dest-in" : l alpha de l image est multiplie par celui du
    // masque, la couleur ne change pas.
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let mask_alpha = mask.get_pixel(x, y).0[3] as u32;
        let alpha = pixel.0[3] as u32;
        pixel.0[3] = ((alpha * mask_alpha) / 255) as u8;
    }
    true
}

/// Coins arrondis sans rendu vectoriel (repli).
fn round_corners_manual(image: &mut RgbaImage, radius: u32) {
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

/// Flou gaussien par libvips, comme le fait sharp. Rend None quand le
/// binaire vips est absent.
fn gauss_blur_vips(image: &RgbaImage, sigma: f64) -> Option<RgbaImage> {
    if !super::vips::available() {
        return None;
    }
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    let blurred = super::vips::gaussblur_padded(&png, sigma).ok()?;
    super::image_ops2::decode(&blurred).ok().map(|decoded| decoded.to_rgba8())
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

        // Geometrie de l ombre : comme l'amont, la toile qui recoit l image
        // et son ombre est plus grande que l image, et l image est decalee
        // pour que l ombre tombe a son decalage.
        let spread = (shadow_blur * 2.0).ceil() as u32;
        let offset_x = shadow_offset_x;
        let offset_y = shadow_offset_y as i64;
        let pad_left = (spread as i64 - offset_x).max(0) as u32;
        let pad_right = (spread as i64 + offset_x).max(0) as u32;
        let pad_top = (spread as i64 - offset_y).max(0) as u32;
        let pad_bottom = (spread as i64 + offset_y).max(0) as u32;
        let framed_width = picture.width() + pad_left + pad_right;
        let framed_height = picture.height() + pad_top + pad_bottom;
        let mut canvas_width = framed_width + 2 * padding;
        let mut canvas_height = framed_height + 2 * padding;

        // Fond.
        let background = match background_type.as_str() {
            "transparent" => RgbaImage::from_pixel(canvas_width, canvas_height, Rgba([0, 0, 0, 0])),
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
                            canvas_width,
                            canvas_height,
                            FilterType::Lanczos3,
                        );
                        resized.to_rgba8()
                    }
                    None => RgbaImage::from_pixel(
                        canvas_width,
                        canvas_height,
                        hex_to_rgba(&background_color, 255),
                    ),
                }
            }
            "linear-gradient" => gradient(
                canvas_width,
                canvas_height,
                &stops,
                angle,
                false,
            ),
            "radial-gradient" => gradient(
                canvas_width,
                canvas_height,
                &stops,
                angle,
                true,
            ),
            _ => RgbaImage::from_pixel(
                canvas_width,
                canvas_height,
                hex_to_rgba(&background_color, 255),
            ),
        };

        // Ombre : comme l amont, la silhouette de l image est teintee de la
        // couleur de l ombre, floutee sur son cadre, puis posee sous l image.
        let mut framed = RgbaImage::new(framed_width, framed_height);
        if shadow_opacity > 0.0 && shadow_blur > 0.0 {
            let alpha = (shadow_opacity / 100.0 * 255.0).round().clamp(0.0, 255.0) as u8;
            let color = hex_to_rgba(&shadow_color, alpha);
            let mut silhouette = RgbaImage::from_pixel(picture.width(), picture.height(), color);
            for (x, y, pixel) in picture.enumerate_pixels() {
                // La teinte est masquee par l image (composition "dest-in"
                // de l amont) : son alpha suit celui de l image.
                let mask = (alpha as u32 * pixel.0[3] as u32 / 255) as u8;
                silhouette.put_pixel(x, y, Rgba([color.0[0], color.0[1], color.0[2], mask]));
            }
            // Le flou de l amont s'arrete au cadre de l image : l ombre ne
            // deborde pas de la silhouette.
            let blurred = gauss_blur_vips(&silhouette, shadow_blur.max(0.3))
                .unwrap_or_else(|| gauss_blur(&silhouette, shadow_blur.max(0.3)));
            image::imageops::overlay(&mut framed, &blurred, spread as i64, spread as i64);
        }
        image::imageops::overlay(&mut framed, &picture, pad_left as i64, pad_top as i64);

        // Toile finale : le fond a la taille de l image cadree, plus la marge.
        let mut canvas = RgbaImage::new(canvas_width, canvas_height);
        if background_type != "transparent" {
            image::imageops::overlay(&mut canvas, &background, 0, 0);
        }
        image::imageops::overlay(&mut canvas, &framed, padding as i64, padding as i64);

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
