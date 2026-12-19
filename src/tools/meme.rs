//! Generateur de memes : texte pose sur une image.
//!
//! L'amont compose un SVG (le texte converti en contours) sur l'image avec
//! sharp. Le port mesure le texte avec ImageMagick, dessine chaque ligne
//! avec le contour de la meme police, puis compose le resultat.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Dossier des polices dans l'image.
const FONT_DIR: &str = "/usr/share/fonts/truetype/snapotter";
/// Dossier des modeles de memes dans l'image.
const TEMPLATE_DIR: &str = "/usr/local/share/snapotter/meme-templates";

/// Police de chaque famille proposee par l'amont.
const FONTS: [(&str, &str); 7] = [
    ("anton", "Anton-Regular.ttf"),
    ("arial-black", "ArchivoBlack-Regular.ttf"),
    ("comic-sans", "ComicNeue-Bold.ttf"),
    ("montserrat", "Montserrat-Black.ttf"),
    ("bebas-neue", "BebasNeue-Regular.ttf"),
    ("permanent-marker", "PermanentMarker-Regular.ttf"),
    ("roboto", "Roboto-Black.ttf"),
];

/// Boite de texte : position et taille en pourcentage de l'image.
struct Box {
    id: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// Dispositions pretes a l'emploi (en pourcentage).
fn layout(layout: &str) -> Vec<Box> {
    let box_ = |id: &str, x: f64, y: f64, width: f64, height: f64| Box {
        id: id.to_string(),
        x,
        y,
        width,
        height,
    };
    match layout {
        "top-only" => vec![box_("top", 5.0, 2.0, 90.0, 25.0)],
        "bottom-only" => vec![box_("bottom", 5.0, 75.0, 90.0, 23.0)],
        "center" => vec![box_("center", 10.0, 35.0, 80.0, 30.0)],
        "side-by-side" => vec![
            box_("left", 2.0, 35.0, 46.0, 30.0),
            box_("right", 52.0, 35.0, 46.0, 30.0),
        ],
        _ => vec![
            box_("top", 5.0, 2.0, 90.0, 20.0),
            box_("bottom", 5.0, 78.0, 90.0, 20.0),
        ],
    }
}

/// Mesure la largeur d'un texte pour une police et une taille.
fn measure(font: &str, size: u32, text: &str) -> f64 {
    let binary = match super::image_ops2::magick_binary() {
        Some(binary) => binary,
        None => return text.len() as f64 * size as f64 * 0.5,
    };
    let mut command = Command::new(&binary);
    if binary == "magick" {
        command.arg("convert");
    }
    command
        .arg("-background")
        .arg("none")
        .arg("-font")
        .arg(font)
        .arg("-pointsize")
        .arg(size.to_string())
        .arg(format!("label:{text}"))
        .arg("-format")
        .arg("%w")
        .arg("info:");
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(output) => String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<f64>()
            .unwrap_or(0.0),
        Err(_) => text.len() as f64 * size as f64 * 0.5,
    }
}

