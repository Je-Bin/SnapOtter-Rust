//! Outils PDF, pilotés par qpdf comme en amont.
//!
//! Les commandes qpdf, les codes de sortie et la classification des erreurs
//! sont repris de packages/doc-engine/src/qpdf.ts et pdf-ops.ts de l'instance
//! en service.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::Value;

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Duree maximale d'un appel qpdf, comme en amont (60 s).
const QPDF_TIMEOUT_MS: u64 = 60_000;

/// Code d'erreur quand la plage de pages sort du document.
pub const PAGE_OUT_OF_RANGE: &str = "PAGE_OUT_OF_RANGE";
/// Code d'erreur quand la plage de pages est mal formee.
pub const INVALID_PAGE_RANGE: &str = "INVALID_PAGE_RANGE";
/// Code d'erreur quand le PDF est protege par un mot de passe.
pub const PDF_PASSWORD_PROTECTED: &str = "PDF_PASSWORD_PROTECTED";

/// Chemin du binaire qpdf (QPDF_PATH ou qpdf dans le PATH).
fn qpdf_binary() -> String {
    std::env::var("QPDF_PATH").unwrap_or_else(|_| "qpdf".to_string())
}

/// Erreur d'entree produite par qpdf, deduite de sa sortie d'erreur.
fn qpdf_input_error(detail: &str) -> Option<ToolError> {
    let lower = detail.to_lowercase();
    if lower.contains("in numeric range") {
        let code = if lower.contains("out of range") {
            PAGE_OUT_OF_RANGE
        } else {
            INVALID_PAGE_RANGE
        };
        return Some(ToolError::invalid_with_code(
            code,
            "The page range doesn't match this PDF's pages.",
        ));
    }
    if detail
        .lines()
        .any(|line| line.trim_end().ends_with(": invalid password"))
    {
        return Some(ToolError::invalid_with_code(
            PDF_PASSWORD_PROTECTED,
            "This PDF is password-protected.",
        ));
    }
    None
}

/// Execute qpdf et rend sa sortie standard.
///
/// Codes de sortie qpdf : 0 = succes, 3 = succes avec avertissements, 2 =
/// erreur. Comme en amont, les erreurs d'entree (plage de pages, mot de
/// passe) sont reconnues sur la sortie d'erreur.
pub fn run_qpdf(args: &[String]) -> Result<String, ToolError> {
    let binary = qpdf_binary();
    let mut command = Command::new(&binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ToolError::unsupported(
                "qpdf binary not found (set QPDF_PATH or install qpdf)",
            ));
        }
        Err(err) => return Err(ToolError::failed(format!("spawn {binary}: {err}"))),
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let handle = std::thread::spawn(move || {
        let mut out = String::new();
        let mut err = String::new();
        if let Some(mut stdout) = stdout {
            let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
        }
        if let Some(mut stderr) = stderr {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
        }
        (out, err)
    });

    let (sender, receiver) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let status = child.wait();
        let _ = sender.send(status);
    });

    let status = match receiver.recv_timeout(Duration::from_millis(QPDF_TIMEOUT_MS)) {
        Ok(status) => status,
        Err(_) => {
            let _ = waiter;
            return Err(ToolError::failed(format!(
                "qpdf timed out after {}s",
                QPDF_TIMEOUT_MS / 1000
            )));
        }
    };
    let (out, err) = handle.join().unwrap_or_default();
    let status = status.map_err(|e| ToolError::failed(format!("qpdf: {e}")))?;
    let code = status.code().unwrap_or(-1);
    if code == 0 || code == 3 {
        return Ok(out);
    }
    let detail = if err.trim().is_empty() {
        out.chars().rev().take(1000).collect::<String>()
    } else {
        err.chars().rev().take(1000).collect::<String>()
    };
    if code == 2 {
        if let Some(error) = qpdf_input_error(&detail) {
            return Err(error);
        }
    }
    Err(ToolError::failed(format!("qpdf exited {code}: {detail}")))
}

