//! Outils restants : metadonnees EXIF, presentations, EPUB, stabilisation
//! video et couture d'images.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use image::imageops::FilterType;
use image::{DynamicImage, Rgba, RgbaImage};
use serde_json::Value;

use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Le nom de base du fichier d'entree.
fn base_of(filename: &str) -> String {
    filename
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| filename.to_string())
}

/// Sortie : un fichier produit.
fn file_output(filename: &str, content_type: &str, path: &Path) -> Result<ToolOutcome, ToolError> {
    let data = std::fs::read(path).map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: content_type.to_string(),
        data,
        warnings: Vec::new(),
        result: Value::Null,
        extra_files: Vec::new(),
    }))
}

/// Nettoie une valeur de metadonnee : pas de retour a la ligne, pas de
/// guillemets.
fn clean_metadata(value: &str) -> String {
    value.replace(['\r', '\n'], " ").replace('"', "'").trim().to_string()
}

// ── edit-metadata ─────────────────────────────────────────────────

/// Outil edit-metadata : ecrit ou retire les metadonnees EXIF d'une image.
pub struct EditMetadata;

impl ToolHandler for EditMetadata {
    fn id(&self) -> &'static str {
        "edit-metadata"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text("title", None),
            Field::text("author", None),
            Field::text("artist", None),
            Field::text("copyright", None),
            Field::text("imageDescription", None),
            Field::text("software", None),
            Field::text("dateTime", None),
            Field::text("dateTimeOriginal", None),
            Field::boolean("clearGps", false),
            Field::boolean("iptcTitle", false),
            Field::boolean("iptcHeadline", false),
            Field::boolean("iptcCity", false),
            Field::boolean("iptcState", false),
            Field::text("setAllDates", None),
            Field::number_optional("gpsLatitude"),
            Field::number_optional("gpsLongitude"),
            Field::number_optional("gpsAltitude"),
            Field::text("keywords", None),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let text = |name: &str| -> Option<String> {
            settings
                .get(name)
                .and_then(|v| v.as_str())
                .map(|value| clean_metadata(value))
                .filter(|value| !value.is_empty())
        };
        let flag = |name: &str| {
            settings
                .get(name)
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        };
        let number = |name: &str| -> Option<f64> {
            settings.get(name).and_then(|v| v.as_f64())
        };

        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let out_path = ctx.scratch_dir.join(format!("{base}_metadata"));
        std::fs::copy(&in_path, &out_path).map_err(|e| ToolError::failed(e.to_string()))?;

