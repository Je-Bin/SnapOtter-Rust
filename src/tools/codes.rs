//! Codes QR et codes-barres.
//!
//! L'amont genere les QR avec la bibliotheque JavaScript "qrcode", les
//! codes-barres avec "bwip-js", et les lit avec "zxing-wasm" (ZXing C++
//! compile en WebAssembly). Le port Rust s'appuie sur les memes moteurs sous
//! forme de binaires systeme : qrencode pour le QR, zint pour la generation
//! 1D/2D, et zxing-cpp (le meme ZXing C++) pour la lecture.

use std::path::PathBuf;

use base64::Engine;
use image::{imageops::FilterType, DynamicImage, ImageFormat, RgbImage, RgbaImage};
use serde_json::{json, Value};

use super::procs;
use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Capacite maximale en octets de texte general, par niveau de correction
/// d'erreur (comme l'amont).
const QR_CAPACITY: [(&str, usize); 4] = [("L", 2953), ("M", 2331), ("Q", 1663), ("H", 1273)];

/// Correspondance entre les types amont et ceux de zint.
const BARCODE_TYPES: [(&str, &str); 6] = [
    ("code128", "CODE128"),
    ("ean13", "13"),
    ("upca", "UPCA"),
    ("code39", "CODE39"),
    ("itf14", "ITF14"),
    ("datamatrix", "DATAMATRIX"),
];

/// Convertit une couleur hexadecimale en composantes RVB.
fn hex_to_rgb(hex: &str) -> (u8, u8, u8) {
    let cleaned = hex.trim_start_matches('#');
    let parse = |start: usize| -> u8 {
        u8::from_str_radix(&cleaned.get(start..start + 2).unwrap_or("00"), 16).unwrap_or(0)
    };
    (parse(0), parse(2), parse(4))
}

