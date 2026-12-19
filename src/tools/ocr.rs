//! Extraction de texte : OCR d'images et de PDF, par Tesseract.
//!
//! Le niveau rapide de l'amont s'appuie sur Tesseract ; le port fait de
//! meme, et detecte le script quand la langue est automatique.

use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Les deux ensembles de langues essayes par l'amont en mode automatique.
const AUTO_LATIN_LANGUAGES: &str = "eng+deu+fra+spa";
const AUTO_CJK_LANGUAGES: &str = "jpn+chi_sim";

/// Seuil de presence CJK pour retenir la famille CJK (amont).
const AUTO_CJK_MIN_SCRIPT_RATIO: f64 = 0.18;
/// Ratio CJK qui suffit a lui seul (amont).
const AUTO_CJK_STRONG_SCRIPT_RATIO: f64 = 0.3;
/// Nombre de caracteres CJK qui autorise la comparaison des lectures (amont).
const AUTO_CJK_COMPARATIVE_MIN_CHARACTERS: usize = 5;

/// Les langues de l'amont et le modele Tesseract correspondant.
fn tesseract_language(language: &str) -> Option<&'static str> {
    match language {
        "en" => Some("eng"),
        "de" => Some("deu"),
        "fr" => Some("fra"),
        "es" => Some("spa"),
        "zh" => Some("chi_sim"),
        "ja" => Some("jpn"),
        "ko" => Some("kor"),
        "ar" => Some("ara"),
        _ => None,
    }
}

/// Detecte le script de l'image, comme le fait le mode automatique.
fn detect_script(path: &Path) -> Option<&'static str> {
    let output = Command::new("tesseract")
        .arg(path)
        .arg("stdout")
        .arg("--psm")
        .arg("0")
        .arg("-l")
        .arg("osd")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("Script:") else {
            continue;
        };
        return match rest.trim() {
            "Japanese" => Some("jpn"),
            "Han" | "Chinese" => Some("chi_sim"),
            "Hangul" | "Korean" => Some("kor"),
            "Arabic" => Some("ara"),
            "Latin" => Some("eng"),
            "Cyrillic" => Some("eng"),
            "Greek" => Some("eng"),
            "Hebrew" => Some("eng"),
            "Devanagari" => Some("eng"),
            _ => None,
        };
    }
    None
}

/// Execute Tesseract sur une image et rend le texte extrait.
///
/// Le mode automatique de Tesseract (psm 3) laisse passer les images a peu
/// de texte ; le mode « bloc uniforme » (psm 6) les lit, et le mode « texte
/// dispersé » (psm 11) sert de repli.
fn run_tesseract(path: &Path, language: Option<&str>) -> Result<String, ToolError> {
    // Les deux dispositions sont mesurees : le mode « texte dispersé »
    // ne remplace le mode « bloc uniforme » que si son gain est net.
    let block = tesseract_tsv(path, language, 6);
    let sparse = tesseract_tsv(path, language, 11);
    match (block, sparse) {
        (Some(block), Some(sparse)) => {
            if sparse.score >= block.score + 0.25 {
                Ok(sparse.text)
            } else {
                Ok(block.text)
            }
        }
        (Some(block), None) => Ok(block.text),
        (None, Some(sparse)) => Ok(sparse.text),
        (None, None) => tesseract_once(path, language, 6),
    }
}

/// Une disposition de texte, son score et le temoignage de script.
struct Layout {
    text: String,
    score: f64,
    /// Les caracteres CJK lus : temoignage d'un texte CJK.
    cjk_characters: usize,
    /// Les caracteres visibles lus.
    visible_characters: usize,
}

/// Le caractere appartient-il aux plages CJK de l'amont ?
fn is_cjk_character(character: char) -> bool {
    let code = character as u32;
    (0x3040..=0x30ff).contains(&code)
        || (0x3400..=0x9fff).contains(&code)
        || (0xac00..=0xd7af).contains(&code)
        || (0x1100..=0x11ff).contains(&code)
}