/// Extrait la couche texte d'un PDF avec poppler.
///
/// Le saut de formulaire qui separe les pages est conserve : l'appelant
/// decide comment le rendre.
pub fn run_pdftotext(input: &Path, output: &Path) -> Result<(), ToolError> {
    let output = Command::new("pdftotext")
        .arg(input)
        .arg(output)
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
    Ok(())
}

/// Nombre de pages d'un PDF.
pub fn qpdf_page_count(path: &Path) -> Result<u32, ToolError> {
    let out = run_qpdf(&["--show-npages".to_string(), path.to_string_lossy().into_owned()])?;
    out.trim()
        .parse::<u32>()
        .map_err(|_| ToolError::failed(format!("qpdf returned a non-numeric page count: {}", out.trim())))
}

/// Le PDF demande-t-il un mot de passe ?
pub fn qpdf_requires_password(path: &Path) -> Result<bool, ToolError> {
    let binary = qpdf_binary();
    let output = Command::new(&binary)
        .arg("--requires-password")
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| ToolError::failed(format!("qpdf: {err}")))?;
    Ok(output.status.code() == Some(0))
}

/// Verifie la structure d'un PDF.
pub fn qpdf_check(path: &Path) -> Result<(), ToolError> {
    run_qpdf(&["--check".to_string(), path.to_string_lossy().into_owned()]).map(|_| ())
}

/// Fusionne des PDF (au moins deux), pages entieres, ordre des entrees.
pub fn qpdf_merge(inputs: &[PathBuf], out: &Path) -> Result<(), ToolError> {
    if inputs.len() < 2 {
        return Err(ToolError::invalid("qpdfMerge needs at least two inputs"));
    }
    let mut args: Vec<String> = vec!["--empty".to_string(), "--pages".to_string()];
    for input in inputs {
        args.push(input.to_string_lossy().into_owned());
    }
    args.push("--".to_string());
    args.push(out.to_string_lossy().into_owned());
    run_qpdf(&args).map(|_| ())
}

/// Extrait une plage de pages (syntaxe qpdf).
pub fn qpdf_split_ranges(input: &Path, range: &str, out: &Path) -> Result<(), ToolError> {
    assert_valid_range(range)?;
    run_qpdf(&[
        input.to_string_lossy().into_owned(),
        "--pages".to_string(),
        ".".to_string(),
        range.to_string(),
        "--".to_string(),
        out.to_string_lossy().into_owned(),
    ])
    .map(|_| ())
}

/// Tourne les pages d'une plage.
pub fn qpdf_rotate(
    input: &Path,
    angle: u32,
    range: &str,
    out: &Path,
) -> Result<(), ToolError> {
    assert_valid_range(range)?;
    run_qpdf(&[
        format!("--rotate=+{angle}:{range}"),
        input.to_string_lossy().into_owned(),
        out.to_string_lossy().into_owned(),
    ])
    .map(|_| ())
}

/// Applique une specification de pages a un document.
pub fn qpdf_pages_spec(input: &Path, spec: &str, out: &Path) -> Result<(), ToolError> {
    assert_valid_range(spec)?;
    run_qpdf(&[
        input.to_string_lossy().into_owned(),
        "--pages".to_string(),
        ".".to_string(),
        spec.to_string(),
        "--".to_string(),
        out.to_string_lossy().into_owned(),
    ])
    .map(|_| ())
}

