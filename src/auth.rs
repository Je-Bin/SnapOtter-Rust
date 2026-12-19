//! Authentification : hachage de mot de passe, sessions, jetons.
//!
//! Le format de hachage est celui de l'amont (scrypt, sel hex de 32 octets,
//! cle de 64 octets, stockage "sel:hash" en hex) : les comptes deja crees
//! dans l'instance en service restent valides sans rehash.

use rusqlite::params;
use sha2::{Digest, Sha256};

use crate::db::Db;

/// Longueur du sel, en octets.
const SALT_LENGTH: usize = 32;
/// Longueur de la cle derivee, en octets.
const KEY_LENGTH: usize = 64;

/// Derive une cle scrypt a partir d'un mot de passe et d'un sel.
///
/// L'amont passe a scrypt le sel **en hexadecimal** : Node utilise alors les
/// octets ASCII de cette chaine (64 octets), pas les 32 octets decodees. Le
/// port Rust fait pareil, sinon aucun hash amont ne se verifierait.
fn scrypt_key(password: &str, salt_hex: &str) -> Option<Vec<u8>> {
    let salt = salt_hex.as_bytes();
    // Node utilise N=16384, r=8, p=1 par defaut : les memes parametres
    // sont obligatoires pour que les hachages amont restent valides.
    let params = scrypt::Params::new(14, 8, 1, KEY_LENGTH).ok()?;
    let mut out = vec![0u8; KEY_LENGTH];
    scrypt::scrypt(password.as_bytes(), &salt, &params, &mut out).ok()?;
    Some(out)
}

/// Hache un mot de passe. Format de stockage : "sel_hex:hash_hex".
///
/// Le mot de passe est normalise en NFKC avant le hachage, comme en amont :
/// un meme mot de passe saisi par deux claviers differents doit produire le
/// meme hash.
pub fn hash_password(password: &str) -> Result<String, String> {
    let mut salt = [0u8; SALT_LENGTH];
    use rand::RngCore;
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let salt_hex = hex::encode(salt);
    let key = scrypt_key(&normalize_password(password), &salt_hex).ok_or("scrypt failed")?;
    Ok(format!("{salt_hex}:{}", hex::encode(key)))
}

/// Verifie un mot de passe face a un hash stocke, en temps constant.
///
/// Les hachages anterieurs a la normalisation ont ete produits depuis le
/// texte brut : les deux formes sont donc essayees, comme en amont.
pub fn verify_password(password: &str, stored: &str) -> bool {
    let mut parts = stored.split(':');
    let (Some(salt), Some(hash)) = (parts.next(), parts.next()) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let Ok(expected) = hex::decode(hash) else {
        return false;
    };
    for candidate in password_candidates(password) {
        let Some(derived) = scrypt_key(&candidate, salt) else {
            continue;
        };
        if derived.len() != expected.len() {
            continue;
        }
        // Comparaison en temps constant.
        let mut diff = 0u8;
        for (a, b) in derived.iter().zip(expected.iter()) {
            diff |= a ^ b;
        }
        if diff == 0 {
            return true;
        }
    }
    false
}

/// Normalisation NFKC du mot de passe, comme en amont.
///
/// Un mot de passe est compare comme du texte Unicode, pas comme les octets
/// qu'un clavier a produits : NFKC replie aussi les variantes de
/// compatibilite (lettres pleine largeur, chiffres cercles, ligatures).
pub fn normalize_password(password: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    password.nfkc().collect()
}

/// Les formes a essayer contre un hash stocke, dans l'ordre.
pub fn password_candidates(password: &str) -> Vec<String> {
    let normalized = normalize_password(password);
    if normalized == password {
        vec![normalized]
    } else {
        vec![normalized, password.to_string()]
    }
}

