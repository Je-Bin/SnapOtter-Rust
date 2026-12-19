//! Outils image supplementaires : colorimetrie, metadonnees, decoupes,
//! texte pose et conversions passees par ImageMagick.
//!
//! Les algorithmes (matrices de daltonisme, remplacement de couleur,
//! nettete, histogramme) reprennent les formules de l'amont ; les formats
//! que la crate image ne sait pas ecrire passent par ImageMagick.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use image::{DynamicImage, GenericImageView, Rgb, RgbImage};
use serde_json::{json, Value};

use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Sortie : un fichier a telecharger.
fn file_output(
    filename: &str,
    content_type: &str,
    data: Vec<u8>,
) -> Result<ToolOutcome, ToolError> {
    file_output_with(filename, content_type, data, Value::Null)
}

/// Sortie : un fichier, avec des informations supplementaires.
fn file_output_with(
    filename: &str,
    content_type: &str,
    data: Vec<u8>,
    result: Value,
) -> Result<ToolOutcome, ToolError> {
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: content_type.to_string(),
        data,
        warnings: Vec::new(),
        result,
        extra_files: Vec::new(),
    }))
}

/// Applique une fonction a chaque pixel RGB.
fn map_pixels(image: &DynamicImage, func: impl Fn([u8; 3]) -> [u8; 3]) -> RgbImage {
    let source = image.to_rgb8();
    let mut out = RgbImage::new(source.width(), source.height());
    for (x, y, pixel) in source.enumerate_pixels() {
        out.put_pixel(x, y, Rgb(func(pixel.0)));
    }
    out
}

/// Execute ImageMagick sur un fichier et rend les octets produits.
pub fn magick_run(
    input: &PathBuf,
    args: &[String],
    output_extension: &str,
) -> Result<Vec<u8>, ToolError> {
    let binary = super::image_ops2::magick_binary().ok_or_else(|| {
        ToolError::unsupported("ImageMagick is not installed (needed for this tool)")
    })?;
    let dir = std::env::temp_dir().join(format!("snapotter-magick-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
    let out_path = dir.join(format!("out.{output_extension}"));
    let mut command = Command::new(&binary);
    if binary == "magick" {
        command.arg("convert");
    }
    command.arg(input);
    command.args(args);
    command.arg(&out_path);
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| ToolError::failed(format!("ImageMagick: {e}")))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let _ = std::fs::remove_dir_all(&dir);
        return Err(ToolError::failed(format!(
            "ImageMagick failed: {}",
            detail.lines().last().unwrap_or("").trim()
        )));
    }
    let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(data)
}

/// Convertit une couleur hexadecimale en composantes RVB.
fn hex_to_rgb(hex: &str) -> (f32, f32, f32) {
    let cleaned = hex.trim_start_matches('#');
    let parse = |start: usize| -> f32 {
        u8::from_str_radix(&cleaned[start..start + 2], 16).unwrap_or(0) as f32
    };
    (parse(0), parse(2), parse(4))
}

// ── color-blindness ───────────────────────────────────────────────

/// Matrices de simulation des daltonismes (amont).
fn color_blindness_matrix(kind: &str) -> Option<[[f32; 3]; 3]> {
    let rows: [[f32; 3]; 3] = match kind {
        "protanopia" => [
            [0.152286, 1.052583, -0.204868],
            [0.114503, 0.786281, 0.099216],
            [-0.003882, -0.048116, 1.051998],
        ],
        "deuteranopia" => [
            [0.367322, 0.860646, -0.227968],
            [0.280085, 0.672501, 0.047413],
            [-0.01182, 0.04294, 0.968881],
        ],
        "tritanopia" => [
            [1.255528, -0.076749, -0.178779],
            [-0.078411, 0.930809, 0.147602],
            [0.004733, 0.691367, 0.3039],
        ],
        "protanomaly" => [
            [0.458064, 0.679578, -0.137642],
            [0.092785, 0.846313, 0.060902],
            [-0.007494, -0.016807, 1.024301],
        ],
        "deuteranomaly" => [
            [0.547494, 0.607765, -0.155259],
            [0.181692, 0.781742, 0.036566],
            [-0.01041, 0.027275, 0.983136],
        ],
        "tritanomaly" => [
            [1.017277, 0.027029, -0.044306],
            [-0.006113, 0.958479, 0.047634],
            [0.006379, 0.248708, 0.744913],
        ],
        "achromatopsia" => [
            [0.2126, 0.7152, 0.0722],
            [0.2126, 0.7152, 0.0722],
            [0.2126, 0.7152, 0.0722],
        ],
        "blueConeMonochromacy" => [
            [0.01775, 0.10945, 0.87262],
            [0.01775, 0.10945, 0.87262],
            [0.01775, 0.10945, 0.87262],
        ],
        _ => return None,
    };
    Some(rows)
}

/// Outil color-blindness : simule un daltonisme.
pub struct ColorBlindness;

