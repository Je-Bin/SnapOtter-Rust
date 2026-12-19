//! Composition d'images : superposition (compose) et collage.
//!
//! L'amont s'appuie sur sharp (libvips). Le port travaille directement sur
//! les pixels avec la crate "image" : la geometrie (position, zoom, recadrage)
//! est identique, l'echantillonnage peut differer legerement.

use image::{imageops::FilterType, DynamicImage, Rgba, RgbaImage};
use serde_json::{json, Value};

use super::collage_templates;
use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Taille de base d'une toile de collage.
const COLLAGE_BASE_SIZE: u32 = 2400;

/// Compose deux images : la seconde est posee sur la premiere.
pub struct Compose;

impl ToolHandler for Compose {
    fn id(&self) -> &'static str {
        "compose"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::number_bounded_default("x", 0.0, 100000.0, 0.0),
            Field::number_bounded_default("y", 0.0, 100000.0, 0.0),
            Field::number_bounded_default("opacity", 0.0, 100.0, 100.0),
            Field::enumeration(
                "blendMode",
                &[
                    "over",
                    "multiply",
                    "screen",
                    "overlay",
                    "darken",
                    "lighten",
                    "hard-light",
                    "soft-light",
                    "difference",
                    "exclusion",
                ],
                Some("over"),
            ),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let x = settings.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0).floor() as i64;
        let y = settings.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0).floor() as i64;
        let opacity = settings.get("opacity").and_then(|v| v.as_f64()).unwrap_or(100.0);
        let blend = settings
            .get("blendMode")
            .and_then(|v| v.as_str())
            .unwrap_or("over")
            .to_string();

        // L'overlay arrive dans le champ "overlay", la base dans n'importe
        // quel autre champ.
        let mut base: Option<&super::ToolInput> = None;
        let mut overlay: Option<&super::ToolInput> = None;
        for input in &ctx.inputs {
            if input.field == "overlay" {
                overlay = Some(input);
            } else if base.is_none() {
                base = Some(input);
            }
        }
        let base = base.ok_or_else(|| ToolError::invalid("No base image provided"))?;
        let overlay = overlay.ok_or_else(|| ToolError::invalid("No overlay image provided"))?;

        let base_image = super::image_ops2::decode(&base.data)?;
        let overlay_image = super::image_ops2::decode(&overlay.data)?;
        let (base_width, base_height) = (base_image.width() as i64, base_image.height() as i64);
        let available_width = base_width - x;
        let available_height = base_height - y;
        if available_width <= 0 || available_height <= 0 {
            return Err(ToolError::invalid(
                "Overlay position is outside the base image",
            ));
        }

        // L'overlay est rogne (pas redimensionne) quand il deborde.
        let mut overlay_rgba = overlay_image.to_rgba8();
        if overlay_rgba.width() as i64 > available_width || overlay_rgba.height() as i64 > available_height
        {
            let width = (overlay_rgba.width() as i64).min(available_width) as u32;
            let height = (overlay_rgba.height() as i64).min(available_height) as u32;
            overlay_rgba = image::imageops::crop_imm(
                &overlay_rgba,
                0,
                0,
                width.min(overlay_rgba.width()),
                height.min(overlay_rgba.height()),
            )
            .to_image();
        }
        // L'opacite multiplie le canal alpha.
        if opacity < 100.0 {
            let factor = (opacity / 100.0).max(0.0) as f32;
            for pixel in overlay_rgba.pixels_mut() {
                pixel.0[3] = (pixel.0[3] as f32 * factor).round().clamp(0.0, 255.0) as u8;
            }
        }

        let mut canvas = base_image.to_rgba8();
        blend_over(&mut canvas, &overlay_rgba, x, y, &blend);

        let format = super::image_ops2::detect_format(&base.data);
        let (encoded_format, extension, content_type) = match format {
            image::ImageFormat::Jpeg => (image::ImageFormat::Jpeg, "jpg", "image/jpeg"),
            image::ImageFormat::Png => (image::ImageFormat::Png, "png", "image/png"),
            image::ImageFormat::WebP => (image::ImageFormat::WebP, "webp", "image/webp"),
            image::ImageFormat::Gif => (image::ImageFormat::Gif, "gif", "image/gif"),
            image::ImageFormat::Tiff => (image::ImageFormat::Tiff, "tiff", "image/tiff"),
            _ => (image::ImageFormat::Png, "png", "image/png"),
        };
        let name = super::image_ops2::base_name_pub(&base.filename);
        let data = super::image_ops2::encode(
            &DynamicImage::ImageRgba8(canvas),
            encoded_format,
            Some(95),
        )?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{name}_composed.{extension}"),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Compose l'overlay sur la base avec le mode de melange demande.
