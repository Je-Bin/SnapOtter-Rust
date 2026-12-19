//! Detection de doublons et generation de favicons.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use image::imageops::FilterType;
use image::{DynamicImage, GrayImage, Rgba, RgbaImage};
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
fn hex_to_rgb(hex: &str) -> (u8, u8, u8) {
    let cleaned = hex.trim_start_matches('#');
    let parse = |start: usize| -> u8 {
        u8::from_str_radix(&cleaned[start..start + 2], 16).unwrap_or(0)
    };
    (parse(0), parse(2), parse(4))
}

/// Le dHash 128 bits de l'amont : 64 bits de lignes (9x8) et 64 bits de
/// colonnes (8x9).
fn dhash_128(image: &DynamicImage) -> Vec<bool> {
    let mut hash = Vec::with_capacity(128);
    let rows = image
        .resize_exact(9, 8, FilterType::Triangle)
        .to_luma8();
    for y in 0..8 {
        for x in 0..8 {
            hash.push(rows.get_pixel(x, y).0[0] > rows.get_pixel(x + 1, y).0[0]);
        }
    }
    let columns = image
        .resize_exact(8, 9, FilterType::Triangle)
        .to_luma8();
    for y in 0..8 {
        for x in 0..8 {
            hash.push(columns.get_pixel(x, y).0[0] > columns.get_pixel(x, y + 1).0[0]);
        }
    }
    hash
}

/// Distance de Hamming entre deux empreintes.
fn hamming_distance(a: &[bool], b: &[bool]) -> usize {
    a.iter().zip(b.iter()).filter(|(left, right)| left != right).count()
}

/// Outil find-duplicates : regroupe les images qui se ressemblent.
pub struct FindDuplicates;