        let mut args: Vec<String> = Vec::new();
        if let Some(artist) = text("artist").or_else(|| text("author")) {
            args.push(format!("-Artist={artist}"));
        }
        if let Some(copyright) = text("copyright") {
            args.push(format!("-Copyright={copyright}"));
        }
        if let Some(description) = text("imageDescription") {
            args.push(format!("-ImageDescription={description}"));
        }
        if let Some(software) = text("software") {
            args.push(format!("-Software={software}"));
        }
        if let Some(title) = text("title") {
            args.push(format!("-XMP:Title={title}"));
        }
        if let Some(date) = text("dateTime") {
            args.push(format!("-ModifyDate={date}"));
        }
        if let Some(date) = text("dateTimeOriginal") {
            args.push(format!("-DateTimeOriginal={date}"));
        }
        if let Some(dates) = text("setAllDates") {
            args.push(format!("-AllDates={dates}"));
        }
        if flag("clearGps") {
            args.push("-gps:all=".to_string());
        }
        if let Some(latitude) = number("gpsLatitude") {
            args.push(format!("-GPSLatitude={}", latitude.abs()));
            args.push(format!(
                "-GPSLatitudeRef={}",
                if latitude >= 0.0 { "N" } else { "S" }
            ));
        }
        if let Some(longitude) = number("gpsLongitude") {
            args.push(format!("-GPSLongitude={}", longitude.abs()));
            args.push(format!(
                "-GPSLongitudeRef={}",
                if longitude >= 0.0 { "E" } else { "W" }
            ));
        }
        if let Some(altitude) = number("gpsAltitude") {
            args.push(format!("-GPSAltitude={}", altitude.abs()));
            args.push(format!(
                "-GPSAltitudeRef={}",
                if altitude >= 0.0 {
                    "Above Sea Level"
                } else {
                    "Below Sea Level"
                }
            ));
        }
        if let Some(keywords) = text("keywords") {
            let list: Vec<String> = keywords
                .split(',')
                .map(|part| clean_metadata(part))
                .filter(|part| !part.is_empty())
                .collect();
            if list.is_empty() {
                args.push("-IPTC:Keywords=".to_string());
                args.push("-XMP:Subject=".to_string());
            } else {
                for keyword in list {
                    args.push(format!("-IPTC:Keywords+={keyword}"));
                    args.push(format!("-XMP:Subject+={keyword}"));
                }
            }
        }
        if flag("iptcTitle") {
            args.push("-IPTC:ObjectName=".to_string());
        }
        if flag("iptcHeadline") {
            args.push("-IPTC:Headline=".to_string());
        }
        if flag("iptcCity") {
            args.push("-IPTC:City=".to_string());
        }
        if flag("iptcState") {
            args.push("-IPTC:Province-State=".to_string());
        }
        if args.is_empty() {
            // Rien a changer : le fichier est rendu tel quel.
            let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
            return Ok(ToolOutcome::File(ToolOutput {
                filename: input.filename.clone(),
                content_type: super::image_ops2::format_parts(
                    super::image_ops2::detect_format(&input.data),
                )
                .1
                .to_string(),
                data,
                warnings: Vec::new(),
                result: Value::Null,
                extra_files: Vec::new(),
            }));
        }
        args.push(out_path.to_string_lossy().into_owned());
        let output = Command::new("exiftool")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    ToolError::unsupported(
                        "exiftool binary not found (set EXIFTOOL_PATH or install libimage-exiftool-perl)",
                    )
                } else {
                    ToolError::failed(format!("spawn exiftool: {err}"))
                }
            })?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(ToolError::failed(format!(
                "exiftool failed: {}",
                detail.lines().last().unwrap_or("").trim()
            )));
        }
        let extension = input
            .filename
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_lowercase())
            .unwrap_or_else(|| "jpg".to_string());
        let content_type = match extension.as_str() {
            "png" => "image/png",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "tif" | "tiff" => "image/tiff",
            _ => "image/jpeg",
        };
        file_output(
            &format!("{base}_metadata.{extension}"),
            content_type,
            &out_path,
        )
    }
}

// ── convert-presentation ───────────────────────────────────────────

/// Outil convert-presentation : convertit une presentation.
pub struct ConvertPresentation;

impl ToolHandler for ConvertPresentation {
    fn id(&self) -> &'static str {
        "convert-presentation"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration("format", &["pptx", "odp"], None)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::invalid_at("format", "Required"))?
            .to_string();
        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let out_dir = ctx.scratch_dir.join("media");
        std::fs::create_dir_all(&out_dir).map_err(|e| ToolError::failed(e.to_string()))?;
        let produced =
            super::doc_tools::convert_with_libreoffice(&in_path, &out_dir, &format, &format)?;
        let content_type = match format.as_str() {
            "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            _ => "application/vnd.oasis.opendocument.presentation",
        };
        file_output(&format!("{base}.{format}"), content_type, &produced)
    }
}

// ── to-epub / epub-convert ────────────────────────────────────────

/// Outil to-epub : transforme un document en EPUB.
pub struct ToEpub;

impl ToolHandler for ToEpub {
    fn id(&self) -> &'static str {
        "to-epub"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        schema::validate(&ctx.settings, &[])?;
        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let out_path = ctx.scratch_dir.join(format!("{base}.epub"));
        super::doc_tools::convert_with_pandoc(&in_path, &out_path, &[])?;
        file_output(&format!("{base}.epub"), "application/epub+zip", &out_path)
    }
}

/// Outil epub-convert : transforme un EPUB en autre chose.
pub struct EpubConvert;

impl ToolHandler for EpubConvert {
    fn id(&self) -> &'static str {
        "epub-convert"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration("format", &["pdf", "docx", "html", "md"], None)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::invalid_at("format", "Required"))?
            .to_string();
        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;

        // L'EPUB porte ses propres ressources (couverture, images, CSS) :
        // pandoc les inline en URI de donnees.
        let self_contained = vec!["--embed-resources".to_string(), "--standalone".to_string()];
        if format == "pdf" {
            // PDF : l'EPUB devient du HTML, puis le HTML devient le PDF.
            let html_path = ctx.scratch_dir.join(format!("{base}.html"));
            super::doc_tools::convert_with_pandoc(&in_path, &html_path, &self_contained)?;
            let out_dir = ctx.scratch_dir.join("media");
            std::fs::create_dir_all(&out_dir).map_err(|e| ToolError::failed(e.to_string()))?;
            let produced = super::doc_tools::convert_with_libreoffice(&html_path, &out_dir, "pdf", "pdf")?;
            return file_output(&format!("{base}.pdf"), "application/pdf", &produced);
        }
        let out_path = ctx.scratch_dir.join(format!("{base}.{format}"));
        let extra = if format == "html" {
            self_contained.clone()
        } else {
            Vec::new()
        };
        super::doc_tools::convert_with_pandoc(&in_path, &out_path, &extra)?;
        let content_type = match format.as_str() {
            "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "html" => "text/html",
            "md" => "text/markdown",
            _ => "application/octet-stream",
        };
        file_output(&format!("{base}.{format}"), content_type, &out_path)
    }
}

