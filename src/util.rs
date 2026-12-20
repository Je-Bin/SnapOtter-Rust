//! Petits utilitaires partages.

use chrono::{DateTime, SecondsFormat, Utc};

/// La version de l'application amont que le port reproduit.
///
/// L amont annonce 2.4.0 dans ses reponses (sante, administration, mise a
/// jour) ; le port doit annoncer la meme version pour que l interface reste
/// identique. La version du crate Rust reste, elle, celle du port.
pub const UPSTREAM_VERSION: &str = "2.4.0";

/// Horodatage UTC au format ISO 8601 (identique a la sortie de Date en JS).
pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Horodatage UTC decale de quelques heures.
pub fn iso_in(hours: i64) -> String {
    let ts: DateTime<Utc> = Utc::now() + chrono::Duration::hours(hours);
    ts.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Encode un nom de fichier comme le fait encodeURIComponent en JS.
pub fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let c = *byte as char;
        if c.is_ascii_alphanumeric() || "-_.!~*'()".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Sanitise un nom de fichier : ni chemin, ni caractere de controle.
pub fn sanitize_filename(name: &str) -> String {
    let base = name
        .rsplit('/')
        .next()
        .unwrap_or(name)
        .rsplit('\\')
        .next()
        .unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        "fichier".to_string()
    } else {
        trimmed
    }
}