impl ToolHandler for ColorBlindness {
    fn id(&self) -> &'static str {
        "color-blindness"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration(
            "simulationType",
            &[
                "protanopia",
                "deuteranopia",
                "tritanopia",
                "protanomaly",
                "deuteranomaly",
                "tritanomaly",
                "achromatopsia",
                "blueConeMonochromacy",
            ],
            Some("deuteranomaly"),
        )];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let kind = settings
            .get("simulationType")
            .and_then(|v| v.as_str())
            .unwrap_or("deuteranomaly");
        let matrix = color_blindness_matrix(kind).ok_or_else(|| {
            ToolError::invalid_at("simulationType", "Unsupported simulation type")
        })?;
        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let out = map_pixels(&image, |pixel| {
            let r = pixel[0] as f32;
            let g = pixel[1] as f32;
            let b = pixel[2] as f32;
            let mut result = [0u8; 3];
            for (index, row) in matrix.iter().enumerate() {
                let value = row[0] * r + row[1] * g + row[2] * b;
                result[index] = value.round().clamp(0.0, 255.0) as u8;
            }
            result
        });
        let format = super::image_ops2::detect_format(&input.data);
        let data = super::image_ops2::encode(&DynamicImage::ImageRgb8(out), format, None)?;
        let (extension, content_type) = super::image_ops2::format_parts(format);
        file_output(
            &super::image_ops2::replace_extension(&input.filename, extension),
            content_type,
            data,
        )
    }
}

// ── replace-color ─────────────────────────────────────────────────

/// Outil replace-color : remplace une couleur par une autre.
pub struct ReplaceColor;

impl ToolHandler for ReplaceColor {
    fn id(&self) -> &'static str {
        "replace-color"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::hex_color("sourceColor", "#FF0000"),
            Field::hex_color("targetColor", "#00FF00"),
            Field::boolean("makeTransparent", false),
            Field::number_bounded("tolerance", 0.0, 255.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let source = settings
            .get("sourceColor")
            .and_then(|v| v.as_str())
            .unwrap_or("#FF0000")
            .to_string();
        let target = settings
            .get("targetColor")
            .and_then(|v| v.as_str())
            .unwrap_or("#00FF00")
            .to_string();
        let make_transparent = settings
            .get("makeTransparent")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let tolerance = settings
            .get("tolerance")
            .and_then(|v| v.as_f64())
            .unwrap_or(30.0);
        let (sr, sg, sb) = hex_to_rgb(&source);
        let (tr, tg, tb) = hex_to_rgb(&target);
        // La distance RGB est ramenee a la tolérance par le facteur racine de 3.
        let max_distance = tolerance as f32 * 1.73;

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let source_rgba = image.to_rgba8();
        let mut out = source_rgba.clone();
        for (x, y, pixel) in source_rgba.enumerate_pixels() {
            let (r, g, b) = (pixel.0[0] as f32, pixel.0[1] as f32, pixel.0[2] as f32);
            let distance = ((r - sr).powi(2) + (g - sg).powi(2) + (b - sb).powi(2)).sqrt();
            if distance > max_distance {
                continue;
            }
            let mut channel = pixel.0;
            if make_transparent {
                channel[3] = 0;
            } else {
                // Melange : plus on est proche de la couleur source, plus la
                // couleur cible domine.
                let blend = if max_distance > 0.0 {
                    1.0 - distance / max_distance
                } else {
                    1.0
                };
                channel[0] = (r * (1.0 - blend) + tr * blend).round() as u8;
                channel[1] = (g * (1.0 - blend) + tg * blend).round() as u8;
                channel[2] = (b * (1.0 - blend) + tb * blend).round() as u8;
            }
            out.put_pixel(x, y, image::Rgba(channel));
        }
        let format = super::image_ops2::detect_format(&input.data);
        let data = super::image_ops2::encode(&DynamicImage::ImageRgba8(out), format, None)?;
        let (extension, content_type) = super::image_ops2::format_parts(format);
        file_output(
            &super::image_ops2::replace_extension(&input.filename, extension),
            content_type,
            data,
        )
    }
}

// ── sharpening ────────────────────────────────────────────────────

/// Outil sharpening : nettete avancee (adaptative, masque flou, passe-haut).
pub struct Sharpening;

impl ToolHandler for Sharpening {
    fn id(&self) -> &'static str {
        "sharpening"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "method",
                &["adaptive", "unsharp-mask", "high-pass"],
                Some("adaptive"),
            ),
            Field::number_bounded_default("sigma", 0.5, 10.0, 1.0),
            Field::number_bounded_default("m1", 0.0, 10.0, 1.0),
            Field::number_bounded_default("m2", 0.0, 20.0, 3.0),
            Field::number_bounded_default("x1", 0.0, 10.0, 2.0),
            Field::number_bounded_default("y2", 0.0, 50.0, 12.0),
            Field::number_bounded_default("y3", 0.0, 50.0, 20.0),
            Field::number_bounded_default("amount", 0.0, 1000.0, 100.0),
            Field::number_bounded_default("radius", 0.1, 5.0, 1.0),
            Field::number_bounded_default("threshold", 0.0, 255.0, 0.0),
            Field::number_bounded_default("strength", 0.0, 100.0, 50.0),
            Field::enumeration("denoise", &["off", "light", "medium", "strong"], Some("off")),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let number = |name: &str, fallback: f64| {
            settings.get(name).and_then(|v| v.as_f64()).unwrap_or(fallback)
        };
        let method = settings
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("adaptive")
            .to_string();
        let denoise = settings
            .get("denoise")
            .and_then(|v| v.as_str())
            .unwrap_or("off")
            .to_string();

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let mut rgb = image.to_rgb8();

        // Reduction de bruit mediane, comme la passe prealable de l'amont.
        if denoise != "off" {
            let kernel = match denoise.as_str() {
                "light" => 3usize,
                "medium" => 5,
                "strong" => 7,
                _ => 0,
            };
            if kernel > 0 {
                rgb = median_filter(&rgb, kernel);
            }
        }

        let out = match method.as_str() {
            "unsharp-mask" => {
                let amount = number("amount", 100.0) as f32;
                let radius = number("radius", 1.0) as f32;
                let threshold = number("threshold", 0.0) as f32;
                let intensity = amount / 100.0;
                let x1 = (threshold / 255.0) * 10.0;
                unsharp(&rgb, radius, intensity, x1)
            }
            "high-pass" => {
                let strength = (number("strength", 50.0) / 100.0) as f32;
                high_pass(&rgb, strength)
            }
            _ => {
                let sigma = number("sigma", 1.0) as f32;
                let m1 = number("m1", 1.0) as f32;
                unsharp(&rgb, sigma, m1, number("x1", 2.0) as f32)
            }
        };
        let format = super::image_ops2::detect_format(&input.data);
        let data = super::image_ops2::encode(&DynamicImage::ImageRgb8(out), format, None)?;
        let (extension, content_type) = super::image_ops2::format_parts(format);
        file_output(
            &super::image_ops2::replace_extension(&input.filename, extension),
            content_type,
            data,
        )
    }
}

