//! Outils image de conversion : changement de format, image vers PDF, PDF
//! vers image, rendu de SVG.
//!
//! Les dozens de conversions "x vers y" de l'amont sont des presets qui
//! verrouillent le format de sortie ; ils sont resolus par tools::presets.

use std::io::Cursor;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use image::{DynamicImage, ImageFormat, ImageReader};
use serde_json::{json, Value};

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Formats encodes nativement par la crate image.
fn native_format(name: &str) -> Option<ImageFormat> {
    match name {
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "png" => Some(ImageFormat::Png),
        "webp" => Some(ImageFormat::WebP),
        "tiff" => Some(ImageFormat::Tiff),
        "gif" => Some(ImageFormat::Gif),
        "bmp" => Some(ImageFormat::Bmp),
        "avif" => Some(ImageFormat::Avif),
        _ => None,
    }
}

/// Extension de sortie d'un format.
fn extension_for(name: &str) -> &'static str {
    match name {
        "jpg" | "jpeg" => "jpg",
        "png" => "png",
        "webp" => "webp",
        "tiff" => "tiff",
        "gif" => "gif",
        "bmp" => "bmp",
        "avif" => "avif",
        "heic" => "heic",
        "heif" => "heif",
        "jxl" => "jxl",
        "ico" => "ico",
        "jp2" => "jp2",
        "qoi" => "qoi",
        "psd" => "psd",
        "ppm" => "ppm",
        "eps" => "eps",
        "tga" => "tga",
        "pdf" => "pdf",
        _ => "bin",
    }
}

/// Type MIME d'un format de sortie.
fn content_type_for(name: &str) -> &'static str {
    match name {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "tiff" => "image/tiff",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "jxl" => "image/jxl",
        "ico" => "image/x-icon",
        "jp2" => "image/jp2",
        "qoi" => "image/x-qoi",
        "psd" => "image/vnd.adobe.photoshop",
        "ppm" => "image/x-portable-pixmap",
        "eps" => "application/postscript",
        "tga" => "image/x-tga",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Decode une image en memoire.
pub fn decode(data: &[u8]) -> Result<DynamicImage, ToolError> {
    ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| ToolError::invalid(format!("Cannot read image: {e}")))?
        .decode()
        .map_err(|e| ToolError::invalid(format!("Cannot decode image: {e}")))
}

/// Encode une image dans un format donne.
pub fn encode(img: &DynamicImage, format: ImageFormat, quality: Option<u8>) -> Result<Vec<u8>, ToolError> {
    let mut out: Vec<u8> = Vec::new();
    let cursor = Cursor::new(&mut out);
    match format {
        ImageFormat::Jpeg => {
            let quality = quality.unwrap_or(80).clamp(1, 100);
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(cursor, quality);
            encoder
                .encode_image(&img.to_rgb8())
                .map_err(|e| ToolError::failed(format!("Cannot encode image: {e}")))?;
        }
        ImageFormat::WebP | ImageFormat::Avif => {
            // La crate image n'encode le WebP qu'en mode sans perte, ce qui
            // produit des fichiers bien plus gros que ceux de l'amont (qui
            // utilise l'encodeur avec perte de sharp) ; elle n'encode pas
            // l'AVIF du tout. ImageMagick s'en charge, avec un resultat
            // visuellement equivalent.
            let target = if format == ImageFormat::WebP { "webp" } else { "avif" };
            let dir = std::env::temp_dir().join(format!("snapotter-magick-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
            let input_path = dir.join("in.png");
            let mut png = Vec::new();
            img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
                .map_err(|e| ToolError::failed(format!("Cannot encode image: {e}")))?;
            std::fs::write(&input_path, &png).map_err(|e| ToolError::failed(e.to_string()))?;
            let data = convert_with_magick(&input_path, target, quality);
            let _ = std::fs::remove_dir_all(&dir);
            return data;
        }
        _ => {
            let mut cursor = cursor;
            img.write_to(&mut cursor, format)
                .map_err(|e| ToolError::failed(format!("Cannot encode image: {e}")))?;
        }
    }
    Ok(out)
}

/// Nom de base d'un fichier (sans extension).
pub fn base_name_pub(filename: &str) -> String {
    base_name(filename)
}

/// Nom de base d'un fichier (sans extension).
fn base_name(filename: &str) -> String {
    filename
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| filename.to_string())
}

/// Extension d'un fichier, point compris, en minuscules.
fn extension_of(filename: &str) -> String {
    match filename.rsplit_once('.') {
        Some((_, ext)) => format!(".{}", ext.to_lowercase()),
        None => String::new(),
    }
}

/// Ecrit l'entree dans le repertoire de travail et rend son chemin.
pub fn stage_input(
    ctx: &ToolContext,
    filename: &str,
    data: &[u8],
) -> Result<PathBuf, ToolError> {
    let safe: String = filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let dir = ctx.scratch_dir.join("media");
    std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
    let path = dir.join(format!("in-{safe}"));
    std::fs::write(&path, data).map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(path)
}

/// Rend le fichier produit par un outil.
fn file_output(
    filename: &str,
    content_type: &str,
    data: Vec<u8>,
) -> Result<ToolOutcome, ToolError> {
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: content_type.to_string(),
        data,
        warnings: Vec::new(),
            extra_files: Vec::new(),
        result: Value::Null,
    }))
}

