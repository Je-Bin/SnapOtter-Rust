//! Outils PDF supplementaires : rognage, redimensionnement, imposition,
//! filigrane, numerotation, aplatissement, niveaux de gris, PDF/A, compression.
//!
//! pdfcpu fait l'imposition et le rognage, Ghostscript la compression et les
//! conversions de couleur, comme l'amont.

use std::path::PathBuf;

use serde_json::{json, Value};

use super::pdf_engine::{self, CropBox};
use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Ecrit l'entree dans le repertoire de travail et rend son chemin.
fn stage(ctx: &ToolContext, filename: &str, data: &[u8]) -> Result<PathBuf, ToolError> {
    let safe: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = ctx.scratch_dir.join(format!("in-{safe}"));
    std::fs::write(&path, data).map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(path)
}

/// Nom de base d'un fichier, sans extension.
fn base_name(filename: &str) -> String {
    filename
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| filename.to_string())
}

/// Sortie : un PDF.
fn pdf_output(filename: &str, data: Vec<u8>) -> Result<ToolOutcome, ToolError> {
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: "application/pdf".to_string(),
        data,
        warnings: Vec::new(),
        result: Value::Null,
        extra_files: Vec::new(),
    }))
}

/// Champ numerique borne avec valeur par defaut.
fn bounded(name: &'static str, min: f64, max: f64, default: f64) -> Field {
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

/// Champ entier borne avec valeur par defaut.
fn bounded_int(name: &'static str, min: f64, max: f64, default: f64) -> Field {
    Field {
        name,
        kind: FieldKind::Number {
            min: Some(min),
            max: Some(max),
            integer: true,
            positive: false,
            default: Some(default),
        },
        required: false,
    }
}

// ── crop-pdf ──────────────────────────────────────────────────────

/// Outil crop-pdf : rogne les pages d'un PDF.
pub struct CropPdf;

impl ToolHandler for CropPdf {
    fn id(&self) -> &'static str {
        "crop-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("mode", &["uniform", "sides", "region"], Some("uniform")),
            bounded("margin", 0.0, 2000.0, 20.0),
            bounded("top", 0.0, 2000.0, 0.0),
            bounded("right", 0.0, 2000.0, 0.0),
            bounded("bottom", 0.0, 2000.0, 0.0),
            bounded("left", 0.0, 2000.0, 0.0),
            bounded("x", 0.0, 14_400.0, 0.0),
            bounded("y", 0.0, 14_400.0, 0.0),
            bounded("width", 1.0, 14_400.0, 288.0),
            bounded("height", 1.0, 14_400.0, 432.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let number = |name: &str| settings.get(name).and_then(|v| v.as_f64()).unwrap_or(0.0);
        let mode = settings
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("uniform")
            .to_string();

        let box_ = match mode.as_str() {
            "sides" => CropBox::Sides {
                top: number("top"),
                right: number("right"),
                bottom: number("bottom"),
                left: number("left"),
            },
            "region" => CropBox::Region {
                x: number("x"),
                y: number("y"),
                width: number("width"),
                height: number("height"),
            },
            _ => CropBox::Uniform {
                margin: number("margin"),
            },
        };

        let input = ctx.input()?;
        let in_path = stage(ctx, &input.filename, &input.data)?;
        // La boite est verifiee avant l'ecriture : pdfcpu ecrirait un CropBox
        // inverse au lieu d'echouer.
        let sizes = pdf_engine::page_sizes(&pdf_engine::pages(&in_path)?);
        pdf_engine::assert_crop_fits(&box_, &sizes)?;

        let base = base_name(&input.filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_cropped.pdf"));
        pdf_engine::crop(&in_path, &box_, &out_path)?;
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        pdf_output(&format!("{base}_cropped.pdf"), data)
    }
}

// ── resize-pdf-pages ──────────────────────────────────────────────

/// Outil resize-pdf-pages : redimensionne toutes les pages.
pub struct ResizePdfPages;

impl ToolHandler for ResizePdfPages {
    fn id(&self) -> &'static str {
        "resize-pdf-pages"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "pageSize",
                &["4x6in", "100x150mm", "a4", "a5", "a6", "letter", "legal", "custom"],
                Some("4x6in"),
            ),
            bounded("width", 0.0, 100_000.0, 4.0),
            bounded("height", 0.0, 100_000.0, 6.0),
            Field::enumeration("unit", &["in", "mm"], Some("in")),
            Field::boolean("keepOrientation", false),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let page_size = settings
            .get("pageSize")
            .and_then(|v| v.as_str())
            .unwrap_or("4x6in")
            .to_string();
        let unit = settings
            .get("unit")
            .and_then(|v| v.as_str())
            .unwrap_or("in")
            .to_string();
        let keep_orientation = settings
            .get("keepOrientation")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let width = settings.get("width").and_then(|v| v.as_f64()).unwrap_or(4.0);
        let height = settings.get("height").and_then(|v| v.as_f64()).unwrap_or(6.0);

        // Tailles de portrait, en points.
        let (points_width, points_height) = if page_size == "custom" {
            let per_unit = if unit == "mm" { 72.0 / 25.4 } else { 72.0 };
            (width * per_unit, height * per_unit)
        } else {
            match page_size.as_str() {
                "100x150mm" => (283.46, 425.2),
                "a4" => (595.28, 841.89),
                "a5" => (419.53, 595.28),
                "a6" => (297.64, 419.53),
                "letter" => (612.0, 792.0),
                "legal" => (612.0, 1008.0),
                _ => (288.0, 432.0),
            }
        };
        // Les cotes personnalisees sont bornees, comme en amont.
        if page_size == "custom" {
            for (name, points) in [("width", points_width), ("height", points_height)] {
                if !(36.0..=14_400.0).contains(&points) {
                    let message = if unit == "in" {
                        "Custom page sides must be 0.5-200 in"
                    } else {
                        "Custom page sides must be 12.7-5080 mm"
                    };
                    return Err(ToolError::invalid_at(name, message));
                }
            }
        }

        let input = ctx.input()?;
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let base = base_name(&input.filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_resized.pdf"));
        pdf_engine::resize(
            &in_path,
            points_width,
            points_height,
            keep_orientation,
            &out_path,
        )?;
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        pdf_output(&format!("{base}_resized.pdf"), data)
    }
}

// ── nup-pdf ───────────────────────────────────────────────────────

/// Outil nup-pdf : plusieurs pages par feuille.
pub struct NupPdf;

impl ToolHandler for NupPdf {
    fn id(&self) -> &'static str {
        "nup-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [bounded_int("perSheet", 2.0, 16.0, 2.0)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let per_sheet = settings
            .get("perSheet")
            .and_then(|v| v.as_f64())
            .unwrap_or(2.0) as u32;
        if !matches!(per_sheet, 2 | 3 | 4 | 8 | 9 | 12 | 16) {
            return Err(ToolError::invalid_at(
                "perSheet",
                "Invalid n-up value. Must be one of: 2, 3, 4, 8, 9, 12, 16",
            ));
        }
        let input = ctx.input()?;
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let base = base_name(&input.filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_nup.pdf"));
        pdf_engine::nup(&in_path, per_sheet, &out_path)?;
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        pdf_output(&format!("{base}_nup.pdf"), data)
    }
}

// ── booklet-pdf ───────────────────────────────────────────────────

/// Outil booklet-pdf : imposition en brochure.
pub struct BookletPdf;

impl ToolHandler for BookletPdf {
    fn id(&self) -> &'static str {
        "booklet-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [bounded_int("perSheet", 2.0, 8.0, 2.0)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let per_sheet = settings
            .get("perSheet")
            .and_then(|v| v.as_f64())
            .unwrap_or(2.0) as u32;
        if !matches!(per_sheet, 2 | 4 | 6 | 8) {
            return Err(ToolError::invalid_at(
                "perSheet",
                "Invalid booklet value. Must be one of: 2, 4, 6, 8",
            ));
        }
        let input = ctx.input()?;
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let base = base_name(&input.filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_booklet.pdf"));
        pdf_engine::booklet(&in_path, per_sheet, &out_path)?;
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        pdf_output(&format!("{base}_booklet.pdf"), data)
    }
}

// ── watermark-pdf ─────────────────────────────────────────────────

/// Outil watermark-pdf : filigrane texte sur toutes les pages.
pub struct WatermarkPdf;

impl ToolHandler for WatermarkPdf {
    fn id(&self) -> &'static str {
        "watermark-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text_required("text", 200),
            Field::enumeration(
                "position",
                &["tl", "tc", "tr", "l", "c", "r", "bl", "bc", "br"],
                Some("c"),
            ),
            bounded_int("fontSize", 6.0, 72.0, 48.0),
            bounded("opacity", 0.05, 1.0, 0.3),
            bounded("rotation", -180.0, 180.0, 45.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let text = settings
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if text.trim().is_empty() {
            return Err(ToolError::invalid_at("text", "Watermark text cannot be blank"));
        }
        let position = settings
            .get("position")
            .and_then(|v| v.as_str())
            .unwrap_or("c")
            .to_string();
        let font_size = settings
            .get("fontSize")
            .and_then(|v| v.as_f64())
            .unwrap_or(48.0);
        let opacity = settings
            .get("opacity")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.3);
        let rotation = settings
            .get("rotation")
            .and_then(|v| v.as_f64())
            .unwrap_or(45.0);

        let input = ctx.input()?;
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let base = base_name(&input.filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_watermarked.pdf"));
        pdf_engine::text_stamp(
            &in_path,
            &text,
            &position,
            font_size,
            opacity,
            rotation,
            &out_path,
        )?;
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        pdf_output(&format!("{base}_watermarked.pdf"), data)
    }
}

// ── pdf-page-numbers ──────────────────────────────────────────────

/// Outil pdf-page-numbers : numerote les pages.
pub struct PdfPageNumbers;

impl ToolHandler for PdfPageNumbers {
    fn id(&self) -> &'static str {
        "pdf-page-numbers"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "position",
                &["bl", "bc", "br", "tl", "tc", "tr"],
                Some("bc"),
            ),
            bounded_int("fontSize", 6.0, 24.0, 10.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let position = settings
            .get("position")
            .and_then(|v| v.as_str())
            .unwrap_or("bc")
            .to_string();
        let font_size = settings
            .get("fontSize")
            .and_then(|v| v.as_f64())
            .unwrap_or(10.0);

        let input = ctx.input()?;
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let base = base_name(&input.filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_numbered.pdf"));
        pdf_engine::text_stamp(
            &in_path,
            "Page %p of %P",
            &position,
            font_size,
            1.0,
            0.0,
            &out_path,
        )?;
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        pdf_output(&format!("{base}_numbered.pdf"), data)
    }
}

// ── flatten-pdf ───────────────────────────────────────────────────

/// Outil flatten-pdf : aplatit les annotations et les formulaires.
pub struct FlattenPdf;

impl ToolHandler for FlattenPdf {
    fn id(&self) -> &'static str {
        "flatten-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        schema::validate(&ctx.settings, &[])?;
        let input = ctx.input()?;
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let base = base_name(&input.filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_flattened.pdf"));
        pdf_engine::gs_flatten(&in_path, &out_path)?;
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        pdf_output(&format!("{base}_flattened.pdf"), data)
    }
}

// ── grayscale-pdf ─────────────────────────────────────────────────

/// Outil grayscale-pdf : passe le document en niveaux de gris.
pub struct GrayscalePdf;

impl ToolHandler for GrayscalePdf {
    fn id(&self) -> &'static str {
        "grayscale-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        schema::validate(&ctx.settings, &[])?;
        let input = ctx.input()?;
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let base = base_name(&input.filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_grayscale.pdf"));
        pdf_engine::gs_grayscale(&in_path, &out_path)?;
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        pdf_output(&format!("{base}_grayscale.pdf"), data)
    }
}

// ── pdfa-convert ──────────────────────────────────────────────────

/// Outil pdfa-convert : convertit le document en PDF/A-2b.
pub struct PdfaConvert;

impl ToolHandler for PdfaConvert {
    fn id(&self) -> &'static str {
        "pdfa-convert"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        schema::validate(&ctx.settings, &[])?;
        let input = ctx.input()?;
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let base = base_name(&input.filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_pdfa.pdf"));
        pdf_engine::gs_pdfa(&in_path, &out_path)?;
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        pdf_output(&format!("{base}_pdfa.pdf"), data)
    }
}

// ── compress-pdf ──────────────────────────────────────────────────

/// L'axe de qualite unique shared par les deux modes.
///
/// La qualite 1..100 separe la resolution (150 a 300 points par pouce) et la
/// qualite JPEG (0,1 a 2,5). La taille de sortie croit avec la qualite.
pub fn params_for_quality(quality: f64) -> (f64, f64) {
    let clamped = quality.round().clamp(1.0, 100.0);
    let dpi = if clamped >= 50.0 {
        300.0
    } else {
        (150.0 + ((300.0 - 150.0) * clamped) / 50.0).round()
    };
    let factor = 0.1 + 2.4 * ((100.0 - clamped) / 99.0).powf(1.5);
    (dpi, factor)
}

/// Outil compress-pdf : compresse par qualite ou vise une taille cible.
pub struct CompressPdf;

impl ToolHandler for CompressPdf {
    fn id(&self) -> &'static str {
        "compress-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("mode", &["quality", "targetSize"], Some("quality")),
            bounded_int("quality", 1.0, 100.0, 75.0),
            bounded("targetSizeKb", 1.0, 1_000_000.0, 100.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let mode = settings
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("quality")
            .to_string();
        let quality = settings
            .get("quality")
            .and_then(|v| v.as_f64())
            .unwrap_or(75.0);
        let target_kb = settings.get("targetSizeKb").and_then(|v| v.as_f64());

        let input = ctx.input()?;
        let in_path = stage(ctx, &input.filename, &input.data)?;
        let base = base_name(&input.filename);
        let out_path = ctx.scratch_dir.join(format!("{base}_compressed.pdf"));

        let mut result = Value::Null;
        if mode == "targetSize" {
            let Some(target_kb) = target_kb else {
                return Err(ToolError::invalid_at(
                    "targetSizeKb",
                    "targetSizeKb is required when mode is targetSize",
                ));
            };
            let target_bytes = target_kb * 1024.0;
            // Recherche dichotomique de la plus grande sortie qui tient sous la
            // cible.
            let mut low = 1i64;
            let mut high = 100i64;
            let mut best: Option<(PathBuf, u64)> = None;
            let mut smallest: Option<(PathBuf, u64)> = None;
            for iteration in 0..8 {
                if low > high {
                    break;
                }
                let q = ((low + high) / 2) as f64;
                let (dpi, factor) = params_for_quality(q);
                let candidate = ctx
                    .scratch_dir
                    .join(format!("cand-q{}.pdf", q.round() as i64));
                pdf_engine::gs_compress_tuned(&in_path, &candidate, dpi, factor)?;
                let size = std::fs::metadata(&candidate)
                    .map_err(|e| ToolError::failed(e.to_string()))?
                    .len();
                let entry = (candidate, size);
                if smallest.as_ref().map(|other| size < other.1).unwrap_or(true) {
                    smallest = Some(entry.clone());
                }
                if (size as f64) <= target_bytes {
                    let better = best.as_ref().map(|other| size > other.1).unwrap_or(true);
                    if better {
                        best = Some(entry);
                    }
                    if (size as f64) >= target_bytes * 0.9 {
                        break;
                    }
                    low = q as i64 + 1;
                } else {
                    high = q as i64 - 1;
                }
                let _ = iteration;
            }
            let chosen = best.or(smallest).ok_or_else(|| {
                ToolError::failed("No compression candidate was produced")
            })?;
            // Un outil de compression ne doit jamais grossir le fichier.
            if chosen.1 >= input.data.len() as u64 {
                std::fs::write(&out_path, &input.data).map_err(|e| ToolError::failed(e.to_string()))?;
            } else {
                std::fs::copy(&chosen.0, &out_path).map_err(|e| ToolError::failed(e.to_string()))?;
            }
            let final_size = std::fs::metadata(&out_path)
                .map_err(|e| ToolError::failed(e.to_string()))?
                .len();
            result = json!({
                "targetKb": target_kb,
                "targetMet": (final_size as f64) <= target_bytes,
            });
        } else {
            let (dpi, factor) = params_for_quality(quality);
            pdf_engine::gs_compress_tuned(&in_path, &out_path, dpi, factor)?;
            let size = std::fs::metadata(&out_path)
                .map_err(|e| ToolError::failed(e.to_string()))?
                .len();
            if size >= input.data.len() as u64 {
                std::fs::write(&out_path, &input.data).map_err(|e| ToolError::failed(e.to_string()))?;
            }
        }

        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}_compressed.pdf"),
            content_type: "application/pdf".to_string(),
            data,
            warnings: Vec::new(),
            result,
            extra_files: Vec::new(),
        }))
    }
}