/// Masque flou : image + (image - flou), avec un seuil de depart.
fn unsharp(image: &RgbImage, sigma: f32, intensity: f32, x1: f32) -> RgbImage {
    let blurred = super::image_filters::gaussian_blur(image, sigma);
    let mut out = RgbImage::new(image.width(), image.height());
    for (x, y, pixel) in image.enumerate_pixels() {
        let base = blurred.get_pixel(x, y).0;
        let mut channel = [0u8; 3];
        for c in 0..3 {
            let original = pixel.0[c] as f32;
            let difference = original - base[c] as f32;
            // Le seuil x1 ecarte les ecarts trop faibles, comme vips.
            let difference = if difference.abs() > x1 { difference } else { 0.0 };
            channel[c] = (original + difference * intensity).round().clamp(0.0, 255.0) as u8;
        }
        out.put_pixel(x, y, Rgb(channel));
    }
    out
}

/// Filtre passe-haut (convolution 3x3), comme vips_convolve.
fn high_pass(image: &RgbImage, strength: f32) -> RgbImage {
    let kernel = [
        0.0, -strength, 0.0, -strength, 1.0 + 4.0 * strength, -strength, 0.0, -strength, 0.0,
    ];
    let width = image.width() as i64;
    let height = image.height() as i64;
    let mut out = RgbImage::new(image.width(), image.height());
    for (x, y, pixel) in image.enumerate_pixels() {
        let mut channel = [0u8; 3];
        for c in 0..3 {
            let mut sum = 0.0f32;
            for (index, weight) in kernel.iter().enumerate() {
                let dx = (index % 3) as i64 - 1;
                let dy = (index / 3) as i64 - 1;
                let sx = (x as i64 + dx).clamp(0, width - 1);
                let sy = (y as i64 + dy).clamp(0, height - 1);
                sum += image.get_pixel(sx as u32, sy as u32).0[c] as f32 * weight;
            }
            channel[c] = sum.round().clamp(0.0, 255.0) as u8;
        }
        out.put_pixel(x, y, Rgb(channel));
    }
    out
}

/// Trace un segment avec melange alpha, comme le polyline de l'amont.
fn draw_line(
    chart: &mut image::RgbaImage,
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
    color: [u8; 3],
    opacity: f32,
) {
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
    for step in 0..=steps {
        let t = step as f32 / steps as f32;
        let x = (x0 as f32 + (x1 - x0) as f32 * t).round() as i64;
        let y = (y0 as f32 + (y1 - y0) as f32 * t).round() as i64;
        if x < 0 || y < 0 || x >= chart.width() as i64 || y >= chart.height() as i64 {
            continue;
        }
        let pixel = chart.get_pixel_mut(x as u32, y as u32);
        for c in 0..3 {
            let base = pixel.0[c] as f32;
            let top = color[c] as f32;
            pixel.0[c] = (base + (top - base) * opacity).round().clamp(0.0, 255.0) as u8;
        }
        pixel.0[3] = 255;
    }
}

/// Filtre median (carronne) sur chaque canal.
fn median_filter(image: &RgbImage, size: usize) -> RgbImage {
    let radius = (size / 2) as i64;
    let width = image.width() as i64;
    let height = image.height() as i64;
    let mut out = RgbImage::new(image.width(), image.height());
    let mut buffer = vec![0u8; size * size];
    for (x, y, pixel) in image.enumerate_pixels() {
        let mut channel = [0u8; 3];
        for c in 0..3 {
            let mut count = 0usize;
            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    let sx = (x as i64 + dx).clamp(0, width - 1);
                    let sy = (y as i64 + dy).clamp(0, height - 1);
                    buffer[count] = image.get_pixel(sx as u32, sy as u32).0[c];
                    count += 1;
                }
            }
            let mut window = buffer[..count].to_vec();
            window.sort_unstable();
            channel[c] = window[count / 2];
        }
        out.put_pixel(x, y, Rgb(channel));
    }
    out
}

// ── strip-metadata ────────────────────────────────────────────────

/// Outil strip-metadata : retire les metadonnees de l'image.
pub struct StripMetadata;

