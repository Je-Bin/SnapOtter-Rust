//! Outils de donnees et de fichiers, purement en Rust.
//!
//! Les comportements viennent de apps/api/src/lib/base64-text.ts,
//! apps/api/src/lib/convert-case.ts et des routes csv-json, yaml-json et
//! merge-csvs de l'amont.

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use fancy_regex::Regex;
use serde_json::json;

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolResult};

/// Nombre maximal de caracteres accepts par les outils texte.
pub const TEXT_MAX_CHARS: usize = 1_000_000;

/// Expression d'un mot : lettres, marques et chiffres, apostrophes internes.
fn word_regex() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[\p{L}\p{M}\p{N}]+(?:['\u{2019}][\p{L}\p{M}\p{N}]+)*")
            .expect("expression de mot")
    })
}

/// Decoupe un texte en mots d'identifiant, comme l'amont.
///
/// Les regles, verifiees par sonde contre l'instance en service :
/// - une suite de majuscules non suivie d'une minuscule forme un mot
///   ("XMLHTTP") ; si elle est suivie d'une minuscule, la derniere
///   majuscule ouvre le mot suivant ("XMLHttp" -> "XML", "Http") ;
/// - une majuscule isolee suivie de minuscules forme un seul mot ;
/// - une suite de chiffres forme un mot.
pub fn split_identifier_words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let current = chars[index];
        if current.is_numeric() {
            let start = index;
            while index < chars.len() && chars[index].is_numeric() {
                index += 1;
            }
            words.push(chars[start..index].iter().collect());
            continue;
        }
        if current.is_uppercase() {
            let mut run_end = index;
            while run_end < chars.len() && chars[run_end].is_uppercase() {
                run_end += 1;
            }
            let followed_by_lowercase =
                run_end < chars.len() && chars[run_end].is_lowercase();
            if followed_by_lowercase && run_end - index == 1 {
                // Majuscule isolee + suite de minuscules : un seul mot.
                let mut end = run_end;
                while end < chars.len() && chars[end].is_lowercase() {
                    end += 1;
                }
                words.push(chars[index..end].iter().collect());
                index = end;
                continue;
            }
            if followed_by_lowercase {
                // La derniere majuscule de la suite ouvre le mot suivant.
                words.push(chars[index..run_end - 1].iter().collect());
                index = run_end - 1;
                continue;
            }
            words.push(chars[index..run_end].iter().collect());
            index = run_end;
            continue;
        }
        // Suite de minuscules : seuls les lettres entrent dans le mot, la
        // ponctuation est ignoree comme en amont.
        let start = index;
        while index < chars.len()
            && chars[index].is_alphabetic()
            && !chars[index].is_uppercase()
            && !chars[index].is_numeric()
        {
            index += 1;
        }
        let word: String = chars[start..index].iter().collect();
        if !word.is_empty() {
            words.push(word);
        }
        if index == start {
            // Caractere qui n'entre dans aucun mot (ponctuation, espace).
            index += 1;
        }
    }
    words
}

/// Expression d'un mot d'identifiant (avec les ruptures de casse).
fn identifier_regex() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?:\p{Lu}\p{M}*)+(?!\p{Ll}\p{Lo}\p{M}])|[\p{Lu}\p{Lt}]?[\p{Ll}\p{Lo}\p{Lm}\p{M}]+|\p{N}+",
        )
        .expect("expression d'identifiant")
    })
}

/// Mots mineurs restant en minuscules dans un titre (style Chicago).
const TITLE_MINOR_WORDS: [&str; 18] = [
    "a", "an", "and", "as", "at", "but", "by", "for", "in", "nor", "of", "on", "or",
    "per", "the", "to", "vs", "via",
];

/// Modes de conversion de casse acceptes.
pub const CASE_MODES: [&str; 11] = [
    "upper", "lower", "sentence", "title", "capitalized", "inverse", "alternating", "camel",
    "pascal", "snake", "kebab",
];

/// Mise en majuscules, avec les cas particuliers turcs et azeris.
fn upper(text: &str, locale: Option<&str>) -> String {
    match locale {
        Some(tag) if tag.starts_with("tr") || tag.starts_with("az") => {
            text.chars()
                .map(|c| match c {
                    'i' => '\u{0130}',
                    other => other.to_uppercase().next().unwrap_or(other),
                })
                .collect()
        }
        _ => text.to_uppercase(),
    }
}