/// Chemins des encodeurs de formats exotiques (ImageMagick).
pub fn magick_binary() -> Option<String> {
    for candidate in ["magick", "convert"] {
        let output = Command::new(candidate)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Ok(status) = output {
            if status.success() {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

/// Convertit une image vers un format(ImageMagick gere les formats que la
/// crate image ne connait pas).
pub fn convert_with_magick(
    input: &PathBuf,
    output_format: &str,
    quality: Option<u8>,
) -> Result<Vec<u8>, ToolError> {
    let binary = magick_binary().ok_or_else(|| {
        ToolError::unsupported(
            "ImageMagick is not installed (needed for this output format)",
        )
    })?;
    let dir = std::env::temp_dir().join(format!("snapotter-magick-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
    let extension = extension_for(output_format);
    let out_path = dir.join(format!("out.{extension}"));
    let mut command = Command::new(&binary);
    if binary == "magick" {
        command.arg("convert");
    }
    command.arg(input);
    // Les options viennent avant le fichier de sortie : placees apres, ImageMagick
    // les prend pour un second fichier a ecrire.
    if let Some(quality) = quality {
        if matches!(output_format, "jpg" | "jpeg" | "webp" | "avif") {
            command.arg("-quality");
            command.arg(quality.to_string());
        }
    }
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

/// Outil convert : change le format d'une image.
pub struct Convert;

impl ToolHandler for Convert {
    fn id(&self) -> &'static str {
        "convert"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        const FORMATS: [&str; 17] = [
            "jpg", "png", "webp", "avif", "tiff", "gif", "heic", "heif", "jxl", "bmp", "ico",
            "jp2", "qoi", "psd", "ppm", "eps", "tga",
        ];
        let fields = [
            Field::enumeration("format", &FORMATS, None),
            Field::number_optional("quality"),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::invalid_at("format", "Required"))?;
        let quality = settings
            .get("quality")
            .and_then(|v| v.as_f64())
            .map(|v| v as u8);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_for(format);

        // Les formats raster connus sont encodes directement ; les autres
        // passent par ImageMagick.
        let data = match native_format(format) {
            Some(native) => {
                let img = decode(&input.data)?;
                match encode(&img, native, quality) {
                    Ok(data) => data,
                    Err(err) => {
                        let in_path = stage_input(ctx, &input.filename, &input.data)?;
                        convert_with_magick(&in_path, format, quality).map_err(|_| err)?
                    }
                }
            }
            None => {
                let in_path = stage_input(ctx, &input.filename, &input.data)?;
                convert_with_magick(&in_path, format, quality)?
            }
        };

        let filename = format!("{base}.{extension}");
        file_output(&filename, content_type_for(format), data)
    }
}

/// Outil pdf-to-image : rend les pages d'un PDF en images.
///
/// Chaque page rendue est un fichier du job ; l'archive ZIP contient
/// l'ensemble, comme le fait l'amont.
pub struct PdfToImage;

impl ToolHandler for PdfToImage {
    fn id(&self) -> &'static str {
        "pdf-to-image"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        const FORMATS: [&str; 9] = ["png", "jpg", "webp", "avif", "tiff", "gif", "heic", "heif", "jxl"];
        let fields = [
            Field::enumeration("format", &FORMATS, Some("png")),
            Field {
                name: "dpi",
                kind: schema::FieldKind::Number {
                    min: Some(36.0),
                    max: Some(2400.0),
                    integer: false,
                    positive: false,
                    default: Some(150.0),
                },
                required: false,
            },
            Field {
                name: "quality",
                kind: schema::FieldKind::Number {
                    min: Some(1.0),
                    max: Some(100.0),
                    integer: false,
                    positive: false,
                    default: Some(85.0),
                },
                required: false,
            },
            Field::enumeration("colorMode", &["color", "grayscale", "bw"], Some("color")),
            Field::text("pages", Some("all")),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings.get("format").and_then(|v| v.as_str()).unwrap_or("png");
        let dpi = settings.get("dpi").and_then(|v| v.as_f64()).unwrap_or(150.0);
        let quality = settings.get("quality").and_then(|v| v.as_f64()).unwrap_or(85.0);
        let color_mode = settings
            .get("colorMode")
            .and_then(|v| v.as_str())
            .unwrap_or("color");
        let pages_spec = settings
            .get("pages")
            .and_then(|v| v.as_str())
            .unwrap_or("all")
            .to_string();

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, &input.filename, &input.data)?;

        let total_pages = qpdf_page_count(&in_path)?;
        let selected = parse_page_range(&pages_spec, total_pages)?;
        if selected.is_empty() {
            return Err(ToolError::invalid("Invalid page range format"));
        }

        let dir = ctx.scratch_dir.join("media");
        let extension = extension_for(format);
        let gs = std::env::var("GS_PATH").unwrap_or_else(|_| "gs".to_string());

        let mut rendered: Vec<(String, Vec<u8>)> = Vec::new();
        let mut pages_info: Vec<Value> = Vec::new();
        for page in &selected {
            let filename = format!("{base}-page-{page}.{extension}");
            let out_path = dir.join(&filename);
            let args = vec![
                "-dSAFER".to_string(),
                "-dBATCH".to_string(),
                "-dNOPAUSE".to_string(),
                "-dFirstPage=".to_string() + &page.to_string(),
                "-dLastPage=".to_string() + &page.to_string(),
                "-sDEVICE=png16m".to_string(),
                format!("-r{dpi}"),
                format!("-sOutputFile={}", out_path.to_string_lossy()),
                in_path.to_string_lossy().into_owned(),
            ];
            let output = Command::new(&gs)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .map_err(|err| {
                    if err.kind() == std::io::ErrorKind::NotFound {
                        ToolError::unsupported(
                            "ghostscript binary not found (set GS_PATH or install ghostscript)",
                        )
                    } else {
                        ToolError::failed(format!("ghostscript: {err}"))
                    }
                })?;
            if !output.status.success() {
                let detail = String::from_utf8_lossy(&output.stderr);
                return Err(ToolError::failed(format!(
                    "ghostscript failed: {}",
                    detail.lines().last().unwrap_or("").trim()
                )));
            }
            let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
            pages_info.push(json!({
                "page": page,
                "downloadUrl": format!("/api/v1/download/{}/{filename}", ctx.job_id),
                "size": data.len(),
            }));
            rendered.push((filename, data));
        }

        // L'archive contient toutes les pages rendues.
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buffer);
            let options = zip::write::FileOptions::<()>::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, data) in &rendered {
                zip.start_file(name.clone(), options)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                std::io::Write::write_all(&mut zip, data)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
            }
            zip.finish().map_err(|e| ToolError::failed(e.to_string()))?;
        }

        let zip_size = buffer.get_ref().len() as u64;
        let zip_filename = "pdf-pages.zip";
        let zip_url = format!("/api/v1/download/{}/{zip_filename}", ctx.job_id);
        let result = json!({
            "format": format,
            "pageCount": total_pages,
            "pages": pages_info,
            "selectedPages": selected,
            "zipUrl": zip_url,
            "zipSize": zip_size,
        });
        let _ = (quality, color_mode);

        Ok(ToolOutcome::File(ToolOutput {
            filename: zip_filename.to_string(),
            content_type: "application/zip".to_string(),
            data: buffer.into_inner(),
            warnings: Vec::new(),
            result,
            extra_files: rendered,
        }))
    }
}

/// Nombre de pages d'un PDF, via qpdf.
fn qpdf_page_count(path: &PathBuf) -> Result<u32, ToolError> {
    let output = Command::new(std::env::var("QPDF_PATH").unwrap_or_else(|_| "qpdf".to_string()))
        .arg("--show-npages")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                ToolError::unsupported("qpdf binary not found (set QPDF_PATH or install qpdf)")
            } else {
                ToolError::failed(format!("qpdf: {err}"))
            }
        })?;
    if !output.status.success() {
        return Err(ToolError::invalid("Invalid or corrupt PDF file"));
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u32>()
        .map_err(|_| ToolError::invalid("Invalid or corrupt PDF file"))
}