/// Le score d'une disposition, comme l'amont : la couverture de confiance
/// des caracteres, ponderee par le logarithme du nombre de caracteres bien
/// lus. Le mode « texte dispersé » (psm 11) ne remplace le mode « bloc
/// uniforme » (psm 6) que si son gain est net.
fn parse_tsv(tsv: &str) -> Option<Layout> {
    let mut lines: Vec<(String, Vec<String>)> = Vec::new();
    let mut words: Vec<(usize, f64)> = Vec::new();
    for row in tsv.lines().skip(1) {
        if row.is_empty() {
            continue;
        }
        let fields: Vec<&str> = row.split('\t').collect();
        if fields.len() < 12 || !matches!(fields[0], "1" | "2" | "3" | "4" | "5") {
            continue;
        }
        if fields[0] != "5" {
            continue;
        }
        let text = fields[11..].join("\t").trim().to_string();
        if text.is_empty() {
            continue;
        }
        let confidence: f64 = fields[10].parse().ok()?;
        if !(0.0..=100.0).contains(&confidence) {
            return None;
        }
        let key = fields[1..5].join(":");
        match lines.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, words_line)) => words_line.push(text.clone()),
            None => lines.push((key, vec![text.clone()])),
        }
        let characters = text.chars().filter(|c| !c.is_whitespace()).count();
        words.push((characters, confidence / 100.0));
    }
    let text = lines
        .iter()
        .map(|(_, words_line)| words_line.join(" "))
        .collect::<Vec<String>>()
        .join("\n");
    let visible: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    let cjk_characters = visible.iter().filter(|c| is_cjk_character(**c)).count();
    let visible_characters = visible.len();
    let character_count: usize = words.iter().map(|(count, _)| *count).sum();
    if character_count == 0 {
        return Some(Layout {
            text,
            score: 0.0,
            cjk_characters,
            visible_characters,
        });
    }
    let coverage: f64 = words
        .iter()
        .map(|(count, confidence)| *count as f64 * confidence)
        .sum::<f64>()
        / character_count as f64;
    let high_confidence: f64 = words
        .iter()
        .map(|(count, confidence)| {
            *count as f64 * ((confidence - 0.3) / 0.7).clamp(0.0, 1.0)
        })
        .sum();
    Some(Layout {
        text,
        score: coverage * (1.0 + high_confidence).ln(),
        cjk_characters,
        visible_characters,
    })
}

