//! Filtres et effets image : ajustements de couleur, nettete, optimisation web.
//!
//! L'ordre des operations suit l'amont : lumierete, contraste, exposition,
//! saturation et teinte, puis les matrices de recomposition (temperature,
//! teinte verte/magenta, canaux, sepia), puis les effets (gris, inversion)
//! et enfin la nettete.

use image::{DynamicImage, Rgb, RgbImage};
use serde_json::{json, Value};

use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Matrice de recomposition 3x3, comme la matrice de sharp.
#[derive(Debug, Clone, Copy)]
pub struct Matrix3x3 {
    pub rows: [[f32; 3]; 3],
}

impl Matrix3x3 {
    /// Matrice identite.
    pub fn identity() -> Self {
        Self {
            rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// Matrice diagonale (multiplicateurs par canal).
    pub fn diagonal(r: f32, g: f32, b: f32) -> Self {
        Self {
            rows: [[r, 0.0, 0.0], [0.0, g, 0.0], [0.0, 0.0, b]],
        }
    }

    /// Produit de deux matrices.
    pub fn multiply(a: &Matrix3x3, b: &Matrix3x3) -> Self {
        let mut rows = [[0.0f32; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                rows[i][j] = a.rows[i][0] * b.rows[0][j]
                    + a.rows[i][1] * b.rows[1][j]
                    + a.rows[i][2] * b.rows[2][j];
            }
        }
        Self { rows }
    }

    /// Applique la matrice a un pixel.
    pub fn apply(&self, pixel: [u8; 3]) -> [u8; 3] {
        let r = pixel[0] as f32;
        let g = pixel[1] as f32;
        let b = pixel[2] as f32;
        let mut out = [0u8; 3];
        for (index, row) in self.rows.iter().enumerate() {
            let value = row[0] * r + row[1] * g + row[2] * b;
            out[index] = value.round().clamp(0.0, 255.0) as u8;
        }
        out
    }
}

/// Matrice sepia standard.
fn sepia_matrix() -> Matrix3x3 {
    Matrix3x3 {
        rows: [
            [0.393, 0.769, 0.189],
            [0.349, 0.686, 0.168],
            [0.272, 0.534, 0.131],
        ],
    }
}

/// Matrice de temperature et de teinte verte/magenta.
fn temperature_tint_matrix(temperature: f64, tint: f64) -> Matrix3x3 {
    let t = (temperature / 100.0) as f32;
    let n = (tint / 100.0) as f32;
    Matrix3x3 {
        rows: [
            [1.0 + t * 0.15 + n * 0.1, 0.0, 0.0],
            [0.0, 1.0 + t * 0.05 - n * 0.15, 0.0],
            [0.0, 0.0, 1.0 - t * 0.15 + n * 0.1],
        ],
    }
}

/// Applique une fonction a chaque pixel RGB.
fn map_pixels(image: &DynamicImage, func: impl Fn([u8; 3]) -> [u8; 3]) -> RgbImage {
    let source = image.to_rgb8();
    let mut out = RgbImage::new(source.width(), source.height());
    for (x, y, pixel) in source.enumerate_pixels() {
        let rgb = [pixel[0], pixel[1], pixel[2]];
        out.put_pixel(x, y, Rgb(func(rgb)));
    }
    out
}

/// Multiplie la saturation (espace HSL), comme le modulate de sharp.
fn modulate_saturation(image: &DynamicImage, multiplier: f32) -> RgbImage {
    map_pixels(image, |pixel| {
        let max = pixel[0].max(pixel[1]).max(pixel[2]) as f32;
        let min = pixel[0].min(pixel[1]).min(pixel[2]) as f32;
        let luma = (max + min) / 2.0 / 255.0;
        if (max - min).abs() < f32::EPSILON {
            return pixel;
        }
        let delta = (max - min) / 255.0;
        let s = delta / (1.0 - (2.0 * luma - 1.0).abs());
        let s = (s * multiplier).clamp(0.0, 1.0);
        // La teinte est inchangee : on recalcule les composantes RGB.
        let h = hue_of(pixel);
        hsl_to_rgb(h, s, luma)
    })
}

/// Teinte d'un pixel, en degres.
fn hue_of(pixel: [u8; 3]) -> f32 {
    let r = pixel[0] as f32 / 255.0;
    let g = pixel[1] as f32 / 255.0;
    let b = pixel[2] as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    if delta.abs() < f32::EPSILON {
        return 0.0;
    }
    let hue = if (max - r).abs() < f32::EPSILON {
        ((g - b) / delta) % 6.0
    } else if (max - g).abs() < f32::EPSILON {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    let hue = hue * 60.0;
    if hue < 0.0 {
        hue + 360.0
    } else {
        hue
    }
}

/// Convertit HSL en RGB.
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs() * s).max(0.0);
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Rotation de la teinte de quelques degres.
fn modulate_hue(image: &DynamicImage, degrees: f32) -> RgbImage {
    map_pixels(image, |pixel| {
        let max = pixel[0].max(pixel[1]).max(pixel[2]) as f32;
        let min = pixel[0].min(pixel[1]).min(pixel[2]) as f32;
        let luma = (max + min) / 2.0 / 255.0;
        let delta = (max - min) / 255.0;
        if (delta).abs() < f32::EPSILON {
            return pixel;
        }
        let s = delta / (1.0 - (2.0 * luma - 1.0).abs());
        let h = (hue_of(pixel) + degrees).rem_euclid(360.0);
        hsl_to_rgb(h, s, luma)
    })
}

/// Outil adjust-colors : reglages de couleur combines.
pub struct AdjustColors;

impl ToolHandler for AdjustColors {
    fn id(&self) -> &'static str {
        "adjust-colors"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            bounded("brightness", -100.0, 100.0, 0.0),
            bounded("contrast", -100.0, 100.0, 0.0),
            bounded("exposure", -100.0, 100.0, 0.0),
            bounded("saturation", -100.0, 100.0, 0.0),
            bounded("temperature", -100.0, 100.0, 0.0),
            bounded("tint", -100.0, 100.0, 0.0),
            Field {
                name: "hue",
                kind: FieldKind::Number {
                    min: Some(-180.0),
                    max: Some(180.0),
                    integer: true,
                    positive: false,
                    default: Some(0.0),
                },
                required: false,
            },
            bounded("sharpness", 0.0, 100.0, 0.0),
            bounded("red", 0.0, 200.0, 100.0),
            bounded("green", 0.0, 200.0, 100.0),
            bounded("blue", 0.0, 200.0, 100.0),
            Field::enumeration("effect", &["none", "grayscale", "sepia", "invert"], Some("none")),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let number = |key: &str| settings.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;

        // Lumierete : multiplicateur, comme modulate de sharp.
        let brightness = number("brightness");
        let mut output = image.clone();
        if brightness != 0.0 {
            let multiplier = (1.0 + brightness / 100.0) as f32;
            output = DynamicImage::ImageRgb8(map_pixels(&output, |pixel| {
                [
                    (pixel[0] as f32 * multiplier).round().clamp(0.0, 255.0) as u8,
                    (pixel[1] as f32 * multiplier).round().clamp(0.0, 255.0) as u8,
                    (pixel[2] as f32 * multiplier).round().clamp(0.0, 255.0) as u8,
                ]
            }));
        }

        // Contraste : transformation lineaire autour du gris moyen.
        let contrast = number("contrast");
        if contrast != 0.0 {
            let slope = 1.0 + contrast / 100.0;
            let intercept = 128.0 * (1.0 - slope);
            output = DynamicImage::ImageRgb8(map_pixels(&output, |pixel| {
                [
                    (pixel[0] as f64 * slope + intercept).round().clamp(0.0, 255.0) as u8,
                    (pixel[1] as f64 * slope + intercept).round().clamp(0.0, 255.0) as u8,
                    (pixel[2] as f64 * slope + intercept).round().clamp(0.0, 255.0) as u8,
                ]
            }));
        }

        // Exposition negative : assombrit les tons moyens (gamma > 1).
        let exposure = number("exposure");
        if exposure < 0.0 {
            let strength = (exposure.abs() / 100.0) as f32;
            let gamma = 1.0 + strength * 2.0;
            output = DynamicImage::ImageRgb8(map_pixels(&output, |pixel| {
                [
                    (255.0 * (pixel[0] as f32 / 255.0).powf(1.0 / gamma)).round() as u8,
                    (255.0 * (pixel[1] as f32 / 255.0).powf(1.0 / gamma)).round() as u8,
                    (255.0 * (pixel[2] as f32 / 255.0).powf(1.0 / gamma)).round() as u8,
                ]
            }));
        }

        // Saturation et teinte.
        let saturation = number("saturation");
        let hue = number("hue");
        if saturation != 0.0 {
            output = DynamicImage::ImageRgb8(modulate_saturation(
                &output,
                (1.0 + saturation / 100.0) as f32,
            ));
        }
        if hue != 0.0 {
            output = DynamicImage::ImageRgb8(modulate_hue(&output, hue as f32));
        }

        // Matrices de recomposition : temperature, teinte, canaux, sepia.
        let temperature = number("temperature");
        let tint = number("tint");
        let red = number("red");
        let green = number("green");
        let blue = number("blue");
        let effect = settings
            .get("effect")
            .and_then(|v| v.as_str())
            .unwrap_or("none");
        let mut matrix = Matrix3x3::identity();
        if temperature != 0.0 || tint != 0.0 {
            matrix = Matrix3x3::multiply(
                &temperature_tint_matrix(temperature, tint),
                &matrix,
            );
        }
        if red != 100.0 || green != 100.0 || blue != 100.0 {
            matrix = Matrix3x3::multiply(
                &Matrix3x3::diagonal(
                    (red / 100.0) as f32,
                    (green / 100.0) as f32,
                    (blue / 100.0) as f32,
                ),
                &matrix,
            );
        }
        if effect == "sepia" {
            matrix = Matrix3x3::multiply(&sepia_matrix(), &matrix);
        }
        let mut changed = false;
        for i in 0..3 {
            for j in 0..3 {
                if (matrix.rows[i][j] - Matrix3x3::identity().rows[i][j]).abs() > f32::EPSILON {
                    changed = true;
                }
            }
        }
        if changed {
            output = DynamicImage::ImageRgb8(map_pixels(&output, |pixel| matrix.apply(pixel)));
        }

        // Effets.
        if effect == "grayscale" {
            let rgb = output.to_rgb8();
            let mut luma = image::GrayImage::new(rgb.width(), rgb.height());
            for (x, y, pixel) in rgb.enumerate_pixels() {
                let value = (0.2126f32 * pixel[0] as f32
                    + 0.7152f32 * pixel[1] as f32
                    + 0.0722f32 * pixel[2] as f32)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                luma.put_pixel(x, y, image::Luma([value]));
            }
            output = DynamicImage::ImageLuma8(luma);
        }
        if effect == "invert" {
            output = DynamicImage::ImageRgb8(map_pixels(&output, |pixel| {
                [255 - pixel[0], 255 - pixel[1], 255 - pixel[2]]
            }));
        }

        // Nettete : sigma de 0,5 a 10, comme l'amont.
        let sharpness = number("sharpness");
        if sharpness > 0.0 {
            let sigma = 0.5 + (sharpness / 100.0) as f32 * 9.5;
            // Masque flou : original + (original - flou), avec un flou
            // gaussien separable.
            let source = output.to_rgb8();
            let blurred = gaussian_blur(&source, sigma);
            let mut sharpened = RgbImage::new(source.width(), source.height());
            for (x, y, pixel) in source.enumerate_pixels() {
                let base = blurred.get_pixel(x, y).0;
                let mut out = [0u8; 3];
                for c in 0..3 {
                    let value = pixel[c] as f32 + (pixel[c] as f32 - base[c] as f32);
                    out[c] = value.round().clamp(0.0, 255.0) as u8;
                }
                sharpened.put_pixel(x, y, Rgb(out));
            }
            output = DynamicImage::ImageRgb8(sharpened);
        }

        let format = super::image_ops2::detect_format(&input.data);
        let data = super::image_ops2::encode(&output, format, None)?;
        let (extension, content_type) = super::image_ops2::format_parts(format);

        Ok(ToolOutcome::File(ToolOutput {
            filename: super::image_ops2::replace_extension(&input.filename, extension),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Champ numerique borne avec defaut.
fn bounded(name: &'static str, min: f64, max: f64, default: f64) -> Field {
    Field {
        name,
        kind: FieldKind::Number {
            min: Some(min),
            max: Some(max),
            integer: false,
            positive: false,
            default: Some(default),
        },
        required: false,
    }
}

/// Outil optimize-for-web : prepare une image pour le web.
pub struct OptimizeForWeb;

impl ToolHandler for OptimizeForWeb {
    fn id(&self) -> &'static str {
        "optimize-for-web"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "format",
                &["webp", "jpeg", "avif", "png", "jxl"],
                Some("webp"),
            ),
            bounded("quality", 1.0, 100.0, 80.0),
            Field::number_optional("maxWidth"),
            Field::number_optional("maxHeight"),
            Field::boolean("progressive", true),
            Field::boolean("stripMetadata", true),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings.get("format").and_then(|v| v.as_str()).unwrap_or("webp");
        let quality = settings.get("quality").and_then(|v| v.as_f64()).unwrap_or(80.0) as u8;
        let max_width = settings.get("maxWidth").and_then(|v| v.as_f64());
        let max_height = settings.get("maxHeight").and_then(|v| v.as_f64());

        let input = ctx.input()?;
        let mut image = super::image_ops2::decode(&input.data)?;
        if max_width.is_some() || max_height.is_some() {
            // Redimensionnement "inside" : la plus grande dimension borne.
            let (width, height) = (image.width(), image.height());
            let mut target_width = width;
            let mut target_height = height;
            if let Some(max_width) = max_width {
                target_width = max_width as u32;
                target_height = (height as f64 * max_width / width as f64).round() as u32;
            }
            if let Some(max_height) = max_height {
                let candidate = (width as f64 * max_height / height as f64).round() as u32;
                if max_width.is_none() || candidate < target_width {
                    target_width = candidate;
                    target_height = max_height as u32;
                }
            }
            if target_width != width || target_height != height {
                image = image.resize_exact(
                    target_width.max(1),
                    target_height.max(1),
                    image::imageops::FilterType::Lanczos3,
                );
            }
        }

        let target = match format {
            "jpeg" => image::ImageFormat::Jpeg,
            "png" => image::ImageFormat::Png,
            "avif" => {
                let _ = quality;
                return Err(ToolError::unsupported("AVIF output needs ImageMagick"));
            }
            "jxl" => {
                return Err(ToolError::unsupported(
                    "JXL output needs ImageMagick",
                ));
            }
            _ => image::ImageFormat::WebP,
        };
        // Le WebP et l'AVIF passent par ImageMagick quand la crate image ne
        // sait pas les encoder.
        let data = match super::image_ops2::encode(&image, target, Some(quality)) {
            Ok(data) => data,
            Err(err) => {
                let dir = std::env::temp_dir().join(format!(
                    "snapotter-optweb-{}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or_default()
                ));
                std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
                let source = dir.join("source.png");
                image.save(&source).map_err(|e| ToolError::failed(e.to_string()))?;
                let result = super::image_ops2::convert_with_magick(&source, format, Some(quality));
                let _ = std::fs::remove_dir_all(&dir);
                result.map_err(|_| err)?
            }
        };
        let (extension, content_type) = super::image_ops2::format_parts(target);

        Ok(ToolOutcome::File(ToolOutput {
            filename: super::image_ops2::replace_extension(&input.filename, extension),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            // L'amont ne renvoie pas le format dans la reponse.
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Flou gaussien separable (rayon = 3 sigma).
pub fn gaussian_blur(image: &RgbImage, sigma: f32) -> RgbImage {
    if sigma <= 0.0 {
        return image.clone();
    }
    let radius = (3.0 * sigma).ceil().max(1.0) as usize;
    let size = 2 * radius + 1;
    let mut kernel: Vec<f32> = Vec::with_capacity(size);
    let mut sum = 0.0f32;
    for index in 0..size {
        let offset = index as f32 - radius as f32;
        let value = (-offset * offset / (2.0 * sigma * sigma)).exp();
        kernel.push(value);
        sum += value;
    }
    for value in kernel.iter_mut() {
        *value /= sum;
    }

    // Passe horizontale.
    let (width, height) = (image.width() as usize, image.height() as usize);
    let mut horizontal: Vec<[f32; 3]> = vec![[0.0; 3]; width * height];
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0.0f32; 3];
            for (offset, weight) in kernel.iter().enumerate() {
                let sx = (x + offset).saturating_sub(radius).min(width - 1);
                let pixel = image.get_pixel(sx as u32, y as u32).0;
                for c in 0..3 {
                    acc[c] += pixel[c] as f32 * weight;
                }
            }
            horizontal[y * width + x] = acc;
        }
    }
    // Passe verticale.
    let mut out = RgbImage::new(image.width(), image.height());
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0.0f32; 3];
            for (offset, weight) in kernel.iter().enumerate() {
                let sy = (y + offset).saturating_sub(radius).min(height - 1);
                let pixel = horizontal[sy * width + x];
                for c in 0..3 {
                    acc[c] += pixel[c] * weight;
                }
            }
            out.put_pixel(
                x as u32,
                y as u32,
                Rgb([
                    acc[0].round().clamp(0.0, 255.0) as u8,
                    acc[1].round().clamp(0.0, 255.0) as u8,
                    acc[2].round().clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }
    out
}