// ── stabilize-video ────────────────────────────────────────────────

/// Outil stabilize-video : stabilise une video (vidstab).
pub struct StabilizeVideo;

impl ToolHandler for StabilizeVideo {
    fn id(&self) -> &'static str {
        "stabilize-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field {
            name: "smoothing",
            kind: FieldKind::Number {
                min: Some(5.0),
                max: Some(60.0),
                integer: true,
                positive: false,
                default: Some(15.0),
            },
            required: false,
        }];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let smoothing = settings
            .get("smoothing")
            .and_then(|v| v.as_f64())
            .unwrap_or(15.0) as i64;

        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let extension = input
            .filename
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_lowercase())
            .unwrap_or_else(|| "mp4".to_string());
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let transforms = ctx.scratch_dir.join("transforms.trf");
        // Premiere passe : la detection des mouvements.
        run_ffmpeg(&[
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-an".to_string(),
            "-vf".to_string(),
            format!("vidstabdetect=result={}", transforms.to_string_lossy()),
            "-f".to_string(),
            "null".to_string(),
            "-".to_string(),
        ])?;
        let out_name = format!("{base}_stabilized.{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        std::fs::create_dir_all(ctx.scratch_dir.join("media"))
            .map_err(|e| ToolError::failed(e.to_string()))?;
        // Seconde passe : la correction.
        run_ffmpeg(&[
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            format!(
                "copy,vidstabtransform=input={}:smoothing={smoothing}",
                transforms.to_string_lossy()
            ),
            out_path.to_string_lossy().into_owned(),
        ])?;
        let content_type = super::media_ops::video_content_type(&format!(".{extension}"));
        file_output(&out_name, content_type, &out_path)
    }
}

/// Execute ffmpeg.
fn run_ffmpeg(args: &[String]) -> Result<(), ToolError> {
    let output = Command::new("ffmpeg")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| ToolError::failed(format!("spawn ffmpeg: {err}")))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(ToolError::failed(format!(
            "ffmpeg failed: {}",
            detail.lines().last().unwrap_or("").trim()
        )));
    }
    Ok(())
}

// ── stitch ────────────────────────────────────────────────────────

/// Outil stitch : assemble des images en une seule.
pub struct Stitch;