/// Une passe de Tesseract qui rend le TSV (mots, confiances).
fn tesseract_tsv(
    path: &Path,
    language: Option<&str>,
    psm: u32,
) -> Option<Layout> {
    let dir = std::env::temp_dir().join(format!("snapotter-ocr-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).ok()?;
    let output_base = dir.join("out");
    let mut command = Command::new("tesseract");
    command.arg(path).arg(&output_base);
    if let Some(language) = language {
        command.arg("-l").arg(language);
    }
    command.arg("--psm").arg(psm.to_string());
    command.arg("tsv");
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    let tsv = std::fs::read_to_string(dir.join("out.tsv")).ok()?;
    let _ = std::fs::remove_dir_all(&dir);
    if !output.status.success() {
        return None;
    }
    parse_tsv(&tsv)
}
/// Une passe de Tesseract, dans un mode de segmentation donne.
fn tesseract_once(
    path: &Path,
    language: Option<&str>,
    psm: u32,
) -> Result<String, ToolError> {
    let dir = std::env::temp_dir().join(format!("snapotter-ocr-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
    let output_base = dir.join("out");
    let mut command = Command::new("tesseract");
    command.arg(path).arg(&output_base);
    if let Some(language) = language {
        command.arg("-l").arg(language);
    }
    command.arg("--psm").arg(psm.to_string());
    command.arg("txt");
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                ToolError::unsupported("tesseract binary not found (set TESSERACT_PATH or install tesseract)")
            } else {
                ToolError::failed(format!("spawn tesseract: {err}"))
            }
        })?;
    let text_path = dir.join("out.txt");
    let text = std::fs::read_to_string(&text_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let last = detail.lines().last().unwrap_or("").trim().to_string();
        // Une langue absente est une erreur d'entree, pas une panne.
        if last.contains("Failed loading language") || last.contains("Error opening data file") {
            return Err(ToolError::invalid(format!(
                "OCR language not available: {last}"
            )));
        }
        return Err(ToolError::failed(format!("tesseract failed: {last}")));
    }
    Ok(text)
}

/// Les langues essayees quand la detection de script reste muette.
///
/// L'amont detecte la langue avec son moteur ; Tesseract n'a besoin que d'un
/// modele, mais sa detection de script echoue sur les images tres pauvres en
/// texte. On balaie alors les modeles installes et on garde la lecture la
/// plus fournie.
const FALLBACK_LANGUAGES: [&str; 8] = [
    "eng", "jpn", "chi_sim", "kor", "ara", "fra", "deu", "spa",
];

/// La qualite d'une lecture : la confiance moyenne, et le nombre de
/// caracteres appartenant a un mot d'au moins deux caracteres.
///
/// Une lecture qui ne contient aucun mot de deux caracteres n'est pas du
/// texte : c'est du bruit de reconnaissance. La confiance, ensuite, departage
/// les lectures restantes.
fn tesseract_quality(path: &Path, language: &str) -> (usize, f64) {
    let Ok(output) = Command::new("tesseract")
        .arg(path)
        .arg("stdout")
        .arg("-l")
        .arg(language)
        .arg("--psm")
        .arg("6")
        .arg("tsv")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    else {
        return (0, 0.0);
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut total = 0f64;
    let mut weight = 0f64;
    let mut meaningful = 0usize;
    for line in text.lines().skip(1) {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 12 || fields[0] != "5" {
            continue;
        }
        let word = fields[11];
        if word.trim().is_empty() {
            continue;
        }
        let Ok(confidence) = fields[10].parse::<f64>() else {
            continue;
        };
        let length = word.chars().count().max(1) as f64;
        total += confidence * length;
        weight += length;
        if word.chars().count() >= 2 {
            meaningful += word.chars().count();
        }
    }
    let confidence = if weight > 0.0 { total / weight } else { 0.0 };
    (meaningful, confidence)
}

/// La famille de langues retenue, comme l'amont.
///
/// L'amont ne se fie pas a la detection de script de Tesseract, qui echoue
/// sous dix caracteres : il lit l'image avec les deux ensembles (latin et
/// CJK) et compare les lectures. La presence de caracteres CJK tranche.
fn detect_language(path: &Path) -> &'static str {
    let latin = tesseract_tsv(path, Some(AUTO_LATIN_LANGUAGES), 6);
    let cjk = tesseract_tsv(path, Some(AUTO_CJK_LANGUAGES), 6);
    match (latin, cjk) {
        (Some(latin), Some(cjk)) => select_language_family(&latin, &cjk),
        _ => detect_language_fallback(path),
    }
}

/// La famille de langues retenue, d apres les deux lectures.
///
/// La presence de caracteres CJK dans la lecture CJK tranche : il en faut
/// au moins deux, et soit la proportion est forte, soit la lecture CJK est
/// au moins aussi bonne que la lecture latine.
fn select_language_family(latin: &Layout, cjk: &Layout) -> &'static str {
    let ratio = cjk.cjk_characters as f64 / cjk.visible_characters.max(1) as f64;
    let baseline = cjk.cjk_characters >= 2 && ratio >= AUTO_CJK_MIN_SCRIPT_RATIO;
    let strong = ratio >= AUTO_CJK_STRONG_SCRIPT_RATIO;
    let comparative =
        cjk.cjk_characters >= AUTO_CJK_COMPARATIVE_MIN_CHARACTERS && cjk.score >= latin.score;
    if baseline && (strong || comparative) {
        AUTO_CJK_LANGUAGES
    } else {
        AUTO_LATIN_LANGUAGES
    }
}