impl ToolHandler for FindDuplicates {
    fn id(&self) -> &'static str {
        "find-duplicates"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field {
            name: "threshold",
            kind: FieldKind::Number {
                min: Some(0.0),
                max: Some(20.0),
                integer: false,
                positive: false,
                default: Some(8.0),
            },
            required: false,
        }];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let threshold = settings
            .get("threshold")
            .and_then(|v| v.as_f64())
            .unwrap_or(8.0)
            .max(0.0) as usize;

        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid(
                "At least 2 images are required for duplicate detection",
            ));
        }

        struct Info {
            filename: String,
            hash: Vec<bool>,
            width: u32,
            height: u32,
            size: usize,
            format: String,
            thumbnail: Option<String>,
        }

        let mut infos: Vec<Info> = Vec::new();
        let mut skipped: Vec<Value> = Vec::new();
        for (index, input) in ctx.inputs.iter().enumerate() {
            let image = match super::image_ops2::decode(&input.data) {
                Ok(image) => image,
                Err(_) => {
                    skipped.push(json!({
                        "filename": input.filename,
                        "reason": "Failed to decode image",
                    }));
                    let _ = index;
                    continue;
                }
            };
            let (width, height) = (image.width(), image.height());
            let format = super::image_ops2::detect_format(&input.data);
            let format_name = match format {
                image::ImageFormat::Jpeg => "jpeg",
                image::ImageFormat::Png => "png",
                image::ImageFormat::WebP => "webp",
                image::ImageFormat::Gif => "gif",
                image::ImageFormat::Tiff => "tiff",
                image::ImageFormat::Bmp => "bmp",
                _ => "unknown",
            };
            // Une vignette de 200 pixels de large, en base64.
            let thumbnail = image
                .resize(200, u32::MAX, FilterType::Triangle)
                .to_rgb8();
            let thumbnail = {
                let mut buffer = Vec::new();
                DynamicImage::ImageRgb8(thumbnail)
                    .write_to(&mut std::io::Cursor::new(&mut buffer), image::ImageFormat::Jpeg)
                    .ok()
                    .map(|_| format!("data:image/jpeg;base64,{}", base64_encode(&buffer)))
            };
            infos.push(Info {
                filename: input.filename.clone(),
                hash: dhash_128(&image),
                width,
                height,
                size: input.data.len(),
                format: format_name.to_string(),
                thumbnail,
            });
        }

        if infos.len() < 2 {
            return Err(ToolError::invalid(
                "At least 2 processable images are required for duplicate detection",
            ));
        }

        let mut assigned: Vec<bool> = vec![false; infos.len()];
        let mut groups: Vec<Value> = Vec::new();
        let mut group_counter = 0usize;
        for i in 0..infos.len() {
            if assigned[i] {
                continue;
            }
            let mut members: Vec<(usize, f64)> = vec![(i, 100.0)];
            for j in (i + 1)..infos.len() {
                if assigned[j] {
                    continue;
                }
                let distance = hamming_distance(&infos[i].hash, &infos[j].hash);
                if distance <= threshold {
                    let similarity = ((1.0 - distance as f64 / 128.0) * 10000.0).round() / 100.0;
                    members.push((j, similarity));
                    assigned[j] = true;
                }
            }
            if members.len() <= 1 {
                continue;
            }
            assigned[i] = true;
            group_counter += 1;
            // La meilleure image est la plus grande, puis la plus lourde.
            let mut best = 0usize;
            for position in 1..members.len() {
                let current = &infos[members[position].0];
                let reference = &infos[members[best].0];
                let current_pixels = current.width * current.height;
                let reference_pixels = reference.width * reference.height;
                if current_pixels > reference_pixels
                    || (current_pixels == reference_pixels && current.size > reference.size)
                {
                    best = position;
                }
            }
            let files: Vec<Value> = members
                .iter()
                .enumerate()
                .map(|(position, (index, similarity))| {
                    let info = &infos[*index];
                    json!({
                        "filename": info.filename,
                        "similarity": similarity,
                        "width": info.width,
                        "height": info.height,
                        "fileSize": info.size,
                        "format": info.format,
                        "isBest": position == best,
                        "thumbnail": info.thumbnail,
                    })
                })
                .collect();
            groups.push(json!({ "groupId": group_counter, "files": files }));
        }

        // Les groupes sont classes par similarite decroissante.
        groups.sort_by(|left, right| {
            let best_of = |group: &Value| {
                group
                    .get("files")
                    .and_then(|files| files.as_array())
                    .and_then(|files| {
                        files
                            .iter()
                            .filter_map(|file| file.get("similarity").and_then(|value| value.as_f64()))
                            .fold(None::<f64>, |best, value| {
                                Some(best.map_or(value, |current| current.max(value)))
                            })
                    })
                    .unwrap_or(0.0)
            };
            best_of(right)
                .partial_cmp(&best_of(left))
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // L'espace economisable est la somme des doublons qui ne sont pas
        // les meilleurs.
        let mut space_saveable = 0i64;
        for group in &groups {
            if let Some(files) = group.get("files").and_then(|files| files.as_array()) {
                for file in files {
                    let is_best = file
                        .get("isBest")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false);
                    if !is_best {
                        space_saveable += file
                            .get("fileSize")
                            .and_then(|value| value.as_i64())
                            .unwrap_or(0);
                    }
                }
            }
        }

        let mut payload = json!({
            "duplicateGroups": groups,
            "totalImages": infos.len() as i64,
            "uniqueImages": infos.len() as i64 - group_counter as i64,
            "spaceSaveable": space_saveable,
        });
        if !skipped.is_empty() {
            payload["skippedFiles"] = Value::Array(skipped);
        }
        Ok(ToolOutcome::Json(payload))
    }
}

/// Encode des octets en base64 standard.
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Les icones generees par l'outil favicon.
const FAVICON_SIZES: [(&str, u32); 6] = [
    ("favicon-16x16.png", 16),
    ("favicon-32x32.png", 32),
    ("favicon-48x48.png", 48),
    ("apple-touch-icon.png", 180),
    ("android-chrome-192x192.png", 192),
    ("android-chrome-512x512.png", 512),
];

/// Outil favicon : produit le jeu d'icones d'un site.
pub struct Favicon;