/// Mise en minuscules, avec les cas particuliers turcs et azeris.
fn lower(text: &str, locale: Option<&str>) -> String {
    match locale {
        Some(tag) if tag.starts_with("tr") || tag.starts_with("az") => {
            text.chars()
                .map(|c| match c {
                    'I' => '\u{0131}',
                    '\u{0130}' => 'i',
                    other => other.to_lowercase().next().unwrap_or(other),
                })
                .collect()
        }
        _ => text.to_lowercase(),
    }
}

/// Premiere lettre en majuscule, le reste inchange.
fn capitalize(word: &str, locale: Option<&str>) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => {
            let head = upper(&first.to_string(), locale);
            format!("{head}{}", chars.as_str())
        }
        None => String::new(),
    }
}

/// Applique une fonction a chaque ligne, en conservant les fins de ligne.
fn map_lines<F>(text: &str, mut func: F) -> String
where
    F: FnMut(&str) -> String,
{
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let (line, remainder) = match rest.find(['\r', '\n']) {
            Some(index) => {
                let end = rest[index..]
                    .chars()
                    .next()
                    .map(|c| c.len_utf8())
                    .unwrap_or(1);
                (&rest[..index], &rest[index..index + end])
            }
            None => (rest, ""),
        };
        out.push_str(&func(line));
        out.push_str(remainder);
        rest = match rest.find(['\r', '\n']) {
            Some(index) => {
                let end = rest[index..]
                    .chars()
                    .next()
                    .map(|c| c.len_utf8())
                    .unwrap_or(1);
                &rest[index + end..]
            }
            None => "",
        };
    }
    out
}

/// Premiere lettre de chaque phrase en majuscule.
fn sentence_case(text: &str, locale: Option<&str>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cap_next = true;
    let mut after_terminator = false;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            if cap_next && ch.is_alphabetic() {
                out.push_str(&upper(&ch.to_string(), locale));
            } else {
                out.push(ch);
            }
            cap_next = false;
            after_terminator = false;
            continue;
        }
        if ch == '\n' || ch == '\r' {
            cap_next = true;
        } else if ch.is_whitespace() {
            if after_terminator {
                cap_next = true;
            }
        } else if ch == '.' || ch == '!' || ch == '?' || ch == '\u{2026}' {
            after_terminator = true;
        }
        out.push(ch);
    }
    out
}

/// Majuscule a chaque mot d'une ligne, sauf les mots mineurs.
fn title_case_line(line: &str, locale: Option<&str>) -> String {
    let mut matches: Vec<(usize, String)> = Vec::new();
    for found in word_regex().find_iter(line) {
        if let Ok(m) = found {
            matches.push((m.start(), m.as_str().to_string()));
        }
    }
    if matches.is_empty() {
        return line.to_string();
    }
    let last = matches.len() - 1;
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0usize;
    for (index, (start, word)) in matches.iter().enumerate() {
        let keep_lower = index != 0 && index != last && TITLE_MINOR_WORDS.contains(&word.as_str());
        out.push_str(&line[cursor..*start]);
        if keep_lower {
            out.push_str(word);
        } else {
            out.push_str(&capitalize(word, locale));
        }
        cursor = start + word.len();
    }
    out.push_str(&line[cursor..]);
    out
}

/// Convertit un texte dans le mode demande.
pub fn convert_case(text: &str, mode: &str, locale: Option<&str>) -> String {
    match mode {
        "upper" => upper(text, locale),
        "lower" => lower(text, locale),
        "sentence" => sentence_case(&lower(text, locale), locale),
        "capitalized" => {
            let lowered = lower(text, locale);
            let mut out = String::with_capacity(lowered.len());
            let mut cursor = 0usize;
            for found in word_regex().find_iter(&lowered) {
                let Ok(m) = found else { continue };
                out.push_str(&lowered[cursor..m.start()]);
                out.push_str(&capitalize(m.as_str(), locale));
                cursor = m.end();
            }
            out.push_str(&lowered[cursor..]);
            out
        }
        "title" => map_lines(&lower(text, locale), |line| title_case_line(line, locale)),
        "inverse" => text
            .chars()
            .map(|ch| {
                let up = upper(&ch.to_string(), locale);
                if up == ch.to_string() {
                    lower(&ch.to_string(), locale)
                } else {
                    up
                }
            })
            .collect(),
        "alternating" => {
            let mut index = 0usize;
            let mut out = String::with_capacity(text.len());
            for ch in text.chars() {
                if !ch.is_alphabetic() {
                    out.push(ch);
                    continue;
                }
                if index % 2 == 0 {
                    out.push_str(&lower(&ch.to_string(), locale));
                } else {
                    out.push_str(&upper(&ch.to_string(), locale));
                }
                index += 1;
            }
            out
        }
        "camel" | "pascal" | "snake" | "kebab" => map_lines(text, |line| {
            let words: Vec<String> = split_identifier_words(line)
                .iter()
                .map(|word| lower(word, locale))
                .collect();
            match mode {
                "snake" => words.join("_"),
                "kebab" => words.join("-"),
                _ => words
                    .iter()
                    .enumerate()
                    .map(|(i, word)| {
                        if i == 0 && mode == "camel" {
                            word.clone()
                        } else {
                            capitalize(word, locale)
                        }
                    })
                    .collect(),
            }
        }),
        _ => text.to_string(),
    }
}