/// Repartit un texte en lignes qui tiennent dans une largeur.
fn wrap(font: &str, size: u32, text: &str, max_width: f64) -> Vec<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in words {
        let candidate = if current.is_empty() {
            word.to_string()
        } else {
            format!("{current} {word}")
        };
        if measure(font, size, &candidate) <= max_width || current.is_empty() {
            current = candidate;
        } else {
            lines.push(current);
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Outil meme-generator : pose du texte sur une image.
pub struct MemeGenerator;

impl ToolHandler for MemeGenerator {
    fn id(&self) -> &'static str {
        "meme-generator"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text("templateId", None),
            Field::enumeration(
                "textLayout",
                &["top-bottom", "top-only", "bottom-only", "center", "side-by-side"],
                Some("top-bottom"),
            ),
            Field::text("fontFamily", Some("anton")),
            // La taille de police est facultative : l amont calcule une
            // taille adaptee quand elle est absente.
            Field::number_bounded_optional("fontSize", 8.0, 200.0),
            Field::hex_color("textColor", "#ffffff"),
            Field::hex_color("strokeColor", "#000000"),
            Field::enumeration("textAlign", &["left", "center", "right"], Some("center")),
            Field::boolean("allCaps", true),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let template_id = settings
            .get("templateId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let layout_name = settings
            .get("textLayout")
            .and_then(|v| v.as_str())
            .unwrap_or("top-bottom")
            .to_string();
        let font_family = settings
            .get("fontFamily")
            .and_then(|v| v.as_str())
            .unwrap_or("anton")
            .to_string();
        let forced_size = settings.get("fontSize").and_then(|v| v.as_f64());
        let text_color = settings
            .get("textColor")
            .and_then(|v| v.as_str())
            .unwrap_or("#ffffff")
            .to_string();
        let stroke_color = settings
            .get("strokeColor")
            .and_then(|v| v.as_str())
            .unwrap_or("#000000")
            .to_string();
        let align = settings
            .get("textAlign")
            .and_then(|v| v.as_str())
            .unwrap_or("center")
            .to_string();
        let all_caps = settings.get("allCaps").and_then(|v| v.as_bool()).unwrap_or(true);

        // Le texte fourni par l'utilisateur, par identifiant de boite.
        let mut texts: Vec<(String, String)> = Vec::new();
        if let Some(list) = ctx.settings.get("textBoxes").and_then(|v| v.as_array()) {
            for item in list {
                if let (Some(id), Some(text)) = (
                    item.get("id").and_then(|v| v.as_str()),
                    item.get("text").and_then(|v| v.as_str()),
                ) {
                    texts.push((id.to_string(), text.to_string()));
                }
            }
        }

        // Source de l'image : un fichier envoye, ou un modele.
        let (image_bytes, image_name, boxes) = if let Some(input) = ctx.inputs.first() {
            let boxes = if template_id.is_empty() {
                layout(&layout_name)
            } else {
                template_boxes(&template_id)?
            };
            (input.data.clone(), input.filename.clone(), boxes)
        } else if !template_id.is_empty() {
            let (bytes, name, boxes) = template_image(&template_id)?;
            (bytes, name, boxes)
        } else {
            return Err(ToolError::invalid(
                "Either templateId or an image file is required",
            ));
        };

        let image = super::image_ops2::decode(&image_bytes)?;
        let (width, height) = (image.width() as f64, image.height() as f64);

        let font_name = FONTS
            .iter()
            .find(|(name, _)| *name == font_family)
            .map(|(_, file)| file.to_string())
            .unwrap_or_else(|| "Anton-Regular.ttf".to_string());
        let font_path = PathBuf::from(FONT_DIR).join(&font_name);

        // Un dessin par boite de texte.
        let mut draws: Vec<Vec<String>> = Vec::new();
        for box_ in &boxes {
            let raw = texts
                .iter()
                .find(|(id, _)| *id == box_.id)
                .map(|(_, text)| text.clone())
                .unwrap_or_default();
            if raw.trim().is_empty() {
                continue;
            }
            let text = if all_caps { raw.to_uppercase() } else { raw };
            let left = box_.x / 100.0 * width;
            let top = box_.y / 100.0 * height;
            let box_width = box_.width / 100.0 * width;
            let box_height = box_.height / 100.0 * height;
            let padding = (box_width * 0.05).round().max(8.0);
            let inner_width = (box_width - 2.0 * padding).max(1.0);
            let inner_height = (box_height - 2.0 * padding).max(1.0);

            // Taille de police : recherche dichotomique, comme l'amont.
            let size = match forced_size {
                Some(value) => value.round().max(8.0) as u32,
                None => {
                    let maximum = ((inner_height / 5.0).floor() as u32)
                        .min((inner_width / 8.0).floor() as u32)
                        .min(200)
                        .max(8);
                    let mut low = 8u32;
                    let mut high = maximum;
                    let mut best = 8u32;
                    while low <= high {
                        let middle = (low + high) / 2;
                        let lines = wrap(&font_path.to_string_lossy(), middle, &text, inner_width);
                        if lines.is_empty() {
                            break;
                        }
                        let fits = lines.len() as f64 * middle as f64 * 1.2 <= inner_height
                            && lines
                                .iter()
                                .map(|line| {
                                    measure(&font_path.to_string_lossy(), middle, line)
                                })
                                .fold(0.0f64, f64::max)
                                <= inner_width;
                        if fits {
                            best = middle;
                            low = middle + 1;
                        } else {
                            high = middle.saturating_sub(1);
                        }
                    }
                    best
                }
            };

            let lines = wrap(&font_path.to_string_lossy(), size, &text, inner_width);
            if lines.is_empty() {
                continue;
            }
            let total_height = lines.len() as f64 * size as f64 * 1.2;
            let baseline = top + padding + (inner_height - total_height) / 2.0 + size as f64 * 0.85;
            for (index, line) in lines.iter().enumerate() {
                let line_width = measure(&font_path.to_string_lossy(), size, line);
                let x = match align.as_str() {
                    "left" => left + padding,
                    "right" => left + padding + inner_width - line_width,
                    _ => left + padding + (inner_width - line_width) / 2.0,
                };
                let y = baseline + index as f64 * size as f64 * 1.2;
                let stroke_width = ((size as f64 * 0.04).round() as u32).max(1);
                let escaped = line.replace('\'', "\\'").replace('%', "%%");
                let mut draw: Vec<String> = Vec::new();
                draw.push("-fill".to_string());
                draw.push(text_color.clone());
                draw.push("-stroke".to_string());
                draw.push(stroke_color.clone());
                draw.push("-strokewidth".to_string());
                draw.push(stroke_width.to_string());
                draw.push("-draw".to_string());
                draw.push(format!("text {x},{y} '{escaped}'"));
                draws.push(draw);
            }
        }

        // Composition : le texte est dessine sur l'image.
        let binary = super::image_ops2::magick_binary().ok_or_else(|| {
            super::procs::missing("ImageMagick", "to draw the meme text")
        })?;
        let dir = super::procs::workdir(ctx, "meme");
        let in_path = dir.join("in.png");
        let out_path = dir.join("out.png");
        let mut buffer = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut buffer), image::ImageFormat::Png)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        std::fs::write(&in_path, &buffer).map_err(|e| ToolError::failed(e.to_string()))?;

        let mut command = Command::new(&binary);
        if binary == "magick" {
            command.arg("convert");
        }
        command.arg(&in_path);
        command.arg("-font");
        command.arg(&font_path);
        command.arg("-pointsize");
        command.arg("0");
        for draw in &draws {
            command.args(draw);
        }
        command.arg(&out_path);
        let output = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| ToolError::failed(format!("ImageMagick: {e}")))?;
        let data = std::fs::read(&out_path).ok();
        if !output.status.success() || data.is_none() {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(ToolError::unprocessable(
                "Processing failed",
                detail.lines().last().unwrap_or("").trim(),
            ));
        }
        let data = data.unwrap_or_default();

        // Format de sortie : celui de l'image source.
        let format = super::image_ops2::detect_format(&image_bytes);
        let (encoded, extension, content_type) = match format {
            image::ImageFormat::Jpeg => (image::ImageFormat::Jpeg, "jpg", "image/jpeg"),
            image::ImageFormat::Png => (image::ImageFormat::Png, "png", "image/png"),
            image::ImageFormat::WebP => (image::ImageFormat::WebP, "webp", "image/webp"),
            image::ImageFormat::Gif => (image::ImageFormat::Gif, "gif", "image/gif"),
            _ => (image::ImageFormat::Png, "png", "image/png"),
        };
        let name = super::image_ops2::base_name_pub(&image_name);
        let out = super::image_ops2::encode(
            &image::DynamicImage::ImageRgba8(
                image::load_from_memory(&data)
                    .map_err(|e| ToolError::failed(e.to_string()))?
                    .to_rgba8(),
            ),
            encoded,
            Some(95),
        )?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{name}.{extension}"),
            content_type: content_type.to_string(),
            data: out,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Boites de texte d'un modele de meme.
fn template_boxes(template_id: &str) -> Result<Vec<Box>, ToolError> {
    let (bytes, _, _) = template_image(template_id)?;
    let manifest: Value = serde_json::from_slice(&bytes)
        .map_err(|e| ToolError::invalid(format!("Template not found: {template_id}")))?;
    let templates = manifest
        .get("templates")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ToolError::invalid(format!("Template not found: {template_id}")))?;
    let template = templates
        .iter()
        .find(|t| t.get("id").and_then(|v| v.as_str()) == Some(template_id))
        .ok_or_else(|| ToolError::invalid(format!("Template not found: {template_id}")))?;
    let boxes = template
        .get("textBoxes")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|item| {
                    Some(Box {
                        id: item.get("id")?.as_str()?.to_string(),
                        x: item.get("x")?.as_f64()?,
                        y: item.get("y")?.as_f64()?,
                        width: item.get("width")?.as_f64()?,
                        height: item.get("height")?.as_f64()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(boxes)
}

/// Image d'un modele de meme (et son manifeste).
fn template_image(template_id: &str) -> Result<(Vec<u8>, String, Vec<Box>), ToolError> {
    let manifest_path = PathBuf::from(TEMPLATE_DIR).join("meme-templates.json");
    let manifest = std::fs::read(&manifest_path)
        .map_err(|_| ToolError::invalid(format!("Template not found: {template_id}")))?;
    let parsed: Value = serde_json::from_slice(&manifest)
        .map_err(|_| ToolError::invalid(format!("Template not found: {template_id}")))?;
    let templates = parsed
        .get("templates")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ToolError::invalid(format!("Template not found: {template_id}")))?;
    let template = templates
        .iter()
        .find(|t| t.get("id").and_then(|v| v.as_str()) == Some(template_id))
        .ok_or_else(|| ToolError::invalid(format!("Template not found: {template_id}")))?;
    let filename = template
        .get("filename")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::invalid(format!("Template not found: {template_id}")))?;
    let path = PathBuf::from(TEMPLATE_DIR).join("full").join(filename);
    let bytes = std::fs::read(&path).map_err(|_| {
        ToolError::invalid(format!("Template image not found: {filename}"))
    })?;
    Ok((bytes, format!("meme-{template_id}.png"), Vec::new()))
}

/// Message de resultat pour les usages hors outil.
pub fn meme_payload(value: Value) -> Value {
    json!({ "value": value })
}
