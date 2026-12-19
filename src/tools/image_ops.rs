//! Outils image : redimensionnement et conversion de format.
//!
//! L'amont s'appuie sur sharp (libvips). Le port Rust utilise la crate
//! "image" : le rendu est equivalent pour les operations geometriques
//! (redimensionnement, recadrage, rotation, conversion), avec des differences
//! possibles sur le detail de l'echantillonnage. Le harnais de parite
//! compare les dimensions, le format et la difference pixel moyenne.

use std::io::Cursor;

use image::{imageops::FilterType, DynamicImage, ImageFormat, ImageReader};
use serde_json::Value;

use super::{ToolOutcome, 
    bool_setting, enum_setting, number_setting, string_setting, ToolContext, ToolError,
    ToolHandler, ToolInput, ToolOutput, ToolResult,
};

/// Largeur ou hauteur maximale en pixels.
pub const MAX_RESIZE_OUTPUT_DIMENSION: f64 = 16383.0;
/// Facteur d'echelle maximal, en pourcentage.
pub const MAX_RESIZE_PERCENTAGE: f64 = 1000.0;
/// Plafond de pixels pour la sortie du redimensionnement (64 MP).
pub const MAX_RESIZE_OUTPUT_PIXELS: f64 = 67_108_864.0;
/// Resolution d'impression maximale, en points par pouce.
pub const MAX_IMAGE_DPI: f64 = 2400.0;

/// Dimensions cibles calculees.
#[derive(Debug, Clone, Copy)]
struct Target {
    width: u32,
    height: u32,
}

/// Convertit une taille physique en pixels pour une resolution donnee.
fn physical_to_pixels(value: f64, unit: &str, dpi: f64) -> f64 {
    let inches = match unit {
        "in" => value,
        "cm" => value / 2.54,
        "mm" => value / 25.4,
        _ => value,
    };
    inches * dpi
}

/// Lit les reglages de redimensionnement et calcule les dimensions cibles.
fn resolve_target(settings: &Value) -> Result<Target, ToolError> {
    let unit = enum_setting(settings, "unit", &["px", "cm", "mm", "in"], "px")?;
    let dpi = number_setting(settings, "dpi")?.unwrap_or(300.0);
    if !(1.0..=MAX_IMAGE_DPI).contains(&dpi) {
        return Err(ToolError::invalid(format!(
            "dpi must be between 1 and {}",
            MAX_IMAGE_DPI as u64
        )));
    }
    let width = number_setting(settings, "width")?;
    let height = number_setting(settings, "height")?;
    let percentage = number_setting(settings, "percentage")?;
    let preset = string_setting(settings, "preset")?;

    if unit != "px" {
        if percentage.is_some() {
            return Err(ToolError::invalid_at(
                "unit",
                "A physical unit cannot be combined with percentage",
            ));
        }
        if preset.is_some() {
            return Err(ToolError::invalid_at(
                "unit",
                "A physical unit cannot be combined with a preset",
            ));
        }
    }

    if preset.is_some() {
        if width.is_some() || height.is_some() || percentage.is_some() {
            return Err(ToolError::invalid_at(
                "preset",
                "A preset sets the size; use width, height, or percentage without a preset",
            ));
        }
    }

    if width.is_none() && height.is_none() && percentage.is_none() && preset.is_none() {
        return Err(ToolError::invalid_at(
            "width",
            "At least one of width, height, percentage, or preset is required",
        ));
    }

    let mut target: Target = if let Some(pct) = percentage {
        if !(pct > 0.0 && pct <= MAX_RESIZE_PERCENTAGE) {
            return Err(ToolError::invalid(format!(
                "percentage must be greater than 0 and at most {}",
                MAX_RESIZE_PERCENTAGE as u64
            )));
        }
        // Le facteur est applique plus bas, sur les dimensions d'origine.
        Target { width: 0, height: 0 }
    } else {
        let to_px = |v: Option<f64>| -> Option<f64> {
            v.map(|value| {
                if unit == "px" {
                    value
                } else {
                    physical_to_pixels(value, &unit, dpi)
                }
            })
        };
        let w = to_px(width);
        let h = to_px(height);
        if unit == "px" {
            for (key, value) in [("width", width), ("height", height)] {
                if let Some(v) = value {
                    if v.fract() != 0.0 {
                        return Err(ToolError::invalid(format!(
                            "{key} must be a whole number of pixels"
                        )));
                    }
                }
            }
        }
        match (w, h) {
            (Some(w), Some(h)) => Target { width: w as u32, height: h as u32 },
            (Some(w), None) => Target { width: w as u32, height: 0 },
            (None, Some(h)) => Target { width: 0, height: h as u32 },
            (None, None) => {
                return Err(ToolError::invalid_at(
                    "width",
                    "At least one of width, height, percentage, or preset is required",
                ))
            }
        }
    };

    // L'instance en service refuse une sortie au-dela de 64 MP.
    if target.width as f64 * target.height as f64 > MAX_RESIZE_OUTPUT_PIXELS {
        return Err(ToolError::invalid_with_code(
            "RESULT_TOO_LARGE",
            format!(
                "Resize output must not exceed {} total pixels",
                MAX_RESIZE_OUTPUT_PIXELS
            ),
        ));
    }

    for value in [target.width as f64, target.height as f64] {
        if value > MAX_RESIZE_OUTPUT_DIMENSION {
            return Err(ToolError::invalid(format!(
                "width and height must be at most {}",
                MAX_RESIZE_OUTPUT_DIMENSION as u64
            )));
        }
    }

    Ok(target)
}