/// Encode un texte en Base64.
pub fn encode_base64_text(text: &str, url_safe: bool) -> String {
    let bytes = text.as_bytes();
    if url_safe {
        // base64url de Node ne met jamais de remplissage.
        URL_SAFE_NO_PAD.encode(bytes)
    } else {
        STANDARD.encode(bytes)
    }
}

/// Codes d'echec du decodage Base64.
pub const ENCODED_TEXT_INVALID: &str = "ENCODED_TEXT_INVALID";
pub const DECODED_DATA_NOT_TEXT: &str = "DECODED_DATA_NOT_TEXT";

/// Decode du Base64 vers un texte UTF-8.
pub fn decode_base64_text(input: &str) -> Result<String, &'static str> {
    let compact: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    let standard_ok = compact
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=');
    let url_ok = compact
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '=');
    if !standard_ok && !url_ok {
        return Err(ENCODED_TEXT_INVALID);
    }
    let body = compact.trim_end_matches('=');
    if body.len() % 4 == 1 {
        return Err(ENCODED_TEXT_INVALID);
    }
    if compact.len() > body.len() && compact.len() % 4 != 0 {
        return Err(ENCODED_TEXT_INVALID);
    }
    let normalized = body.replace('-', "+").replace('_', "/");
    // Node decode l'entree sans remplissage ; on remet le remplissage pour
    // que le decodeur Rust accepte la meme chaine.
    let padded = match normalized.len() % 4 {
        0 => normalized.clone(),
        2 => format!("{normalized}=="),
        3 => format!("{normalized}="),
        _ => return Err(ENCODED_TEXT_INVALID),
    };
    let bytes = STANDARD
        .decode(padded.as_bytes())
        .map_err(|_| ENCODED_TEXT_INVALID)?;
    String::from_utf8(bytes).map_err(|_| DECODED_DATA_NOT_TEXT)
}

/// Outil base64 : encode ou decode un texte.
pub struct Base64;

impl ToolHandler for Base64 {
    fn id(&self) -> &'static str {
        "base64"
    }

    fn returns_json(&self) -> bool {
        true
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text_required("text", TEXT_MAX_CHARS),
            Field::enumeration("mode", &["encode", "decode"], None),
            Field::boolean("urlSafe", false),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let text = settings.get("text").and_then(|v| v.as_str()).unwrap_or_default();
        let mode = settings.get("mode").and_then(|v| v.as_str()).unwrap_or("encode");
        let url_safe = settings.get("urlSafe").and_then(|v| v.as_bool()).unwrap_or(false);

        if mode == "encode" {
            return Ok(ToolOutcome::Json(json!({
                "mode": mode,
                "result": encode_base64_text(text, url_safe),
            })));
        }

        match decode_base64_text(text) {
            Ok(decoded) => Ok(ToolOutcome::Json(json!({
                "mode": mode,
                "result": decoded,
            }))),
            Err(code) => Err(ToolError {
                details: None,
                kind: super::ToolErrorKind::InvalidInput,
                message: if code == DECODED_DATA_NOT_TEXT {
                    "The Base64 input decodes to binary data, not UTF-8 text".to_string()
                } else {
                    "The input is not valid Base64".to_string()
                },
                path: None,
                code: Some(code.to_string()),
            }),
        }
    }
}

/// Outil convert-case : conversion de casse.
pub struct ConvertCase;

impl ToolHandler for ConvertCase {
    fn id(&self) -> &'static str {
        "convert-case"
    }

    fn returns_json(&self) -> bool {
        true
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text_required("text", TEXT_MAX_CHARS),
            Field::enumeration("mode", &CASE_MODES, None),
            Field::text("locale", None),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let text = settings.get("text").and_then(|v| v.as_str()).unwrap_or_default();
        let mode = settings.get("mode").and_then(|v| v.as_str()).unwrap_or("upper");
        let locale = settings.get("locale").and_then(|v| v.as_str());
        Ok(ToolOutcome::Json(json!({
            "mode": mode,
            "result": convert_case(text, mode, locale),
        })))
    }
}