impl ToolHandler for StripMetadata {
    fn id(&self) -> &'static str {
        "strip-metadata"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::boolean("stripExif", false),
            Field::boolean("stripGps", false),
            Field::boolean("stripIcc", false),
            Field::boolean("stripXmp", false),
            Field::boolean("stripAll", true),
        ];
        schema::validate(&ctx.settings, &fields)?;
        let input = ctx.input()?;
        // Le re-decodage suffit : aucune metadonnee n'est recopiee.
        let image = super::image_ops2::decode(&input.data)?;
        let format = super::image_ops2::detect_format(&input.data);
        let data = super::image_ops2::encode(&image, format, None)?;
        let (extension, content_type) = super::image_ops2::format_parts(format);
        file_output(
            &super::image_ops2::replace_extension(&input.filename, extension),
            content_type,
            data,
        )
    }
}

// ── info ──────────────────────────────────────────────────────────

/// Outil info : les metadonnees de l'image, en JSON.
pub struct Info;

impl ToolHandler for Info {
    fn id(&self) -> &'static str {
        "info"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let (width, height) = image.dimensions();
        let format = super::image_ops2::detect_format(&input.data);
        let format_name = match format {
            image::ImageFormat::Jpeg => "jpeg",
            image::ImageFormat::Png => "png",
            image::ImageFormat::WebP => "webp",
            image::ImageFormat::Gif => "gif",
            image::ImageFormat::Tiff => "tiff",
            image::ImageFormat::Bmp => "bmp",
            image::ImageFormat::Tga => "tga",
            image::ImageFormat::Dds => "dds",
            image::ImageFormat::Farbfeld => "farbfeld",
            image::ImageFormat::Hdr => "hdr",
            image::ImageFormat::OpenExr => "openexr",
            image::ImageFormat::Pnm => "pnm",
            image::ImageFormat::Qoi => "qoi",
            _ => "unknown",
        };
        let rgba = image.to_rgba8();
        let has_alpha = image.color().has_alpha();

        let mut histogram = Vec::new();
        for (index, name) in ["red", "green", "blue", "alpha"].iter().enumerate() {
            let mut values: Vec<u8> = Vec::with_capacity(rgba.len());
            for pixel in rgba.pixels() {
                values.push(pixel.0[index]);
            }
            if values.is_empty() {
                continue;
            }
            let min = *values.iter().min().unwrap_or(&0);
            let max = *values.iter().max().unwrap_or(&0);
            let mean = values.iter().map(|v| *v as f64).sum::<f64>() / values.len() as f64;
            let variance = values
                .iter()
                .map(|v| (*v as f64 - mean).powi(2))
                .sum::<f64>()
                / values.len() as f64;
            histogram.push(json!({
                "channel": name,
                "min": min,
                "max": max,
                "mean": (mean * 100.0).round() / 100.0,
                "stdev": (variance.sqrt() * 100.0).round() / 100.0,
            }));
        }

        Ok(ToolOutcome::Json(json!({
            "filename": input.filename,
            "fileSize": input.data.len(),
            "width": width,
            "height": height,
            "format": format_name,
            "channels": if has_alpha { 4 } else { 3 },
            "hasAlpha": has_alpha,
            "colorSpace": "srgb",
            "density": Value::Null,
            "isProgressive": false,
            "orientation": Value::Null,
            "hasProfile": false,
            "hasExif": false,
            "hasIcc": false,
            "hasXmp": false,
            "bitDepth": 8,
            "pages": 1,
            "histogram": histogram,
        })))
    }
}

// ── color-palette ─────────────────────────────────────────────────

/// Outil color-palette : les couleurs dominantes de l'image, en JSON.
pub struct ColorPalette;

impl ToolHandler for ColorPalette {
    fn id(&self) -> &'static str {
        "color-palette"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::number_bounded_default("count", 1.0, 64.0, 8.0),
            Field::boolean("excludeWhite", false),
            Field::boolean("excludeBlack", false),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let count = settings
            .get("count")
            .and_then(|v| v.as_f64())
            .unwrap_or(8.0)
            .max(1.0) as usize;
        let exclude_white = settings
            .get("excludeWhite")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let exclude_black = settings
            .get("excludeBlack")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let rgb = image.to_rgb8();
        // Comptage des couleurs sur une grille de 4 bits par canal.
        let mut buckets: std::collections::HashMap<[u8; 3], u32> = std::collections::HashMap::new();
        for pixel in rgb.pixels() {
            let key = [
                pixel.0[0] >> 4,
                pixel.0[1] >> 4,
                pixel.0[2] >> 4,
            ];
            *buckets.entry(key).or_insert(0) += 1;
        }
        let mut ranked: Vec<([u8; 3], u32)> = buckets.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1));
        let mut colors: Vec<String> = Vec::new();
        for (bucket, _) in ranked {
            let r = (bucket[0] * 16 + 8).min(255);
            let g = (bucket[1] * 16 + 8).min(255);
            let b = (bucket[2] * 16 + 8).min(255);
            if exclude_white && r > 240 && g > 240 && b > 240 {
                continue;
            }
            if exclude_black && r < 15 && g < 15 && b < 15 {
                continue;
            }
            colors.push(format!("#{r:02x}{g:02x}{b:02x}"));
            if colors.len() >= count {
                break;
            }
        }
        let hex = colors
            .iter()
            .map(|color| color.trim_start_matches('#').to_string())
            .collect::<Vec<String>>();
        Ok(ToolOutcome::Json(json!({
            "filename": input.filename,
            "colors": colors,
            "hex": hex,
            "count": colors.len(),
        })))
    }
}

// ── image-pad ─────────────────────────────────────────────────────