/// Le repli quand une des deux sondes echoue : la detection de script de
/// Tesseract, puis le balayage des modeles installes.
fn detect_language_fallback(path: &Path) -> &'static str {
    if let Some(code) = detect_script(path) {
        return code;
    }
    let mut best = "eng";
    let mut best_quality = (0usize, -1f64);
    for code in FALLBACK_LANGUAGES {
        let Ok(text) = run_tesseract(path, Some(code)) else {
            continue;
        };
        if text.chars().all(|c| c.is_whitespace()) {
            continue;
        }
        let quality = tesseract_quality(path, code);
        if quality > best_quality {
            best_quality = quality;
            best = code;
        }
    }
    best
}

/// Extrait le texte, en detectant la langue quand elle est automatique.
fn extract_text(path: &Path, language: &str) -> Result<String, ToolError> {
    if language == "auto" {
        let code = detect_language(path);
        return run_tesseract(path, Some(code));
    }
    run_tesseract(path, tesseract_language(language))
}

/// Le charge utile du resultat, comme l'amont.
fn ocr_payload(text: &str, requested: &str) -> Value {
    let mut payload = json!({
        "text": text,
        "device": "cpu",
        "engine": "tesseract",
        "degraded": false,
        "provider": "native",
        "warnings": [],
        "actualQuality": "fast",
        "requestedQuality": requested,
    });
    if text.trim().is_empty() {
        payload["warning"] = json!("No text was detected in this image.");
    }
    payload
}

/// Outil ocr : extrait le texte d'une image.
pub struct Ocr;

impl ToolHandler for Ocr {
    fn id(&self) -> &'static str {
        "ocr"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("quality", &["fast", "balanced", "best"], None),
            Field::enumeration(
                "language",
                &["auto", "en", "de", "fr", "es", "zh", "ja", "ko", "ar"],
                Some("auto"),
            ),
            Field::boolean("enhance", false),
            Field::enumeration("engine", &["tesseract", "paddleocr"], None),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let language = settings
            .get("language")
            .and_then(|v| v.as_str())
            .unwrap_or("auto")
            .to_string();
        let quality = settings
            .get("quality")
            .and_then(|v| v.as_str())
            .unwrap_or("fast")
            .to_string();

        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;

        let text = extract_text(&in_path, &language)?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}_ocr.txt"),
            content_type: "text/plain".to_string(),
            data: text.as_bytes().to_vec(),
            warnings: Vec::new(),
            result: ocr_payload(&text, &quality),
            extra_files: Vec::new(),
        }))
    }
}

/// Outil ocr-pdf : extrait le texte des pages d'un PDF.
pub struct OcrPdf;

impl ToolHandler for OcrPdf {
    fn id(&self) -> &'static str {
        "ocr-pdf"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("quality", &["fast", "balanced", "best"], None),
            Field::enumeration(
                "language",
                &["auto", "en", "de", "fr", "es", "zh", "ja", "ko", "ar"],
                Some("auto"),
            ),
            Field::boolean("enhance", false),
            Field::enumeration("engine", &["tesseract", "paddleocr"], None),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let language = settings
            .get("language")
            .and_then(|v| v.as_str())
            .unwrap_or("auto")
            .to_string();
        let quality = settings
            .get("quality")
            .and_then(|v| v.as_str())
            .unwrap_or("fast")
            .to_string();

        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let in_path = super::image_ops2::stage_input(ctx, &input.filename, &input.data)?;

