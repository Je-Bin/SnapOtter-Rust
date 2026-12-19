//! Erreurs exposees au client, alignees sur l'amont
//! (apps/api/src/lib/errors.ts).

/// Retire les sequences ANSI et les caracteres de controle de terminal.
///
/// Les outils en sous-processus (ffmpeg, un spinner de progression) ecrivent
/// des sequences ANSI dans leur sortie d'erreur : le message doit rester du
/// texte. La tabulation et le retour a la ligne sont conserves.
pub fn strip_control_chars(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut chars = message.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\u{1b}' => {
                // Sequence ANSI CSI : ESC [ ... octet final.
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
            }
            '\u{09}' | '\u{0a}' => out.push(character),
            control if (control as u32) <= 0x1f || control as u32 == 0x7f => {}
            other => out.push(other),
        }
    }
    out
}

/// Racines dont les chemins ne doivent jamais sortir du serveur.
const INTERNAL_ROOTS: [&str; 6] = ["/tmp", "/data", "/app", "/opt", "/home", "/workspace"];

/// Retire les chemins internes du message.
///
/// Le serveur ne doit pas divulguer sa structure de fichiers. Chaque racine
/// connue est remplacee par "[internal]", avec le reste du chemin.
pub fn strip_internal_paths(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    'outer: while !rest.is_empty() {
        let mut best: Option<(usize, &str)> = None;
        for root in INTERNAL_ROOTS {
            if let Some(index) = rest.find(root) {
                // La racine doit commencer un chemin : precedee d'un separateur
                // ou en debut de chaine.
                let before = rest[..index].chars().last();
                let starts_path = match before {
                    None => true,
                    Some(character) => {
                        !character.is_alphanumeric() && character != '.' && character != '-' && character != '_'
                    }
                };
                if !starts_path {
                    continue;
                }
                if best.map(|(other, _)| index < other).unwrap_or(true) {
                    best = Some((index, root));
                }
            }
        }
        let Some((index, root)) = best else {
            out.push_str(rest);
            break 'outer;
        };
        out.push_str(&rest[..index]);
        out.push_str("[internal]");
        let after = &rest[index + root.len()..];
        let end = after
            .find(|c: char| {
                c.is_whitespace() || c == '\'' || c == '"' || c == ')' || c == '}' || c == '\x60'
            })
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out
}

/// Le message contient-il la trace brute d'un echec d'outil externe ?
fn is_raw_tool_failure(message: &str) -> bool {
    let lower = message.to_lowercase();
    for prefix in ["ffmpeg exited ", "ffprobe exited "] {
        if let Some(rest) = lower.find(prefix) {
            let tail = &lower[rest + prefix.len()..];
            if tail.starts_with(|c: char| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    lower.contains("traceback (most recent call")
        || lower.contains("segmentation fault")
        || lower.contains("core dumped")
}

/// Un detail d'erreur presentable par le client.
///
/// Les messages de validation intentionnels (courts, une ligne) passent
/// inchanges apres nettoyage des chemins ; les traces brutes des outils
/// s'effondrent en une phrase generique. L'erreur complete reste dans les
/// journaux du serveur.
pub fn friendly_error(message: &str) -> String {
    let cleaned = strip_internal_paths(&strip_control_chars(message));
    if is_raw_tool_failure(&cleaned) || cleaned.len() > 280 || cleaned.lines().count() > 3 {
        return "Processing failed. The file may be in an unsupported or corrupted format."
            .to_string();
    }
    cleaned
}
