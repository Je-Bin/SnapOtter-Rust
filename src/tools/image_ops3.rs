//! Outils image de mise en forme : bordure, decoupes ronde et-circulaire,
//! pixelisation, vignettage, duotone, vignette de remplacement (LQIP).
//!
//! Les geometries sont reprises de l'amont (extraction carree fondee sur le
//! zoom et les decalages, meme ordre des couches pour la bordure).

use image::{DynamicImage, Rgba, RgbaImage};
use serde_json::Value;

use super::image_filters::gaussian_blur;
use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Analyse une couleur hexadecimale en RGBA.
fn parse_hex(value: &str) -> [u8; 4] {
    let hex = value.trim().trim_start_matches('#');
    let byte = |index: usize| -> u8 {
        u8::from_str_radix(hex.get(index..index + 2).unwrap_or("00"), 16).unwrap_or(0)
    };
    if hex.len() >= 8 {
        [byte(0), byte(2), byte(4), byte(6)]
    } else {
        [byte(0), byte(2), byte(4), 255]
    }
}

/// Rend le fichier produit par un outil.
fn output(
    filename: &str,
    content_type: &str,
    data: Vec<u8>,
) -> Result<ToolOutcome, ToolError> {
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: content_type.to_string(),
        data,
        warnings: Vec::new(),
        result: Value::Null,
        extra_files: Vec::new(),
    }))
}

/// Nom de base d'un fichier (sans extension).
fn base_name(filename: &str) -> String {
    filename
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| filename.to_string())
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

/// Outil border : bordure et marge autour de l'image.
pub struct Border;

impl ToolHandler for Border {
    fn id(&self) -> &'static str {
        "border"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            bounded_int("borderWidth", 0.0, 2000.0, 10.0),
            Field::hex_color("borderColor", "#000000"),
            bounded_int("padding", 0.0, 200.0, 0.0),
            Field::hex_color("paddingColor", "#FFFFFF"),
            bounded_int("cornerRadius", 0.0, 2000.0, 0.0),
            Field::boolean("shadow", false),
            bounded_int("shadowBlur", 1.0, 200.0, 15.0),
            bounded_int("shadowOffsetX", -50.0, 50.0, 0.0),
            bounded_int("shadowOffsetY", -50.0, 50.0, 5.0),
            Field::hex_color("shadowColor", "#000000"),
            bounded("shadowOpacity", 0.0, 100.0, 40.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let number = |key: &str| settings.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
        let text = |key: &str| {
            settings
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("#000000")
                .to_string()
        };

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;

        // 1. Marge, 2. bordure : chaque couche est ajoutee de l'exterieur.
        let padding = number("padding") as u32;
        let border_width = number("borderWidth") as u32;
        let mut current = image.to_rgba8();

        if padding > 0 {
            let color = parse_hex(&text("paddingColor"));
            current = extend(&current, padding, color);
        }
        if border_width > 0 {
            let color = parse_hex(&text("borderColor"));
            current = extend(&current, border_width, color);
        }

        // 3. Coins arrondis : un masque circulaire dans chaque coin.
        let corner_radius = number("cornerRadius") as u32;
        if corner_radius > 0 {
            let (width, height) = (current.width(), current.height());
            let radius = corner_radius.min(width / 2).min(height / 2);
            let mut out = RgbaImage::new(width, height);
            for (x, y, pixel) in current.enumerate_pixels() {
                if inside_rounded_rect(x as f32, y as f32, width as f32, height as f32, radius as f32) {
                    out.put_pixel(x, y, *pixel);
                }
            }
            current = out;
        }

        // 4. Ombre portee : silhouette floue, decalee, sous l'image.
        let has_shadow = settings.get("shadow").and_then(|v| v.as_bool()).unwrap_or(false);
        if has_shadow {
            let blur = number("shadowBlur");
            let spread = (blur * 2.0).ceil() as u32;
            let offset_x = number("shadowOffsetX") as i32;
            let offset_y = number("shadowOffsetY") as i32;
            let shadow_color = parse_hex(&text("shadowColor"));
            let opacity = number("shadowOpacity") / 100.0;

            let (width, height) = (current.width(), current.height());
            let mut silhouette = RgbaImage::new(width, height);
            for (x, y, pixel) in current.enumerate_pixels() {
                let alpha = (pixel[3] as f32 * opacity as f32).round() as u8;
                silhouette.put_pixel(
                    x,
                    y,
                    Rgba([shadow_color[0], shadow_color[1], shadow_color[2], alpha]),
                );
            }
            let blurred = gaussian_blur_rgba(&silhouette, blur as f32);

            let canvas_width = width + 2 * spread;
            let canvas_height = height + 2 * spread;
            let mut canvas = RgbaImage::new(canvas_width, canvas_height);
            for (x, y, pixel) in blurred.enumerate_pixels() {
                let target_x = x as i32 + offset_x;
                let target_y = y as i32 + offset_y;
                if target_x >= 0
                    && target_y >= 0
                    && (target_x as u32) < canvas_width
                    && (target_y as u32) < canvas_height
                {
                    canvas.put_pixel(target_x as u32, target_y as u32, *pixel);
                }
            }
            // L'image vient par-dessus l'ombre.
            for (x, y, pixel) in current.enumerate_pixels() {
                let target_x = x as i32 + spread as i32 + offset_x;
                let target_y = y as i32 + spread as i32 + offset_y;
                if target_x >= 0
                    && target_y >= 0
                    && (target_x as u32) < canvas_width
                    && (target_y as u32) < canvas_height
                {
                    canvas.put_pixel(target_x as u32, target_y as u32, *pixel);
                }
            }
            current = canvas;
        }

        let data = super::image_ops2::encode(
            &DynamicImage::ImageRgba8(current),
            super::image_ops2::detect_format(&input.data),
            None,
        )?;
        let (extension, content_type) =
            super::image_ops2::format_parts(super::image_ops2::detect_format(&input.data));
        output(
            &format!("{}.{extension}", base_name(&input.filename)),
            content_type,
            data,
        )
    }
}

