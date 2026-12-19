//! Outils fichiers et archives : creation et extraction de ZIP, fusion de
//! fichiers texte.
//!
//! Les limites de securite de l'amont sont reprises : nombre d'entrees, taille
//! par entree, taille totale et rapport de compression, plus le refus des
//! chemins qui sortent de l'archive (zip slip).

use std::io::{Cursor, Read, Write};

use serde_json::{json, Value};

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Nombre maximum d'entrees dans une archive.
const MAX_ENTRIES: usize = 1000;
/// Taille maximale d'une entree (200 Mio).
const MAX_ENTRY_SIZE: u64 = 200 * 1024 * 1024;
/// Taille totale maximale decompressee (500 Mio).
const MAX_TOTAL_SIZE: u64 = 500 * 1024 * 1024;
/// Rapport maximum entre taille compressee et taille decompressee.
const MAX_RATIO: u64 = 100;

/// Rend le fichier produit par un outil.
fn file_output(
    filename: &str,
    content_type: &str,
    data: Vec<u8>,
    result: Value,
) -> Result<ToolOutcome, ToolError> {
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: content_type.to_string(),
        data,
        warnings: Vec::new(),
            extra_files: Vec::new(),
        result,
    }))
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

/// Outil create-zip : archive plusieurs fichiers.
pub struct CreateZip;

impl ToolHandler for CreateZip {
    fn id(&self) -> &'static str {
        "create-zip"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid("Zipping needs at least two files"));
        }
        // Les noms sont dedoublonnes : base-1.ext, base-2.ext...
        let mut used: Vec<String> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for input in &ctx.inputs {
            let ext = extension_of(&input.filename);
            let stem = base_name(&input.filename);
            let mut name = input.filename.clone();
            let mut counter = 1usize;
            while used.iter().any(|u| u.eq_ignore_ascii_case(&name)) {
                name = format!("{stem}-{counter}{ext}");
                counter += 1;
            }
            used.push(name.to_lowercase());
            names.push(name);
        }

        let mut buffer = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buffer);
            let options = zip::write::FileOptions::<()>::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (index, input) in ctx.inputs.iter().enumerate() {
                zip.start_file(names[index].clone(), options)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                zip.write_all(&input.data)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
            }
            zip.finish().map_err(|e| ToolError::failed(e.to_string()))?;
        }
        file_output(
            "archive.zip",
            "application/zip",
            buffer.into_inner(),
            Value::Null,
        )
    }
}

/// Outil extract-zip : extrait une archive.
pub struct ExtractZip;

impl ToolHandler for ExtractZip {
    fn id(&self) -> &'static str {
        "extract-zip"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let mut archive = zip::ZipArchive::new(Cursor::new(&input.data))
            .map_err(|e| ToolError::invalid(format!("Cannot open ZIP: {e}")))?;

        if archive.len() > MAX_ENTRIES {
            return Err(ToolError::invalid(format!(
                "Archive has too many entries (max {MAX_ENTRIES})"
            )));
        }