/// Etend une specification de pages ("all", "1-3", "2,5") en numeros.
fn parse_page_range(spec: &str, total: u32) -> Result<Vec<u32>, ToolError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        return Ok((1..=total).collect());
    }
    let mut pages: Vec<u32> = Vec::new();
    for segment in trimmed.split(',') {
        let segment = segment.trim();
        if segment.is_empty() {
            return Err(ToolError::invalid("Invalid page range format"));
        }
        if let Some((start, end)) = segment.split_once('-') {
            let start: u32 = start
                .trim()
                .parse()
                .map_err(|_| ToolError::invalid("Invalid page range format"))?;
            let end: u32 = end
                .trim()
                .parse()
                .map_err(|_| ToolError::invalid("Invalid page range format"))?;
            if start < 1 || end < 1 {
                return Err(ToolError::invalid("Page numbers must be positive"));
            }
            if start > end {
                return Err(ToolError::invalid("Invalid page range: start exceeds end"));
            }
            if end > total {
                return Err(ToolError::invalid(format!(
                    "Page(s) {end} out of range (document has {total} pages)"
                )));
            }
            for page in start..=end {
                pages.push(page);
            }
        } else {
            let page: u32 = segment
                .parse()
                .map_err(|_| ToolError::invalid("Invalid page range format"))?;
            if page < 1 {
                return Err(ToolError::invalid("Page numbers must be positive"));
            }
            if page > total {
                return Err(ToolError::invalid(format!(
                    "Page(s) {page} out of range (document has {total} pages)"
                )));
            }
            pages.push(page);
        }
    }
    pages.sort_unstable();
    pages.dedup();
    Ok(pages)
}

