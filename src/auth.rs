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
pub fn hash_password(password: &str) -> Result<String, String> {
    let mut salt = [0u8; SALT_LENGTH];
    use rand::RngCore;
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let salt_hex = hex::encode(salt);
    let key = scrypt_key(password, &salt_hex).ok_or("scrypt failed")?;
    Ok(format!("{salt_hex}:{}", hex::encode(key)))
}

/// Verifie un mot de passe face a un hash stocke, en temps constant.
pub fn verify_password(password: &str, stored: &str) -> bool {
    let mut parts = stored.split(':');
    let (Some(salt), Some(hash)) = (parts.next(), parts.next()) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let Some(derived) = scrypt_key(password, salt) else {
        return false;
    };
    let Ok(expected) = hex::decode(hash) else {
        return false;
    };
    if derived.len() != expected.len() {
        return false;
    }
    // Comparaison en temps constant.
    let mut diff = 0u8;
    for (a, b) in derived.iter().zip(expected.iter()) {
        diff |= a ^ b;
    }
    diff == 0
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