        let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
        let mut total: u64 = 0;
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|e| ToolError::invalid(format!("Cannot read ZIP entry: {e}")))?;
            let name = entry.name().to_string();
            // Un chemin qui sort de l'archive est refuse.
            if name.contains("..") || name.starts_with('/') || name.contains('\\') {
                return Err(ToolError::invalid(format!(
                    "Refusing to extract entry with unsafe path: {name}"
                )));
            }
            let declared = entry.size();
            if declared > MAX_ENTRY_SIZE {
                return Err(ToolError::invalid(format!(
                    "Entry {name} is too large (max {} MiB)",
                    MAX_ENTRY_SIZE / 1024 / 1024
                )));
            }
            if declared > 0 && declared.saturating_mul(MAX_RATIO) < entry.compressed_size() {
                return Err(ToolError::invalid(format!(
                    "Entry {name} has an implausible compression ratio"
                )));
            }
            let mut data = Vec::new();
            entry
                .read_to_end(&mut data)
                .map_err(|e| ToolError::invalid(format!("Cannot read ZIP entry: {e}")))?;
            if data.len() as u64 > MAX_ENTRY_SIZE {
                return Err(ToolError::invalid(format!(
                    "Entry {name} is too large (max {} MiB)",
                    MAX_ENTRY_SIZE / 1024 / 1024
                )));
            }
            total += data.len() as u64;
            if total > MAX_TOTAL_SIZE {
                return Err(ToolError::invalid(format!(
                    "Archive expands to more than {} MiB",
                    MAX_TOTAL_SIZE / 1024 / 1024
                )));
            }
            if !entry.is_dir() {
                entries.push((name, data));
            }
        }

        let payload = json!({
            "entries": entries
                .iter()
                .map(|(name, data)| json!({ "name": name, "size": data.len() }))
                .collect::<Vec<Value>>(),
        });

        if entries.len() == 1 {
            let (name, data) = entries.into_iter().next().unwrap();
            return file_output(&name, "application/octet-stream", data, payload);
        }

        // Plusieurs fichiers : on les recompacte dans une archive, comme
        // l'amont.
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buffer);
            let options = zip::write::FileOptions::<()>::default()
                .compression_method(zip::CompressionMethod::Deflated);
            let mut used: Vec<String> = Vec::new();
            for (name, data) in &entries {
                let stem = base_name(name);
                let ext = extension_of(name);
                let mut unique = name.clone();
                let mut counter = 1usize;
                while used.iter().any(|u| u.eq_ignore_ascii_case(&unique)) {
                    unique = format!("{stem}-{counter}{ext}");
                    counter += 1;
                }
                used.push(unique.to_lowercase());
                zip.start_file(unique, options)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                zip.write_all(data)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
            }
            zip.finish().map_err(|e| ToolError::failed(e.to_string()))?;
        }
        let out_name = format!("{}_extracted.zip", base_name(&input.filename));
        file_output(&out_name, "application/zip", buffer.into_inner(), payload)
    }
}

/// Outil merge-text : concatene des fichiers texte.
pub struct MergeText;

impl ToolHandler for MergeText {
    fn id(&self) -> &'static str {
        "merge-text"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration(
            "separator",
            &["blank-line", "rule", "filename-heading"],
            Some("blank-line"),
        )];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let separator = settings
            .get("separator")
            .and_then(|v| v.as_str())
            .unwrap_or("blank-line");

        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid("Merging needs at least two text files"));
        }

        // Le type de sortie suit l'extension, si tous les fichiers la
        // partagent.
        let mut ext = extension_of(&ctx.inputs[0].filename);
        let content_type = match ext.as_str() {
            ".md" | ".markdown" => {
                ext = ".md".to_string();
                "text/markdown"
            }
            ".log" => "text/plain",
            ".txt" => "text/plain",
            _ => {
                ext = ".txt".to_string();
                "text/plain"
            }
        };
        if !ctx
            .inputs
            .iter()
            .all(|input| extension_of(&input.filename) == ext)
        {
            ext = ".txt".to_string();
        }

        let mut bodies: Vec<String> = Vec::new();
        for input in &ctx.inputs {
            if input.data.contains(&0u8) {
                return Err(ToolError::invalid(format!(
                    "{} is not a text file",
                    input.filename
                )));
            }
            let text = String::from_utf8(input.data.clone())
                .map_err(|_| ToolError::invalid(format!("{} is not valid UTF-8 text", input.filename)))?;
            bodies.push(text.trim_end().to_string());
        }

        // Les fins de ligne des fichiers Windows restent Windows : on ne
        // garde CRLF que si aucun fichier ne contient un saut de ligne seul.
        let has_bare_newline = bodies
            .iter()
            .filter(|b| b.contains('\n'))
            .any(|b| b.chars().collect::<Vec<char>>().windows(2).any(|w| w[1] == '\n' && w[0] != '\r'));
        let nl = if has_bare_newline { "\n" } else { "\r\n" };

        let sections: Vec<String> = bodies
            .iter()
            .enumerate()
            .map(|(index, body)| {
                if separator != "filename-heading" {
                    return body.clone();
                }
                let name = ctx.inputs[index]
                    .filename
                    .rsplit('/')
                    .next()
                    .unwrap_or(&ctx.inputs[index].filename)
                    .to_string();
                let heading = if ext == ".md" {
                    format!("# {name}")
                } else {
                    format!("==> {name} <==")
                };
                format!("{heading}{nl}{nl}{body}")
            })
            .collect();

        let joiner = if separator == "rule" {
            format!("{nl}{nl}---{nl}{nl}")
        } else {
            format!("{nl}{nl}")
        };
        let text = format!("{}{nl}", sections.join(&joiner));
        let filename = format!("merged{ext}");
        file_output(
            &filename,
            content_type,
            text.into_bytes(),
            Value::Null,
        )
    }
}
