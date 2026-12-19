//! Outils image multi-fichiers : comparaison, renommage en lot, planche de
//! sprites.

use std::io::Write;

use image::{DynamicImage, Rgba, RgbaImage};
use serde_json::{json, Value};

use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Sortie : une archive ZIP.
fn zip_output(filename: &str, data: Vec<u8>) -> Result<ToolOutcome, ToolError> {
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: "application/zip".to_string(),
        data,
        warnings: Vec::new(),
        result: Value::Null,
        extra_files: Vec::new(),
    }))
}

/// Convertit une couleur hexadecimale en composantes RVB.
pub fn hex_to_rgb(hex: &str) -> (u8, u8, u8) {
    let cleaned = hex.trim_start_matches('#');
    let parse = |start: usize| -> u8 {
        u8::from_str_radix(&cleaned[start..start + 2], 16).unwrap_or(0)
    };
    (parse(0), parse(2), parse(4))
}

// ── compare ───────────────────────────────────────────────────────

/// Outil compare : met deux images en difference.
pub struct Compare;

impl ToolHandler for Compare {
    fn id(&self) -> &'static str {
        "compare"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid(
                "Two image files are required for comparison",
            ));
        }
        let first = super::image_ops2::decode(&ctx.inputs[0].data)?;
        let second = super::image_ops2::decode(&ctx.inputs[1].data)?;
        // Les deux images sont amenees a la meme taille.
        let width = first.width().max(second.width()).max(1);
        let height = first.height().max(second.height()).max(1);
        let a = first.resize_exact(width, height, image::imageops::FilterType::Triangle);
        let b = second.resize_exact(width, height, image::imageops::FilterType::Triangle);
        let a = a.to_rgba8();
        let b = b.to_rgba8();

        let mut diff = RgbaImage::new(width, height);
        let mut total = 0f64;
        let pixel_count = (width as f64) * (height as f64);
        for (x, y, pixel) in diff.enumerate_pixels_mut() {
            let left = a.get_pixel(x, y).0;
            let right = b.get_pixel(x, y).0;
            let dr = (left[0] as i32 - right[0] as i32).unsigned_abs();
            let dg = (left[1] as i32 - right[1] as i32).unsigned_abs();
            let db = (left[2] as i32 - right[2] as i32).unsigned_abs();
            let difference = (dr + dg + db) as f64 / 3.0;
            total += difference;
            if difference > 10.0 {
                // Rouge pour les differences, translucide pour le reste.
                *pixel = Rgba([
                    255,
                    0,
                    0,
                    (difference * 3.0).round().min(255.0) as u8,
                ]);
            } else {
                *pixel = Rgba([left[0], left[1], left[2], 128]);
            }
        }
        let similarity = (100.0 - (total / (pixel_count * 255.0)) * 100.0).max(0.0);
        let similarity = (similarity * 100.0).round() / 100.0;

        let data = super::image_ops2::encode(
            &DynamicImage::ImageRgba8(diff),
            image::ImageFormat::Png,
            None,
        )?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: "diff.png".to_string(),
            content_type: "image/png".to_string(),
            data,
            warnings: Vec::new(),
            result: json!({
                "similarity": similarity,
                "dimensions": { "width": width, "height": height },
            }),
            extra_files: Vec::new(),
        }))
    }
}

// ── bulk-rename ───────────────────────────────────────────────────

/// Outil bulk-rename : renomme des fichiers selon un motif.
pub struct BulkRename;

impl ToolHandler for BulkRename {
    fn id(&self) -> &'static str {
        "bulk-rename"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text("pattern", Some("image-{{index}}")),
            Field {
                name: "startIndex",
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: None,
                    integer: false,
                    positive: false,
                    default: Some(1.0),
                },
                required: false,
            },
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let pattern = settings
            .get("pattern")
            .and_then(|v| v.as_str())
            .unwrap_or("image-{{index}}")
            .to_string();
        let start_index = settings
            .get("startIndex")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0) as usize;

        if ctx.inputs.is_empty() {
            return Err(ToolError::invalid("No files provided"));
        }
        // Le nombre de chiffres du dernier index sert a la forme zero-padee.
        let last = start_index + ctx.inputs.len().saturating_sub(1);
        let width = last.to_string().len();

        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options =
            zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut used: Vec<String> = Vec::new();
        for (position, input) in ctx.inputs.iter().enumerate() {
            let (stem, extension) = match input.filename.rsplit_once('.') {
                Some((stem, extension)) => (stem.to_string(), format!(".{extension}")),
                None => (input.filename.clone(), String::new()),
            };
            let index = start_index + position;
            let padded = format!("{index:0width$}");
            let new_name = format!(
                "{}{extension}",
                pattern
                    .replace("{{index}}", &index.to_string())
                    .replace("{{padded}}", &padded)
                    .replace("{{original}}", &stem)
            );
            let safe = crate::util::sanitize_filename(&new_name);
            // Les noms doivent rester uniques dans l'archive.
            let mut unique = safe.clone();
            let mut suffix = 2;
            while used.contains(&unique) {
                unique = format!(
                    "{}-{suffix}{extension}",
                    safe.trim_end_matches(extension.as_str())
                );
                suffix += 1;
            }
            used.push(unique.clone());
            archive
                .start_file(unique, options)
                .map_err(|e| ToolError::failed(e.to_string()))?;
            archive
                .write_all(&input.data)
                .map_err(|e| ToolError::failed(e.to_string()))?;
        }
        let cursor = archive
            .finish()
            .map_err(|e| ToolError::failed(e.to_string()))?;
        zip_output("renamed.zip", cursor.into_inner())
    }
}

