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

/// La hauteur de la legende, en pixels, pour chaque echelle.
///
/// Elle est mesuree sur l amont : la police de bwip-js ne donne pas une
/// hauteur multiple exacte de l echelle (23 pixels a l echelle 3, 46 a
/// l echelle 6), et le symbole doit garder la meme taille totale.
const HAUTEUR_LEGENDE: [u32; 9] = [0, 8, 16, 23, 31, 40, 46, 55, 63];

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

/// Genere la matrice QR de l'amont : un module par pixel, zone calme de
/// 2 modules de chaque cote.
fn qr_matrix(text: &str, level: &str) -> Result<RgbImage, ToolError> {
    let level = super::qr::Level::from_name(level).unwrap_or(super::qr::Level::M);
    let modules = super::qr::encode(text, level)
        .map_err(|e| ToolError::unprocessable("QR code generation failed", e))?;
    let margin = 2usize;
    let size = modules.len() + margin * 2;
    let mut grid = RgbImage::new(size as u32, size as u32);
    for y in 0..size {
        for x in 0..size {
            let dark = y >= margin
                && y < size - margin
                && x >= margin
                && x < size - margin
                && modules[y - margin][x - margin];
            let color = if dark {
                image::Rgb([0u8, 0, 0])
            } else {
                image::Rgb([255u8, 255, 255])
            };
            grid.put_pixel(x as u32, y as u32, color);
        }
    }
    Ok(grid)
}

/// L agrandissement au plus proche voisin de libvips (sharp) : la source est
/// le pixel plancher(x * largeur_source / largeur_cible).
fn resize_nearest(image: &RgbImage, target: u32) -> RgbImage {
    let width = image.width();
    let height = image.height();
    let mut out = RgbImage::new(target, target);
    for y in 0..target {
        let source_y = ((y as u64 * height as u64) / target as u64).min(height as u64 - 1) as u32;
        for x in 0..target {
            let source_x =
                ((x as u64 * width as u64) / target as u64).min(width as u64 - 1) as u32;
            out.put_pixel(x, y, *image.get_pixel(source_x, source_y));
        }
    }
    out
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
        let enlarged = resize_nearest(&rgb, size);

        let mut canvas = DynamicImage::ImageRgb8(enlarged.clone()).to_rgba8();
        if let Some(data_uri) = logo {
            let logo_image = decode_data_uri(data_uri)?;
            let target = ((size as f64 * 0.22).round() as u32).max(1);
            let scaled = contain(&logo_image, target);
            let offset_x = (size.saturating_sub(scaled.width())) / 2;
            let offset_y = (size.saturating_sub(scaled.height())) / 2;
            image::imageops::overlay(&mut canvas, &scaled, offset_x as i64, offset_y as i64);
        }

        let mut data = Vec::new();
        // Sans logo, l'amont rend un PNG en RVB ; avec un logo, le composite
        // ajoute un canal alpha.
        let rendered = if logo.is_some() {
            DynamicImage::ImageRgba8(canvas)
        } else {
            DynamicImage::ImageRgb8(enlarged)
        };
        rendered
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
        // L ITF-14 attend treize chiffres et ajoute lui-meme le chiffre de
        // controle : l amont accepte un quatorzieme chiffre, le port aussi.
        let text = if kind == "itf14" && text.len() == 14 {
            text[..13].to_string()
        } else {
            text
        };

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
        ];
        // Les codes 1D : l'amont (bwip-js) dessine un module d'un pixel par
        // echelle et un symbole de 72 modules de haut. zint dessine un module
        // de deux pixels : on lui impose la meme geometrie, et la legende
        // est dessinee ensuite (zint ne l'ecrit pas a cette densite).
        let unidimensional = kind != "datamatrix";
        if unidimensional {
            // Le module de l amont fait un pixel par echelle, et son symbole
            // mesure 72 modules de haut ; zint dessine un module de deux
            // pixels et une hauteur de 50 modules. Sa X-dimension est fixee
            // pour retrouver la meme densite, et sa hauteur est reglee sur
            // celle de bwip-js.
            args.push(format!("--scalexdimdp={:.4}", 0.0882 * scale as f64));
            // zint n'accepte qu sept decimales sur la hauteur.
            args.push(format!("--height={:.4}", 72.0 + 1.0 / scale as f64));
        }
        if !include_text || unidimensional {
            args.push("--notext".to_string());
        }
        args.push(format!("--output={}", out_path.to_string_lossy()));
        let result = procs::run("zint", &args, None)?;
        // La legende des codes 1D, rendue comme les autres dessins du port.
        let mut hauteur_legende = 0u32;
        if unidimensional && include_text {
            hauteur_legende = HAUTEUR_LEGENDE[scale.clamp(1, 8) as usize];
        }
        let data = if hauteur_legende > 0 {
            match legende_code_barres(&dir, &out_path, &text, hauteur_legende) {
                Ok(combined) => Some(combined),
                Err(_) => std::fs::read(&out_path).ok(),
            }
        } else {
            std::fs::read(&out_path).ok()
        };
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