impl ToolHandler for Stitch {
    fn id(&self) -> &'static str {
        "stitch"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "direction",
                &["horizontal", "vertical", "grid"],
                Some("horizontal"),
            ),
            Field {
                name: "gridColumns",
                kind: FieldKind::Number {
                    min: Some(2.0),
                    max: Some(100.0),
                    integer: true,
                    positive: false,
                    default: Some(2.0),
                },
                required: false,
            },
            Field::enumeration(
                "resizeMode",
                &["fit", "original", "stretch", "crop"],
                Some("fit"),
            ),
            Field::enumeration("alignment", &["start", "center", "end"], Some("center")),
            bounded_number("gap", 0.0, 1000.0, 0.0),
            bounded_number("border", 0.0, 500.0, 0.0),
            bounded_number("cornerRadius", 0.0, 500.0, 0.0),
            Field::hex_color("backgroundColor", "#FFFFFF"),
            Field::enumeration("format", &["png", "jpeg", "webp", "avif", "jxl"], Some("png")),
            bounded_number("quality", 1.0, 100.0, 90.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let direction = settings
            .get("direction")
            .and_then(|v| v.as_str())
            .unwrap_or("horizontal")
            .to_string();
        let grid_columns = settings
            .get("gridColumns")
            .and_then(|v| v.as_f64())
            .unwrap_or(2.0)
            .max(2.0) as u32;
        let resize_mode = settings
            .get("resizeMode")
            .and_then(|v| v.as_str())
            .unwrap_or("fit")
            .to_string();
        let alignment = settings
            .get("alignment")
            .and_then(|v| v.as_str())
            .unwrap_or("center")
            .to_string();
        let gap = settings.get("gap").and_then(|v| v.as_f64()).unwrap_or(0.0) as u32;
        let border = settings
            .get("border")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u32;
        let background = settings
            .get("backgroundColor")
            .and_then(|v| v.as_str())
            .unwrap_or("#FFFFFF")
            .to_string();
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or("png")
            .to_string();

        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid(
                "At least 2 images are required for stitching",
            ));
        }
        let images: Vec<DynamicImage> = ctx
            .inputs
            .iter()
            .map(|input| super::image_ops2::decode(&input.data))
            .collect::<Result<Vec<DynamicImage>, ToolError>>()?;

        // La taille de la case vient de la plus grande image.
        let cell_width = images.iter().map(|image| image.width()).max().unwrap_or(1);
        let cell_height = images.iter().map(|image| image.height()).max().unwrap_or(1);
        let (columns, rows) = match direction.as_str() {
            "vertical" => (1, images.len() as u32),
            "grid" => {
                let columns = grid_columns.min(images.len() as u32);
                (columns, (images.len() as u32).div_ceil(columns))
            }
            _ => (images.len() as u32, 1),
        };

        let gap_total = gap * (columns.saturating_sub(1));
        let border_total = border * 2;
        let canvas_width = columns * cell_width + gap_total + border_total;
        let canvas_height = rows * cell_height + gap * (rows.saturating_sub(1)) + border_total;
        let (r, g, b) = super::image_extra2::hex_to_rgb(&background);
        let mut canvas = RgbaImage::from_pixel(canvas_width, canvas_height, Rgba([r, g, b, 255]));

        for (index, image) in images.iter().enumerate() {
            let column = index as u32 % columns;
            let row = index as u32 / columns;
            let cell = match resize_mode.as_str() {
                "stretch" => image.resize_exact(cell_width, cell_height, FilterType::Triangle),
                "crop" => {
                    let scaled = image.resize_to_fill(cell_width, cell_height, FilterType::Triangle);
                    scaled
                }
                _ => {
                    // « fit » : l'image est ramenee dans la case sans la
                    // deformer.
                    let scale = (cell_width as f64 / image.width() as f64)
                        .min(cell_height as f64 / image.height() as f64);
                    let width = ((image.width() as f64) * scale).round().max(1.0) as u32;
                    let height = ((image.height() as f64) * scale).round().max(1.0) as u32;
                    image.resize_exact(width, height, FilterType::Triangle)
                }
            };
            let cell = cell.to_rgba8();
            let (cell_width_actual, cell_height_actual) = (cell.width(), cell.height());
            let offset_x = match alignment.as_str() {
                "start" => 0,
                "end" => cell_width.saturating_sub(cell_width_actual),
                _ => (cell_width.saturating_sub(cell_width_actual)) / 2,
            };
            let offset_y = match alignment.as_str() {
                "start" => 0,
                "end" => cell_height.saturating_sub(cell_height_actual),
                _ => (cell_height.saturating_sub(cell_height_actual)) / 2,
            };
            let left = border + column * (cell_width + gap) + offset_x;
            let top = border + row * (cell_height + gap) + offset_y;
            image::imageops::replace(&mut canvas, &cell, i64::from(left), i64::from(top));
        }

        let (target, extension, content_type) = match format.as_str() {
            "jpeg" => (image::ImageFormat::Jpeg, "jpg", "image/jpeg"),
            "webp" => (image::ImageFormat::WebP, "webp", "image/webp"),
            _ => (image::ImageFormat::Png, "png", "image/png"),
        };
        let base = base_of(&ctx.inputs[0].filename);
        let out_path = ctx.scratch_dir.join("media").join(format!("{base}_stitched.{extension}"));
        std::fs::create_dir_all(ctx.scratch_dir.join("media"))
            .map_err(|e| ToolError::failed(e.to_string()))?;
        let mut data = Vec::new();
        DynamicImage::ImageRgba8(canvas)
            .write_to(&mut std::io::Cursor::new(&mut data), target)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}_stitched.{extension}"),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Champ numerique borne avec valeur par defaut.
fn bounded_number(name: &'static str, min: f64, max: f64, default: f64) -> Field {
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

/// Le chemin du binaire ffmpeg, pour les sous-processus.
#[allow(dead_code)]
fn ffmpeg_path() -> PathBuf {
    PathBuf::from("ffmpeg")
}