/// Outil svg-to-raster : rend un SVG en image.
pub struct SvgToRaster;

impl ToolHandler for SvgToRaster {
    fn id(&self) -> &'static str {
        "svg-to-raster"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::number_optional("width"),
            Field::number_optional("height"),
            Field {
                name: "dpi",
                kind: schema::FieldKind::Number {
                    min: Some(36.0),
                    max: Some(2400.0),
                    integer: false,
                    positive: false,
                    default: Some(300.0),
                },
                required: false,
            },
            Field {
                name: "quality",
                kind: schema::FieldKind::Number {
                    min: Some(1.0),
                    max: Some(100.0),
                    integer: false,
                    positive: false,
                    default: Some(90.0),
                },
                required: false,
            },
            Field::text("backgroundColor", Some("#00000000")),
            Field::enumeration(
                "outputFormat",
                &["png", "jpg", "webp", "avif", "tiff", "gif", "heif", "jxl"],
                Some("png"),
            ),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let dpi = settings.get("dpi").and_then(|v| v.as_f64()).unwrap_or(300.0);
        let quality = settings.get("quality").and_then(|v| v.as_f64()).unwrap_or(90.0);
        let width = settings.get("width").and_then(|v| v.as_f64());
        let height = settings.get("height").and_then(|v| v.as_f64());
        let format = settings
            .get("outputFormat")
            .and_then(|v| v.as_str())
            .unwrap_or("png");

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, &input.filename, &input.data)?;
        let dir = ctx.scratch_dir.join("media");
        let extension = extension_for(format);
        let out_path = dir.join(format!("{base}.{extension}"));

        let binary = magick_binary().ok_or_else(|| {
            ToolError::unsupported("ImageMagick is not installed (needed to render SVG)")
        })?;
        let mut command = Command::new(&binary);
        if binary == "magick" {
            command.arg("convert");
        }
        command.arg("-density");
        command.arg(dpi.to_string());
        if let Some(width) = width {
            command.arg("-resize");
            command.arg(format!("{width}x"));
        } else if let Some(height) = height {
            command.arg("-resize");
            command.arg(format!("x{height}"));
        }
        command.arg(&in_path);
        if matches!(format, "jpg" | "webp" | "avif") {
            command.arg("-quality");
            command.arg(quality.to_string());
        }
        command.arg(&out_path);
        let output = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| ToolError::failed(format!("ImageMagick: {e}")))?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            let cause = detail.lines().last().unwrap_or("").trim().to_string();
            // L'amont repond 422 quand la conversion SVG echoue.
            return Err(ToolError::unprocessable("SVG conversion failed", cause));
        }
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        file_output(&format!("{base}.{extension}"), content_type_for(format), data)
    }
}