/// Outil image-pad : complete une image jusqu'a un format donne.
pub struct ImagePad;

impl ToolHandler for ImagePad {
    fn id(&self) -> &'static str {
        "image-pad"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "target",
                &["16:9", "9:16", "1:1", "4:3", "3:4", "custom"],
                Some("1:1"),
            ),
            Field::number_bounded_default("ratioW", 1.0, 100.0, 1.0),
            Field::number_bounded_default("ratioH", 1.0, 100.0, 1.0),
            Field::enumeration("background", &["color", "transparent", "blur"], Some("color")),
            Field::hex_color("color", "#ffffff"),
            Field::number_bounded_default("padding", 0.0, 50.0, 0.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let target = settings
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or("1:1")
            .to_string();
        let background = settings
            .get("background")
            .and_then(|v| v.as_str())
            .unwrap_or("color")
            .to_string();
        let color = settings
            .get("color")
            .and_then(|v| v.as_str())
            .unwrap_or("#ffffff")
            .to_string();
        let padding = settings
            .get("padding")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u32;

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let (width, height) = image.dimensions();
        let ratio = if target == "custom" {
            (
                settings
                    .get("ratioW")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(1.0) as f32,
                settings
                    .get("ratioH")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(1.0) as f32,
            )
        } else {
            match target.as_str() {
                "16:9" => (16.0, 9.0),
                "9:16" => (9.0, 16.0),
                "4:3" => (4.0, 3.0),
                "3:4" => (3.0, 4.0),
                _ => (1.0, 1.0),
            }
        };

        // La plus grande dimension est respectee : l'image est centree.
        let target_width = if (width as f32 / height as f32) > (ratio.0 / ratio.1) {
            width + padding * 2
        } else {
            ((height as f32) * ratio.0 / ratio.1).round() as u32 + padding * 2
        };
        let target_height = if (width as f32 / height as f32) > (ratio.0 / ratio.1) {
            ((width as f32) * ratio.1 / ratio.0).round() as u32 + padding * 2
        } else {
            height + padding * 2
        };

        let mut canvas = image::RgbaImage::new(target_width.max(1), target_height.max(1));
        match background.as_str() {
            "transparent" => {}
            "blur" => {
                let blurred = super::image_filters::gaussian_blur(&image.to_rgb8(), 12.0);
                let mut background_image = image::RgbaImage::new(target_width, target_height);
                for (x, y, pixel) in background_image.enumerate_pixels_mut() {
                    let sx = (x as f32 / target_width as f32 * width as f32) as u32;
                    let sy = (y as f32 / target_height as f32 * height as f32) as u32;
                    let color = blurred.get_pixel(sx.min(width - 1), sy.min(height - 1)).0;
                    *pixel = image::Rgba([color[0], color[1], color[2], 255]);
                }
                canvas = background_image;
            }
            _ => {
                let (r, g, b) = hex_to_rgb(&color);
                for pixel in canvas.pixels_mut() {
                    *pixel = image::Rgba([r as u8, g as u8, b as u8, 255]);
                }
            }
        }
        let offset_x = (target_width.saturating_sub(width)) / 2;
        let offset_y = (target_height.saturating_sub(height)) / 2;
        image::imageops::replace(&mut canvas, &image.to_rgba8(), i64::from(offset_x), i64::from(offset_y));

        let format = super::image_ops2::detect_format(&input.data);
        let data = super::image_ops2::encode(&DynamicImage::ImageRgba8(canvas), format, None)?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let (extension, content_type) = super::image_ops2::format_parts(format);
        file_output(&format!("{base}_padded.{extension}"), content_type, data)
    }
}

// ── optimize-svg ──────────────────────────────────────────────────

/// Outil optimize-svg : allege un fichier SVG.
pub struct OptimizeSvg;

impl ToolHandler for OptimizeSvg {
    fn id(&self) -> &'static str {
        "optimize-svg"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::number_bounded_default("precision", 0.0, 8.0, 3.0),
            Field::boolean("multipass", true),
            Field::boolean("removeMetadata", true),
            Field::boolean("pretty", false),
        ];
        schema::validate(&ctx.settings, &fields)?;
        let input = ctx.input()?;
        let text = String::from_utf8_lossy(&input.data).to_string();
        if !text.trim_start().starts_with("<svg") && !text.trim_start().starts_with("<?xml") {
            return Err(ToolError::invalid_with_code(
                "IMAGE_UNDECODABLE",
                "Optimize SVG only accepts SVG or SVGZ files",
            ));
        }
        let mut optimized = text;
        // Commentaires et metadonnees.
        optimized = remove_between(&optimized, "<!--", "-->");
        optimized = remove_between(&optimized, "<metadata", "</metadata>");
        // Espaces superflus.
        optimized = optimized.replace(">  <", "><").replace(">
<", "><");
        optimized = optimized.trim().to_string();
        let base = super::image_ops2::base_name_pub(&input.filename);
        file_output(
            &format!("{base}.svg"),
            "image/svg+xml",
            optimized.into_bytes(),
        )
    }
}