/// Chiffre un PDF en AES-256 via un fichier de travail qpdf.
///
/// Les mots de passe ne passent jamais dans argv : qpdf lit un fichier JSON
/// de tache, supprime dans un finally.
pub fn qpdf_encrypt(
    input: &Path,
    user_password: &str,
    owner_password: &str,
    out: &Path,
) -> Result<(), ToolError> {
    assert_password(user_password)?;
    assert_password(owner_password)?;
    let job_path = std::env::temp_dir().join(format!("snapotter-qpdf-job-{}.json", uuid::Uuid::new_v4()));
    let job = serde_json::json!({
        "inputFile": input.to_string_lossy(),
        "outputFile": out.to_string_lossy(),
        "encrypt": {
            "userPassword": user_password,
            "ownerPassword": owner_password,
            "256bit": {},
        },
    });
    {
        let mut file = std::fs::File::create(&job_path)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        file.write_all(job.to_string().as_bytes())
            .map_err(|e| ToolError::failed(e.to_string()))?;
        set_private_permissions(&job_path);
    }
    let result = run_qpdf(&[format!("--job-json-file={}", job_path.to_string_lossy())]);
    let _ = std::fs::remove_file(&job_path);
    result.map(|_| ())
}

/// Rend le fichier inaccessible aux autres comptes.
fn set_private_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

/// Dechiffre un PDF avec un mot de passe connu.
pub fn qpdf_decrypt(input: &Path, password: &str, out: &Path) -> Result<(), ToolError> {
    assert_password(password)?;
    run_qpdf(&[
        format!("--password={password}"),
        "--decrypt".to_string(),
        input.to_string_lossy().into_owned(),
        out.to_string_lossy().into_owned(),
    ])
    .map(|_| ())
}

/// Repare un PDF endommage.
pub fn qpdf_repair(input: &Path, out: &Path) -> Result<(), ToolError> {
    run_qpdf(&[
        input.to_string_lossy().into_owned(),
        out.to_string_lossy().into_owned(),
    ])
    .map(|_| ())
}

/// Linearise un PDF.
pub fn qpdf_linearize(input: &Path, out: &Path) -> Result<(), ToolError> {
    run_qpdf(&[
        "--linearize".to_string(),
        input.to_string_lossy().into_owned(),
        out.to_string_lossy().into_owned(),
    ])
    .map(|_| ())
}

/// Un mot de passe doit faire 1 a 256 caracteres.
fn assert_password(password: &str) -> Result<(), ToolError> {
    if password.is_empty() || password.chars().count() > 256 {
        return Err(ToolError::invalid("Password must be 1-256 characters"));
    }
    Ok(())
}

/// Une plage qpdf : chiffres, virgules, tirets, r et z.
pub fn assert_valid_range(range: &str) -> Result<(), ToolError> {
    let valid = !range.is_empty()
        && range.len() <= 200
        && range
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == ',' || c == '-')
        && range
            .chars()
            .next()
            .map(|c| c.is_ascii_digit() || c == 'r' || c == 'z')
            .unwrap_or(false);
    if !valid {
        let short: String = range.chars().take(50).collect();
        return Err(ToolError::invalid(format!("Invalid page range: {short}")));
    }
    Ok(())
}

/// Etend une specification de pages en numeros (1 base).
pub fn parse_page_spec(spec: &str, total: u32) -> Result<BTreeSet<u32>, ToolError> {
    if total < 1 {
        return Err(ToolError::failed("Total page count must be a positive integer"));
    }
    let mut result = BTreeSet::new();
    let parts: Vec<&str> = spec.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err(ToolError::invalid_with_code(
            INVALID_PAGE_RANGE,
            "Empty page specification",
        ));
    }
    for part in parts {
        if part.contains('-') {
            let bounds: Vec<&str> = part.split('-').collect();
            if bounds.len() != 2 {
                let short: String = part.chars().take(50).collect();
                return Err(ToolError::invalid_with_code(
                    INVALID_PAGE_RANGE,
                    format!("Invalid page range: {short}"),
                ));
            }
            let start = resolve_token(bounds[0], total)?;
            let end = resolve_token(bounds[1], total)?;
            let (lo, hi) = (start.min(end), start.max(end));
            for page in lo..=hi {
                result.insert(page);
            }
        } else {
            result.insert(resolve_token(part, total)?);
        }
    }
    Ok(result)
}

