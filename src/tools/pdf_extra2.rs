//! Outils PDF restants : reorganisation, plan de pages multi-documents et
//! conversion vers Markdown.

use std::path::Path;

use serde_json::{json, Value};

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

// ── organize-pdf ──────────────────────────────────────────────────

/// Outil organize-pdf : reordonne les pages d'un PDF.
pub struct OrganizePdf;

impl ToolHandler for OrganizePdf {
    fn id(&self) -> &'static str {
        "organize-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field {
            name: "order",
            kind: FieldKind::Text {
                min_len: Some(1),
                max_len: Some(200),
                default: None,
            },
            required: true,
        }];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let order = settings
            .get("order")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let pages = super::pdf_ops::qpdf_page_count(&in_path)?;
        // La plage doit designer des pages qui existent.
        super::pdf_ops::parse_page_spec(&order, pages)?;

        let out_path = ctx.scratch_dir.join(format!("{base}_organized.pdf"));
        super::pdf_ops::qpdf_pages_spec(&in_path, &order, &out_path)?;
        file_output(&format!("{base}_organized.pdf"), "application/pdf", &out_path)
    }
}

// ── multi-tool-pdf ────────────────────────────────────────────────

/// Outil multi-tool-pdf : assemble les pages de plusieurs PDF.
pub struct MultiToolPdf;

impl ToolHandler for MultiToolPdf {
    fn id(&self) -> &'static str {
        "multi-tool-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        // Le plan et les comptes de pages sont des tableaux : ils sont lus
        // tels quels, la validation porte sur leurs valeurs.
        schema::validate(&ctx.settings, &[])?;
        let items = ctx
            .settings
            .get("items")
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        if items.is_empty() {
            return Err(ToolError::invalid_at("items", "At least one page is required"));
        }
        let page_counts: Vec<u32> = ctx
            .settings
            .get("pageCounts")
            .and_then(|value| value.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|value| value.as_u64().map(|count| count as u32))
                    .collect()
            })
            .unwrap_or_default();
        if page_counts.len() != ctx.inputs.len() {
            return Err(ToolError::invalid(format!(
                "The plan describes {} documents but {} were uploaded",
                page_counts.len(),
                ctx.inputs.len()
            )));
        }

        // Les documents sont mis en place, et le plan est verifie.
        let mut paths: Vec<std::path::PathBuf> = Vec::new();
        let mut counts: Vec<u32> = Vec::new();
        for (index, input) in ctx.inputs.iter().enumerate() {
            let path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
            let count = super::pdf_ops::qpdf_page_count(&path)?;
            if Some(&count) != page_counts.get(index) {
                return Err(ToolError::invalid(format!(
                    "Document {} has {} pages, the plan says {}",
                    index + 1,
                    count,
                    page_counts[index]
                )));
            }
            paths.push(path);
            counts.push(count);
        }

        // Les pages demandees, groupees par document et dans l'ordre de sortie.
        let mut per_document: Vec<Vec<u32>> = vec![Vec::new(); paths.len()];
        let mut rotations: Vec<(u32, i64)> = Vec::new();
        let mut output_page = 1u32;
        for item in &items {
            let doc = item
                .get("doc")
                .and_then(|value| value.as_u64())
                .ok_or_else(|| ToolError::invalid_at("items", "Each item needs a document index"))?
                as usize;
            let page = item
                .get("page")
                .and_then(|value| value.as_u64())
                .ok_or_else(|| ToolError::invalid_at("items", "Each item needs a page number"))?
                as u32;
            if doc >= paths.len() {
                return Err(ToolError::invalid(format!(
                    "Document {} was not uploaded",
                    doc + 1
                )));
            }
            if page < 1 || page > counts[doc] {
                return Err(ToolError::invalid(format!(
                    "Page {} does not exist in document {}",
                    page,
                    doc + 1
                )));
            }
            per_document[doc].push(page);
            if let Some(rotation) = item.get("rot").and_then(|value| value.as_i64()) {
                rotations.push((output_page, rotation));
            }
            output_page += 1;
        }

        // L'assemblage : qpdf prend les documents et leurs pages.
        let mut args = vec!["--empty".to_string(), "--pages".to_string()];
        for (index, path) in paths.iter().enumerate() {
            let pages = per_document[index]
                .iter()
                .map(|page| page.to_string())
                .collect::<Vec<String>>()
                .join(",");
            args.push(path.to_string_lossy().into_owned());
            args.push(pages);
        }
        args.push("--".to_string());
        let assembled = ctx.scratch_dir.join("assembled.pdf");
        args.push(assembled.to_string_lossy().into_owned());
        super::pdf_ops::run_qpdf(&args)?;

        // Les rotations sont ensuite appliquees page par page.
        let base = base_of(&ctx.inputs[0].filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_multi-tool.pdf"));
        let mut rotate_args: Vec<String> = Vec::new();
        for (page, rotation) in &rotations {
            rotate_args.push(format!("--rotate={rotation}:{page}"));
        }
        if rotate_args.is_empty() {
            std::fs::copy(&assembled, &out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        } else {
            rotate_args.push(assembled.to_string_lossy().into_owned());
            rotate_args.push(out_path.to_string_lossy().into_owned());
            super::pdf_ops::run_qpdf(&rotate_args)?;
        }
        file_output(&format!("{base}_multi-tool.pdf"), "application/pdf", &out_path)
    }
}

// ── pdf-to-markdown ───────────────────────────────────────────────

/// Outil pdf-to-markdown : extrait le texte d'un PDF en Markdown.
pub struct PdfToMarkdown;

impl ToolHandler for PdfToMarkdown {
    fn id(&self) -> &'static str {
        "pdf-to-markdown"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        schema::validate(&ctx.settings, &[])?;
        let input = ctx.input()?;
        let base = base_of(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;
        let raw_path = ctx.scratch_dir.join("text.txt");
        super::pdf_ops::run_pdftotext(&in_path, &raw_path)?;
        let raw = std::fs::read_to_string(&raw_path).unwrap_or_default();
        // poppler separe les pages par un saut de formulaire ; l'amont
        // rend une ligne vide entre les pages.
        let text = format!("{}\n", raw.replace('\u{c}', "").trim_end());
        if text.trim().is_empty() {
            return Err(ToolError::invalid_with_code(
                "NO_TEXT_LAYER",
                "This PDF has no text layer (it may be a scan). Run OCR on it instead.",
            ));
        }
        let chars = text.chars().count();
        let out_path = ctx.scratch_dir.join(format!("{base}.md"));
        std::fs::write(&out_path, &text).map_err(|e| ToolError::failed(e.to_string()))?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}.md"),
            content_type: "text/markdown".to_string(),
            data: text.into_bytes(),
            warnings: Vec::new(),
            result: json!({ "chars": chars }),
            extra_files: Vec::new(),
        }))
    }
}
