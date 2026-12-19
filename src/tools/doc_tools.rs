//! Outils de documents : conversions bureautiques (LibreOffice) et
//! Markdown (pandoc).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Le binaire LibreOffice (soffice).
fn soffice_binary() -> Option<String> {
    if let Ok(path) = std::env::var("SOFFICE_PATH") {
        if !path.is_empty() {
            return Some(path);
        }
    }
    for candidate in ["soffice", "libreoffice"] {
        let found = Command::new(candidate)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if found {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Le binaire pandoc.
fn pandoc_binary() -> Option<String> {
    if let Ok(path) = std::env::var("PANDOC_PATH") {
        if !path.is_empty() {
            return Some(path);
        }
    }
    let found = Command::new("pandoc")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if found {
        Some("pandoc".to_string())
    } else {
        None
    }
}

/// Convertit un document avec LibreOffice et rend le fichier produit.
pub fn convert_with_libreoffice(
    input: &Path,
    out_dir: &Path,
    target: &str,
    extension: &str,
) -> Result<PathBuf, ToolError> {
    let binary = soffice_binary().ok_or_else(|| {
        ToolError::unsupported("soffice binary not found (set SOFFICE_PATH or install LibreOffice)")
    })?;
    // Chaque conversion a son propre profil : deux conversions simultanees ne
    // peuvent pas corrompre un profil partage.
    let profile = std::env::temp_dir().join(format!("snapotter-lo-{}", uuid::Uuid::new_v4()));
    let profile_url = format!("file://{}", profile.display());
    let output = Command::new(&binary)
        .arg(format!("-env:UserInstallation={profile_url}"))
        .arg("--headless")
        .arg("--norestore")
        .arg("--nolockcheck")
        .arg("--nodefault")
        .arg("--convert-to")
        .arg(target)
        .arg("--outdir")
        .arg(out_dir)
        .arg(input)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| ToolError::failed(format!("spawn soffice: {err}")))?;
    let _ = std::fs::remove_dir_all(&profile);
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(ToolError::failed(format!(
            "soffice failed: {}",
            detail.lines().last().unwrap_or("").trim()
        )));
    }
    let produced = out_dir.join(format!(
        "{}.{extension}",
        input
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default()
    ));
    if !produced.is_file() {
        return Err(ToolError::failed(
            "soffice produced no output file".to_string(),
        ));
    }
    Ok(produced)
}

/// Convertit un fichier avec pandoc.
pub fn convert_with_pandoc(
    input: &Path,
    output: &Path,
    extra: &[String],
) -> Result<(), ToolError> {
    let binary = pandoc_binary().ok_or_else(|| {
        ToolError::unsupported("pandoc binary not found (set PANDOC_PATH or install pandoc)")
    })?;
    let mut command = Command::new(&binary);
    command.arg("--sandbox").arg(input).arg("-o").arg(output);
    command.args(extra);
    let result = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| ToolError::failed(format!("spawn pandoc: {err}")))?;
    if !result.status.success() {
        let detail = String::from_utf8_lossy(&result.stderr);
        return Err(ToolError::failed(format!(
            "pandoc failed: {}",
            detail.lines().last().unwrap_or("").trim()
        )));
    }
    Ok(())
}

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

/// Les types MIME des formats produits par LibreOffice.
fn content_type_for(extension: &str) -> &'static str {
    match extension {
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "odt" => "application/vnd.oasis.opendocument.text",
        "rtf" => "application/rtf",
        "txt" => "text/plain",
        "html" => "text/html",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "csv" => "text/csv",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        _ => "application/octet-stream",
    }
}

/// Un outil LibreOffice : le format de sortie est fixe.
macro_rules! libreoffice_tool {
    ($struct_name:ident, $tool_id:literal, $target:literal, $extension:literal) => {
        pub struct $struct_name;

        impl ToolHandler for $struct_name {
            fn id(&self) -> &'static str {
                $tool_id
            }

            fn run(&self, ctx: &ToolContext) -> ToolResult {
                schema::validate(&ctx.settings, &[])?;
                let input = ctx.input()?;
                let base = base_of(&input.filename);
                let safe: String = input
                    .filename
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let in_path = ctx.scratch_dir.join(format!("in-{safe}"));
                std::fs::write(&in_path, &input.data)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                let out_dir = ctx.scratch_dir.join("media");
                std::fs::create_dir_all(&out_dir).map_err(|e| ToolError::failed(e.to_string()))?;
                let produced = convert_with_libreoffice(&in_path, &out_dir, $target, $extension)?;
                let filename = format!("{base}.{}", $extension);
                file_output(&filename, content_type_for($extension), &produced)
            }
        }
    };
}