// ── sprite-sheet ──────────────────────────────────────────────────

/// Outil sprite-sheet : assemble des images en planche.
pub struct SpriteSheet;

impl ToolHandler for SpriteSheet {
    fn id(&self) -> &'static str {
        "sprite-sheet"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "columns",
                kind: FieldKind::Number {
                    min: Some(1.0),
                    max: Some(16.0),
                    integer: true,
                    positive: false,
                    default: Some(4.0),
                },
                required: false,
            },
            Field {
                name: "padding",
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: Some(64.0),
                    integer: true,
                    positive: false,
                    default: Some(0.0),
                },
                required: false,
            },
            Field::hex_color("background", "#ffffff"),
            Field::enumeration("format", &["png", "webp", "jpeg"], Some("png")),
            bounded_quality(),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let columns = settings
            .get("columns")
            .and_then(|v| v.as_f64())
            .unwrap_or(4.0)
            .max(1.0) as u32;
        let padding = settings
            .get("padding")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .max(0.0) as u32;
        let background = settings
            .get("background")
            .and_then(|v| v.as_str())
            .unwrap_or("#ffffff")
            .to_string();
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or("png")
            .to_string();
        let quality = settings
            .get("quality")
            .and_then(|v| v.as_f64())
            .unwrap_or(90.0) as u8;

        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid("This tool needs at least 2 files"));
        }
        let images: Vec<DynamicImage> = ctx
            .inputs
            .iter()
            .map(|input| super::image_ops2::decode(&input.data))
            .collect::<Result<Vec<DynamicImage>, ToolError>>()?;
        // La premiere image donne la taille des cases.
        let cell_width = images[0].width();
        let cell_height = images[0].height();
        let rows = (images.len() as u32).div_ceil(columns);
        let canvas_width = columns * cell_width + (columns - 1) * padding;
        let canvas_height = rows * cell_height + (rows - 1) * padding;
        let (r, g, b) = hex_to_rgb(&background);

        let mut canvas = RgbaImage::from_pixel(canvas_width, canvas_height, Rgba([r, g, b, 255]));
        let mut frames: Vec<Value> = Vec::new();
        for (index, image) in images.iter().enumerate() {
            let column = index as u32 % columns;
            let row = index as u32 / columns;
            let left = column * (cell_width + padding);
            let top = row * (cell_height + padding);
            // La premiere image garde sa taille, les autres sont recadrees.
            let cell = if index == 0 {
                image.clone()
            } else {
                image.resize_exact(
                    cell_width,
                    cell_height,
                    image::imageops::FilterType::Triangle,
                )
            };
            image::imageops::replace(&mut canvas, &cell.to_rgba8(), i64::from(left), i64::from(top));
            frames.push(json!({
                "index": index,
                "left": left,
                "top": top,
                "width": cell_width,
                "height": cell_height,
            }));
        }

        let (target, extension, content_type) = match format.as_str() {
            "webp" => (image::ImageFormat::WebP, "webp", "image/webp"),
            "jpeg" => (image::ImageFormat::Jpeg, "jpg", "image/jpeg"),
            _ => (image::ImageFormat::Png, "png", "image/png"),
        };
        let mut data = Vec::new();
        let mut cursor = std::io::Cursor::new(&mut data);
        DynamicImage::ImageRgba8(canvas)
            .write_to(&mut cursor, target)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        let _ = quality;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("sprite.{extension}"),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result: json!({
                "canvasWidth": canvas_width,
                "canvasHeight": canvas_height,
                "cellWidth": cell_width,
                "cellHeight": cell_height,
                "cols": columns,
                "rows": rows,
                "frames": frames,
            }),
            extra_files: Vec::new(),
        }))
    }
}

/// Champ numerique borne avec valeur par defaut.
fn bounded_quality() -> Field {
    Field {
        name: "quality",
        kind: FieldKind::Number {
            min: Some(1.0),
            max: Some(100.0),
            integer: false,
            positive: false,
            default: Some(90.0),
        },
        required: false,
    }
}
