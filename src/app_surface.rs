//! Surface applicative : preferences, reglages, bibliotheque de fichiers,
//! outils.

use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;

use serde_json::{json, Value};

use crate::api::{ApiError, AppState};
use crate::auth;
use crate::config::SUPPORTED_LOCALES;
use crate::permissions;
use crate::settings_policy;
use crate::util;

/// GET /api/v1/config/auth : la configuration publique d'authentification.
///
/// Reprend l'ordre et le contenu de la route amont (apps/api/src/routes/config.ts) :
/// le SAML et l'imposition du SSO sont des fonctions Entreprise, absentes
/// d'une instance sans licence.
pub async fn config_auth(State(state): State<AppState>) -> Result<axum::response::Response, ApiError> {
    let mut config = serde_json::Map::new();
    config.insert("authEnabled".to_string(), json!(state.cfg.auth_enabled));
    if state.oidc.enabled {
        config.insert("oidcEnabled".to_string(), json!(true));
        let provider = state.oidc.provider_name.trim();
        config.insert(
            "oidcProviderName".to_string(),
            if provider.is_empty() {
                Value::Null
            } else {
                json!(provider)
            },
        );
        config.insert(
            "oidcLoginUrl".to_string(),
            json!("/api/auth/oidc/login"),
        );
    }
    config.insert("ssoEnforced".to_string(), json!(false));
    if state.cfg.auth_enabled {
        config.insert(
            "defaultCredentialsActive".to_string(),
            json!(default_credentials_active(&state)),
        );
    }
    Ok(axum::Json(Value::Object(config)).into_response())
}

/// Le compte seed "admin / admin" est-il encore actif ? Comme en amont, un
/// seul controle scrypt par hachage, mis en cache : cette route est publique.
fn default_credentials_active(state: &AppState) -> bool {
    if state.cfg.default_username != "admin" {
        return false;
    }
    if state.cfg.default_password.as_deref() != Some("admin") {
        return false;
    }
    if state.cfg.skip_must_change_password {
        return false;
    }
    let conn = match state.db.lock() {
        Ok(conn) => conn,
        Err(_) => return false,
    };
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT password_hash, must_change_password FROM users WHERE username = 'admin'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    let Some((hash, must_change)) = row else {
        return false;
    };
    if must_change == 0 || hash.is_empty() {
        return false;
    }
    auth::verify_password("admin", &hash)
}

/// GET /api/v1/config/locale : la langue par defaut de l'instance.
///
/// La ligne "defaultLocale" prime si elle porte une langue supportee ;
/// sinon on retombe sur DEFAULT_LOCALE, puis sur "en".
pub async fn config_locale(State(state): State<AppState>) -> Result<axum::response::Response, ApiError> {
    let fallback = if SUPPORTED_LOCALES.contains(&state.cfg.default_locale.as_str()) {
        state.cfg.default_locale.clone()
    } else {
        "en".to_string()
    };
    let locale = read_setting(&state, "defaultLocale")
        .filter(|value| SUPPORTED_LOCALES.contains(&value.as_str()))
        .unwrap_or(fallback);
    Ok(axum::Json(json!({ "defaultLocale": locale })).into_response())
}