libreoffice_tool!(WordToPdf, "word-to-pdf", "pdf", "pdf");
libreoffice_tool!(ExcelToPdf, "excel-to-pdf", "pdf", "pdf");
libreoffice_tool!(PowerPointToPdf, "powerpoint-to-pdf", "pdf", "pdf");
libreoffice_tool!(HtmlToPdf, "html-to-pdf", "pdf", "pdf");

/// Outil convert-document : convertit un document de bureau.
pub struct ConvertDocument;

impl ToolHandler for ConvertDocument {
    fn id(&self) -> &'static str {
        "convert-document"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration("format", &["docx", "odt", "rtf", "txt"], None)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::invalid_at("format", "Required"))?
            .to_string();

        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let safe: String = input
            .filename
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let in_path = ctx.scratch_dir.join(format!("in-{safe}"));
        std::fs::write(&in_path, &input.data).map_err(|e| ToolError::failed(e.to_string()))?;
        let out_dir = ctx.scratch_dir.join("media");
        std::fs::create_dir_all(&out_dir).map_err(|e| ToolError::failed(e.to_string()))?;
        let produced = convert_with_libreoffice(&in_path, &out_dir, &format, &format)?;
        file_output(
            &format!("{base}.{format}"),
            content_type_for(&format),
            &produced,
        )
    }
}

/// Outil convert-spreadsheet : convertit un tableur.
pub struct ConvertSpreadsheet;

impl ToolHandler for ConvertSpreadsheet {
    fn id(&self) -> &'static str {
        "convert-spreadsheet"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration("format", &["xlsx", "ods", "csv"], None)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::invalid_at("format", "Required"))?
            .to_string();

        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let safe: String = input
            .filename
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let in_path = ctx.scratch_dir.join(format!("in-{safe}"));
        std::fs::write(&in_path, &input.data).map_err(|e| ToolError::failed(e.to_string()))?;
        let out_dir = ctx.scratch_dir.join("media");
        std::fs::create_dir_all(&out_dir).map_err(|e| ToolError::failed(e.to_string()))?;
        let produced = convert_with_libreoffice(&in_path, &out_dir, &format, &format)?;
        file_output(
            &format!("{base}.{format}"),
            content_type_for(&format),
            &produced,
        )
    }
}

/// Outil markdown-to-html : convertit du Markdown en HTML.
pub struct MarkdownToHtml;

impl ToolHandler for MarkdownToHtml {
    fn id(&self) -> &'static str {
        "markdown-to-html"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        schema::validate(&ctx.settings, &[])?;
        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let out_path = ctx.scratch_dir.join(format!("{base}.html"));
        convert_with_pandoc(&in_path, &out_path, &["--standalone".to_string()])?;
        file_output(&format!("{base}.html"), "text/html", &out_path)
    }
}

/// Outil markdown-to-docx : convertit du Markdown en document Word.
pub struct MarkdownToDocx;

impl ToolHandler for MarkdownToDocx {
    fn id(&self) -> &'static str {
        "markdown-to-docx"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        schema::validate(&ctx.settings, &[])?;
        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let out_path = ctx.scratch_dir.join(format!("{base}.docx"));
        convert_with_pandoc(&in_path, &out_path, &[])?;
        file_output(&format!("{base}.docx"), content_type_for("docx"), &out_path)
    }
}

/// Outil markdown-to-pdf : convertit du Markdown en PDF.
pub struct MarkdownToPdf;

impl ToolHandler for MarkdownToPdf {
    fn id(&self) -> &'static str {
        "markdown-to-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        schema::validate(&ctx.settings, &[])?;
        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        // Le Markdown devient du HTML, puis le HTML devient le PDF.
        let html_path = ctx.scratch_dir.join(format!("{base}.html"));
        convert_with_pandoc(&in_path, &html_path, &["--standalone".to_string()])?;
        let out_dir = ctx.scratch_dir.join("media");
        std::fs::create_dir_all(&out_dir).map_err(|e| ToolError::failed(e.to_string()))?;
        let produced = convert_with_libreoffice(&html_path, &out_dir, "pdf", "pdf")?;
        file_output(&format!("{base}.pdf"), "application/pdf", &produced)
    }
}