/// Ajoute une couche uniforme autour d'une image.
fn extend(image: &RgbaImage, margin: u32, color: [u8; 4]) -> RgbaImage {
    let width = image.width() + 2 * margin;
    let height = image.height() + 2 * margin;
    let mut out = RgbaImage::from_pixel(width, height, Rgba(color));
    for (x, y, pixel) in image.enumerate_pixels() {
        out.put_pixel(x + margin, y + margin, *pixel);
    }
    out
}

/// Un point est dans un rectangle a coins arrondis ?
fn inside_rounded_rect(x: f32, y: f32, width: f32, height: f32, radius: f32) -> bool {
    if radius <= 0.0 {
        return true;
    }
    let left = radius;
    let right = width - radius;
    let top = radius;
    let bottom = height - radius;
    let cx = if x < left {
        left
    } else if x > right {
        right
    } else {
        x
    };
    let cy = if y < top {
        top
    } else if y > bottom {
        bottom
    } else {
        y
    };
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= radius * radius
}

/// Flou gaussien sur une image RGBA (le canal alpha est flou aussi).
fn gaussian_blur_rgba(image: &RgbaImage, sigma: f32) -> RgbaImage {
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

    let (width, height) = (image.width() as usize, image.height() as usize);
    let mut horizontal: Vec<[f32; 4]> = vec![[0.0; 4]; width * height];
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0.0f32; 4];
            for (offset, weight) in kernel.iter().enumerate() {
                let sx = (x + offset).saturating_sub(radius).min(width - 1);
                let pixel = image.get_pixel(sx as u32, y as u32).0;
                for c in 0..4 {
                    acc[c] += pixel[c] as f32 * weight;
                }
            }
            horizontal[y * width + x] = acc;
        }
    }
    let mut out = RgbaImage::new(image.width(), image.height());
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0.0f32; 4];
            for (offset, weight) in kernel.iter().enumerate() {
                let sy = (y + offset).saturating_sub(radius).min(height - 1);
                let pixel = horizontal[sy * width + x];
                for c in 0..4 {
                    acc[c] += pixel[c] * weight;
                }
            }
            out.put_pixel(
                x as u32,
                y as u32,
                Rgba([
                    acc[0].round().clamp(0.0, 255.0) as u8,
                    acc[1].round().clamp(0.0, 255.0) as u8,
                    acc[2].round().clamp(0.0, 255.0) as u8,
                    acc[3].round().clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }
    out
}

/// Cadre carree derive du zoom et des decalages, comme l'amont.
fn is_hex_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn square_frame(width: u32, height: u32, zoom: f64, offset_x: f64, offset_y: f64) -> (u32, u32, u32) {
    let mut size = ((width.min(height) as f64) / zoom).round() as u32;
    size = size.clamp(8, width.min(height));
    let mut left = ((width - size) as f64 * offset_x).round() as u32;
    let mut top = ((height - size) as f64 * offset_y).round() as u32;
    left = left.min(width - size);
    top = top.min(height - size);
    (left, top, size)
}

/// Outil circle-crop : decoupe circulaire.
pub struct CircleCrop;

impl ToolHandler for CircleCrop {
    fn id(&self) -> &'static str {
        "circle-crop"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            bounded("zoom", 1.0, 5.0, 1.0),
            bounded("offsetX", 0.0, 1.0, 0.5),
            bounded("offsetY", 0.0, 1.0, 0.5),
            bounded_int("borderWidth", 0.0, 200.0, 0.0),
            Field::hex_color("borderColor", "#ffffff"),
            Field::hex_or_transparent("background", "transparent"),
            bounded_int("outputSize", 0.0, 4096.0, 0.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let number = |key: &str| settings.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
        let text = |key: &str, fallback: &str| {
            settings
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or(fallback)
                .to_string()
        };

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let (width, height) = (image.width(), image.height());
        let (left, top, size) = square_frame(
            width,
            height,
            number("zoom"),
            number("offsetX"),
            number("offsetY"),
        );
        let border_width = (number("borderWidth") as u32).min(size / 2);
        let canvas = size + 2 * border_width;

        let square = image.crop_imm(left, top, size, size).to_rgba8();
        let half = size as f64 / 2.0;
        // Le masque est un SVG rendu par librsvg, comme l amont : c est lui
        // qui anticrenele le bord du cercle.
        let mask_svg = format!(
            "<svg width=\"{size}\" height=\"{size}\"><circle cx=\"{half}\" cy=\"{half}\" r=\"{half}\" fill=\"#fff\"/></svg>"
        );
        let mut circle = square.clone();
        match super::masks::render(&mask_svg) {
            Ok(mask) => super::masks::apply_mask(&mut circle, &mask),
            Err(_) => {
                // Repli sans rendu vectoriel.
                let radius = size as f32 / 2.0;
                let center = size as f32 / 2.0;
                for (x, y, pixel) in circle.enumerate_pixels_mut() {
                    let dx = x as f32 + 0.5 - center;
                    let dy = y as f32 + 0.5 - center;
                    if dx * dx + dy * dy > radius * radius {
                        pixel.0 = [0, 0, 0, 0];
                    }
                }
            }
        }

        let background = text("background", "transparent");
        if background != "transparent" && !is_hex_color(&background) {
            return Err(ToolError::invalid("Invalid settings"));
        }
        let fill = if background == "transparent" {
            [0, 0, 0, 0]
        } else {
            parse_hex(&background)
        };
        let border_color = text("borderColor", "#ffffff");
        let mut canvas_image = RgbaImage::from_pixel(canvas, canvas, Rgba(fill));

        // Anneau de bordure, puis l image circulaire par-dessus.
        if border_width > 0 {
            let ring_svg = format!(
                "<svg width=\"{canvas}\" height=\"{canvas}\"><circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{border_color}\"/></svg>",
                canvas as f64 / 2.0,
                canvas as f64 / 2.0,
                half + border_width as f64
            );
            if let Ok(ring) = super::masks::render(&ring_svg) {
                super::masks::overlay(&mut canvas_image, &ring, 0, 0);
            }
        }
        super::masks::overlay(&mut canvas_image, &circle, border_width as i64, border_width as i64);

        let mut final_image = DynamicImage::ImageRgba8(canvas_image);
        let output_size = number("outputSize") as u32;
        if output_size > 0 {
            final_image = final_image.resize_exact(
                output_size,
                output_size,
                image::imageops::FilterType::Lanczos3,
            );
        }
        let data = super::image_ops2::encode(&final_image, image::ImageFormat::Png, None)?;
        output(
            &format!("{}_circle.png", base_name(&input.filename)),
            "image/png",
            data,
        )
    }
}

/// Le "squircle" de l amont : une superellipse d exposant 4, echantillonnee
/// en 128 points.
fn squircle_path(size: u32) -> String {
    const SAMPLES: usize = 128;
    let a = size as f64 / 2.0;
    let exp = 2.0 / 4.0;
    let mut points = Vec::with_capacity(SAMPLES);
    for index in 0..SAMPLES {
        let t = (index as f64 / SAMPLES as f64) * 2.0 * std::f64::consts::PI;
        let cosine = t.cos();
        let sine = t.sin();
        let x = a + a * cosine.signum() * cosine.abs().powf(exp);
        let y = a + a * sine.signum() * sine.abs().powf(exp);
        points.push(format!("{x:.2},{y:.2}"));
    }
    format!("M{}Z", points.join("L"))
}

/// Le SVG de la forme, comme l amont.
fn shape_svg(shape: &str, size: u32, radius: f64, fill: &str) -> String {
    let body = if shape == "squircle" {
        format!("<path d=\"{}\" fill=\"{fill}\"/>", squircle_path(size))
    } else {
        format!(
            "<rect width=\"{size}\" height=\"{size}\" rx=\"{radius}\" ry=\"{radius}\" fill=\"{fill}\"/>"
        )
    };
    format!("<svg width=\"{size}\" height=\"{size}\">{body}</svg>")
}

/// Outil rounded-crop : decoupe a coins arrondis.
pub struct RoundedCrop;

impl ToolHandler for RoundedCrop {
    fn id(&self) -> &'static str {
        "rounded-crop"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("shape", &["rounded-square", "squircle"], Some("rounded-square")),
            bounded("cornerRadius", 0.0, 50.0, 25.0),
            bounded("zoom", 1.0, 5.0, 1.0),
            bounded("offsetX", 0.0, 1.0, 0.5),
            bounded("offsetY", 0.0, 1.0, 0.5),
            bounded_int("borderWidth", 0.0, 200.0, 0.0),
            Field::hex_color("borderColor", "#ffffff"),
            Field::hex_or_transparent("background", "transparent"),
            bounded_int("outputSize", 0.0, 4096.0, 0.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let number = |key: &str| settings.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
        let text = |key: &str, fallback: &str| {
            settings
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or(fallback)
                .to_string()
        };
        let shape = settings
            .get("shape")
            .and_then(|v| v.as_str())
            .unwrap_or("rounded-square")
            .to_string();

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let (width, height) = (image.width(), image.height());
        let (left, top, size) = square_frame(
            width,
            height,
            number("zoom"),
            number("offsetX"),
            number("offsetY"),
        );
        let border_width = (number("borderWidth") as u32).min(size / 2);
        let canvas = size + 2 * border_width;
        let square = image.crop_imm(left, top, size, size).to_rgba8();

        // Rayon en pourcentage du petit cote (0 = carre, 50 = cercle).
        let radius = (number("cornerRadius") / 100.0 * size as f64).min(size as f64 / 2.0);
        // Le masque est un SVG rendu par librsvg, comme l amont : c est lui
        // qui anticrenele le bord de la forme.
        let mask_svg = shape_svg(&shape, size, radius, "#fff");
        let mut masked = square.clone();
        match super::masks::render(&mask_svg) {
            Ok(mask) => super::masks::apply_mask(&mut masked, &mask),
            Err(_) => {
                // Repli sans rendu vectoriel.
                let radius = radius as f32;
                for (x, y, pixel) in masked.enumerate_pixels_mut() {
                    let inside = if shape == "squircle" {
                        // Superellipse d exposant 4, comme le "squircle" iOS.
                        let nx = (x as f32 + 0.5) / size as f32 * 2.0 - 1.0;
                        let ny = (y as f32 + 0.5) / size as f32 * 2.0 - 1.0;
                        nx.abs().powf(4.0) + ny.abs().powf(4.0) <= 1.0
                    } else {
                        inside_rounded_rect(
                            x as f32,
                            y as f32,
                            size as f32,
                            size as f32,
                            radius,
                        )
                    };
                    if !inside {
                        pixel.0 = [0, 0, 0, 0];
                    }
                }
            }
        }

        let background = text("background", "transparent");
        if background != "transparent" && !is_hex_color(&background) {
            return Err(ToolError::invalid("Invalid settings"));
        }
        let fill = if background == "transparent" {
            [0, 0, 0, 0]
        } else {
            parse_hex(&background)
        };
        let border_color = text("borderColor", "#ffffff");
        let mut canvas_image = RgbaImage::from_pixel(canvas, canvas, Rgba(fill));
        if border_width > 0 {
            // L anneau est la meme forme, etendue a la toile et elargie de
            // l epaisseur de la bordure.
            let ring_svg = shape_svg(&shape, canvas, radius + border_width as f64, &border_color);
            if let Ok(ring) = super::masks::render(&ring_svg) {
                super::masks::overlay(&mut canvas_image, &ring, 0, 0);
            }
        }
        super::masks::overlay(&mut canvas_image, &masked, border_width as i64, border_width as i64);

        let mut final_image = DynamicImage::ImageRgba8(canvas_image);
        let output_size = number("outputSize") as u32;
        if output_size > 0 {
            final_image = final_image.resize_exact(
                output_size,
                output_size,
                image::imageops::FilterType::Lanczos3,
            );
        }
        let data = super::image_ops2::encode(&final_image, image::ImageFormat::Png, None)?;
        output(
            &format!("{}_rounded.png", base_name(&input.filename)),
            "image/png",
            data,
        )
    }
}

/// Outil pixelate : pixelisation par blocs.
pub struct Pixelate;

impl ToolHandler for Pixelate {
    fn id(&self) -> &'static str {
        "pixelate"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [bounded_int("blockSize", 2.0, 128.0, 12.0)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let block_size = settings
            .get("blockSize")
            .and_then(|v| v.as_f64())
            .unwrap_or(12.0) as u32;

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let (width, height) = (image.width(), image.height());
        let source = image.to_rgba8();

        // Moyenne de chaque bloc, puis repetition sur le bloc.
        let mut out = RgbaImage::new(width, height);
        let mut y = 0u32;
        while y < height {
            let block_height = block_size.min(height - y);
            let mut x = 0u32;
            while x < width {
                let block_width = block_size.min(width - x);
                let mut sum = [0u64; 4];
                let mut count = 0u64;
                for sy in y..(y + block_height) {
                    for sx in x..(x + block_width) {
                        let pixel = source.get_pixel(sx, sy).0;
                        for c in 0..4 {
                            sum[c] += pixel[c] as u64;
                        }
                        count += 1;
                    }
                }
                let average = Rgba([
                    (sum[0] / count) as u8,
                    (sum[1] / count) as u8,
                    (sum[2] / count) as u8,
                    (sum[3] / count) as u8,
                ]);
                for sy in y..(y + block_height) {
                    for sx in x..(x + block_width) {
                        out.put_pixel(sx, sy, average);
                    }
                }
                x += block_width;
            }
            y += block_height;
        }

        let format = super::image_ops2::detect_format(&input.data);
        let data = super::image_ops2::encode(&DynamicImage::ImageRgba8(out), format, None)?;
        let (extension, content_type) = super::image_ops2::format_parts(format);
        output(
            &format!("{}.{extension}", base_name(&input.filename)),
            content_type,
            data,
        )
    }
}

/// Outil vignette : assombrissement des bords.
pub struct Vignette;

impl ToolHandler for Vignette {
    fn id(&self) -> &'static str {
        "vignette"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            bounded("strength", 0.1, 1.0, 0.5),
            Field::hex_color("color", "#000000"),
            bounded_int("radius", 0.0, 100.0, 70.0),
            bounded_int("softness", 0.0, 100.0, 50.0),
            bounded_int("roundness", 0.0, 100.0, 100.0),
            bounded_int("centerX", 0.0, 100.0, 50.0),
            bounded_int("centerY", 0.0, 100.0, 50.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let number = |key: &str| settings.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
        let color = parse_hex(
            settings
                .get("color")
                .and_then(|v| v.as_str())
                .unwrap_or("#000000"),
        );

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let (width, height) = (image.width() as f32, image.height() as f32);
        let center_x = width * number("centerX") as f32 / 100.0;
        let center_y = height * number("centerY") as f32 / 100.0;
        let strength = number("strength") as f32;
        let radius = (number("radius") as f32 / 100.0) * width.max(height);
        let softness = (number("softness") as f32 / 100.0).max(0.001);
        let roundness = number("roundness") as f32 / 100.0;

        let source = image.to_rgba8();
        let mut out = RgbaImage::new(source.width(), source.height());
        for (x, y, pixel) in source.enumerate_pixels() {
            let dx = (x as f32 + 0.5 - center_x) / width.max(1.0);
            let dy = (y as f32 + 0.5 - center_y) / height.max(1.0);
            let mut distance = (dx * dx + dy * dy).sqrt();
            if roundness < 1.0 {
                // Un arrondi plus carre rapproche le point du centre.
                distance = distance.powf(1.0 + (1.0 - roundness) * 2.0);
            }
            let start = (radius / width.max(1.0)) * (1.0 - softness);
            let factor = if distance <= start {
                0.0
            } else if distance >= radius / width.max(1.0) {
                1.0
            } else {
                (distance - start) / (softness * (radius / width.max(1.0)).max(0.001))
            };
            let mix = (factor * strength).clamp(0.0, 1.0);
            let mut out_pixel = pixel.0;
            for c in 0..3 {
                out_pixel[c] = ((pixel[c] as f32) * (1.0 - mix) + color[c] as f32 * mix)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            out.put_pixel(x, y, Rgba(out_pixel));
        }

        let format = super::image_ops2::detect_format(&input.data);
        let data = super::image_ops2::encode(&DynamicImage::ImageRgba8(out), format, None)?;
        let (extension, content_type) = super::image_ops2::format_parts(format);
        output(
            &format!("{}.{extension}", base_name(&input.filename)),
            content_type,
            data,
        )
    }
}

/// Outil duotone : deux tons.
pub struct Duotone;

impl ToolHandler for Duotone {
    fn id(&self) -> &'static str {
        "duotone"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::hex_color("shadow", "#1e3a8a"),
            Field::hex_color("highlight", "#fbbf24"),
            bounded_int("intensity", 0.0, 100.0, 100.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let shadow = parse_hex(
            settings
                .get("shadow")
                .and_then(|v| v.as_str())
                .unwrap_or("#1e3a8a"),
        );
        let highlight = parse_hex(
            settings
                .get("highlight")
                .and_then(|v| v.as_str())
                .unwrap_or("#fbbf24"),
        );
        let intensity = settings
            .get("intensity")
            .and_then(|v| v.as_f64())
            .unwrap_or(100.0) as f32
            / 100.0;

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let source = image.to_rgb8();
        let mut out = image::RgbImage::new(source.width(), source.height());
        for (x, y, pixel) in source.enumerate_pixels() {
            let luma = (0.2126f32 * pixel[0] as f32
                + 0.7152f32 * pixel[1] as f32
                + 0.0722f32 * pixel[2] as f32)
                / 255.0;
            let mut mapped = [0u8; 3];
            for c in 0..3 {
                let value = shadow[c] as f32 + (highlight[c] as f32 - shadow[c] as f32) * luma;
                mapped[c] = (value * intensity + pixel[c] as f32 * (1.0 - intensity))
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            out.put_pixel(x, y, image::Rgb(mapped));
        }

        let format = super::image_ops2::detect_format(&input.data);
        let data = super::image_ops2::encode(&DynamicImage::ImageRgb8(out), format, None)?;
        let (extension, content_type) = super::image_ops2::format_parts(format);
        output(
            &format!("{}.{extension}", base_name(&input.filename)),
            content_type,
            data,
        )
    }
}

/// Reduit l'image au plus proche voisin, comme le fait l'amont.
fn vips_nearest(input: &super::ToolInput, width: u32) -> Option<DynamicImage> {
    if !super::vips::available() {
        return None;
    }
    let extension = input
        .filename
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or("png");
    let png = super::vips::resize_nearest(&input.data, extension, Some(width), None).ok()?;
    super::image_ops2::decode(&png).ok()
}

/// Reduit l'image puis la floute comme le fait l'amont (sharp + libvips).
fn vips_lqip(input: &super::ToolInput, width: u32, sigma: f64) -> Option<DynamicImage> {
    if !super::vips::available() {
        return None;
    }
    let extension = input
        .filename
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or("png");
    let reduced = super::vips::resize_fit(
        &input.data,
        extension,
        Some(width),
        None,
        super::vips::Fit::Inside,
        false,
    )
    .ok()?;
    let blurred = super::vips::gaussblur(&reduced, sigma).ok()?;
    super::image_ops2::decode(&blurred).ok()
}

/// Outil lqip-placeholder : vignette de remplacement.
pub struct LqipPlaceholder;

impl ToolHandler for LqipPlaceholder {
    fn id(&self) -> &'static str {
        "lqip-placeholder"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            bounded_int("width", 4.0, 64.0, 16.0),
            bounded("blur", 0.3, 20.0, 2.0),
            Field::enumeration("strategy", &["blur", "pixelate", "solid"], Some("blur")),
            Field::enumeration("format", &["webp", "png", "jpeg"], Some("webp")),
            bounded_int("quality", 1.0, 100.0, 50.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let number = |key: &str| settings.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
        let strategy = settings
            .get("strategy")
            .and_then(|v| v.as_str())
            .unwrap_or("blur")
            .to_string();
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or("webp")
            .to_string();

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let width = number("width") as u32;
        let height = ((image.height() as f64 * width as f64 / image.width() as f64).round() as u32).max(1);
        let mut small = image.resize_exact(width, height, image::imageops::FilterType::Lanczos3);
        let mut out_height = height;

        match strategy.as_str() {
            "solid" => {
                // L'amont prend la couleur moyenne de l image et en fait un
                // carre de la largeur demandee.
                let average = image.resize_exact(1, 1, image::imageops::FilterType::Lanczos3);
                let pixel = average.to_rgba8().get_pixel(0, 0).0;
                small = DynamicImage::ImageRgba8(RgbaImage::from_pixel(width, width, Rgba(pixel)));
                out_height = width;
            }
            "pixelate" => {
                // L'amont reduit au plus proche voisin, sans palier.
                small = vips_nearest(&input, width)
                    .unwrap_or_else(|| {
                        small.resize_exact(width, height, image::imageops::FilterType::Nearest)
                    });
            }
            _ => {
                let blur = number("blur");
                if blur > 0.0 {
                    // L'amont applique un flou gaussien de sharp (libvips) :
                    // on passe par le meme moteur.
                    let blurred = vips_lqip(&input, width, blur).unwrap_or_else(|| {
                        let rgb = small.to_rgb8();
                        DynamicImage::ImageRgb8(gaussian_blur(&rgb, blur as f32))
                    });
                    small = blurred;
                }
            }
        }

        let target = match format.as_str() {
            "png" => image::ImageFormat::Png,
            "jpeg" => image::ImageFormat::Jpeg,
            _ => image::ImageFormat::WebP,
        };
        let quality = number("quality") as u8;
        let data = match super::image_ops2::encode(&small, target, Some(quality)) {
            Ok(data) => data,
            Err(_) => {
                // Le WebP passe par ImageMagick quand la crate ne l'encode pas.
                let dir = std::env::temp_dir().join(format!("snapotter-lqip-{}", std::process::id()));
                std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
                let source = dir.join("small.png");
                small
                    .save(&source)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                let result = super::image_ops2::convert_with_magick(&source, &format, Some(quality));
                let _ = std::fs::remove_dir_all(&dir);
                result?
            }
        };
        let (extension, content_type) = super::image_ops2::format_parts(target);
        // L'amont rend aussi les donnees pretes a l'emploi : data-uri, HTML et CSS.
        let encoded =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &data);
        let data_uri = format!("data:{content_type};base64,{encoded}");
        let result = serde_json::json!({
            "dataUri": data_uri,
            "width": width,
            "height": out_height,
            "bytes": data.len(),
            "strategy": strategy,
            "html": format!("<img src=\"{data_uri}\" />"),
            "css": format!("background-image:url('{data_uri}');background-size:cover;background-position:center;"),
        });
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{}_lqip.{extension}", base_name(&input.filename)),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result,
            extra_files: Vec::new(),
        }))
    }
}