/// Resout un jeton de page (N, rN, z).
fn resolve_token(token: &str, total: u32) -> Result<u32, ToolError> {
    let text = token.trim().to_lowercase();
    let page = if text == "z" {
        total
    } else if let Some(rest) = text.strip_prefix('r') {
        let n: u32 = rest.parse().map_err(|_| {
            let short: String = token.chars().take(20).collect();
            ToolError::invalid_with_code(
                INVALID_PAGE_RANGE,
                format!("Invalid reverse page index: {short}"),
            )
        })?;
        if n < 1 {
            let short: String = token.chars().take(20).collect();
            return Err(ToolError::invalid_with_code(
                INVALID_PAGE_RANGE,
                format!("Invalid reverse page index: {short}"),
            ));
        }
        total.saturating_sub(n - 1)
    } else if text.chars().all(|c| c.is_ascii_digit()) && !text.is_empty() {
        let page: u32 = text.parse().map_err(|_| {
            let short: String = token.chars().take(20).collect();
            ToolError::invalid_with_code(
                INVALID_PAGE_RANGE,
                format!("Invalid page number: {short}"),
            )
        })?;
        if page < 1 {
            return Err(ToolError::invalid_with_code(
                PAGE_OUT_OF_RANGE,
                format!("Page {page} is out of range for a {total}-page document"),
            ));
        }
        page
    } else {
        let short: String = token.chars().take(20).collect();
        return Err(ToolError::invalid_with_code(
            INVALID_PAGE_RANGE,
            format!("Invalid page number: {short}"),
        ));
    };
    if page > total {
        return Err(ToolError::invalid_with_code(
            PAGE_OUT_OF_RANGE,
            format!("Page {page} is out of range for a {total}-page document"),
        ));
    }
    Ok(page)
}

/// Compacte une liste de pages en plages qpdf.
pub fn compress_page_runs(pages: &[u32]) -> String {
    if pages.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut run_start = pages[0];
    let mut run_end = pages[0];
    for page in &pages[1..] {
        if *page == run_end + 1 {
            run_end = *page;
        } else {
            parts.push(if run_start == run_end {
                format!("{run_start}")
            } else {
                format!("{run_start}-{run_end}")
            });
            run_start = *page;
            run_end = *page;
        }
    }
    parts.push(if run_start == run_end {
        format!("{run_start}")
    } else {
        format!("{run_start}-{run_end}")
    });
    parts.join(",")
}

/// Ecrit l'entree dans le repertoire de travail et rend son chemin.
fn stage_input(ctx: &ToolContext, index: usize, filename: &str, data: &[u8]) -> Result<PathBuf, ToolError> {
    let safe: String = filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let path = ctx.scratch_dir.join(format!("in-{index}-{safe}"));
    std::fs::create_dir_all(&ctx.scratch_dir).map_err(|e| ToolError::failed(e.to_string()))?;
    std::fs::write(&path, data).map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(path)
}

/// Nom de base d'un fichier (sans extension).
fn base_name(filename: &str) -> String {
    filename
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| filename.to_string())
}

/// Rend le fichier produit par un outil PDF.
fn pdf_output(filename: &str, path: &Path) -> Result<ToolOutcome, ToolError> {
    let data = std::fs::read(path).map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: "application/pdf".to_string(),
        data,
        warnings: Vec::new(),
            extra_files: Vec::new(),
        result: Value::Null,
    }))
}

/// Outil merge-pdf : fusionne plusieurs PDF.
pub struct MergePdf;

impl ToolHandler for MergePdf {
    fn id(&self) -> &'static str {
        "merge-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid("Merging needs at least two PDFs"));
        }
        let mut paths = Vec::new();
        for (index, input) in ctx.inputs.iter().enumerate() {
            paths.push(stage_input(ctx, index, &input.filename, &input.data)?);
        }
        let out = ctx.scratch_dir.join("merged.pdf");
        qpdf_merge(&paths, &out)?;
        pdf_output("merged.pdf", &out)
    }
}