/// Longueur maximale d'un mot de passe, en points de code.
pub const PASSWORD_MAX_LENGTH: usize = 1024;
/// Garde-fou sur la taille du corps, en unites de code UTF-16.
pub const PASSWORD_MAX_CODE_UNITS: usize = 4096;
/// Longueur minimale d'un mot de passe quand l'administrateur n'en fixe pas.
pub const DEFAULT_PASSWORD_MIN_LENGTH: i64 = 1;
/// Longueur minimale et maximale d'un nom d'utilisateur.
pub const USERNAME_MIN_LENGTH: usize = 3;
pub const USERNAME_MAX_LENGTH: usize = 50;

/// Regles de mot de passe en vigueur.
#[derive(Clone, Copy, Debug)]
pub struct PasswordPolicy {
    pub min_length: i64,
    pub require_uppercase: bool,
    pub require_lowercase: bool,
    pub require_digit: bool,
    pub require_special: bool,
}

/// Regle booleenne active sauf si elle vaut explicitement "false".
pub fn is_password_rule_enabled(stored: Option<&str>) -> bool {
    matches!(stored, Some(value) if value != "false")
}

/// La regle "caractere special" n'est active que si elle vaut "true".
pub fn is_special_rule_enabled(stored: Option<&str>) -> bool {
    stored == Some("true")
}

/// Echec d'une regle de mot de passe.
pub struct PasswordFailure {
    pub message: String,
    pub rule: &'static str,
    pub rules: Vec<&'static str>,
    pub min_length: Option<i64>,
    pub max_length: Option<i64>,
}

/// Le nom d'utilisateur est-il acceptable ? Renvoie le message d'erreur.
pub fn validate_username(username: &str) -> Option<&'static str> {
    let length = username.chars().count();
    if length < USERNAME_MIN_LENGTH || length > USERNAME_MAX_LENGTH {
        return Some("Username must be between 3 and 50 characters");
    }
    if !username
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
    {
        return Some("Username can only contain letters, numbers, dots, hyphens, and underscores");
    }
    if username.to_lowercase() == "anonymous" {
        return Some("Username 'anonymous' is reserved");
    }
    None
}