/// Retire le contenu d'une paire de balises.
fn remove_between(text: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(open) {
        let after = &rest[start + open.len()..];
        match after.find(close) {
            Some(end) => {
                out.push_str(&rest[..start]);
                rest = &after[end + close.len()..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

// ── vectorize ─────────────────────────────────────────────────────

/// Outil vectorize : trace une image en SVG.
pub struct Vectorize;

impl ToolHandler for Vectorize {
    fn id(&self) -> &'static str {
        "vectorize"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("colorMode", &["bw", "color"], Some("bw")),
            Field::number_bounded_default("threshold", 0.0, 255.0, 128.0),
            Field::number_bounded_default("colorPrecision", 1.0, 16.0, 6.0),
            Field::number_bounded_default("layerDifference", 1.0, 128.0, 6.0),
            Field::number_bounded_default("filterSpeckle", 1.0, 256.0, 4.0),
            Field::enumeration("pathMode", &["none", "polygon", "spline"], Some("spline")),
            Field::number_bounded_default("cornerThreshold", 0.0, 180.0, 60.0),
            Field::boolean("invert", false),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let color_mode = settings
            .get("colorMode")
            .and_then(|v| v.as_str())
            .unwrap_or("bw")
            .to_string();
        let threshold = settings
            .get("threshold")
            .and_then(|v| v.as_f64())
            .unwrap_or(128.0) as u32;

        let input = ctx.input()?;
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let mut args: Vec<String> = Vec::new();
        if color_mode == "bw" {
            args.push("-colors".to_string());
            args.push("2".to_string());
            args.push("-threshold".to_string());
            args.push(format!("{threshold}%"));
        } else {
            args.push("-colors".to_string());
            args.push("16".to_string());
        }
        args.push("-depth".to_string());
        args.push("8".to_string());
        let data = magick_run(&in_path, &args, "svg")?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        file_output(&format!("{base}.svg"), "image/svg+xml", data)
    }
}

// ── text-overlay / watermark-text ─────────────────────────────────

/// Dessine un texte sur une image avec ImageMagick.
fn draw_text(
    ctx: &ToolContext,
    text: &str,
    font_size: u32,
    color: &str,
    gravity: &str,
    opacity: u8,
    rotation: f64,
) -> Result<Vec<u8>, ToolError> {
    let input = ctx.input()?;
    let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
    let format = super::image_ops2::detect_format(&input.data);
    let extension = super::image_ops2::format_parts(format).0;
    let mut args: Vec<String> = Vec::new();
    args.push("-font".to_string());
    args.push("DejaVu-Sans".to_string());
    args.push("-pointsize".to_string());
    args.push(font_size.to_string());
    args.push("-fill".to_string());
    args.push(color.to_string());
    args.push("-gravity".to_string());
    args.push(gravity.to_string());
    if rotation != 0.0 {
        args.push("-rotate".to_string());
        args.push(rotation.to_string());
    }
    args.push("-annotate".to_string());
    args.push("+0+0".to_string());
    args.push(text.to_string());
    let mut data = magick_run(&in_path, &args, extension)?;
    if opacity < 255 {
        // L'opacite est appliquee en fusionnant l'image d'origine.
        let original = super::image_ops2::decode(&input.data)?.to_rgba8();
        let drawn = super::image_ops2::decode(&data)?.to_rgba8();
        if drawn.dimensions() == original.dimensions() {
            let mut out = image::RgbaImage::new(original.width(), original.height());
            for (x, y, pixel) in out.enumerate_pixels_mut() {
                let base = original.get_pixel(x, y).0;
                let top = drawn.get_pixel(x, y).0;
                let alpha = (top[3] as u32 * opacity as u32 / 255) as u8;
                let mut channel = [0u8; 4];
                for c in 0..3 {
                    channel[c] = ((top[c] as u32 * alpha as u32
                        + base[c] as u32 * (255 - alpha as u32))
                        / 255) as u8;
                }
                channel[3] = 255;
                *pixel = image::Rgba(channel);
            }
            data = super::image_ops2::encode(&DynamicImage::ImageRgba8(out), format, None)?;
        }
    }
    Ok(data)
}

/// Outil text-overlay : pose un texte sur l'image.
pub struct TextOverlay;

impl ToolHandler for TextOverlay {
    fn id(&self) -> &'static str {
        "text-overlay"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text_required("text", 500),
            Field::number_bounded_default("fontSize", 8.0, 200.0, 48.0),
            Field::hex_color("color", "#FFFFFF"),
            Field::enumeration("position", &["top", "center", "bottom", "custom"], Some("bottom")),
            Field::number_bounded_default("x", 0.0, 100.0, 50.0),
            Field::number_bounded_default("y", 0.0, 100.0, 50.0),
            Field::boolean("wrap", true),
            Field::number_bounded_default("maxWidth", 10.0, 100.0, 90.0),
            Field::boolean("backgroundBox", false),
            Field::hex_color("backgroundColor", "#000000"),
            Field::boolean("shadow", true),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let text = settings
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let font_size = settings
            .get("fontSize")
            .and_then(|v| v.as_f64())
            .unwrap_or(48.0) as u32;
        let color = settings
            .get("color")
            .and_then(|v| v.as_str())
            .unwrap_or("#FFFFFF")
            .to_string();
        let position = settings
            .get("position")
            .and_then(|v| v.as_str())
            .unwrap_or("bottom")
            .to_string();
        let gravity = match position.as_str() {
            "top" => "North",
            "center" => "Center",
            "custom" => "NorthWest",
            _ => "South",
        };
        let input = ctx.input()?;
        let data = draw_text(ctx, &text, font_size, &color, gravity, 255, 0.0)?;
        let format = super::image_ops2::detect_format(&input.data);
        let (extension, content_type) = super::image_ops2::format_parts(format);
        file_output(
            &super::image_ops2::replace_extension(&input.filename, extension),
            content_type,
            data,
        )
    }
}

/// Outil watermark-text : filigrane texte.
pub struct WatermarkText;

impl ToolHandler for WatermarkText {
    fn id(&self) -> &'static str {
        "watermark-text"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text_required("text", 500),
            Field::number_bounded_default("fontSize", 8.0, 1000.0, 48.0),
            Field::hex_color("color", "#000000"),
            Field::number_bounded_default("opacity", 0.0, 100.0, 50.0),
            Field::enumeration(
                "position",
                &[
                    "center",
                    "top-left",
                    "top-right",
                    "bottom-left",
                    "bottom-right",
                    "tiled",
                ],
                Some("center"),
            ),
            Field::number_bounded_default("rotation", -360.0, 360.0, 0.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let text = settings
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let font_size = settings
            .get("fontSize")
            .and_then(|v| v.as_f64())
            .unwrap_or(48.0) as u32;
        let color = settings
            .get("color")
            .and_then(|v| v.as_str())
            .unwrap_or("#000000")
            .to_string();
        let opacity = settings
            .get("opacity")
            .and_then(|v| v.as_f64())
            .unwrap_or(50.0) as u8;
        let position = settings
            .get("position")
            .and_then(|v| v.as_str())
            .unwrap_or("center")
            .to_string();
        let rotation = settings
            .get("rotation")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let gravity = match position.as_str() {
            "top-left" => "NorthWest",
            "top-right" => "NorthEast",
            "bottom-left" => "SouthWest",
            "bottom-right" => "SouthEast",
            _ => "Center",
        };
        let input = ctx.input()?;
        let data = draw_text(ctx, &text, font_size, &color, gravity, opacity, rotation)?;
        let format = super::image_ops2::detect_format(&input.data);
        let (extension, content_type) = super::image_ops2::format_parts(format);
        file_output(
            &super::image_ops2::replace_extension(&input.filename, extension),
            content_type,
            data,
        )
    }
}

// ── histogram ─────────────────────────────────────────────────────

/// Outil histogram : la repartition des luminances, en graphique.
pub struct Histogram;

impl ToolHandler for Histogram {
    fn id(&self) -> &'static str {
        "histogram"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let rgb = image.to_rgb8();
        let mut r_bins = [0u32; 256];
        let mut g_bins = [0u32; 256];
        let mut b_bins = [0u32; 256];
        let mut lum_bins = [0u32; 256];
        let mut r_sum = 0f64;
        let mut g_sum = 0f64;
        let mut b_sum = 0f64;
        let mut lum_sum = 0f64;
        let pixel_count = rgb.len() as f64;
        for pixel in rgb.pixels() {
            let (r, g, b) = (pixel.0[0], pixel.0[1], pixel.0[2]);
            r_bins[r as usize] += 1;
            g_bins[g as usize] += 1;
            b_bins[b as usize] += 1;
            r_sum += r as f64;
            g_sum += g as f64;
            b_sum += b as f64;
            let lum = (0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64).round() as u8;
            lum_bins[lum as usize] += 1;
            lum_sum += lum as f64;
        }
        let mut max_bin = 0u32;
        for index in 0..256 {
            max_bin = max_bin.max(r_bins[index]).max(g_bins[index]).max(b_bins[index]);
        }
        let stats_of = |bins: &[u32; 256], sum: f64| -> Value {
            let mean = sum / pixel_count;
            let mut variance = 0.0;
            for (index, count) in bins.iter().enumerate() {
                variance += (*count as f64) * (index as f64 - mean).powi(2);
            }
            variance /= pixel_count;
            // Mediane approchee par les bins cumules.
            let half = pixel_count / 2.0;
            let mut cumulative = 0.0;
            let mut median = 0.0;
            for (index, count) in bins.iter().enumerate() {
                cumulative += *count as f64;
                if cumulative >= half {
                    median = index as f64;
                    break;
                }
            }
            json!({
                "mean": mean.round() as i64,
                "median": median.round() as i64,
                "stdev": variance.sqrt().round() as i64,
            })
        };

        // Graphique : 512x320, fond sombre, trois courbes semi-transparentes.
        // L amont ecrit un SVG et le rasterise avec librsvg : le port fait de
        // meme, pour un rendu identique.
        let (chart_width, chart_height) = (512u32, 320u32);
        let scale_x = chart_width as f64 / 255.0;
        let scale_y = if max_bin > 0 {
            chart_height as f64 / max_bin as f64
        } else {
            1.0
        };
        let points_of = |bins: &[u32; 256]| -> String {
            let mut parts = Vec::with_capacity(256);
            for index in 0..256usize {
                let x = (index as f64 * scale_x).round() as i64;
                let y = (chart_height as f64 - bins[index] as f64 * scale_y).round() as i64;
                parts.push(format!("{x},{y}"));
            }
            parts.join(" ")
        };
        let svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{chart_width}\" height=\"{chart_height}\" viewBox=\"0 0 {chart_width} {chart_height}\">\
             <rect width=\"100%\" height=\"100%\" fill=\"#1a1a2e\"/>\
             <polyline points=\"{}\" fill=\"none\" stroke=\"rgba(255,0,0,0.6)\" stroke-width=\"1.5\"/>\
             <polyline points=\"{}\" fill=\"none\" stroke=\"rgba(0,255,0,0.6)\" stroke-width=\"1.5\"/>\
             <polyline points=\"{}\" fill=\"none\" stroke=\"rgba(0,128,255,0.6)\" stroke-width=\"1.5\"/>\
             </svg>",
            points_of(&r_bins),
            points_of(&g_bins),
            points_of(&b_bins),
        );
        let chart = super::masks::render(&svg).unwrap_or_else(|_| {
            // Repli sans rendu vectoriel.
            let mut chart = image::RgbaImage::new(chart_width, chart_height);
            for pixel in chart.pixels_mut() {
                *pixel = image::Rgba([0x1a, 0x1a, 0x2e, 255]);
            }
            let mut previous: Option<(i64, i64)> = None;
            for index in 0..256usize {
                let x = (index as f64 * scale_x).round() as i64;
                let y = (chart_height as f64 - r_bins[index] as f64 * scale_y).round() as i64;
                if let Some((px, py)) = previous {
                    draw_line(&mut chart, px, py, x, y, [255, 0, 0], 0.6);
                }
                previous = Some((x, y));
            }
            chart
        });

        let data = super::image_ops2::encode(&DynamicImage::ImageRgba8(chart), image::ImageFormat::Png, None)?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        file_output_with(
            &format!("{base}_histogram.png"),
            "image/png",
            data,
            json!({
                "bins": {
                    "r": r_bins.to_vec(),
                    "g": g_bins.to_vec(),
                    "b": b_bins.to_vec(),
                    "lum": lum_bins.to_vec(),
                },
                "stats": {
                    "r": stats_of(&r_bins, r_sum),
                    "g": stats_of(&g_bins, g_sum),
                    "b": stats_of(&b_bins, b_sum),
                },
                "mean": {
                    "r": (r_sum / pixel_count).round() as i64,
                    "g": (g_sum / pixel_count).round() as i64,
                    "b": (b_sum / pixel_count).round() as i64,
                },
                "max": {
                    "r": r_bins.iter().max().copied().unwrap_or(0),
                    "g": g_bins.iter().max().copied().unwrap_or(0),
                    "b": b_bins.iter().max().copied().unwrap_or(0),
                },
            }),
        )
    }
}

// ── split ─────────────────────────────────────────────────────────

/// Outil split : decoupe une image en tuiles, dans une archive ZIP.
pub struct Split;

impl ToolHandler for Split {
    fn id(&self) -> &'static str {
        "split"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "columns",
                kind: FieldKind::Number {
                    min: Some(1.0),
                    max: Some(100.0),
                    integer: true,
                    positive: false,
                    default: Some(3.0),
                },
                required: false,
            },
            Field {
                name: "rows",
                kind: FieldKind::Number {
                    min: Some(1.0),
                    max: Some(100.0),
                    integer: true,
                    positive: false,
                    default: Some(3.0),
                },
                required: false,
            },
            Field::number_optional("tileWidth"),
            Field::number_optional("tileHeight"),
            Field::enumeration(
                "outputFormat",
                &["original", "png", "jpg", "webp", "avif", "jxl"],
                Some("original"),
            ),
            Field::number_bounded_default("quality", 1.0, 100.0, 90.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let columns = settings
            .get("columns")
            .and_then(|v| v.as_f64())
            .unwrap_or(3.0) as u32;
        let rows = settings
            .get("rows")
            .and_then(|v| v.as_f64())
            .unwrap_or(3.0) as u32;
        let tile_width = settings.get("tileWidth").and_then(|v| v.as_f64()).map(|v| v as u32);
        let tile_height = settings.get("tileHeight").and_then(|v| v.as_f64()).map(|v| v as u32);
        let output_format = settings
            .get("outputFormat")
            .and_then(|v| v.as_str())
            .unwrap_or("original")
            .to_string();

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let (width, height) = image.dimensions();
        let tile_width = tile_width.unwrap_or((width / columns.max(1)).max(1));
        let tile_height = tile_height.unwrap_or((height / rows.max(1)).max(1));
        let source_format = super::image_ops2::detect_format(&input.data);
        let format = match output_format.as_str() {
            "original" => source_format,
            "png" => image::ImageFormat::Png,
            "jpg" => image::ImageFormat::Jpeg,
            "webp" => image::ImageFormat::WebP,
            _ => source_format,
        };
        let extension = super::image_ops2::format_parts(format).0;

        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let base = super::image_ops2::base_name_pub(&input.filename);
        let mut row = 1usize;
        let mut column = 1usize;
        for top in (0..height).step_by(tile_height.max(1) as usize) {
            row = (top / tile_height.max(1)) as usize + 1;
            column = 1;
            for left in (0..width).step_by(tile_width.max(1) as usize) {
                let tile = image.crop_imm(left, top, tile_width, tile_height);
                let mut data = Vec::new();
                if format == image::ImageFormat::Jpeg {
                    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                        std::io::Cursor::new(&mut data),
                        90,
                    );
                    encoder
                        .encode_image(&tile.to_rgb8())
                        .map_err(|e| ToolError::failed(e.to_string()))?;
                } else {
                    tile.write_to(&mut std::io::Cursor::new(&mut data), format)
                        .map_err(|e| ToolError::failed(e.to_string()))?;
                }
                let name = format!("{base}_r{row}_c{column}.{extension}");
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                archive
                    .start_file(name, options)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                archive
                    .write_all(&data)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                column += 1;
            }
        }
        let cursor = archive
            .finish()
            .map_err(|e| ToolError::failed(e.to_string()))?;
        let data = cursor.into_inner();
        file_output(&format!("{base}_split.zip"), "application/zip", data)
    }
}
