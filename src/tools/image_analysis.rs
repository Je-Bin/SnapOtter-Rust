//! Outils image d'analyse et de composition : calcul de rapport,
//! filigrane image, encodage base64, decoupe en tuiles.

use image::{DynamicImage, Rgba, RgbaImage};
use serde_json::{json, Value};

use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Nombre de decimales conservees dans un rapport.
const RATIO_PRECISION: u32 = 4;
/// Plus petite reponse affichable avec deux decimales.
const MIN_DECIMAL_RESULT: f64 = 0.01;
/// Plus petite dimension acceptee.
const MIN_DIMENSION: f64 = 0.0001;
/// Plus grande dimension acceptee.
const MAX_DIMENSION: f64 = 1_000_000.0;

/// PGCD de deux entiers.
fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// Nombre de decimales d'une valeur.
fn decimal_places(value: f64) -> u32 {
    let text = format!("{value}");
    let fraction = text.split('.').nth(1).unwrap_or("");
    (fraction.len() as u32).min(RATIO_PRECISION)
}

/// Rapport simplifie, comme l'amont.
fn simplified_ratio(width: f64, height: f64) -> String {
    let scale = 10f64.powi(decimal_places(width).max(decimal_places(height)) as i32);
    let w = (width * scale).round() as u64;
    let h = (height * scale).round() as u64;
    let divisor = gcd(w, h);
    format!("{}:{}", w / divisor, h / divisor)
}

/// Arrondit une valeur de sortie, sans jamais descendre a zero.
fn to_precision(value: f64, round: bool) -> f64 {
    if round {
        value.round().max(1.0)
    } else {
        ((value * 100.0).round() / 100.0).max(MIN_DECIMAL_RESULT)
    }
}

/// Outil aspect-ratio-calculator : calcule un rapport.
pub struct AspectRatioCalculator;

impl ToolHandler for AspectRatioCalculator {
    fn id(&self) -> &'static str {
        "aspect-ratio-calculator"
    }

    fn returns_json(&self) -> bool {
        true
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "width",
                kind: FieldKind::Number {
                    min: Some(MIN_DIMENSION),
                    max: Some(MAX_DIMENSION),
                    integer: false,
                    positive: false,
                    default: None,
                },
                required: true,
            },
            Field {
                name: "height",
                kind: FieldKind::Number {
                    min: Some(MIN_DIMENSION),
                    max: Some(MAX_DIMENSION),
                    integer: false,
                    positive: false,
                    default: None,
                },
                required: true,
            },
            Field {
                name: "newWidth",
                kind: FieldKind::Number {
                    min: Some(MIN_DIMENSION),
                    max: Some(MAX_DIMENSION),
                    integer: false,
                    positive: false,
                    default: None,
                },
                required: false,
            },
            Field {
                name: "newHeight",
                kind: FieldKind::Number {
                    min: Some(MIN_DIMENSION),
                    max: Some(MAX_DIMENSION),
                    integer: false,
                    positive: false,
                    default: None,
                },
                required: false,
            },
            Field::boolean("round", true),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let width = settings.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let height = settings.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let new_width = settings.get("newWidth").and_then(|v| v.as_f64());
        let new_height = settings.get("newHeight").and_then(|v| v.as_f64());
        let round = settings.get("round").and_then(|v| v.as_bool()).unwrap_or(true);

        if new_width.is_some() && new_height.is_some() {
            return Err(ToolError::invalid_at(
                "newHeight",
                "Set newWidth or newHeight, not both",
            ));
        }

        let (solved_width, solved_height) = if let Some(new_width) = new_width {
            (
                Some(new_width),
                Some(to_precision(new_width * height / width, round)),
            )
        } else if let Some(new_height) = new_height {
            (
                Some(to_precision(new_height * width / height, round)),
                Some(new_height),
            )
        } else {
            (None, None)
        };

        Ok(ToolOutcome::Json(json!({
            "width": width,
            "height": height,
            "ratio": simplified_ratio(width, height),
            "ratioDecimal": ((width / height) * 10_000.0).round() / 10_000.0,
            "newWidth": solved_width,
            "newHeight": solved_height,
        })))
    }
}

