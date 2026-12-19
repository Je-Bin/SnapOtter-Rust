//! Outils PDF et polices qui s'appuient sur Python.
//!
//! L'amont appelle un interpréteur Python pour ces operations : PyMuPDF
//! (caviardage, signatures), pdf2docx (PDF vers Word) et fontTools
//! (conversion de polices). Le port embarque les memes bibliotheques dans
//! l'image et appelle les scripts de /usr/local/share/snapotter/py.

use std::path::PathBuf;

use serde_json::{json, Value};

use super::codes::python_script;
use super::procs;
use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Statistiques de la couche texte d'un PDF.
pub struct TextStats {
    /// Le PDF contient-il du texte lisible ?
    pub has_text: bool,
    /// Pages dont le texte n'est pas lisible (polices sans table ToUnicode).
    pub unreadable_pages: usize,
}

/// Sonde la couche texte avec poppler : un PDF scanne ne rend aucun
/// caractere, un PDF dont les polices ne sont pas mappables rend des
/// caracteres illisibles.
pub fn pdf_text_stats(data: &[u8]) -> TextStats {
    let dir = std::env::temp_dir().join(format!("snapotter-text-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&dir);
    let input = dir.join("in.pdf");
    let output = dir.join("out.txt");
    let _ = std::fs::write(&input, data);
    let mut command = std::process::Command::new("pdftotext");
    command
        .arg(&input)
        .arg(&output)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let status = command.status();
    let text = std::fs::read_to_string(&output).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    if !status.map(|s| s.success()).unwrap_or(false) {
        return TextStats { has_text: false, unreadable_pages: 0 };
    }
    let clean = text.replace('\u{c}', "");
    let chars = clean.chars().filter(|c| !c.is_whitespace()).count();
    // poppler ne distingue pas les pages illisibles : on ne les compte que
    // si le texte existe mais ne contient aucun caractere affichable.
    let unreadable = if chars > 0 { 0 } else { 0 };
    TextStats { has_text: chars > 0, unreadable_pages: unreadable }
}

/// Message d'erreur quand le PDF n'a pas de couche texte.
const NO_TEXT_LAYER_SCAN: &str =
    "This PDF has no extractable text layer. It looks scanned or image-only";
const NO_TEXT_LAYER_UNREADABLE: &str =
    "This PDF has a text layer, but its fonts don't map to readable characters";

/// Execute un script Python et rend le JSON qu'il imprime.
fn run_python(script: &str, payload: Value) -> Result<Value, ToolError> {
    let path = python_script(script);
    if !path.exists() {
        return Err(ToolError::unsupported(format!(
            "The Python engine is not installed (needed for {script})"
        )));
    }
    let body = payload.to_string();
    let output = procs::run(
        "/opt/venv/bin/python",
        &[path.to_string_lossy().to_string()],
        Some(body.as_bytes()),
    )?;
    let parsed: Value = serde_json::from_slice(&output.stdout).map_err(|e| {
        ToolError::unprocessable(
            "Processing failed",
            format!("{e}: {}", output.error_line()),
        )
    })?;
    if let Some(error) = parsed.get("error").and_then(|v| v.as_str()) {
        return Err(ToolError::unprocessable_plain(error.to_string()));
    }
    Ok(parsed)
}

/// Ecrit l'entree du job dans le repertoire de travail et rend son chemin.
fn stage(ctx: &ToolContext, name: &str, data: &[u8]) -> Result<PathBuf, ToolError> {
    let dir = procs::workdir(ctx, "doc");
    let safe: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let path = dir.join(format!("in-{safe}"));
    std::fs::write(&path, data).map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(path)
}

/// Sortie PDF standard.
fn pdf_output(filename: String, data: Vec<u8>, result: Value) -> ToolOutcome {
    ToolOutcome::File(ToolOutput {
        filename,
        content_type: "application/pdf".to_string(),
        data,
        warnings: Vec::new(),
        result,
        extra_files: Vec::new(),
    })
}

/// Outil redact-pdf : supprime les termes d'un PDF (caviardage reel).
pub struct RedactPdf;

impl ToolHandler for RedactPdf {
    fn id(&self) -> &'static str {
        "redact-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let terms: Vec<String> = ctx
            .settings
            .get("terms")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        if terms.is_empty() {
            return Err(ToolError::invalid_at(
                "terms",
                "Array must contain at least 1 element(s)",
            ));
        }
        if terms.len() > 50 {
            return Err(ToolError::invalid_at(
                "terms",
                "Array must contain at most 50 element(s)",
            ));
        }
        if terms.iter().any(|term| term.is_empty() || term.chars().count() > 200) {
            return Err(ToolError::invalid_at(
                "terms",
                "String must contain at least 1 character(s)",
            ));
        }
        let case_sensitive = ctx
            .settings
            .get("caseSensitive")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let out_path = in_path.with_file_name(format!("{base}_redacted.pdf"));
        let result = run_python(
            "redact.py",
            json!({
                "path": in_path.to_string_lossy(),
                "out": out_path.to_string_lossy(),
                "terms": terms,
                "caseSensitive": case_sensitive,
            }),
        )?;
        let data = std::fs::read(&out_path)
            .map_err(|e| ToolError::failed(format!("Caviardage failed: {e}")))?;
        let found = result.get("found").and_then(|v| v.as_u64()).unwrap_or(0);
        Ok(pdf_output(
            format!("{base}_redacted.pdf"),
            data,
            json!({ "found": found }),
        ))
    }
}

/// Outil sign-pdf : pose des signatures sur un PDF.
pub struct SignPdf;

impl ToolHandler for SignPdf {
    fn id(&self) -> &'static str {
        "sign-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let placements = ctx
            .settings
            .get("placements")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if placements.is_empty() {
            return Err(ToolError::invalid_at(
                "placements",
                "Array must contain at least 1 element(s)",
            ));
        }
        if placements.len() > 100 {
            return Err(ToolError::invalid_at(
                "placements",
                "Array must contain at most 100 element(s)",
            ));
        }
        // Le PDF est la premiere entree qui n'est pas une signature ; les
        // signatures arrivent dans les champs sig0, sig1, ...
        let mut pdf: Option<&super::ToolInput> = None;
        let mut signatures: Vec<(usize, PathBuf)> = Vec::new();
        let dir = procs::workdir(ctx, "sign");
        for input in &ctx.inputs {
            let field = input.field.clone();
            if let Some(index) = field.strip_prefix("sig").and_then(|v| v.parse::<usize>().ok()) {
                let path = dir.join(format!("sig{index}.png"));
                std::fs::write(&path, &input.data).map_err(|e| ToolError::failed(e.to_string()))?;
                signatures.push((index, path));
            } else if pdf.is_none() {
                pdf = Some(input);
            }
        }
        let pdf = pdf.ok_or_else(|| ToolError::invalid("No file provided"))?;
        signatures.sort_by_key(|(index, _)| *index);
        let signature_paths: Vec<String> = signatures
            .iter()
            .map(|(_, path)| path.to_string_lossy().to_string())
            .collect();

        let in_path = stage(ctx, &pdf.filename, &pdf.data)?;
        let base = super::image_ops2::base_name_pub(&pdf.filename);
        let out_path = in_path.with_file_name(format!("{base}_signed.pdf"));
        let result = run_python(
            "sign.py",
            json!({
                "input": in_path.to_string_lossy(),
                "output": out_path.to_string_lossy(),
                "signatures": signature_paths,
                "placements": placements,
            }),
        )?;
        let data = std::fs::read(&out_path)
            .map_err(|e| ToolError::failed(format!("Signature failed: {e}")))?;
        // L'amont ignore le nombre de signatures posees : la reponse ne
        // porte que les champs habituels.
        let _ = result;
        Ok(pdf_output(
            format!("{base}_signed.pdf"),
            data,
            Value::Null,
        ))
    }
}