/// Outil image-to-pdf : assemble des images en PDF.
pub struct ImageToPdf;

impl ToolHandler for ImageToPdf {
    fn id(&self) -> &'static str {
        "image-to-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("pageSize", &["A4", "Letter", "A3", "A5"], Some("A4")),
            Field::enumeration("orientation", &["portrait", "landscape"], Some("portrait")),
            Field {
                name: "margin",
                kind: schema::FieldKind::Number {
                    min: Some(0.0),
                    max: Some(500.0),
                    integer: false,
                    positive: false,
                    default: Some(20.0),
                },
                required: false,
            },
            Field::boolean("collate", true),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let page_size = settings.get("pageSize").and_then(|v| v.as_str()).unwrap_or("A4");
        let orientation = settings
            .get("orientation")
            .and_then(|v| v.as_str())
            .unwrap_or("portrait");
        let margin = settings.get("margin").and_then(|v| v.as_f64()).unwrap_or(20.0);

        // Taille de page en points, comme l'amont.
        let (mut page_width, mut page_height) = match page_size {
            "Letter" => (612.0, 792.0),
            "A3" => (841.89, 1190.55),
            "A5" => (419.53, 595.28),
            _ => (595.28, 841.89),
        };
        if orientation == "landscape" {
            std::mem::swap(&mut page_width, &mut page_height);
        }

        let mut pages: Vec<(String, Vec<u8>, u32, u32)> = Vec::new();
        for input in &ctx.inputs {
            let img = decode(&input.data)?;
            let (width, height) = (img.width(), img.height());
            // Les images sont encodees en JPEG pour l'inclusion dans le PDF.
            let mut encoded: Vec<u8> = Vec::new();
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                Cursor::new(&mut encoded),
                90,
            );
            encoder
                .encode_image(&img.to_rgb8())
                .map_err(|e| ToolError::failed(e.to_string()))?;
            pages.push((input.filename.clone(), encoded, width, height));
        }
        if pages.is_empty() {
            return Err(ToolError::invalid("At least one image is required"));
        }

        let pdf = build_pdf(&pages, page_width, page_height, margin);
        let base = base_name(&ctx.inputs[0].filename);
        let result = json!({ "pages": pages.len() });
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}.pdf"),
            content_type: "application/pdf".to_string(),
            data: pdf,
            warnings: Vec::new(),
            result,
            extra_files: Vec::new(),
        }))
    }
}

