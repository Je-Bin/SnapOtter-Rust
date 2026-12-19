//! Outils de donnees et de metadonnees : decoupe de CSV, extraction de
//! texte d'un PDF, metadonnees d'un PDF, calcul de proportions.

use std::io::Write;
use std::process::{Command, Stdio};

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

/// Lit un CSV sans en-tete, comme papaparse (header: false, skipEmptyLines).
fn read_csv_rows(text: &str) -> Vec<Vec<String>> {
    let delimiter = super::csv_ops::detect_delimiter(text);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if quoted {
            if character == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(character);
            }
            continue;
        }
        match character {
            '"' => quoted = true,
            '\r' => {}
            '\n' => {
                current.push(std::mem::take(&mut field));
                if !(current.len() == 1 && current[0].trim().is_empty()) {
                    rows.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
            }
            other if other == delimiter => {
                current.push(std::mem::take(&mut field));
            }
            other => field.push(other),
        }
    }
    if !field.is_empty() || !current.is_empty() {
        current.push(field);
        if !(current.len() == 1 && current[0].trim().is_empty()) {
            rows.push(current);
        }
    }
    rows
}

/// Serialise des lignes en CSV, comme papaparse.
fn write_csv_rows(rows: &[Vec<String>]) -> String {
    let quote = |value: &str| -> String {
        if value.contains(',') || value.contains('\n') || value.contains('\r') || value.contains('"') {
            format!("\"{}\"", value.replace('"', "\"\""))
        } else {
            value.to_string()
        }
    };
    let mut out = String::new();
    for row in rows {
        let cells: Vec<String> = row.iter().map(|value| quote(value)).collect();
        out.push_str(&cells.join(","));
        out.push_str("\r\n");
    }
    out
}

/// Outil split-csv : decoupe un CSV en plusieurs morceaux.
pub struct SplitCsv;

impl ToolHandler for SplitCsv {
    fn id(&self) -> &'static str {
        "split-csv"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "rowsPerFile",
                kind: FieldKind::Number {
                    min: Some(1.0),
                    max: Some(1_000_000.0),
                    integer: true,
                    positive: false,
                    default: Some(1000.0),
                },
                required: false,
            },
            Field::boolean("keepHeader", true),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let rows_per_file = settings
            .get("rowsPerFile")
            .and_then(|v| v.as_f64())
            .unwrap_or(1000.0)
            .max(1.0) as usize;
        let keep_header = settings
            .get("keepHeader")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let text = String::from_utf8_lossy(&input.data).to_string();
        let rows = read_csv_rows(&text);
        if rows.is_empty() {
            return Err(ToolError::invalid("CSV file is empty"));
        }
        // La premiere ligne est toujours l'en-tete ; keepHeader decide si elle
        // est repetee dans chaque morceau.
        let header = rows[0].clone();
        let data_rows = &rows[1..];
        if data_rows.is_empty() {
            return Err(ToolError::invalid("No data rows to split"));
        }

        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options =
            zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut index = 1usize;
        for chunk in data_rows.chunks(rows_per_file) {
            let part = if keep_header {
                let mut rows = vec![header.clone()];
                rows.extend(chunk.iter().cloned());
                rows
            } else {
                chunk.to_vec()
            };
            let name = format!("part-{index}.csv");
            archive
                .start_file(name, options)
                .map_err(|e| ToolError::failed(e.to_string()))?;
            archive
                .write_all(write_csv_rows(&part).as_bytes())
                .map_err(|e| ToolError::failed(e.to_string()))?;
            index += 1;
        }
        let cursor = archive
            .finish()
            .map_err(|e| ToolError::failed(e.to_string()))?;
        zip_output(&format!("{base}_parts.zip"), cursor.into_inner())
    }
}

/// Outil pdf-to-text : extrait la couche texte d'un PDF.
pub struct PdfToText;

impl ToolHandler for PdfToText {
    fn id(&self) -> &'static str {
        "pdf-to-text"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        schema::validate(&ctx.settings, &[])?;
        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let out_path = ctx.scratch_dir.join(format!("{base}.txt"));

        let output = Command::new("pdftotext")
            .arg(&in_path)
            .arg(&out_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    ToolError::unsupported(
                        "pdftotext binary not found (set PDFTOTEXT_PATH or install poppler-utils)",
                    )
                } else {
                    ToolError::failed(format!("spawn pdftotext: {err}"))
                }
            })?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(ToolError::failed(format!(
                "pdftotext failed: {}",
                detail.lines().last().unwrap_or("").trim()
            )));
        }
        let raw = std::fs::read_to_string(&out_path).unwrap_or_default();
        // poppler separe les pages par un saut de formulaire ; l'amont les
        // separe par une ligne vide.
        let text = format!("{}\n", raw.replace('\u{c}', "").trim_end());
        // Un PDF scanne n'a pas de couche texte : mieux vaut le dire que
        // rendre un fichier vide.
        if text.trim().is_empty() {
            return Err(ToolError::invalid_with_code(
                "NO_TEXT_LAYER",
                "This PDF has no text layer (it may be a scan). Run OCR on it instead.",
            ));
        }
        let chars = text.chars().count();
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}.txt"),
            content_type: "text/plain".to_string(),
            data: text.into_bytes(),
            warnings: Vec::new(),
            result: json!({ "chars": chars }),
            extra_files: Vec::new(),
        }))
    }
}

/// Outil pdf-metadata : ecrit ou efface les metadonnees d'un PDF.
pub struct PdfMetadata;