/// Outil split-pdf : extrait une plage ou decoupe en morceaux.
pub struct SplitPdf;

impl ToolHandler for SplitPdf {
    fn id(&self) -> &'static str {
        "split-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("mode", &["range", "every"], Some("range")),
            Field::text("range", None),
            Field::number_optional("everyN"),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let mode = settings.get("mode").and_then(|v| v.as_str()).unwrap_or("range");
        let range = settings.get("range").and_then(|v| v.as_str()).map(|s| s.to_string());
        let every_n = settings.get("everyN").and_then(|v| v.as_f64()).map(|v| v as u32);
        if mode == "range" && range.is_none() {
            return Err(ToolError::invalid_at(
            "range",
            "range required for range mode; everyN required for every mode",
        ));
        }
        if mode == "every" && every_n.is_none() {
            return Err(ToolError::invalid_at(
            "everyN",
            "range required for range mode; everyN required for every mode",
        ));
        }

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;

        if mode == "range" {
            let range = range.unwrap_or_default();
            let total = qpdf_page_count(&in_path)?;
            parse_page_spec(&range, total)?;
            let out = ctx.scratch_dir.join(format!("{base}_pages.pdf"));
            qpdf_split_ranges(&in_path, &range, &out)?;
            return pdf_output(&format!("{base}_pages.pdf"), &out);
        }

        let n = every_n.unwrap_or(1);
        let total = qpdf_page_count(&in_path)?;
        let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
        let mut start = 1u32;
        while start <= total {
            let end = (start + n - 1).min(total);
            let part_path = ctx.scratch_dir.join(format!("part-{}.pdf", parts.len() + 1));
            qpdf_split_ranges(&in_path, &format!("{start}-{end}"), &part_path)?;
            let data = std::fs::read(&part_path).map_err(|e| ToolError::failed(e.to_string()))?;
            parts.push((format!("part-{}.pdf", parts.len() + 1), data));
            start = end + 1;
        }

        let mut buffer = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buffer);
            let options = zip::write::FileOptions::<()>::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, data) in &parts {
                zip.start_file(name, options)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                zip.write_all(data)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
            }
            zip.finish().map_err(|e| ToolError::failed(e.to_string()))?;
        }
        let filename = format!("{base}_parts.zip");
        Ok(ToolOutcome::File(ToolOutput {
            filename,
            content_type: "application/zip".to_string(),
            data: buffer.into_inner(),
            warnings: Vec::new(),
            extra_files: Vec::new(),
            result: Value::Null,
        }))
    }
}

/// Outil rotate-pdf : tourne les pages.
pub struct RotatePdf;

impl ToolHandler for RotatePdf {
    fn id(&self) -> &'static str {
        "rotate-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        // L'angle est un nombre (zod literal 90 | 180 | 270), pas une chaine.
        let fields = [
            Field {
                name: "angle",
                kind: schema::FieldKind::Number {
                    min: None,
                    max: None,
                    integer: true,
                    positive: false,
                    default: Some(90.0),
                },
                required: false,
            },
            Field::text("range", Some("1-z")),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let angle: u32 = settings
            .get("angle")
            .and_then(|v| v.as_f64())
            .map(|v| v as u32)
            .unwrap_or(90);
        if !matches!(angle, 90 | 180 | 270) {
            return Err(ToolError::invalid_at(
                "angle",
                "Invalid enum value. Expected 90 | 180 | 270",
            ));
        }
        let range = settings
            .get("range")
            .and_then(|v| v.as_str())
            .unwrap_or("1-z")
            .to_string();

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let total = qpdf_page_count(&in_path)?;
        parse_page_spec(&range, total)?;
        let out = ctx.scratch_dir.join(format!("{base}_rotated.pdf"));
        qpdf_rotate(&in_path, angle, &range, &out)?;
        pdf_output(&format!("{base}_rotated.pdf"), &out)
    }
}