/// Outil watermark-image : pose un filigrane sur une image.
pub struct WatermarkImage;

impl ToolHandler for WatermarkImage {
    fn id(&self) -> &'static str {
        "watermark-image"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "position",
                &["center", "top-left", "top-right", "bottom-left", "bottom-right"],
                Some("bottom-right"),
            ),
            Field {
                name: "opacity",
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: Some(100.0),
                    integer: false,
                    positive: false,
                    default: Some(50.0),
                },
                required: false,
            },
            Field {
                name: "scale",
                kind: FieldKind::Number {
                    min: Some(1.0),
                    max: Some(100.0),
                    integer: false,
                    positive: false,
                    default: Some(25.0),
                },
                required: false,
            },
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let position = settings
            .get("position")
            .and_then(|v| v.as_str())
            .unwrap_or("bottom-right");
        let opacity = settings.get("opacity").and_then(|v| v.as_f64()).unwrap_or(50.0) as f32;
        let scale = settings.get("scale").and_then(|v| v.as_f64()).unwrap_or(25.0) as f32;

        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid("No watermark image provided"));
        }
        let main = &ctx.inputs[0];
        let watermark = &ctx.inputs[1];
        let base = super::image_ops2::decode(&main.data)?;
        let mark = super::image_ops2::decode(&watermark.data)?;
        let (main_width, main_height) = (base.width(), base.height());

        // Le filigrane est redimensionne sur la largeur, sans depasser la
        // hauteur de l'image de fond.
        let mark_width = ((main_width as f32 * scale / 100.0).round() as u32).max(1);
        let mut scaled = mark.resize_exact(
            mark_width,
            main_height,
            image::imageops::FilterType::Lanczos3,
        );
        let scaled = if mark.width() as f32 * scale / 100.0 > main_width as f32 * scale / 100.0 {
            scaled
        } else {
            mark.resize(
                mark_width,
                main_height,
                image::imageops::FilterType::Lanczos3,
            )
        };

        // L'opacite remplace le canal alpha du filigrane.
        let mut mark_rgba = scaled.to_rgba8();
        let alpha = (opacity / 100.0 * 255.0).round() as u8;
        for pixel in mark_rgba.pixels_mut() {
            pixel.0[3] = alpha;
        }
        let (mark_width, mark_height) = (mark_rgba.width(), mark_rgba.height());

        let pad = 20i64;
        let (top, left) = match position {
            "top-left" => (pad, pad),
            "top-right" => (pad, (main_width as i64 - mark_width as i64 - pad).max(0)),
            "bottom-left" => ((main_height as i64 - mark_height as i64 - pad).max(0), pad),
            "bottom-right" => (
                (main_height as i64 - mark_height as i64 - pad).max(0),
                (main_width as i64 - mark_width as i64 - pad).max(0),
            ),
            _ => (
                ((main_height as i64 - mark_height as i64) / 2).max(0),
                ((main_width as i64 - mark_width as i64) / 2).max(0),
            ),
        };

        let mut canvas = base.to_rgba8();
        for (x, y, pixel) in mark_rgba.enumerate_pixels() {
            let target_x = x as i64 + left;
            let target_y = y as i64 + top;
            if target_x >= 0 && target_y >= 0 {
                let (tx, ty) = (target_x as u32, target_y as u32);
                if tx < canvas.width() && ty < canvas.height() {
                    let base_pixel = canvas.get_pixel(tx, ty).0;
                    let alpha = pixel.0[3] as u32;
                    let mut out = [0u8; 4];
                    for c in 0..3 {
                        out[c] = ((pixel.0[c] as u32 * alpha
                            + base_pixel[c] as u32 * (255 - alpha))
                            / 255) as u8;
                    }
                    out[3] = 255;
                    canvas.put_pixel(tx, ty, Rgba(out));
                }
            }
        }

        let format = super::image_ops2::detect_format(&main.data);
        let data = super::image_ops2::encode(
            &DynamicImage::ImageRgba8(canvas),
            format,
            None,
        )?;
        let (extension, content_type) = super::image_ops2::format_parts(format);
        let base_name = super::image_ops2::replace_extension(&main.filename, extension);
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base_name}_watermarked.{extension}"),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Outil image-to-base64 : encode une image en base64.
pub struct ImageToBase64;