///
/// libvips melange en espace premultiplie : les couleurs sont multipliees
/// par leur alpha avant le melange, le resultat du melange est pondere par
/// le produit des deux alpha, et l ensemble est renormalise par l alpha
/// final. C est ce qui distingue le rendu de l amont de la formule W3C non
/// premultipliee, des que le calque est translucide.
fn blend_over(
    canvas: &mut RgbaImage,
    overlay: &RgbaImage,
    x: i64,
    y: i64,
    blend: &str,
) {
    for (ox, oy, pixel) in overlay.enumerate_pixels() {
        let cx = ox as i64 + x;
        let cy = oy as i64 + y;
        if cx < 0 || cy < 0 || cx >= canvas.width() as i64 || cy >= canvas.height() as i64 {
            continue;
        }
        let source = pixel.0;
        let alpha_s = source[3] as f32 / 255.0;
        if alpha_s <= 0.0 {
            continue;
        }
        let target = canvas.get_pixel_mut(cx as u32, cy as u32);
        let alpha_b = target.0[3] as f32 / 255.0;
        let alpha_o = alpha_s + alpha_b - alpha_s * alpha_b;
        let source_p = [
            source[0] as f32 / 255.0 * alpha_s,
            source[1] as f32 / 255.0 * alpha_s,
            source[2] as f32 / 255.0 * alpha_s,
        ];
        let target_p = [
            target.0[0] as f32 / 255.0 * alpha_b,
            target.0[1] as f32 / 255.0 * alpha_b,
            target.0[2] as f32 / 255.0 * alpha_b,
        ];
        let mixed = blend_pixel(source_p, target_p, blend);
        for channel in 0..3 {
            let value = if blend == "over" {
                // "over" : la source recouvre le fond.
                source_p[channel] + target_p[channel] * (1.0 - alpha_s)
            } else {
                mixed[channel] * alpha_s * alpha_b
                    + source_p[channel] * (1.0 - alpha_b)
                    + target_p[channel] * (1.0 - alpha_s)
            };
            target.0[channel] = (value / alpha_o.max(f32::EPSILON) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
        target.0[3] = (alpha_o * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

/// Melange deux couleurs premultipliees selon le mode de l'amont.
fn blend_pixel(source: [f32; 3], target: [f32; 3], mode: &str) -> [f32; 3] {
    let s = source;
    let t = target;
    let mix = |a: f32, b: f32| -> f32 {
        match mode {
            "multiply" => a * b,
            "screen" => 1.0 - (1.0 - a) * (1.0 - b),
            "overlay" => {
                if b <= 0.5 {
                    2.0 * a * b
                } else {
                    1.0 - 2.0 * (1.0 - a) * (1.0 - b)
                }
            }
            "darken" => a.min(b),
            "lighten" => a.max(b),
            "hard-light" => {
                if a <= 0.5 {
                    2.0 * a * b
                } else {
                    1.0 - 2.0 * (1.0 - a) * (1.0 - b)
                }
            }
            // "soft-light" : la source se module sur le fond, comme dans la
            // specification W3C.
            "soft-light" => {
                if a <= 0.5 {
                    b - (1.0 - 2.0 * a) * b * (1.0 - b)
                } else {
                    let d = if b <= 0.25 {
                        ((16.0 * b - 12.0) * b + 4.0) * b
                    } else {
                        b.sqrt()
                    };
                    b + (2.0 * a - 1.0) * (d - b)
                }
            }
            "difference" => (a - b).abs(),
            "exclusion" => a + b - 2.0 * a * b,
            // "over" : la source recouvre le fond.
            _ => a,
        }
    };
    let mut out = [0f32; 3];
    for channel in 0..3 {
        out[channel] = mix(s[channel], t[channel]).clamp(0.0, 1.0);
    }
    out
}

/// Reglages d'une cellule de collage.
struct CellSettings {
    image_index: i64,
    pan_x: f64,
    pan_y: f64,
    zoom: f64,
    object_fit: String,
}

/// Outil collage : assemble plusieurs images dans une grille.
pub struct Collage;

impl ToolHandler for Collage {
    fn id(&self) -> &'static str {
        "collage"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text_required("templateId", 100),
            Field::number_bounded_default("gap", 0.0, 500.0, 8.0),
            Field::number_bounded_default("cornerRadius", 0.0, 500.0, 0.0),
            Field::text("backgroundColor", Some("#FFFFFF")),
            Field::enumeration(
                "aspectRatio",
                &["free", "1:1", "4:3", "3:2", "16:9", "9:16", "4:5"],
                Some("free"),
            ),
            Field::enumeration(
                "outputFormat",
                &["png", "jpeg", "webp", "avif", "jxl"],
                Some("png"),
            ),
            Field::number_bounded_default("quality", 1.0, 100.0, 90.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let template_id = settings
            .get("templateId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let template = collage_templates::find(&template_id)
            .ok_or_else(|| ToolError::invalid(format!("Unknown template: {template_id}")))?;
        let gap = settings.get("gap").and_then(|v| v.as_f64()).unwrap_or(8.0).round() as u32;
        let corner_radius = settings
            .get("cornerRadius")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .round() as u32;
        let background = settings
            .get("backgroundColor")
            .and_then(|v| v.as_str())
            .unwrap_or("#FFFFFF")
            .to_string();
        let aspect = settings
            .get("aspectRatio")
            .and_then(|v| v.as_str())
            .unwrap_or("free")
            .to_string();
        let output_format = settings
            .get("outputFormat")
            .and_then(|v| v.as_str())
            .unwrap_or("png")
            .to_string();
        let quality = settings.get("quality").and_then(|v| v.as_f64()).unwrap_or(90.0) as u8;

        // Les cellules fournies par le client remplacent les reglages par
        // defaut des emplacements.
        let mut cells: Vec<CellSettings> = template
            .cells
            .iter()
            .enumerate()
            .map(|(index, _)| CellSettings {
                image_index: index as i64,
                pan_x: 0.0,
                pan_y: 0.0,
                zoom: 1.0,
                object_fit: "cover".to_string(),
            })
            .collect();
        if let Some(list) = ctx.settings.get("cells").and_then(|v| v.as_array()) {
            for (index, item) in list.iter().enumerate() {
                if index >= cells.len() {
                    break;
                }
                if let Some(value) = item.get("imageIndex").and_then(|v| v.as_i64()) {
                    cells[index].image_index = value;
                }
                if let Some(value) = item.get("panX").and_then(|v| v.as_f64()) {
                    cells[index].pan_x = value;
                }
                if let Some(value) = item.get("panY").and_then(|v| v.as_f64()) {
                    cells[index].pan_y = value;
                }
                if let Some(value) = item.get("zoom").and_then(|v| v.as_f64()) {
                    cells[index].zoom = value;
                }
                if let Some(value) = item.get("objectFit").and_then(|v| v.as_str()) {
                    cells[index].object_fit = value.to_string();
                }
            }
        }

        let mut warnings: Vec<String> = Vec::new();
        let used: Vec<i64> = cells.iter().map(|cell| cell.image_index).collect();
        let needed = template.count as i64;
        if !ctx.settings.get("cells").is_some() && (ctx.inputs.len() as i64) < needed {
            return Err(ToolError::invalid_with_code(
                "INVALID_SETTINGS",
                format!(
                    "Template \"{template_id}\" needs {needed} images, {} given. Upload more images, or send cells with imageIndex -1 for the slots to leave empty.",
                    ctx.inputs.len()
                ),
            ));
        }
        if ctx.inputs.len() as i64 > needed {
            let names: Vec<String> = ctx.inputs[needed as usize..]
                .iter()
                .map(|input| input.filename.clone())
                .collect();
            warnings.push(format!(
                "Template \"{template_id}\" holds {needed} images, so {} extra were ignored: {}",
                names.len(),
                names.join(", ")
            ));
        }
        if used.iter().all(|index| *index < 0) {
            return Err(ToolError::invalid(
                "At least one cell must reference a provided image",
            ));
        }

        // Dimensions de la toile.
        let multiplier = match aspect.as_str() {
            "1:1" => 1.0,
            "4:3" => 3.0 / 4.0,
            "3:2" => 2.0 / 3.0,
            "16:9" => 9.0 / 16.0,
            "9:16" => 16.0 / 9.0,
            "4:5" => 5.0 / 4.0,
            _ => 0.0,
        };
        let (canvas_width, canvas_height) = if multiplier <= 0.0 {
            (COLLAGE_BASE_SIZE, 1800)
        } else if multiplier > 1.0 {
            (
                (COLLAGE_BASE_SIZE as f64 / multiplier).round() as u32,
                COLLAGE_BASE_SIZE,
            )
        } else {
            (
                COLLAGE_BASE_SIZE,
                (COLLAGE_BASE_SIZE as f64 * multiplier).round() as u32,
            )
        };

        // Colonnes et lignes : les poids "fr" se partagent l'espace restant.
        let column_weights = template.columns;
        let row_weights = template.rows;
        let column_total: f64 = column_weights.iter().sum();
        let row_total: f64 = row_weights.iter().sum();
        let columns_space = canvas_width.saturating_sub((column_weights.len() as u32 + 1) * gap);
        let rows_space = canvas_height.saturating_sub((row_weights.len() as u32 + 1) * gap);
        let mut column_widths: Vec<u32> = Vec::new();
        let mut column_starts: Vec<u32> = Vec::new();
        let mut cursor = gap;
        for weight in column_weights {
            let width = (weight / column_total * columns_space as f64).round() as u32;
            column_widths.push(width);
            column_starts.push(cursor);
            cursor += width + gap;
        }
        let mut row_heights: Vec<u32> = Vec::new();
        let mut row_starts: Vec<u32> = Vec::new();
        let mut cursor = gap;
        for weight in row_weights {
            let height = (weight / row_total * rows_space as f64).round() as u32;
            row_heights.push(height);
            row_starts.push(cursor);
            cursor += height + gap;
        }

        // Fond.
        let (background_rgba, transparent) = if background == "transparent" {
            ([0u8, 0, 0, 0], true)
        } else {
            (
                [
                    u8::from_str_radix(background.trim_start_matches('#').get(0..2).unwrap_or("ff"), 16).unwrap_or(255),
                    u8::from_str_radix(background.trim_start_matches('#').get(2..4).unwrap_or("ff"), 16).unwrap_or(255),
                    u8::from_str_radix(background.trim_start_matches('#').get(4..6).unwrap_or("ff"), 16).unwrap_or(255),
                    255,
                ],
                false,
            )
        };
        let mut canvas = RgbaImage::from_pixel(canvas_width, canvas_height, Rgba(background_rgba));

        // Images decodees, dans l'ordre d'arrivee.
        let mut decoded: Vec<Option<DynamicImage>> = Vec::new();
        for input in &ctx.inputs {
            decoded.push(super::image_ops2::decode(&input.data).ok());
        }

        for (index, cell) in template.cells.iter().enumerate() {
            let settings = &cells[index];
            if settings.image_index < 0 {
                continue;
            }
            let source = match decoded.get(settings.image_index as usize).and_then(|v| v.as_ref()) {
                Some(image) => image,
                None => continue,
            };
            let left = column_starts[cell.0 - 1];
            let top = row_starts[cell.2 - 1];
            let right = column_starts[cell.1 - 1] + column_widths[cell.1 - 1];
            let bottom = row_starts[cell.3 - 1] + row_heights[cell.3 - 1];
            let cell_width = right.saturating_sub(left);
            let cell_height = bottom.saturating_sub(top);
            if cell_width == 0 || cell_height == 0 {
                continue;
            }
            let piece = fit_cell(source, cell_width, cell_height, settings, background_rgba);
            let mut piece = piece;
            if corner_radius > 0 {
                apply_round_corners(&mut piece, corner_radius);
            }
            image::imageops::overlay(&mut canvas, &piece, left as i64, top as i64);
        }

        let (encoded_format, extension, content_type) = match output_format.as_str() {
            "jpeg" => (image::ImageFormat::Jpeg, "jpg", "image/jpeg"),
            "webp" => (image::ImageFormat::WebP, "webp", "image/webp"),
            "avif" => (image::ImageFormat::Png, "png", "image/png"),
            "jxl" => (image::ImageFormat::Png, "png", "image/png"),
            _ => (image::ImageFormat::Png, "png", "image/png"),
        };
        let _ = transparent;
        let data = super::image_ops2::encode(
            &DynamicImage::ImageRgba8(canvas),
            encoded_format,
            Some(quality),
        )?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("collage.{extension}"),
            content_type: content_type.to_string(),
            data,
            warnings,
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Place une image dans une cellule (cover ou contain, avec zoom et pan).
fn fit_cell(
    source: &DynamicImage,
    cell_width: u32,
    cell_height: u32,
    settings: &CellSettings,
    background: [u8; 4],
) -> RgbaImage {
    let image_width = source.width().max(1) as f64;
    let image_height = source.height().max(1) as f64;
    if settings.object_fit == "contain" {
        let scale = (cell_width as f64 / image_width)
            .min(cell_height as f64 / image_height)
            * settings.zoom;
        let new_width = ((image_width * scale).round() as u32).max(1);
        let new_height = ((image_height * scale).round() as u32).max(1);
        let resized = source.resize_exact(new_width, new_height, FilterType::Lanczos3);
        let offset_x = ((cell_width as f64 - new_width as f64) / 2.0).round() as i64
            + ((settings.pan_x / 100.0) * cell_width as f64).round() as i64;
        let offset_y = ((cell_height as f64 - new_height as f64) / 2.0).round() as i64
            + ((settings.pan_y / 100.0) * cell_height as f64).round() as i64;
        let mut cell = RgbaImage::from_pixel(cell_width, cell_height, Rgba(background));
        image::imageops::overlay(&mut cell, &resized.to_rgba8(), offset_x, offset_y);
        cell
    } else {
        let scale = (cell_width as f64 / image_width)
            .max(cell_height as f64 / image_height)
            * settings.zoom;
        let new_width = ((image_width * scale).round() as u32).max(1);
        let new_height = ((image_height * scale).round() as u32).max(1);
        let resized = source.resize_exact(new_width, new_height, FilterType::Lanczos3);
        // Le pan decale le recadrage central.
        let overflow_x = new_width.saturating_sub(cell_width) as f64;
        let overflow_y = new_height.saturating_sub(cell_height) as f64;
        let left = ((overflow_x / 2.0) - (settings.pan_x / 100.0) * (overflow_x / 2.0))
            .round()
            .clamp(0.0, overflow_x) as u32;
        let top = ((overflow_y / 2.0) - (settings.pan_y / 100.0) * (overflow_y / 2.0))
            .round()
            .clamp(0.0, overflow_y) as u32;
        let cropped = image::imageops::crop_imm(
            &resized.to_rgba8(),
            left,
            top,
            cell_width.min(new_width),
            cell_height.min(new_height),
        )
        .to_image();
        let mut cell = RgbaImage::new(cell_width, cell_height);
        image::imageops::overlay(&mut cell, &cropped, 0, 0);
        cell
    }
}

/// Arrondit les coins d'une cellule.
fn apply_round_corners(image: &mut RgbaImage, radius: u32) {
    let radius = radius.min(image.width() / 2).min(image.height() / 2);
    if radius == 0 {
        return;
    }
    let (width, height) = (image.width(), image.height());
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
                } else if distance > radius as f64 - 1.0 {
                    let alpha = image.get_pixel(x, y).0[3] as f32;
                    let coverage = (radius as f64 - distance).clamp(0.0, 1.0);
                    let value = (alpha as f64 * coverage).round() as u8;
                    let mut pixel = image.get_pixel(x, y).0;
                    pixel[3] = value;
                    image.put_pixel(x, y, Rgba(pixel));
                }
            }
        }
    }
}

/// Outil compose : leve une erreur si l'overlay manque (message amont).
pub fn compose_missing_overlay() -> ToolError {
    ToolError::invalid("No overlay image provided")
}

/// Payload de resultat du collage (facultatif).
pub fn collage_payload(rows: usize) -> Value {
    json!({ "rows": rows })
}