/// Le mot de passe respecte-t-il les regles en vigueur ?
pub fn validate_password_strength(
    typed: &str,
    policy: PasswordPolicy,
) -> Option<PasswordFailure> {
    let code_units: usize = typed.chars().map(|c| c.len_utf16()).sum();
    if code_units > PASSWORD_MAX_CODE_UNITS {
        return Some(PasswordFailure {
            message: format!("Password must be at most {PASSWORD_MAX_LENGTH} characters"),
            rule: "maxLength",
            rules: vec!["maxLength"],
            min_length: None,
            max_length: Some(PASSWORD_MAX_LENGTH as i64),
        });
    }

    // Les regles jugent le texte qui sera hache, pas l'orthographe saisie.
    let password = normalize_password(typed);
    let normalized_length = password.chars().count();
    if normalized_length > PASSWORD_MAX_LENGTH {
        return Some(PasswordFailure {
            message: format!("Password must be at most {PASSWORD_MAX_LENGTH} characters"),
            rule: "maxLength",
            rules: vec!["maxLength"],
            min_length: None,
            max_length: Some(PASSWORD_MAX_LENGTH as i64),
        });
    }
    // Un caractere de controle peut etre enregistre mais jamais saisi.
    if password.chars().any(|c| c.is_control()) {
        return Some(PasswordFailure {
            message: "Password must not contain control characters".to_string(),
            rule: "controlCharacter",
            rules: vec!["controlCharacter"],
            min_length: None,
            max_length: None,
        });
    }

    // La longueur retenue est la plus courte des formes composee et normalisee.
    use unicode_normalization::UnicodeNormalization;
    let composed_length = typed.nfc().count();
    let length = composed_length.min(normalized_length);

    let mut broken: Vec<(&'static str, String)> = Vec::new();
    if (length as i64) < policy.min_length {
        broken.push((
            "minLength",
            format!(
                "Password must be at least {} character{}",
                policy.min_length,
                if policy.min_length == 1 { "" } else { "s" }
            ),
        ));
    }
    if policy.require_uppercase && !password.chars().any(|c| c.is_uppercase()) {
        broken.push((
            "uppercase",
            "Password must contain an uppercase letter".to_string(),
        ));
    }
    if policy.require_lowercase && !password.chars().any(|c| c.is_lowercase()) {
        broken.push((
            "lowercase",
            "Password must contain a lowercase letter".to_string(),
        ));
    }
    if policy.require_digit && !password.chars().any(|c| c.is_numeric()) {
        broken.push(("digit", "Password must contain a digit".to_string()));
    }
    if policy.require_special
        && !password
            .chars()
            .any(|c| !c.is_alphanumeric() && !c.is_control())
    {
        broken.push((
            "special",
            "Password must contain a special character".to_string(),
        ));
    }

    if broken.is_empty() {
        return None;
    }
    let rules: Vec<&'static str> = broken.iter().map(|(rule, _)| *rule).collect();
    let min_length = if rules.contains(&"minLength") {
        Some(policy.min_length)
    } else {
        None
    };
    Some(PasswordFailure {
        message: broken[0].1.clone(),
        rule: broken[0].0,
        rules,
        min_length,
        max_length: None,
    })
}

/// Genere un jeton de session (UUID v4) et son empreinte SHA-256.
///
/// Le client detient le jeton brut ; la table sessions ne contient que
/// l'empreinte, comme en amont.
pub fn create_session_token() -> (String, String) {
    let token = uuid::Uuid::new_v4().to_string();
    let hash = hash_session_token(&token);
    (token, hash)
}

/// Empreinte SHA-256 hexadecimale d'un jeton de session.
pub fn hash_session_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Utilisateur authentifie.
#[derive(Clone, Debug)]
pub struct AuthUser {
    pub id: String,
    pub username: String,
    pub role: String,
    pub team: String,
    pub must_change_password: bool,
}

/// Retire le prefixe "Bearer " d'un en-tete Authorization.
pub fn bearer_token(header: Option<&str>) -> Option<String> {
    let raw = header?.trim();
    if raw.len() < 7 || !raw[..7].eq_ignore_ascii_case("bearer ") {
        return None;
    }
    let token = raw[7..].trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

/// Retrouve l'utilisateur d'un jeton de session valide.
pub fn user_for_session(db: &Db, token: &str) -> Option<AuthUser> {
    let session_hash = hash_session_token(token);
    let conn = db.lock().ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT u.id, u.username, u.role, u.team, u.must_change_password
             FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.id = ?1 AND s.expires_at > ?2",
        )
        .ok()?;
    let now = crate::util::now_iso();
    let mut rows = stmt
        .query(params![session_hash, now])
        .ok()?;
    let row = rows.next().ok()??;
    Some(AuthUser {
        id: row.get(0).ok()?,
        username: row.get(1).ok()?,
        role: row.get(2).ok()?,
        team: row.get(3).ok()?,
        must_change_password: row.get::<_, i64>(4).ok()? != 0,
    })
}

/// Retrouve l'utilisateur associe a une cle d'API (hashed).
pub fn user_for_api_key(db: &Db, raw_key: &str) -> Option<AuthUser> {
    let prefix = api_key_prefix(raw_key);
    let conn = db.lock().ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT u.id, u.username, u.role, u.team, u.must_change_password
             FROM api_keys k JOIN users u ON u.id = k.user_id
             WHERE k.key_prefix = ?1 AND (k.expires_at IS NULL OR k.expires_at > ?2)",
        )
        .ok()?;
    let now = crate::util::now_iso();
    let mut rows = stmt.query(params![prefix, now]).ok()?;
    let row = rows.next().ok()??;
    Some(AuthUser {
        id: row.get(0).ok()?,
        username: row.get(1).ok()?,
        role: row.get(2).ok()?,
        team: row.get(3).ok()?,
        must_change_password: false,
    })
}

/// Prefixe de recherche rapide d'une cle d'API (SHA-256 tronque).
pub fn api_key_prefix(raw_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw_key.as_bytes());
    hex::encode(hasher.finalize())[..16].to_string()
}