/// Assemble des images JPEG en un PDF (une page par image).
fn build_pdf(
    pages: &[(String, Vec<u8>, u32, u32)],
    page_width: f64,
    page_height: f64,
    margin: f64,
) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n");

    let mut objects: Vec<Vec<u8>> = Vec::new();
    // 1 : catalogue, 2 : pages, puis pour chaque page : la page et son image.
    let page_count = pages.len();
    let first_page_obj = 3;
    let kids: Vec<String> = (0..page_count)
        .map(|index| format!("{} 0 R", first_page_obj + index * 2))
        .collect();

    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_count
        )
        .into_bytes(),
    );

    for (index, (_, data, width, height)) in pages.iter().enumerate() {
        let page_obj = first_page_obj + index * 2;
        let image_obj = page_obj + 1;
        // L'image est ajustee a la page, en conservant le rapport.
        let max_width = (page_width - 2.0 * margin).max(1.0);
        let max_height = (page_height - 2.0 * margin).max(1.0);
        let ratio = (*width as f64 / *height as f64).max(0.0001);
        let mut draw_width = max_width;
        let mut draw_height = draw_width / ratio;
        if draw_height > max_height {
            draw_height = max_height;
            draw_width = draw_height * ratio;
        }
        let draw_x = (page_width - draw_width) / 2.0;
        let draw_y = (page_height - draw_height) / 2.0;

        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_width:.2} {page_height:.2}]                  /Resources << /XObject << /Im0 {image_obj} 0 R >> >>                  /Contents {} 0 R >>",
                page_obj + 2
            )
            .into_bytes(),
        );
        objects.push(
            format!(
                "<< /Type /XObject /Subtype /Image /Width {width} /Height {height}                  /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>
                 stream
",
                data.len()
            )
            .into_bytes(),
        );
        objects.push(data.clone());
        objects.push(b"
endstream".to_vec());

        // Flux de contenu : placement de l'image.
        let content = format!(
            "q
{draw_width:.2} 0 0 {draw_height:.2} {draw_x:.2} {draw_y:.2} cm
/Im0 Do
Q
"
        );
        objects.push(
            format!(
                "<< /Length {} >>
stream
{content}endstream",
                content.len()
            )
            .into_bytes(),
        );
    }

    let mut offsets: Vec<usize> = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj
", index + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"
endobj
");
    }

    let xref_offset = out.len();
    out.extend_from_slice(format!("xref
0 {}
", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f 
");
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n 
").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer
<< /Size {} /Root 1 0 R >>
startxref
{}
%%EOF
",
            objects.len() + 1,
            xref_offset
        )
        .as_bytes(),
    );
    out
}

/// Format de l'image d'entree (detecte par les en-tetes).
pub fn detect_format(data: &[u8]) -> ImageFormat {
    ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.format())
        .unwrap_or(ImageFormat::Png)
}

/// Extension et type MIME d'un format.
pub fn format_parts(format: ImageFormat) -> (&'static str, &'static str) {
    match format {
        ImageFormat::Png => ("png", "image/png"),
        ImageFormat::Jpeg => ("jpg", "image/jpeg"),
        ImageFormat::WebP => ("webp", "image/webp"),
        ImageFormat::Tiff => ("tiff", "image/tiff"),
        ImageFormat::Gif => ("gif", "image/gif"),
        ImageFormat::Bmp => ("bmp", "image/bmp"),
        _ => ("bin", "application/octet-stream"),
    }
}

/// Remplace l'extension d'un nom de fichier.
pub fn replace_extension(filename: &str, extension: &str) -> String {
    let stem = filename
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| filename.to_string());
    format!("{stem}.{extension}")
}