impl ToolHandler for ImageToBase64 {
    fn id(&self) -> &'static str {
        "image-to-base64"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "outputFormat",
                &["original", "jpeg", "png", "webp", "avif", "jxl"],
                Some("original"),
            ),
            Field {
                name: "quality",
                kind: FieldKind::Number {
                    min: Some(1.0),
                    max: Some(100.0),
                    integer: true,
                    positive: false,
                    default: Some(80.0),
                },
                required: false,
            },
            bounded_int("maxWidth", 0.0, 100_000.0, 0.0),
            bounded_int("maxHeight", 0.0, 100_000.0, 0.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format_name = settings
            .get("outputFormat")
            .and_then(|v| v.as_str())
            .unwrap_or("original");
        let quality = settings.get("quality").and_then(|v| v.as_f64()).unwrap_or(80.0) as u8;
        let max_width = settings.get("maxWidth").and_then(|v| v.as_f64()).unwrap_or(0.0) as u32;
        let max_height = settings.get("maxHeight").and_then(|v| v.as_f64()).unwrap_or(0.0) as u32;

        let input = ctx.input()?;
        let mut image = super::image_ops2::decode(&input.data)?;
        let original_size = input.data.len();
        if max_width > 0 || max_height > 0 {
            image = image.resize(max_width, max_height, image::imageops::FilterType::Lanczos3);
        }
        let (mime, data) = if format_name == "original" {
            let mime = match input.filename.to_lowercase().rsplit_once('.') {
                Some((_, ext)) if ext == "jpg" || ext == "jpeg" => "image/jpeg",
                Some((_, ext)) if ext == "png" => "image/png",
                Some((_, ext)) if ext == "webp" => "image/webp",
                Some((_, ext)) if ext == "gif" => "image/gif",
                Some((_, ext)) if ext == "tiff" || ext == "tif" => "image/tiff",
                _ => "application/octet-stream",
            };
            (mime.to_string(), input.data.clone())
        } else {
            let target = match format_name {
                "jpeg" => image::ImageFormat::Jpeg,
                "png" => image::ImageFormat::Png,
                "webp" => image::ImageFormat::WebP,
                _ => super::image_ops2::detect_format(&input.data),
            };
            let encoded = super::image_ops2::encode(&image, target, Some(quality))
                .unwrap_or_else(|_| input.data.clone());
            let (_, content_type) = super::image_ops2::format_parts(target);
            (content_type.to_string(), encoded)
        };

        let encoded =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &data);
        let overhead = if original_size > 0 {
            ((data.len() as f64 - original_size as f64) / original_size as f64 * 100.0 * 100.0).round()
                / 100.0
        } else {
            0.0
        };

        let result = json!({
            "filename": input.filename,
            "mimeType": mime,
            "width": image.width(),
            "height": image.height(),
            "originalSize": original_size,
            "encodedSize": data.len(),
            "overheadPercent": overhead,
            "base64": encoded,
            "dataUri": format!("data:{mime};base64,{encoded}"),
        });

        // L'amont repond par lot : un tableau de resultats et un tableau
        // d'erreurs, sans fichier a telecharger.
        Ok(ToolOutcome::Json(json!({
            "results": [result],
            "errors": [],
        })))
    }
}

/// Champ entier borne avec defaut.
fn bounded_int(name: &'static str, min: f64, max: f64, default: f64) -> Field {
    Field {
        name,
        kind: FieldKind::Number {
            min: Some(min),
            max: Some(max),
            integer: true,
            positive: false,
            default: Some(default),
        },
        required: false,
    }
}
