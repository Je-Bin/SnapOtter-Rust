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
    ToolHandler, ToolOutput, ToolResult,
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

    let target: Target = if let Some(pct) = percentage {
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

/// Remplace l'extension d'un nom de fichier.
pub fn replace_extension(filename: &str, extension: &str) -> String {
    let base = filename
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| filename.to_string());
    format!("{base}.{extension}")
}

/// Redimensionne par libvips, comme le fait l'amont. Rend None quand le
/// binaire vips est absent (poste de developpement hors image).
fn vips_fit(
    bytes: &[u8],
    extension: &str,
    target: Target,
    fit: &str,
    alpha: bool,
) -> Option<DynamicImage> {
    if !super::vips::available() {
        return None;
    }
    let mode = match fit {
        "cover" => super::vips::Fit::Cover,
        "fill" => super::vips::Fit::Fill,
        "inside" => super::vips::Fit::Inside,
        "outside" => super::vips::Fit::Outside,
        _ => super::vips::Fit::Contain,
    };
    let png = super::vips::resize_fit(
        bytes,
        extension,
        Some(target.width),
        Some(target.height),
        mode,
        alpha,
    )
    .ok()?;
    decode(&png).ok()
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
        // L'amont ignore les reglages hors schema (zod les retire) : le fond
        // n'est pas reglable, il vaut transparent quand le format de sortie
        // porte l alpha, noir opaque sinon.
        let background = None;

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

        // Le format de sortie est celui de l image d'entree, comme l'amont.
        let format = ImageReader::new(Cursor::new(&input.data))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.format())
            .unwrap_or(ImageFormat::Png);

        (ctx.report)(20, Some("redimensionnement"));
        // L'amont rend avec sharp, qui est une enveloppe de libvips : le
        // meme moteur donne ici un reechantillonnage identique au pixel pres.
        let alpha = matches!(
            format,
            ImageFormat::Png
                | ImageFormat::WebP
                | ImageFormat::Avif
                | ImageFormat::Tiff
                | ImageFormat::Gif
        );
        // L amont garde les frames d une animation : le redimensionnement
        // est applique a chacune, et l animation est reecrite.
        if let Some(loaded) = super::animated::read(&input.data) {
            let mut frames = Vec::with_capacity(loaded.animation.frames.len());
            for (delay, frame) in &loaded.animation.frames {
                let mut png = Vec::new();
                frame
                    .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                let resized = vips_fit(&png, "png", target, &fit, alpha)
                    .unwrap_or_else(|| apply_fit(frame, target, &fit, background));
                frames.push((*delay, resized));
            }
            (ctx.report)(80, Some("encodage"));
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
                result: serde_json::json!({}),
            }));
        }

        let extension = input
            .filename
            .rsplit_once('.')
            .map(|(_, ext)| ext)
            .unwrap_or("png");
        let output = match vips_fit(&input.data, extension, target, &fit, alpha) {
            Some(rendered) => rendered,
            None => apply_fit(&img, target, &fit, background),
        };

        (ctx.report)(80, Some("encodage"));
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