impl ToolHandler for Favicon {
    fn id(&self) -> &'static str {
        "favicon"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::hex_color("background", "#ffffff"),
            Field {
                name: "padding",
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: Some(40.0),
                    integer: true,
                    positive: false,
                    default: Some(0.0),
                },
                required: false,
            },
            Field {
                name: "radius",
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: Some(50.0),
                    integer: true,
                    positive: false,
                    default: Some(0.0),
                },
                required: false,
            },
            Field::hex_color("themeColor", "#ffffff"),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let background = settings
            .get("background")
            .and_then(|v| v.as_str())
            .unwrap_or("#ffffff")
            .to_string();
        let padding = settings
            .get("padding")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .max(0.0) as u32;
        let radius = settings
            .get("radius")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .max(0.0) as u32;

        let input = ctx.input()?;
        let image = super::image_ops2::decode(&input.data)?;
        let largest = 512u32;
        // L'image est centree sur un canevas carre, avec le fond et le
        //gerbe demandes.
        let (r, g, b) = hex_to_rgb(&background);
        let inner = largest.saturating_sub(padding * 2).max(1);
        let scaled = image
            .resize(inner, inner, FilterType::Triangle)
            .to_rgba8();
        let mut canvas = RgbaImage::from_pixel(largest, largest, Rgba([r, g, b, 255]));
        let offset = (largest - inner) / 2;
        image::imageops::replace(&mut canvas, &scaled, i64::from(offset), i64::from(offset));
        if radius > 0 {
            round_corners(&mut canvas, radius);
        }

        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options =
            zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut png_paths: Vec<PathBuf> = Vec::new();
        let scratch = std::env::temp_dir().join(format!("snapotter-favicon-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&scratch).map_err(|e| ToolError::failed(e.to_string()))?;
        for (name, size) in FAVICON_SIZES {
            let icon = if size == largest {
                canvas.clone()
            } else {
                let resized = image::imageops::resize(
                    &canvas,
                    size,
                    size,
                    FilterType::Triangle,
                );
                resized
            };
            let data = encode_png(&icon)?;
            let path = scratch.join(name);
            std::fs::write(&path, &data).map_err(|e| ToolError::failed(e.to_string()))?;
            png_paths.push(path);
            archive
                .start_file(name, options)
                .map_err(|e| ToolError::failed(e.to_string()))?;
            archive
                .write_all(&data)
                .map_err(|e| ToolError::failed(e.to_string()))?;
        }
        // L'icone multi-tailles, assemble par ImageMagick.
        let ico_path = scratch.join("favicon.ico");
        let mut command = Command::new("magick");
        if command
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| !status.success())
            .unwrap_or(true)
        {
            command = Command::new("convert");
        }
        command
            .arg(&png_paths[0])
            .arg(&png_paths[1])
            .arg(&png_paths[2])
            .arg(&png_paths[5])
            .arg(&ico_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| ToolError::failed(format!("spawn magick: {e}")))?;
        if let Ok(data) = std::fs::read(&ico_path) {
            archive
                .start_file("favicon.ico", options)
                .map_err(|e| ToolError::failed(e.to_string()))?;
            archive
                .write_all(&data)
                .map_err(|e| ToolError::failed(e.to_string()))?;
        }
        let _ = std::fs::remove_dir_all(&scratch);
        let cursor = archive
            .finish()
            .map_err(|e| ToolError::failed(e.to_string()))?;
        zip_output("favicon.zip", cursor.into_inner())
    }
}

/// Encode une image en PNG.
fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, ToolError> {
    let mut data = Vec::new();
    DynamicImage::ImageRgba8(image.clone())
        .write_to(&mut std::io::Cursor::new(&mut data), image::ImageFormat::Png)
        .map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(data)
}

/// Arrondit les coins d'une image.
fn round_corners(image: &mut RgbaImage, radius: u32) {
    let width = image.width() as i64;
    let height = image.height() as i64;
    let radius = radius.min(image.width().min(image.height()) / 2) as i64;
    for y in 0..height {
        for x in 0..width {
            // Distance au centre du coin le plus proche.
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
            if dx > 0 && dy > 0 && (dx * dx + dy * dy) > radius * radius {
                let pixel = image.get_pixel_mut(x as u32, y as u32);
                pixel.0[3] = 0;
            }
        }
    }
}

/// Un niveau de gris moyen, non utilise ailleurs.
#[allow(dead_code)]
fn mean_gray(image: &GrayImage) -> f64 {
    let total: u64 = image.pixels().map(|pixel| u64::from(pixel.0[0])).sum();
    total as f64 / image.pixels().count().max(1) as f64
}