/// Applique le mode d'ajustement demande.
fn apply_fit(
    img: &DynamicImage,
    target: Target,
    fit: &str,
    background: Option<[u8; 4]>,
) -> DynamicImage {
    let (src_w, src_h) = (img.width() as f64, img.height() as f64);
    let (tw, th) = (target.width as f64, target.height as f64);

    let scale = match fit {
        "fill" => None,
        "cover" | "outside" => Some((tw / src_w).max(th / src_h)),
        _ => Some((tw / src_w).min(th / src_h)),
    };

    let Some(scale) = scale else {
        return img.resize_exact(target.width, target.height, FilterType::Lanczos3);
    };

    let new_w = ((src_w * scale).round() as u32).max(1);
    let new_h = ((src_h * scale).round() as u32).max(1);
    let scaled = img.resize_exact(new_w, new_h, FilterType::Lanczos3);

    match fit {
        "cover" => {
            if scaled.width() > target.width || scaled.height() > target.height {
                let x = (scaled.width() - target.width) / 2;
                let y = (scaled.height() - target.height) / 2;
                scaled.crop_imm(x, y, target.width, target.height)
            } else {
                scaled
            }
        }
        "contain" => {
            let pad_x = target.width.saturating_sub(scaled.width());
            let pad_y = target.height.saturating_sub(scaled.height());
            if pad_x == 0 && pad_y == 0 {
                return scaled;
            }
            let bg = background.unwrap_or([0, 0, 0, 0]);
            let mut canvas = image::RgbaImage::new(target.width, target.height);
            for pixel in canvas.pixels_mut() {
                *pixel = image::Rgba(bg);
            }
            let offset_x = pad_x / 2;
            let offset_y = pad_y / 2;
            let rgba = scaled.to_rgba8();
            for (sx, sy, pixel) in rgba.enumerate_pixels() {
                let x = offset_x + sx;
                let y = offset_y + sy;
                if x < target.width && y < target.height {
                    // Composition "over" : un fond semi-transparent laisse
                    // passer l'image d'origine.
                    let bg_pixel = canvas.get_pixel(x, y).0;
                    let out = blend(bg_pixel, pixel.0);
                    canvas.put_pixel(x, y, image::Rgba(out));
                }
            }
            DynamicImage::ImageRgba8(canvas)
        }
        _ => scaled,
    }
}

/// Compose un pixel source sur un fond.
fn blend(bg: [u8; 4], fg: [u8; 4]) -> [u8; 4] {
    let alpha = fg[3] as u32;
    if alpha == 255 {
        return fg;
    }
    if alpha == 0 {
        return bg;
    }
    let inv = 255 - alpha;
    [
        ((fg[0] as u32 * alpha + bg[0] as u32 * inv) / 255) as u8,
        ((fg[1] as u32 * alpha + bg[1] as u32 * inv) / 255) as u8,
        ((fg[2] as u32 * alpha + bg[2] as u32 * inv) / 255) as u8,
        255,
    ]
}

/// Analyse une couleur hexadecimale (#rrggbb ou #rrggbbaa).
fn parse_hex_color(value: &str) -> Option<[u8; 4]> {
    let hex = value.trim().trim_start_matches('#');
    let (r, g, b, a) = match hex.len() {
        6 => (
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
            255,
        ),
        8 => (
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
            u8::from_str_radix(&hex[6..8], 16).ok()?,
        ),
        _ => return None,
    };
    Some([r, g, b, a])
}

/// Decode une image en memoire.
fn decode(data: &[u8]) -> Result<DynamicImage, ToolError> {
    ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| ToolError::invalid(format!("Cannot read image: {e}")))?
        .decode()
        .map_err(|e| ToolError::invalid(format!("Cannot decode image: {e}")))
}