/// Genere la matrice QR (un pixel par module, zone calme de 2 modules).
fn qr_matrix(text: &str, level: &str) -> Result<image::GrayImage, ToolError> {
    if procs::which("qrencode").is_none() {
        return Err(procs::missing("qrencode", "this tool"));
    }
    let dir = std::env::temp_dir().join(format!("snapotter-qr-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
    let out_path = dir.join("qr.png");
    let args = vec![
        "-t".to_string(),
        "PNG".to_string(),
        "-o".to_string(),
        out_path.to_string_lossy().to_string(),
        // Un pixel par module, comme le rendu de l'amont (npm qrcode) qui
        // produit la matrice avant de l'agrandir.
        "-s".to_string(),
        "1".to_string(),
        // Zone calme de 2 modules de chaque cote.
        "-m".to_string(),
        "2".to_string(),
        "-l".to_string(),
        level.to_string(),
    ];
    let result = procs::run("qrencode", &args, Some(text.as_bytes()))?;
    let data = std::fs::read(&out_path).map_err(|e| {
        let _ = std::fs::remove_dir_all(&dir);
        ToolError::unprocessable("QR code generation failed", e.to_string())
    })?;
    let _ = std::fs::remove_dir_all(&dir);
    if result.status != 0 {
        return Err(ToolError::unprocessable(
            "QR code generation failed",
            result.error_line(),
        ));
    }
    let decoded = image::load_from_memory(&data)
        .map_err(|e| ToolError::unprocessable("QR code generation failed", e.to_string()))?;
    Ok(decoded.to_luma8())
}

/// Redimensionne une image en mode "contain" sur un fond transparent.
fn contain(image: &DynamicImage, target: u32) -> RgbaImage {
    let width = image.width().max(1);
    let height = image.height().max(1);
    let scale = (target as f64 / width as f64).min(target as f64 / height as f64);
    let new_width = ((width as f64 * scale).round() as u32).max(1);
    let new_height = ((height as f64 * scale).round() as u32).max(1);
    image.resize_exact(new_width, new_height, FilterType::Lanczos3).to_rgba8()
}

/// Outil qr-generate : produit un code QR en PNG.
pub struct QrGenerate;

impl ToolHandler for QrGenerate {
    fn id(&self) -> &'static str {
        "qr-generate"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "text",
                kind: schema::FieldKind::Text {
                    min_len: Some(1),
                    max_len: Some(2000),
                    default: None,
                },
                required: true,
            },
            Field::number_bounded_default("size", 100.0, 10000.0, 400.0),
            Field::enumeration("errorCorrection", &["L", "M", "Q", "H"], Some("M")),
            Field::hex_color("foreground", "#000000"),
            Field::hex_color("background", "#FFFFFF"),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let text = settings
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let size = settings.get("size").and_then(|v| v.as_f64()).unwrap_or(400.0) as u32;
        let level = settings
            .get("errorCorrection")
            .and_then(|v| v.as_str())
            .unwrap_or("M")
            .to_string();
        let foreground = settings
            .get("foreground")
            .and_then(|v| v.as_str())
            .unwrap_or("#000000")
            .to_string();
        let background = settings
            .get("background")
            .and_then(|v| v.as_str())
            .unwrap_or("#FFFFFF")
            .to_string();
        // Un logo impose le niveau H, comme en amont.
        let logo = ctx.settings.get("logoDataUri").and_then(|v| v.as_str());
        let effective_level = if logo.is_some() { "H" } else { level.as_str() };

        // Capacite : l'amont refuse un texte trop long pour le niveau demande.
        let capacity = QR_CAPACITY
            .iter()
            .find(|(name, _)| *name == effective_level)
            .map(|(_, size)| *size)
            .unwrap_or(2953);
        let bytes = text.as_bytes().len();
        if bytes > capacity {
            let remedy = if logo.is_some() {
                "A logo always uses level H. Shorten the text or remove the logo."
            } else if effective_level == "L" {
                "Shorten the text."
            } else {
                "Shorten the text or choose a lower error correction level."
            };
            return Err(ToolError::invalid_at(
                "text",
                format!(
                    "text: {bytes} bytes is too long for error correction level {effective_level}, which holds at most {capacity} bytes of general text (more if it is only digits or uppercase letters). {remedy}"
                ),
            ));
        }

        let matrix = qr_matrix(&text, effective_level)?;
        let (fg, bg) = (hex_to_rgb(&foreground), hex_to_rgb(&background));
        let mut rgb = RgbImage::new(matrix.width(), matrix.height());
        for (x, y, pixel) in matrix.enumerate_pixels() {
            let color = if pixel[0] < 128 { fg } else { bg };
            rgb.put_pixel(x, y, image::Rgb([color.0, color.1, color.2]));
        }
        // Agrandissement au plus proche voisin, comme le sharp de l'amont.
        let enlarged = DynamicImage::ImageRgb8(rgb).resize_exact(size, size, FilterType::Nearest);

        let mut canvas = enlarged.to_rgba8();
        if let Some(data_uri) = logo {
            let logo_image = decode_data_uri(data_uri)?;
            let target = ((size as f64 * 0.22).round() as u32).max(1);
            let scaled = contain(&logo_image, target);
            let offset_x = (size.saturating_sub(scaled.width())) / 2;
            let offset_y = (size.saturating_sub(scaled.height())) / 2;
            image::imageops::overlay(&mut canvas, &scaled, offset_x as i64, offset_y as i64);
        }

        let mut data = Vec::new();
        DynamicImage::ImageRgba8(canvas)
            .write_to(&mut std::io::Cursor::new(&mut data), ImageFormat::Png)
            .map_err(|e| ToolError::failed(e.to_string()))?;

        Ok(ToolOutcome::File(ToolOutput {
            filename: "qrcode.png".to_string(),
            content_type: "image/png".to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Decode une image donnee en data-URI (PNG ou JPEG).
fn decode_data_uri(data_uri: &str) -> Result<DynamicImage, ToolError> {
    let payload = data_uri
        .strip_prefix("data:image/png;base64,")
        .or_else(|| data_uri.strip_prefix("data:image/jpeg;base64,"))
        .ok_or_else(|| ToolError::invalid("Invalid logo image"))?;
    if payload.len() > 700_000 {
        return Err(ToolError::invalid("Invalid logo image"));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|_| ToolError::invalid("Invalid logo image"))?;
    image::load_from_memory(&bytes).map_err(|_| ToolError::invalid("Invalid logo image"))
}

/// Outil barcode-generate : produit un code-barres en PNG.
pub struct BarcodeGenerate;

impl ToolHandler for BarcodeGenerate {
    fn id(&self) -> &'static str {
        "barcode-generate"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "text",
                kind: schema::FieldKind::Text {
                    min_len: Some(1),
                    max_len: Some(256),
                    default: None,
                },
                required: true,
            },
            Field::enumeration(
                "type",
                &["code128", "ean13", "upca", "code39", "itf14", "datamatrix"],
                Some("code128"),
            ),
            Field::number_bounded_default("scale", 1.0, 8.0, 3.0),
            Field::boolean("includeText", true),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let text = settings
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let kind = settings
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("code128")
            .to_string();
        let scale = settings.get("scale").and_then(|v| v.as_f64()).unwrap_or(3.0) as i64;
        let include_text = settings
            .get("includeText")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let zint_type = BARCODE_TYPES
            .iter()
            .find(|(name, _)| *name == kind)
            .map(|(_, zint)| (*zint).to_string())
            .unwrap_or_else(|| "CODE128".to_string());

        if procs::which("zint").is_none() {
            return Err(procs::missing("zint", "this tool"));
        }
        let dir = std::env::temp_dir().join(format!("snapotter-bc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
        let out_path = dir.join("barcode.png");
        let mut args = vec![
            format!("--barcode={zint_type}"),
            format!("--data={text}"),
            format!("--scale={scale}"),
            "--bg=FFFFFF".to_string(),
            format!("--output={}", out_path.to_string_lossy()),
        ];
        if !include_text {
            args.push("--notext".to_string());
        }
        let result = procs::run("zint", &args, None)?;
        let data = std::fs::read(&out_path).ok();
        let _ = std::fs::remove_dir_all(&dir);
        match data {
            Some(data) if !data.is_empty() => Ok(ToolOutcome::File(ToolOutput {
                filename: "barcode.png".to_string(),
                content_type: "image/png".to_string(),
                data,
                warnings: Vec::new(),
                result: Value::Null,
                extra_files: Vec::new(),
            })),
            _ => Err(ToolError::invalid(format!(
                "Invalid text for this barcode type: {}",
                result.error_line()
            ))),
        }
    }
}

/// Outil barcode-read : lit les codes-barres d'une image et renvoie la liste
/// des codes trouves, avec une image annotee.
pub struct BarcodeRead;

impl ToolHandler for BarcodeRead {
    fn id(&self) -> &'static str {
        "barcode-read"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::boolean("tryHarder", true)];
        let _ = schema::validate(&ctx.settings, &fields)?;

        let input = ctx.input()?;
        if input.data.is_empty() {
            return Err(ToolError::invalid("No image file provided"));
        }
        let image = super::image_ops2::decode(&input.data).map_err(|err| {
            ToolError::unprocessable_plain(format!("Failed to decode image file: {}", err.message))
        })?;
        let stem = super::image_ops2::base_name_pub(&input.filename);
        let width = image.width() as f64;
        let height = image.height() as f64;
        if width == 0.0 || height == 0.0 {
            return Err(ToolError::unprocessable_plain(
                "Could not determine image dimensions",
            ));
        }

        // Le decodeur est le script Python embarque (zxing-cpp, le meme
        // moteur que zxing-wasm en amont).
        let dir = procs::workdir(ctx, "barcode");
        let png_path = dir.join("input.png");
        let mut png = Vec::new();
        DynamicImage::ImageRgba8(image.to_rgba8())
            .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        std::fs::write(&png_path, &png).map_err(|e| ToolError::failed(e.to_string()))?;

        let script = python_script("barcode_read.py");
        let payload = json!({"path": png_path.to_string_lossy()}).to_string();
        let output = procs::run(
            "/opt/venv/bin/python",
            &[script.to_string_lossy().to_string()],
            Some(payload.as_bytes()),
        )?;
        let parsed: Value = serde_json::from_slice(&output.stdout).map_err(|e| {
            ToolError::unprocessable(
                "Barcode reading failed",
                format!("{e}: {}", output.error_line()),
            )
        })?;
        if let Some(error) = parsed.get("error").and_then(|v| v.as_str()) {
            return Err(ToolError::unprocessable("Barcode reading failed", error));
        }
        let barcodes = parsed
            .get("results")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        // Image annotee : les boites des codes, numerotees.
        let annotated = if barcodes.is_empty() {
            png.clone()
        } else {
            annotate(&png, &barcodes, width, height)?
        };
        let filename = format!("annotated-{stem}.png");
        let url = format!(
            "{}/api/v1/download/{}/{}",
            ctx.base_path, ctx.job_id, filename
        );
        Ok(ToolOutcome::JsonWithFile {
            payload: json!({
                "filename": input.filename,
                "barcodes": barcodes,
                "annotatedUrl": url,
                "previewUrl": url,
            }),
            file: ToolOutput {
                filename,
                content_type: "image/png".to_string(),
                data: annotated,
                warnings: Vec::new(),
                result: Value::Null,
                extra_files: Vec::new(),
            },
        })
    }
}

/// Chemin d'un script Python embarque dans l'image.
pub fn python_script(name: &str) -> PathBuf {
    PathBuf::from("/usr/local/share/snapotter/py").join(name)
}

/// Dessine les boites des codes-barres sur l'image.
fn annotate(
    png: &[u8],
    barcodes: &[Value],
    width: f64,
    height: f64,
) -> Result<Vec<u8>, ToolError> {
    let binary = super::image_ops2::magick_binary()
        .ok_or_else(|| procs::missing("ImageMagick", "to annotate barcodes"))?;
    let dir = std::env::temp_dir().join(format!("snapotter-bc-annot-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
    let in_path = dir.join("in.png");
    let out_path = dir.join("out.png");
    std::fs::write(&in_path, png).map_err(|e| ToolError::failed(e.to_string()))?;

    let stroke_width = (2.0f64).max((width.min(height) / 200.0).round());
    let font_size = (14.0f64).max((width.min(height) / 40.0).round());
    let palette = ["#e6194b", "#3cb44b", "#ffe119", "#4363d8", "#f58231", "#911eb4"];

    let mut args: Vec<String> = vec![in_path.to_string_lossy().to_string()];
    for (index, barcode) in barcodes.iter().enumerate() {
        let position = barcode.get("position");
        let point = |name: &str| -> Option<(f64, f64)> {
            position
                .and_then(|p| p.get(name))
                .and_then(|p| {
                    Some((
                        p.get("x").and_then(|v| v.as_f64())?,
                        p.get("y").and_then(|v| v.as_f64())?,
                    ))
                })
        };
        let (top_left, top_right, bottom_right, bottom_left) = match (
            point("topLeft"),
            point("topRight"),
            point("bottomRight"),
            point("bottomLeft"),
        ) {
            (Some(tl), Some(tr), Some(br), Some(bl)) => (tl, tr, br, bl),
            _ => continue,
        };
        let color = palette[index % palette.len()];
        args.push("-stroke".to_string());
        args.push(color.to_string());
        args.push("-strokewidth".to_string());
        args.push(format!("{stroke_width}"));
        args.push("-fill".to_string());
        args.push("none".to_string());
        args.push("-draw".to_string());
        args.push(format!(
            "polygon {},{} {},{} {},{} {},{}",
            top_left.0, top_left.1, top_right.0, top_right.1, bottom_right.0, bottom_right.1,
            bottom_left.0, bottom_left.1
        ));
    }
    args.push("-pointsize".to_string());
    args.push(format!("{font_size}"));
    args.push("-fill".to_string());
    args.push("white".to_string());
    args.push("-stroke".to_string());
    args.push("black".to_string());
    args.push("-strokewidth".to_string());
    args.push("1".to_string());
    for (index, barcode) in barcodes.iter().enumerate() {
        if let Some(position) = barcode.get("position") {
            if let Some(top_left) = position.get("topLeft") {
                let x = top_left.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y = top_left.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                args.push("-draw".to_string());
                args.push(format!("text {},{} '{}'", x, y, index + 1));
            }
        }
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
    let _ = std::fs::remove_dir_all(&dir);
    if !output.status.success() {
        return Err(ToolError::failed(format!(
            "ImageMagick failed: {}",
            output.stderr
                .iter()
                .map(|b| *b as char)
                .collect::<String>()
                .lines()
                .last()
                .unwrap_or("")
                .trim()
        )));
    }
    data.ok_or_else(|| ToolError::failed("Could not build the annotated image"))
}