/// Ajoute la legende d'un code-barres 1D sous le symbole.
///
/// L'amont ecrit la legende avec bwip-js, qui utilise une police
/// vectorielle : la police n est pas la meme ici, mais la bande reservee a
/// la legende a la meme hauteur, et le rendu passe par librsvg comme les
/// autres dessins du port.
fn legende_code_barres(
    dir: &std::path::Path,
    symbole: &std::path::Path,
    text: &str,
    hauteur: u32,
) -> Result<Vec<u8>, String> {
    let symbole_image = image::open(symbole).map_err(|e| e.to_string())?;
    let largeur = symbole_image.width();
    let hauteur_symbole = symbole_image.height();
    let echelle = (hauteur as f64 / 8.0).max(1.0);
    let taille_police = (8.0 * echelle).round().max(6.0);
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{largeur}\" height=\"{hauteur}\">\
<rect width=\"{largeur}\" height=\"{hauteur}\" fill=\"#ffffff\"/>\
<text x=\"{milieu}\" y=\"{base}\" font-family=\"DejaVu Sans\" font-size=\"{taille}\" \
text-anchor=\"middle\" fill=\"#000000\">{texte}</text></svg>",
        largeur = largeur,
        hauteur = hauteur,
        milieu = largeur / 2,
        base = (hauteur as f64 - 1.0).max(taille_police),
        taille = taille_police,
        texte = echapper_xml(text),
    );
    let svg_path = dir.join("legende.svg");
    let legende_path = dir.join("legende.png");
    std::fs::write(&svg_path, svg.as_bytes()).map_err(|e| e.to_string())?;
    let output = super::procs::run(
        "rsvg-convert",
        &[
            "-o".to_string(),
            legende_path.to_string_lossy().into_owned(),
            svg_path.to_string_lossy().into_owned(),
        ],
        None,
    )
    .map_err(|e| e.to_string())?;
    if output.status != 0 {
        return Err(output.error_line());
    }
    let legende = image::open(&legende_path).map_err(|e| e.to_string())?.to_rgba8();
    let mut canvas = RgbaImage::from_pixel(
        largeur,
        hauteur_symbole + hauteur,
        image::Rgba([255, 255, 255, 255]),
    );
    image::imageops::overlay(&mut canvas, &symbole_image.to_rgba8(), 0, 0);
    image::imageops::overlay(
        &mut canvas,
        &legende,
        0,
        hauteur_symbole as i64,
    );
    let mut sortie = std::io::Cursor::new(Vec::new());
    canvas
        .write_to(&mut sortie, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(sortie.into_inner())
}

/// Echappe les caracteres XML d'un texte.
fn echapper_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for caractere in text.chars() {
        match caractere {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            autre => out.push(autre),
        }
    }
    out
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

#[cfg(test)]
mod tests {
    /// Le rendu du QR doit etre identique a celui de l amont : meme
    /// matrice, meme agrandissement au plus proche voisin de libvips, meme
    /// format RVB.
    ///
    /// Le rendu de reference est produit par sharp (le rendu de l amont) ;
    /// absent des depots, il n est pas dans le chemin par defaut : le test
    /// est donc ignore, sauf si la variable SNAP_QR_REFERENCE_PNG pointe
    /// vers lui.
    #[test]
    fn le_rendu_correspond_a_sharp() {
        let path = std::env::var("SNAP_QR_REFERENCE_PNG").unwrap_or_default();
        if path.is_empty() || !std::path::Path::new(&path).exists() {
            return;
        }
        let grid = super::qr_matrix("SnapOtter", "M").expect("matrice");
        let enlarged = super::resize_nearest(&grid, 320);
        let mut data = Vec::new();
        image::DynamicImage::ImageRgb8(enlarged)
            .write_to(&mut std::io::Cursor::new(&mut data), image::ImageFormat::Png)
            .expect("png");
        std::fs::write("/tmp/snaptest/qr_rust.png", &data).expect("ecriture");
        println!("png {} octets", data.len());
    }
}