/// Lit un reglage de la table settings.
fn read_setting(state: &AppState, key: &str) -> Option<String> {
    let conn = state.db.lock().ok()?;
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        rusqlite::params![key],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

/// GET /api/v1/preferences : les preferences de l'utilisateur connecte.
pub async fn get_preferences(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let mut stmt = conn
        .prepare("SELECT key, value FROM user_preferences WHERE user_id = ?1")
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let rows = stmt
        .query_map(rusqlite::params![user.id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut preferences = serde_json::Map::new();
    for row in rows {
        let (key, raw) = row.map_err(|e| ApiError::internal(e.to_string()))?;
        let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        // La colonne stocke { "value": ... } comme l'amont.
        let value = value
            .get("value")
            .cloned()
            .unwrap_or(value);
        preferences.insert(key, value);
    }
    Ok(axum::Json(json!({ "preferences": Value::Object(preferences) })).into_response())
}

/// PUT /api/v1/preferences : enregistre les preferences de l'utilisateur.
pub async fn put_preferences(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    // L amont lit le corps sans exiger de type de contenu : un corps vide
    // vaut un objet vide.
    let body = crate::api::json_body_or_empty(&body)?;
    let Some(entries) = body.as_object() else {
        return Err(ApiError::bad_request("Invalid preferences body"));
    };
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let mut sorted: Vec<(&String, &Value)> = entries.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    for (key, value) in sorted {
        let stored = json!({ "value": value });
        conn.execute(
            "INSERT INTO user_preferences (user_id, key, value, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(user_id, key) DO UPDATE SET value = ?3, updated_at = ?4",
            rusqlite::params![user.id, key, stored.to_string(), util::now_iso()],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    Ok(axum::Json(json!({ "ok": true })).into_response())
}

/// GET /api/v1/settings : les reglages de l'instance.
///
/// Chaque cle passe par sa politique : une cle hors registre n'est jamais
/// exposee, une cle de securite demande la permission correspondante, et
/// une valeur masquee revient en "********".
pub async fn get_settings(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "settings:read") {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    let held = permissions::permissions_for_role(&user.role);
    let full_admin = user.role == "admin";
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let mut stmt = conn
        .prepare("SELECT key, value FROM settings")
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let rows = stmt
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut settings = serde_json::Map::new();
    for row in rows {
        let (key, value) = row.map_err(|e| ApiError::internal(e.to_string()))?;
        let Some(policy) = settings_policy::policy_for(&key) else {
            continue;
        };
        if !settings_policy::has_authority(policy.read, &held, full_admin) {
            continue;
        }
        if let Some(storage_key) = policy.storage_key {
            if storage_key != key {
                continue;
            }
        }
        let shown = if policy.redacted {
            "********".to_string()
        } else {
            value
        };
        settings.insert(key, Value::String(shown));
    }
    Ok(axum::Json(json!({ "settings": Value::Object(settings) })).into_response())
}

/// PUT /api/v1/settings : enregistre des reglages.
///
/// Toute la validation passe avant la moindre ecriture, comme en amont :
/// une cle inconnue, une valeur invalide ou une autorite insuffisante
/// laisse la base intacte.
pub async fn put_settings(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "settings:write") {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    // L amont lit le corps sans exiger de type de contenu : un corps vide
    // vaut un objet vide.
    let body = crate::api::json_body_or_empty(&body)?;
    let Some(entries) = body.as_object() else {
        return Err(ApiError::new(
            axum::http::StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "Request body must be a JSON object with key-value pairs",
        ));
    };
    let held = permissions::permissions_for_role(&user.role);
    let full_admin = user.role == "admin";

    let mut writes: Vec<(String, String)> = Vec::new();
    let mut canonical: Vec<String> = Vec::new();
    for (key, value) in entries {
        let raw = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        if settings_policy::contains_html_tag(key) || settings_policy::contains_html_tag(&raw) {
            return Err(ApiError::new(
                axum::http::StatusCode::BAD_REQUEST,
                "VALIDATION_ERROR",
                "Settings keys and values must not contain HTML tags",
            ));
        }
        let (storage_key, text) = match settings_policy::prepare(key, value) {
            settings_policy::Prepared::Unknown { key } => {
                return Err(ApiError::new(
                    axum::http::StatusCode::BAD_REQUEST,
                    "UNKNOWN_SETTING",
                    format!("Unknown setting \"{key}\""),
                )
                .with_field("setting", Value::String(key)));
            }
            settings_policy::Prepared::Invalid { key, details } => {
                let mut error = ApiError::new(
                    axum::http::StatusCode::BAD_REQUEST,
                    "VALIDATION_ERROR",
                    format!("Invalid value for setting \"{key}\""),
                );
                error.details = Some(Value::Array(details).to_string());
                error.extra.insert("setting".to_string(), Value::String(key));
                return Err(error);
            }
            settings_policy::Prepared::Ok { key, value } => (key, value),
        };
        let Some(policy) = settings_policy::policy_for(key) else {
            return Err(ApiError::new(
                axum::http::StatusCode::BAD_REQUEST,
                "UNKNOWN_SETTING",
                format!("Unknown setting \"{key}\""),
            ));
        };
        if policy.write == settings_policy::Authority::None {
            return Err(ApiError::new(
                axum::http::StatusCode::BAD_REQUEST,
                "READONLY_SETTING",
                format!("Setting \"{key}\" cannot be modified via the API"),
            ));
        }
        if !settings_policy::has_authority(policy.write, &held, full_admin) {
            let code = if policy.write == settings_policy::Authority::FullAdmin {
                "ESCALATION_DENIED"
            } else {
                "FORBIDDEN"
            };
            let message = if code == "ESCALATION_DENIED" {
                "Full administrator authority required".to_string()
            } else {
                format!("Setting \"{key}\" requires {}", authority_label(policy.write))
            };
            return Err(ApiError::new(
                axum::http::StatusCode::FORBIDDEN,
                code,
                message,
            ));
        }
        // Un secret masque renvoie par GET doit rester inchange.
        if policy.redacted && text == "********" {
            continue;
        }
        if canonical.contains(&storage_key) {
            return Err(ApiError::new(
                axum::http::StatusCode::BAD_REQUEST,
                "VALIDATION_ERROR",
                format!("Setting \"{key}\" duplicates \"{storage_key}\" in the same request"),
            ));
        }
        canonical.push(storage_key.clone());
        writes.push((storage_key, text));
    }

    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let now = util::now_iso();
    for (key, text) in &writes {
        conn.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = ?2, updated_at = ?3",
            rusqlite::params![key, text, now],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
        if key == "passwordRequireDigit" {
            let _ = conn.execute(
                "DELETE FROM settings WHERE key = 'passwordRequireNumber'",
                [],
            );
        }
    }
    Ok(axum::Json(json!({ "ok": true, "updatedCount": writes.len() })).into_response())
}

/// Libelle lisible d'une autorite, pour les messages d'erreur.
fn authority_label(authority: settings_policy::Authority) -> String {
    match authority {
        settings_policy::Authority::Permission(name) => name.to_string(),
        settings_policy::Authority::FullAdmin => "full administrator".to_string(),
        settings_policy::Authority::None => "none".to_string(),
    }
}

/// GET /api/auth/session : la session courante.
///
/// Sans authentification, l'amont renvoie un utilisateur administrateur
/// anonyme ; avec elle, il renvoie l'utilisateur du jeton et la date
/// d'expiration de la session.
pub async fn session(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    if !state.cfg.auth_enabled {
        return Ok(axum::Json(json!({
            "user": {
                "id": "anonymous",
                "username": "anonymous",
                "role": "admin",
                "mustChangePassword": false,
                "permissions": permissions::permissions_for_role("admin"),
            },
            "expiresAt": Value::Null,
        }))
        .into_response());
    }
    let Some(token) = crate::api::session_token(&headers) else {
        return Err(ApiError::new(
            axum::http::StatusCode::UNAUTHORIZED,
            "AUTH_REQUIRED",
            "No session token provided",
        ));
    };
    let session_hash = auth::hash_session_token(&token);
    let conn = state
        .db
        .lock()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let row: Option<(String, String, String, i64, String, Option<String>, Option<String>, i64, i64, String, Option<String>)> = conn
        .query_row(
            "SELECT u.id, u.username, u.role, u.must_change_password, u.auth_provider,
                    u.email, u.external_id, u.totp_enabled,
                    CASE WHEN u.password_hash IS NULL OR u.password_hash = '' THEN 0 ELSE 1 END,
                    s.expires_at, s.id_token
             FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.id = ?1",
            rusqlite::params![session_hash],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                ))
            },
        )
        .ok();
    let Some((id, username, role, must_change, provider, email, external_id, totp, has_password, expires_at, id_token)) =
        row
    else {
        return Err(ApiError::new(
            axum::http::StatusCode::UNAUTHORIZED,
            "AUTH_REQUIRED",
            "Session expired or invalid",
        ));
    };
    // Une session expiree est supprimee, comme en amont.
    if expires_at.as_str() <= util::now_iso().as_str() {
        let _ = conn.execute(
            "DELETE FROM sessions WHERE id = ?1",
            rusqlite::params![session_hash],
        );
        return Err(ApiError::new(
            axum::http::StatusCode::UNAUTHORIZED,
            "AUTH_REQUIRED",
            "Session expired or invalid",
        ));
    }
    let login_method = if id_token.is_some() {
        "oidc"
    } else if provider == "saml" {
        "saml"
    } else {
        "local"
    };
    let provider = if provider.is_empty() {
        "local".to_string()
    } else {
        provider
    };
    Ok(axum::Json(json!({
        "user": {
            "id": id,
            "username": username,
            "role": role,
            "mustChangePassword": if state.cfg.skip_must_change_password { false } else { must_change != 0 },
            "permissions": permissions::permissions_for_role(&role),
            "authProvider": provider,
            "loginMethod": login_method,
            "email": email,
            "hasLocalPassword": has_password != 0,
            "hasOidcLink": provider == "oidc" && external_id.map(|v| !v.is_empty()).unwrap_or(false),
            "totpEnabled": totp != 0,
        },
        "expiresAt": expires_at,
    }))
    .into_response())
}

/// GET /api/v1/features : l'etat des packs de fonctions.
///
/// Le port n'installe pas de pack : seul l'OCR est present, comme sur
/// l'instance en service.
pub async fn list_features(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    require_user(&state, &headers)?;
    let bundles: Vec<Value> = crate::feature_status::BUNDLES
        .iter()
        .map(|bundle| {
            let installed = crate::feature_status::bundle_is_installed(bundle.id);
            let mut fiche = json!({
                "id": bundle.id,
                "name": bundle.name,
                "description": bundle.description,
                "status": if installed { "installed" } else { "not_installed" },
                "installedVersion": if installed { Value::String("bundled".to_string()) } else { Value::Null },
                "estimatedSize": bundle.estimated_size,
                // Tailles propres a l'instance : le port n'installe pas de
                // pack, elles ne sont donc pas connues.
                "downloadBytes": Value::Null,
                "installedBytes": Value::Null,
                "enablesTools": bundle.enables_tools,
                "progress": Value::Null,
                "error": Value::Null,
            });
            // Le pack OCR a un runtime portable : il porte en plus les
            // informations de compatibilite, absentes des autres packs.
            if bundle.id == "ocr" {
                let extra = json!({
                    "missingDownloadBytes": Value::Null,
                    "compatibility": Value::Null,
                    "compatibilityReason": Value::Null,
                    "availableQualities": Value::Null,
                    "requiredMemoryBytes": Value::Null,
                    "effectiveMemoryBytes": Value::Null,
                    "selectedTarget": Value::Null,
                    "healthyGeneration": Value::Null,
                });
                if let (Some(target), Some(source)) = (fiche.as_object_mut(), extra.as_object()) {
                    for (name, value) in source {
                        target.insert(name.clone(), value.clone());
                    }
                }
            }
            fiche
        })
        .collect();
    // Le port n'a pas de GPU : l'agrandissement est plafonne par le CPU,
    // comme sur l'instance en service (4 megapixels par defaut).
    let upscale_cpu_max_mp = std::env::var("SNAPOTTER_UPSCALE_CPU_MAX_MP")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(4);
    Ok(axum::Json(json!({
        "bundles": bundles,
        "upscaleCpuMaxMp": upscale_cpu_max_mp,
    }))
    .into_response())
}

/// GET /api/v1/files : la bibliotheque de fichiers de l'utilisateur.
pub async fn list_files(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let limit: i64 = params
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(50)
        .clamp(1, 500);
    let offset: i64 = params
        .get("offset")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        .max(0);
    let search = params.get("search").cloned();

    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    // Une seule version par chaine : la plus recente.
    let mut sql = String::from(
        "SELECT id, user_id, original_name, stored_name, mime_type, size, width, height,          version, parent_id, tool_chain, created_at FROM user_files          WHERE (parent_id IS NULL OR id IN          (SELECT MAX(id) FROM user_files GROUP BY COALESCE(parent_id, id)))",
    );
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if !permissions::role_has(&user.role, "files:all") {
        sql.push_str(" AND user_id = ?");
        args.push(Box::new(user.id.clone()));
    }
    if let Some(search) = search {
        sql.push_str(" AND original_name LIKE ?");
        args.push(Box::new(format!("%{search}%")));
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ? OFFSET ?");
    args.push(Box::new(limit));
    args.push(Box::new(offset));

    let mut stmt = conn.prepare(&sql).map_err(|e| ApiError::internal(e.to_string()))?;
    let params: Vec<&dyn rusqlite::ToSql> = args.iter().map(|value| value.as_ref()).collect();
    let rows = stmt
        .query_map(params.as_slice(), |row| {
            // La forme est celle de serializeFile en amont : ni
            // l'identifiant de stockage ni le proprietaire n'y figurent.
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "originalName": row.get::<_, String>(2)?,
                "mimeType": row.get::<_, String>(4)?,
                "size": row.get::<_, i64>(5)?,
                "width": row.get::<_, Option<i64>>(6)?,
                "height": row.get::<_, Option<i64>>(7)?,
                "version": row.get::<_, i64>(8)?,
                "parentId": row.get::<_, Option<String>>(9)?,
                "toolChain": row
                    .get::<_, Option<String>>(10)?
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                    .and_then(|value| value.as_array().cloned())
                    .unwrap_or_default(),
                "createdAt": row.get::<_, String>(11)?,
            }))
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut files = Vec::new();
    for row in rows {
        files.push(row.map_err(|e| ApiError::internal(e.to_string()))?);
    }
    let total: i64 = conn
        .query_row("SELECT count(*) FROM user_files", [], |row| row.get(0))
        .unwrap_or(0);
    Ok(axum::Json(json!({
        "files": files,
        "total": total,
        "limit": limit,
        "offset": offset,
    }))
    .into_response())
}

/// GET /api/v1/api-keys : les cles d'API de l'utilisateur.
pub async fn list_api_keys(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let mut stmt = conn
        .prepare(
            "SELECT id, name, key_prefix, permissions, created_at, last_used_at, expires_at
             FROM api_keys WHERE user_id = ?1 ORDER BY created_at DESC",
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let rows = stmt
        .query_map(rusqlite::params![user.id], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "name": row.get::<_, String>(1)?,
                "prefix": row.get::<_, Option<String>>(2)?,
                "permissions": row.get::<_, Option<String>>(3)?,
                "createdAt": row.get::<_, String>(4)?,
                "lastUsedAt": row.get::<_, Option<String>>(5)?,
                "expiresAt": row.get::<_, Option<String>>(6)?,
            }))
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut keys = Vec::new();
    for row in rows {
        keys.push(row.map_err(|e| ApiError::internal(e.to_string()))?);
    }
    Ok(axum::Json(json!({ "apiKeys": keys })).into_response())
}

/// POST /api/v1/api-keys : cree une cle d'API.
pub async fn create_api_key(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let body = crate::api::json_body_or_empty(&body)?;
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Default API Key")
        .to_string();
    let expires_at = body
        .get("expiresAt")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let raw_key = format!("sk_{}", uuid::Uuid::new_v4().simple());
    let hash = auth::api_key_prefix(&raw_key);
    let key_hash = format!(
        "sha256:{}",
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(raw_key.as_bytes()))
    );
    let id = uuid::Uuid::new_v4().to_string();
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    conn.execute(
        "INSERT INTO api_keys (id, user_id, key_hash, key_prefix, name, permissions, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            id,
            user.id,
            key_hash,
            hash,
            name,
            body.get("permissions").map(|v| v.to_string()),
            util::now_iso(),
            expires_at,
        ],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((
        axum::http::StatusCode::CREATED,
        axum::Json(json!({
            "id": id,
            "name": name,
            "key": raw_key,
            "prefix": hash,
            "createdAt": util::now_iso(),
        })),
    )
        .into_response())
}

/// DELETE /api/v1/api-keys/:id : supprime une cle d'API.
pub async fn delete_api_key(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let deleted = conn
        .execute(
            "DELETE FROM api_keys WHERE id = ?1 AND user_id = ?2",
            rusqlite::params![id, user.id],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    if deleted == 0 {
        return Err(ApiError::not_found("API key not found"));
    }
    Ok(axum::Json(json!({ "ok": true })).into_response())
}

/// Utilisateur de la requete, ou erreur 401.
fn require_user(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<auth::AuthUser, ApiError> {
    let token = crate::api::session_token(headers).ok_or_else(ApiError::unauthorized)?;
    auth::user_for_session(&state.db, &token)
        .or_else(|| auth::user_for_api_key(&state.db, &token))
        .ok_or_else(|| {
            ApiError::new(
                axum::http::StatusCode::UNAUTHORIZED,
                "AUTH_REQUIRED",
                "Session expired or invalid",
            )
        })
}