        // Chaque page est rendue en image par Ghostscript, puis lue.
        let dir = ctx.scratch_dir.join("ocr");
        std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
        let pattern = dir.join("page-%d.png");
        let render = Command::new("gs")
            .arg("-dSAFER")
            .arg("-dBATCH")
            .arg("-dNOPAUSE")
            .arg("-dQUIET")
            .arg("-sDEVICE=png16m")
            .arg("-r200")
            .arg(format!("-sOutputFile={}", pattern.to_string_lossy()))
            .arg(&in_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    ToolError::unsupported("gs binary not found (set GS_PATH or install ghostscript)")
                } else {
                    ToolError::failed(format!("spawn gs: {err}"))
                }
            })?;
        if !render.status.success() {
            let detail = String::from_utf8_lossy(&render.stderr);
            return Err(ToolError::failed(format!(
                "gs failed: {}",
                detail.lines().last().unwrap_or("").trim()
            )));
        }
        let mut pages: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .map_err(|e| ToolError::failed(e.to_string()))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension()
                    .map(|ext| ext == "png")
                    .unwrap_or(false)
            })
            .collect();
        pages.sort();

        // La langue est determinee sur la premiere page : un document est
        // homogene, et le balayage des modeles serait repete pour rien.
        let page_language = if language == "auto" {
            // Un document est homogene : la detection de script de la premiere
            // page suffit, et le balayage des modeles serait repete pour rien.
            pages
                .first()
                .and_then(|page| detect_script(page))
                .unwrap_or("eng")
        } else {
            tesseract_language(&language).unwrap_or("eng")
        };
        // Chaque page est introduite par un marqueur, comme l'amont.
        let mut parts: Vec<String> = Vec::new();
        for (index, page) in pages.iter().enumerate() {
            let page_text = run_tesseract(page, Some(page_language))?;
            parts.push(format!(
                "--- Page {} ---\n\n{}",
                index + 1,
                page_text.trim_end()
            ));
        }
        let text = parts.join("\n\n");
        // Le PDF renvoie le nombre de pages lues, pas le texte : celui-ci
        // est dans le fichier produit.
        let mut payload = ocr_payload("", &quality);
        if let Some(object) = payload.as_object_mut() {
            object.remove("text");
        }
        payload["pages"] = json!(pages.len());
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}_ocr.txt"),
            content_type: "text/plain".to_string(),
            data: text.as_bytes().to_vec(),
            warnings: Vec::new(),
            result: payload,
            extra_files: Vec::new(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{select_language_family, Layout, AUTO_CJK_LANGUAGES, AUTO_LATIN_LANGUAGES};

    fn lecture(cjk: usize, visibles: usize, score: f64) -> Layout {
        Layout {
            text: String::new(),
            score,
            cjk_characters: cjk,
            visible_characters: visibles,
        }
    }

    /// Deux caracteres CJK suffisent quand ils dominent la lecture.
    #[test]
    fn deux_caracteres_cjk_retiennent_le_cjk() {
        let latin = lecture(0, 2, 0.5);
        let cjk = lecture(2, 2, 0.5);
        assert_eq!(select_language_family(&latin, &cjk), AUTO_CJK_LANGUAGES);
    }

    /// Un seul caractere CJK ne suffit pas.
    #[test]
    fn un_seul_caractere_cjk_ne_suffit_pas() {
        let latin = lecture(0, 10, 0.9);
        let cjk = lecture(1, 10, 0.9);
        assert_eq!(select_language_family(&latin, &cjk), AUTO_LATIN_LANGUAGES);
    }

    /// Une presence CJK marginale, et une lecture latine meilleure : le
    /// latin l'emporte (le rapport comparatif exige cinq caracteres CJK).
    #[test]
    fn une_presence_cjk_marginale_et_latine_privilegie() {
        let latin = lecture(0, 10, 0.9);
        let cjk = lecture(2, 10, 0.1);
        assert_eq!(select_language_family(&latin, &cjk), AUTO_LATIN_LANGUAGES);
    }

    /// Une presence CJK marginale, mais une lecture CJK au moins aussi
    /// bonne : le CJK l'emporte.
    #[test]
    fn une_presence_cjk_marginale_et_cjk_privilegie() {
        let latin = lecture(0, 10, 0.1);
        let cjk = lecture(5, 10, 0.5);
        assert_eq!(select_language_family(&latin, &cjk), AUTO_CJK_LANGUAGES);
    }

    /// Beaucoup de CJK, meme disperses : la famille CJK l'emporte.
    #[test]
    fn une_lecture_cjk_dense_l_emporte() {
        let latin = lecture(0, 20, 0.2);
        let cjk = lecture(12, 20, 0.2);
        assert_eq!(select_language_family(&latin, &cjk), AUTO_CJK_LANGUAGES);
    }
}