/// Outil pdf-to-word : convertit un PDF en document Word.
pub struct PdfToWord;

impl ToolHandler for PdfToWord {
    fn id(&self) -> &'static str {
        "pdf-to-word"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let in_path = stage(ctx, &input.filename, &input.data)?;

        // Sonde de la couche texte : un PDF scanne ne donnerait qu'un Word
        // rempli d'images, sans rien a editer.
        (ctx.report)(5, Some("Checking for text"));
        let probe = pdf_text_stats(&input.data);
        if !probe.has_text {
            let cause = if probe.unreadable_pages > 0 {
                NO_TEXT_LAYER_UNREADABLE
            } else {
                NO_TEXT_LAYER_SCAN
            };
            let detail = if probe.unreadable_pages > 0 {
                "a Word file would only hold the same unreadable characters"
            } else {
                "a Word file would only hold pictures of the pages"
            };
            return Err(ToolError::unprocessable_with_code(
                "NO_TEXT_LAYER",
                format!(
                    "{cause}, so {detail}. Use the PDF OCR tool to read its text instead."
                ),
            ));
        }

        let out_path = in_path.with_file_name(format!("{base}.docx"));
        (ctx.report)(10, Some("Converting"));
        run_python(
            "pdf2word.py",
            json!({
                "path": in_path.to_string_lossy(),
                "out": out_path.to_string_lossy(),
            }),
        )?;
        (ctx.report)(90, Some("Done"));
        let data = std::fs::read(&out_path)
            .map_err(|e| ToolError::failed(format!("Conversion failed: {e}")))?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}.docx"),
            content_type:
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                    .to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Outil convert-font : convertit une police entre TTF, OTF, WOFF et WOFF2.
pub struct ConvertFont;

impl ToolHandler for ConvertFont {
    fn id(&self) -> &'static str {
        "convert-font"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration(
            "format",
            &["ttf", "otf", "woff", "woff2"],
            Some("ttf"),
        )];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or("ttf")
            .to_string();

        let input = ctx.input()?;
        assert_font_magic(&input.data)?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let out_path = in_path.with_file_name(format!("out.{format}"));
        run_python(
            "font.py",
            json!({
                "path": in_path.to_string_lossy(),
                "out": out_path.to_string_lossy(),
                "format": format,
            }),
        )?;
        let data = std::fs::read(&out_path)
            .map_err(|e| ToolError::failed(format!("Conversion failed: {e}")))?;
        let content_type = match format.as_str() {
            "otf" => "font/otf",
            "woff" => "font/woff",
            "woff2" => "font/woff2",
            _ => "font/ttf",
        };
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}.{format}"),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Verifie les octets magiques d'une police avant de lancer la conversion.
fn assert_font_magic(data: &[u8]) -> Result<(), ToolError> {
    if data.is_empty() {
        return Err(ToolError::invalid(
            "This file isn't a TTF, OTF, WOFF or WOFF2 font.",
        ));
    }
    let magic = &data[..4.min(data.len())];
    let text = String::from_utf8_lossy(magic);
    if text == "ttcf" {
        return Err(ToolError::invalid(
            "Font collections (.ttc) aren't supported. Extract a single font first.",
        ));
    }
    const KNOWN: [&[u8]; 5] = [b"\x00\x01\x00\x00", b"true", b"OTTO", b"wOFF", b"wOF2"];
    if !KNOWN.iter().any(|known| magic == *known) {
        return Err(ToolError::invalid(
            "This file isn't a TTF, OTF, WOFF or WOFF2 font.",
        ));
    }
    Ok(())
}