impl ToolHandler for PdfMetadata {
    fn id(&self) -> &'static str {
        "pdf-metadata"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text("title", None),
            Field::text("author", None),
            Field::text("subject", None),
            Field::text("keywords", None),
            Field::boolean("stripAll", false),
            Field::boolean("removeAttachments", false),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let strip_all = settings
            .get("stripAll")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let remove_attachments = settings
            .get("removeAttachments")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if remove_attachments && !strip_all {
            return Err(ToolError::invalid_at(
                "removeAttachments",
                "removeAttachments requires stripAll",
            ));
        }

        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let out_path = ctx.scratch_dir.join(format!("{base}_metadata.pdf"));
        std::fs::copy(&in_path, &out_path).map_err(|e| ToolError::failed(e.to_string()))?;

        let mut command = Command::new("exiftool");
        if strip_all {
            command.arg("-all=");
            if remove_attachments {
                command.arg("-Attachments=");
            }
        }
        for (key, tag) in [
            ("title", "Title"),
            ("author", "Author"),
            ("subject", "Subject"),
            ("keywords", "Keywords"),
        ] {
            if let Some(value) = settings.get(key).and_then(|v| v.as_str()) {
                if !value.is_empty() {
                    command.arg(format!("-{tag}={value}"));
                }
            }
        }
        command.arg(&out_path);
        let output = command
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
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        // Les metadonnees sont relues dans le PDF produit, comme l'amont.
        let metadata = read_pdf_metadata(&out_path);
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}_metadata.pdf"),
            content_type: "application/pdf".to_string(),
            data,
            warnings: Vec::new(),
            result: json!({ "metadata": metadata }),
            extra_files: Vec::new(),
        }))
    }
}

/// Relit les metadonnees d'un PDF.
fn read_pdf_metadata(path: &std::path::Path) -> Value {
    let Ok(output) = Command::new("exiftool")
        .arg("-json")
        .arg("-Title")
        .arg("-Author")
        .arg("-Subject")
        .arg("-Keywords")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    else {
        return json!({});
    };
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
        return json!({});
    };
    let Some(Value::Object(fields)) = items.first() else {
        return json!({});
    };
    let mut metadata = serde_json::Map::new();
    for key in ["Title", "Author", "Subject", "Keywords"] {
        if let Some(value) = fields.get(key) {
            if !value.is_null() {
                metadata.insert(key.to_string(), value.clone());
            }
        }
    }
    Value::Object(metadata)
}

/// Outil proportion-calculator : regle de trois.
///
/// Le contrat est JSON : le corps porte les trois nombres et le mode, la
/// reponse porte le resultat.
pub struct ProportionCalculator;

impl ToolHandler for ProportionCalculator {
    fn id(&self) -> &'static str {
        "proportion-calculator"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let number = |name: &str| -> Option<f64> {
            ctx.settings.get(name).and_then(|value| value.as_f64())
        };
        let (Some(a), Some(b), Some(c)) = (number("a"), number("b"), number("c")) else {
            return Err(ToolError::invalid_at("a", "Required"));
        };
        if !a.is_finite() || !b.is_finite() || !c.is_finite() {
            return Err(ToolError::invalid_at("a", "Expected number"));
        }
        let mode = ctx
            .settings
            .get("mode")
            .and_then(|value| value.as_str())
            .unwrap_or("direct")
            .to_string();
        if !matches!(mode.as_str(), "direct" | "inverse") {
            return Err(ToolError::invalid_at("mode", "Unsupported mode"));
        }

        let x = solve_proportion(a, b, c, &mode).map_err(|reason| {
            match reason {
                "zero-divisor" => {
                    if mode == "direct" {
                        ToolError::invalid("a must not be 0 in a direct proportion")
                    } else {
                        ToolError::invalid("c must not be 0 in an inverse proportion")
                    }
                }
                _ => ToolError::invalid("The answer is outside the range a number can hold"),
            }
        })?;
        Ok(ToolOutcome::Json(json!({ "mode": mode, "x": x })))
    }
}

/// Resout A est a B comme C est a X.
///
/// Le regroupement du produit et du quotient est choisi pour rester dans les
/// normes des nombres flottants : 1e200 * 1e200 / 1e200 deborde alors que le
/// resultat tient.
fn solve_proportion(a: f64, b: f64, c: f64, mode: &str) -> Result<f64, &'static str> {
    let divisor = if mode == "direct" { a } else { c };
    if divisor == 0.0 {
        return Err("zero-divisor");
    }
    let (p, q) = if mode == "direct" { (b, c) } else { (a, b) };
    if p == 0.0 || q == 0.0 {
        return Ok(0.0);
    }
    // Chaque regroupement est essaie dans l'ordre : le premier dont
    // l'intermediaire et le resultat restent normaux gagne.
    let groupings: [(f64, f64, f64); 3] = [
        (p * q, divisor, 0.0),
        (p / divisor, 1.0, q),
        (q / divisor, 1.0, p),
    ];
    for (index, (intermediate, first, second)) in groupings.into_iter().enumerate() {
        if !is_normal(intermediate) {
            continue;
        }
        let x = match index {
            0 => intermediate / first,
            1 => intermediate * second,
            _ => intermediate * second,
        };
        if !is_normal(x) {
            continue;
        }
        // L arrondi a 15 chiffres significatifs retire le bruit.
        let rounded = format!("{x:.15e}").parse::<f64>().unwrap_or(x);
        return Ok(if rounded.is_finite() { rounded } else { x });
    }
    Err("out-of-range")
}

/// Le nombre est-il normal (ni infini, ni denormal) ?
fn is_normal(value: f64) -> bool {
    value.is_finite() && value.abs() >= 2.2250738585072014e-308
}