/// Outil extract-pages : extrait une plage de pages.
pub struct ExtractPages;

impl ToolHandler for ExtractPages {
    fn id(&self) -> &'static str {
        "extract-pages"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::text_required("range", 200)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let range = settings
            .get("range")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let total = qpdf_page_count(&in_path)?;
        parse_page_spec(&range, total)?;
        let out = ctx.scratch_dir.join(format!("{base}_extracted.pdf"));
        qpdf_pages_spec(&in_path, &range, &out)?;
        pdf_output(&format!("{base}_extracted.pdf"), &out)
    }
}

/// Outil remove-pages : retire des pages.
pub struct RemovePages;

impl ToolHandler for RemovePages {
    fn id(&self) -> &'static str {
        "remove-pages"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::text_required("pages", 200)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let pages = settings
            .get("pages")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let total = qpdf_page_count(&in_path)?;
        let remove_set = parse_page_spec(&pages, total)?;
        let keep: Vec<u32> = (1..=total).filter(|page| !remove_set.contains(page)).collect();
        if keep.is_empty() {
            return Err(ToolError::invalid_with_code(
                "CANNOT_REMOVE_ALL_PAGES",
                "Cannot remove every page from the document",
            ));
        }
        let keep_spec = compress_page_runs(&keep);
        let out = ctx.scratch_dir.join(format!("{base}_removed.pdf"));
        qpdf_pages_spec(&in_path, &keep_spec, &out)?;
        pdf_output(&format!("{base}_removed.pdf"), &out)
    }
}

/// Outil protect-pdf : chiffre le document.
pub struct ProtectPdf;

impl ToolHandler for ProtectPdf {
    fn id(&self) -> &'static str {
        "protect-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text_required("userPassword", 256),
            Field::text("ownerPassword", None),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let user_password = settings
            .get("userPassword")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let owner_password = settings
            .get("ownerPassword")
            .and_then(|v| v.as_str())
            .unwrap_or(&user_password)
            .to_string();

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out = ctx.scratch_dir.join(format!("{base}_protected.pdf"));
        qpdf_encrypt(&in_path, &user_password, &owner_password, &out)?;
        pdf_output(&format!("{base}_protected.pdf"), &out)
    }
}

/// Outil unlock-pdf : dechiffre le document.
pub struct UnlockPdf;

impl ToolHandler for UnlockPdf {
    fn id(&self) -> &'static str {
        "unlock-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::text_required("password", 256)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let password = settings
            .get("password")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out = ctx.scratch_dir.join(format!("{base}_unlocked.pdf"));
        qpdf_decrypt(&in_path, &password, &out).map_err(|err| {
            if err.code.as_deref() == Some(PDF_PASSWORD_PROTECTED) {
                ToolError::invalid_with_code(
                    PDF_PASSWORD_PROTECTED,
                    "The password is incorrect",
                )
            } else {
                err
            }
        })?;
        pdf_output(&format!("{base}_unlocked.pdf"), &out)
    }
}

/// Outil repair-pdf : repare un PDF endommage.
pub struct RepairPdf;

impl ToolHandler for RepairPdf {
    fn id(&self) -> &'static str {
        "repair-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out = ctx.scratch_dir.join(format!("{base}_repaired.pdf"));
        qpdf_repair(&in_path, &out)?;
        pdf_output(&format!("{base}_repaired.pdf"), &out)
    }
}

/// Outil linearize-pdf : linearise le document.
pub struct LinearizePdf;

impl ToolHandler for LinearizePdf {
    fn id(&self) -> &'static str {
        "linearize-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out = ctx.scratch_dir.join(format!("{base}_linearized.pdf"));
        qpdf_linearize(&in_path, &out)?;
        pdf_output(&format!("{base}_linearized.pdf"), &out)
    }
}