/// Ecrit une image dans le format demande.
///
/// La qualite JPEG par defaut est 80, comme sharp : a qualite differente les
/// fichiers produits ne sont plus comparables octet pour octet.
fn encode(img: &DynamicImage, format: ImageFormat) -> Result<Vec<u8>, ToolError> {
    let mut out: Vec<u8> = Vec::new();
    let cursor = Cursor::new(&mut out);
    if format == ImageFormat::Jpeg {
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(cursor, 80);
        encoder
            .encode_image(&img.to_rgb8())
            .map_err(|e| ToolError::failed(format!("Cannot encode image: {e}")))?;
    } else {
        let mut cursor = cursor;
        img.write_to(&mut cursor, format)
            .map_err(|e| ToolError::failed(format!("Cannot encode image: {e}")))?;
    }
    Ok(out)
}

/// Extension et type MIME associes a un format.
fn format_info(format: ImageFormat) -> (&'static str, &'static str) {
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

/// Extension et type MIME pour un nom de format donne par l'utilisateur.
fn format_by_name(name: &str) -> Option<ImageFormat> {
    match name.to_ascii_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpeg" | "jpg" => Some(ImageFormat::Jpeg),
        "webp" => Some(ImageFormat::WebP),
        "gif" => Some(ImageFormat::Gif),
        "tiff" | "tif" => Some(ImageFormat::Tiff),
        "bmp" => Some(ImageFormat::Bmp),
        _ => None,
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

/// Outil "resize" : redimensionne une image.
pub struct Resize;

impl ToolHandler for Resize {
    fn id(&self) -> &'static str {
        "resize"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let settings = &ctx.settings;
        let img = decode(&input.data)?;

        let target = resolve_target(settings)?;
        let fit = enum_setting(
            settings,
            "fit",
            &["contain", "cover", "fill", "inside", "outside"],
            "contain",
        )?;
        let without_enlargement = bool_setting(settings, "withoutEnlargement", false)?;
        let background = string_setting(settings, "background")?
            .and_then(|value| parse_hex_color(&value));

        let (src_w, src_h) = (img.width(), img.height());
        let percentage = number_setting(settings, "percentage")?;
        let mut target = target;
        if let Some(pct) = percentage {
            target.width = ((src_w as f64 * pct / 100.0).round() as u32).max(1);
            target.height = ((src_h as f64 * pct / 100.0).round() as u32).max(1);
        }

        if target.width == 0 {
            let scale = target.height as f64 / src_h as f64;
            target.width = ((src_w as f64 * scale).round() as u32).max(1);
        }
        if target.height == 0 {
            let scale = target.width as f64 / src_w as f64;
            target.height = ((src_h as f64 * scale).round() as u32).max(1);
        }

        if without_enlargement
            && (target.width >= src_w && target.height >= src_h)
        {
            target = Target { width: src_w, height: src_h };
        }

        (ctx.report)(20, Some("redimensionnement"));
        let output = apply_fit(&img, target, &fit, background);

        (ctx.report)(80, Some("encodage"));
        let (format, _) = match string_setting(settings, "format")?
            .as_deref()
            .and_then(format_by_name)
        {
            Some(f) => (f, ()),
            None => (
                ImageReader::new(Cursor::new(&input.data))
                    .with_guessed_format()
                    .ok()
                    .and_then(|r| r.format())
                    .unwrap_or(ImageFormat::Png),
                (),
            ),
        };
        let data = encode(&output, format)?;
        let (extension, content_type) = format_info(format);

        Ok(ToolOutcome::File(ToolOutput {
            filename: replace_extension(&input.filename, extension),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            extra_files: Vec::new(),
            // L'amont n'ajoute pas de champs au resultat pour resize.
            result: serde_json::json!({}),
        }))
    }
}

/// Outil "convert" : convertit une image vers un autre format.
pub struct Convert;

impl ToolHandler for Convert {
    fn id(&self) -> &'static str {
        "convert"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let img = decode(&input.data)?;
        let format_name = string_setting(&ctx.settings, "format")?
            .ok_or_else(|| ToolError::invalid("format is required"))?;
        let format = format_by_name(&format_name)
            .ok_or_else(|| ToolError::invalid(format!("Unsupported format: {format_name}")))?;

        (ctx.report)(40, Some("conversion"));
        let data = encode(&img, format)?;
        let (extension, content_type) = format_info(format);

        Ok(ToolOutcome::File(ToolOutput {
            filename: replace_extension(&input.filename, extension),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            extra_files: Vec::new(),
            result: serde_json::json!({}),
        }))
    }
}

/// Liste des entrees d'un outil (utilise par le harnais de parite).
pub fn inputs_of(ctx: &ToolContext) -> &[ToolInput] {
    &ctx.inputs
}
