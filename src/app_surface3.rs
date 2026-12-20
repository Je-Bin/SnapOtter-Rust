//! Surface applicative : outils populaires, documentation de l'API,
//! pipelines enregistres, administration et edition entreprise.
//!
//! Les fichiers de documentation (specification OpenAPI, llms.txt) sont
//! ceux de l'amont : le port sert exactement les memes textes.

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::time::Duration;

use crate::api::{parse_json_body, session_token, ApiError, AppState};
use crate::auth::{self, AuthUser};
use crate::permissions;
use crate::util;

/// Outils les plus utilises, comme l'amont.
const POPULAR_TOOLS: [&str; 12] = [
    "adjust-colors",
    "csv-json",
    "resize",
    "rotate",
    "crop",
    "merge-text",
    "yaml-json",
    "split-pdf",
    "extract-pages",
    "convert-video",
    "resize-video",
    "convert-audio",
];

/// Specification OpenAPI de l'amont.
const OPENAPI_YAML: &str = include_str!("../assets/openapi.yaml");
/// Resume de l'API pour les modeles.
const LLMS_TXT: &str = include_str!("../assets/llms.txt");
/// Documentation complete pour les modeles.
const LLMS_FULL_TXT: &str = include_str!("../assets/llms-full.txt");
/// Configuration SCIM du fournisseur.
const SCIM_SERVICE_PROVIDER: &str = include_str!("../assets/scim_service_provider.json");
/// Schemas SCIM.
const SCIM_SCHEMAS: &str = include_str!("../assets/scim_schemas.json");
/// Types de ressources SCIM.
const SCIM_RESOURCE_TYPES: &str = include_str!("../assets/scim_resource_types.json");
/// Prefixe des jetons SCIM emis par l amont.
const SCIM_TOKEN_PREFIX: &str = "so_scim_v2_";
/// Refus de la porte enterprise : le provisionnement SCIM exige une licence
/// d entreprise, absente de l edition OSS comme sur l amont deploye.
const SCIM_LICENSE_REFUSAL: &str =
    "SCIM provisioning requires an enterprise license with the scim feature";
/// Plafond de debit SCIM : 1000 requetes par minute et par jeton.
const SCIM_RATE_LIMIT: u32 = 1000;

/// Exige un utilisateur connecte.
fn require_user(state: &AppState, headers: &HeaderMap) -> Result<AuthUser, ApiError> {
    let token = session_token(headers).ok_or_else(ApiError::unauthorized)?;
    auth::user_for_session(&state.db, &token).ok_or_else(ApiError::unauthorized)
}

/// Les permissions effectives d'un role, personnalisees comprises.
///
/// Les roles personnalises sont lus en base, comme en amont : une permission
/// appartient a un role, elle n est pas limitee aux trois roles integres.
pub(crate) fn effective_permissions(state: &AppState, role: &str) -> Vec<String> {
    let stored = state.db.lock().ok().and_then(|conn| {
        conn.query_row(
            "SELECT permissions FROM roles WHERE name = ?1",
            rusqlite::params![role],
            |row| row.get::<_, String>(0),
        )
        .ok()
    });
    if let Some(raw) = stored {
        if let Ok(values) = serde_json::from_str::<Vec<String>>(&raw) {
            if !values.is_empty() {
                return values;
            }
        }
    }
    permissions::permissions_for_role(role)
}

/// Exige une permission precise, comme l amont : le refus porte le meme
/// message, quel que soit le role de l appelant.
pub(crate) fn require_permission(
    state: &AppState,
    headers: &HeaderMap,
    permission: &str,
) -> Result<AuthUser, ApiError> {
    let user = require_user(state, headers)?;
    let held = effective_permissions(state, &user.role);
    if !held.iter().any(|value| value == permission) {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    Ok(user)
}

/// L'utilisateur est-il administrateur ?
fn is_admin(user: &AuthUser) -> bool {
    permissions::role_level(&user.role) >= 3
}

/// Exige un administrateur.
fn require_admin(state: &AppState, headers: &HeaderMap) -> Result<AuthUser, ApiError> {
    let user = require_user(state, headers)?;
    if !is_admin(&user) {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    Ok(user)
}

/// GET /api/v1/tools/popular : les outils les plus utilises.
pub async fn popular_tools() -> Response {
    (StatusCode::OK, Json(json!({ "tools": POPULAR_TOOLS }))).into_response()
}

/// GET /api/v1/openapi.yaml : la specification de l'API.
pub async fn openapi_spec() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/yaml; charset=utf-8")],
        OPENAPI_YAML,
    )
        .into_response()
}

/// GET /llms.txt : le resume de l'API.
pub async fn llms_txt() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        LLMS_TXT,
    )
        .into_response()
}

/// GET /llms-full.txt : la documentation complete.
pub async fn llms_full_txt() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        LLMS_FULL_TXT,
    )
        .into_response()
}

/// Lit les pipelines enregistres de l'utilisateur.
fn load_pipelines(state: &AppState, user: &AuthUser) -> Vec<Value> {
    let conn = match state.db.lock() {
        Ok(conn) => conn,
        Err(_) => return Vec::new(),
    };
    let statement = if is_admin(user) {
        "SELECT id, name, description, steps, created_at FROM pipelines ORDER BY created_at"
    } else {
        "SELECT id, name, description, steps, created_at FROM pipelines \
         WHERE user_id IS NULL OR user_id = ?1 ORDER BY created_at"
    };
    let mapper = |row: &rusqlite::Row| -> rusqlite::Result<Value> {
        let steps: String = row.get(3)?;
        let description: Option<String> = row.get(2)?;
        Ok(json!({
            "id": row.get::<_, String>(0)?,
            "name": row.get::<_, String>(1)?,
            "description": description,
            "steps": serde_json::from_str::<Value>(&steps).unwrap_or(Value::Null),
            "createdAt": row.get::<_, String>(4)?,
        }))
    };
    let mut prepared = match conn.prepare(statement) {
        Ok(prepared) => prepared,
        Err(_) => return Vec::new(),
    };
    let result = if is_admin(user) {
        prepared.query_map([], mapper)
    } else {
        prepared.query_map([user.id.as_str()], mapper)
    };
    match result {
        Ok(iter) => iter.filter_map(|row| row.ok()).collect(),
        Err(_) => Vec::new(),
    }
}

/// GET /api/v1/pipeline/list : les pipelines enregistres.
pub async fn pipeline_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "pipelines:own") {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "pipelines": load_pipelines(&state, &user) })),
    )
        .into_response())
}

/// POST /api/v1/pipeline/save : enregistre un pipeline.
pub async fn pipeline_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body = parse_json_body(&headers, &body)?;
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "pipelines:own") {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    let (name, description, steps) = crate::app_surface2::validate_pipeline(&body)?;
    // La reponse reprend les etapes telles qu envoyees, comme l amont.
    let steps_json = body.get("steps").cloned().unwrap_or(Value::Array(Vec::new()));
    // Chaque etape doit designer un outil connu.
    for (index, (tool_id, _)) in steps.iter().enumerate() {
        if crate::tools::handler(tool_id).is_none() {
            return Err(ApiError::bad_request(format!(
                "Step {} ({}): Tool not found or not available",
                index + 1,
                tool_id
            )));
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let created_at = util::now_iso();
    let stored = serde_json::to_string(&steps).unwrap_or_else(|_| "[]".to_string());
    {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        conn.execute(
            "INSERT INTO pipelines (id, user_id, name, description, steps, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![id, user.id, name, description, stored, created_at],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "name": name,
            "description": description,
            "steps": steps_json,
            "createdAt": created_at,
        })),
    )
        .into_response())
}

/// GET /api/v1/pipeline/{id} : un pipeline enregistre.
pub async fn pipeline_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "pipelines:own") {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    match load_pipelines(&state, &user)
        .into_iter()
        .find(|pipeline| pipeline["id"] == id)
    {
        Some(pipeline) => Ok((StatusCode::OK, Json(pipeline)).into_response()),
        None => Err(ApiError::not_found("Pipeline not found")),
    }
}

/// DELETE /api/v1/pipeline/{id} : supprime un pipeline enregistre.
pub async fn pipeline_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "pipelines:own") {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    let owner: Option<Option<String>> = {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        conn.query_row(
            "SELECT user_id FROM pipelines WHERE id = ?1",
            [&id],
            |row| row.get(0),
        )
        .ok()
    };
    let owner = match owner {
        Some(owner) => owner,
        None => return Err(ApiError::not_found("Pipeline not found")),
    };
    if let Some(owner) = owner {
        if owner != user.id && !is_admin(&user) {
            return Err(ApiError::forbidden(
                "Not authorized to delete this pipeline",
            ));
        }
    }
    {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        conn.execute("DELETE FROM pipelines WHERE id = ?1", [&id])
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    Ok((StatusCode::OK, Json(json!({ "ok": true }))).into_response())
}

/// GET /api/v1/admin/health : l'etat de l'instance (administrateur).
///
/// La forme est celle de l amont : etat, version, duree de fonctionnement,
/// stockage, base, file de jobs, requetes en cours, pools, volume de la
/// bibliotheque et derniere sauvegarde.
pub async fn admin_health(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "system:health")?;
    let db_ok = {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        conn.query_row("SELECT count(*) FROM settings", [], |row| {
            row.get::<_, i64>(0)
        })
        .is_ok()
    };
    let (active, pending, library_storage, last_backup) = {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        let active: i64 = conn
            .query_row(
                "SELECT count(*) FROM jobs WHERE status = 'running'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        let pending: i64 = conn
            .query_row(
                "SELECT count(*) FROM jobs WHERE status = 'queued'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        let library_storage: i64 = conn
            .query_row("SELECT coalesce(sum(storage_used), 0) FROM users", [], |row| {
                row.get(0)
            })
            .unwrap_or(0);
        let last_backup: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'backup_last_completed'",
                [],
                |row| row.get(0),
            )
            .ok();
        (active, pending, library_storage, last_backup)
    };
    let uptime = state.started_at.elapsed().as_secs();
    Ok((
        StatusCode::OK,
        Json(json!({
            "status": if db_ok { "healthy" } else { "degraded" },
            "version": util::UPSTREAM_VERSION,
            "uptime": format!("{uptime}s"),
            "storage": { "mode": "local", "available": "N/A" },
            "database": if db_ok { "ok" } else { "error" },
            "queue": { "active": active, "pending": pending, "delayed": 0 },
            "requestsInFlight": 0,
            "pools": {},
            "libraryStorage": library_storage.to_string(),
            "lastBackup": last_backup,
            "ai": { "gpu": false, "dispatcher": "none" },
            "enterprise": { "active": false },
        })),
    )
        .into_response())
}

/// GET /api/v1/admin/migrations/pending : les migrations en attente.
pub async fn admin_migrations(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "system:health")?;
    Err(upgrade_license_refusal())
}

/// GET /api/v1/admin/support-bundle : un resume pour le support.
pub async fn admin_support_bundle(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "system:health")?;
    Ok((
        StatusCode::OK,
        Json(json!({
            "version": util::UPSTREAM_VERSION,
            "upstream": "snapotter-hq/SnapOtter 2.4.0",
            "tools": state.registry.len(),
            "features": crate::feature_status::installed_bundles(),
        })),
    )
        .into_response())
}

/// GET /api/v1/admin/upgrade-check : la version publiee (hors ligne).
pub async fn admin_upgrade_check(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "system:health")?;
    Err(upgrade_license_refusal())
}

/// GET /api/v1/admin/features/disk-usage : l'occupation des packs.
pub async fn admin_features_disk_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_admin(&state, &headers)?;
    Ok((
        StatusCode::OK,
        Json(json!({
            "bundles": [],
            "installed": crate::feature_status::installed_bundles(),
        })),
    )
        .into_response())
}

/// POST /api/v1/admin/features/{bundleId}/install : installe un pack IA.
pub async fn admin_feature_install(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(bundle_id): Path<String>,
) -> Result<Response, ApiError> {
    require_admin(&state, &headers)?;
    Err(ApiError::not_implemented(format!(
        "The feature bundle '{bundle_id}' cannot be installed in this edition"
    )))
}

/// DELETE /api/v1/admin/features/{bundleId}/uninstall : retire un pack IA.
pub async fn admin_feature_uninstall(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(bundle_id): Path<String>,
) -> Result<Response, ApiError> {
    require_admin(&state, &headers)?;
    Err(ApiError::not_implemented(format!(
        "The feature bundle '{bundle_id}' cannot be uninstalled in this edition"
    )))
}

/// GET /api/v1/roles : les roles (administrateur).
pub async fn list_roles_admin(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_admin(&state, &headers)?;
    crate::app_surface2::list_roles(State(state)).await
}

/// GET /api/v1/teams : les equipes (administrateur).
pub async fn list_teams_admin(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_admin(&state, &headers)?;
    crate::app_surface2::list_teams(State(state)).await
}

/// GET /api/v1/scim/v2/ServiceProviderConfig : la configuration SCIM,
/// publique comme en amont.
pub async fn scim_service_provider() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/scim+json")],
        SCIM_SERVICE_PROVIDER,
    )
        .into_response()
}

/// GET /api/v1/scim/v2/Schemas : les schemas SCIM.
pub async fn scim_schemas() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/scim+json")],
        SCIM_SCHEMAS,
    )
        .into_response()
}

/// GET /api/v1/scim/v2/ResourceTypes : les types de ressources SCIM.
pub async fn scim_resource_types() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/scim+json")],
        SCIM_RESOURCE_TYPES,
    )
        .into_response()
}

/// La porte de mise a jour : l edition OSS n a pas de licence
/// d entreprise, l amont refuse alors ces routes.
pub(crate) fn upgrade_license_refusal() -> ApiError {
    ApiError::forbidden(
        "Upgrade management requires a license with the upgrade_management feature",
    )
}

/// Les pleins pouvoirs d administrateur, avec le refus de licence de la
/// fonction concernee : l amont verifie le role "admin" exact, puis la
/// licence.
pub async fn guard_config_export(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let _ = crate::users::require_admin(&state, &headers);
    Err(ApiError::forbidden(
        "Configuration export requires an enterprise license with the config_export_import feature",
    ))
}

/// L import de configuration, comme l export.
pub async fn guard_config_import(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let _ = crate::users::require_admin(&state, &headers);
    Err(ApiError::forbidden(
        "Configuration import requires an enterprise license with the config_export_import feature",
    ))
}

/// Garde des routes de packs IA : la permission est verifiee, puis le port
/// refuse, les packs n etant pas installables dans cette edition.
pub async fn features_guard(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "features:manage")?;
    Err(ApiError::new(
        StatusCode::NOT_IMPLEMENTED,
        "NOT_IMPLEMENTED",
        "Feature bundles cannot be installed in this edition",
    ))
}

/// Garde des routes de l edition entreprise : la permission de l amont est
/// verifiee, puis la fonction est refusee, faute de licence.
pub async fn guard_ip_allowlist(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "security:manage")?;
    Err(ApiError::forbidden(
        "IP allowlisting requires an enterprise license with the ip_allowlist feature",
    ))
}

/// Garde des routes de gel legal.
pub async fn guard_legal_hold(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "compliance:manage")?;
    Err(ApiError::forbidden(
        "Legal hold requires an enterprise license with the legal_hold feature",
    ))
}

/// Garde des routes SIEM.
pub async fn guard_siem(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "webhooks:manage")?;
    Err(ApiError::forbidden(
        "SIEM forwarding requires an enterprise license with the siem_forwarding feature",
    ))
}

/// Garde des routes de webhooks.
pub async fn guard_webhooks(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "webhooks:manage")?;
    Err(ApiError::forbidden(
        "Webhook management requires a license with the admin_alerts and webhooks features",
    ))
}

/// Garde des routes d export d audit.
pub async fn guard_audit_export(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "audit:read")?;
    Err(ApiError::forbidden(
        "Audit export requires an enterprise license with the audit_export feature",
    ))
}

/// Garde des routes d export GDPR.
pub async fn guard_compliance_export(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "compliance:manage")?;
    Err(ApiError::forbidden(
        "GDPR data export requires an enterprise license with the gdpr_lifecycle feature",
    ))
}

/// Garde des routes de purge GDPR.
pub async fn guard_compliance_purge(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "compliance:manage")?;
    Err(ApiError::forbidden(
        "GDPR data purge requires an enterprise license with the gdpr_lifecycle feature",
    ))
}

/// POST /api/v1/enterprise/scim/token : emet un jeton SCIM global.
///
/// Le jeton n est renvoye qu une fois : seul son hash est conserve, comme
/// l amont.
pub async fn create_scim_token(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // L amont exige les pleins pouvoirs d administrateur.
    if crate::users::require_admin(&state, &headers).is_err() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ESCALATION_DENIED",
            "Full administrator authority required",
        ));
    }
    // Porte enterprise : sans licence SCIM, l amont refuse l emission du
    // jeton, comme le refuse sur l instance deployee.
    if !scim_licensed() {
        return Ok(scim_error(403, SCIM_LICENSE_REFUSAL));
    }
    let mut bytes = [0u8; 32];
    {
        use rand::RngCore;
        rand::rngs::OsRng.fill_bytes(&mut bytes);
    }
    let token = format!("so_scim_v2_{}", hex::encode(bytes));
    let hash = crate::auth::hash_password(&token).map_err(ApiError::internal)?;
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    conn.execute(
        "INSERT INTO settings (key, value, updated_at) VALUES ('scim_token_hash', ?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        rusqlite::params![hash, util::now_iso()],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "token": token,
            "message": "Save this token -- it cannot be retrieved again",
        })),
    )
        .into_response())
}

/// DELETE /api/v1/enterprise/scim/token : revoque le jeton SCIM.
pub async fn revoke_scim_token(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if crate::users::require_admin(&state, &headers).is_err() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ESCALATION_DENIED",
            "Full administrator authority required",
        ));
    }
    // Porte enterprise : sans licence SCIM, l amont refuse la revocation.
    if !scim_licensed() {
        return Ok(scim_error(403, SCIM_LICENSE_REFUSAL));
    }
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let _ = conn.execute("DELETE FROM settings WHERE key = 'scim_token_hash'", []);
    // L amont repond 204, sans corps.
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Cette edition est l'edition OSS : la provision SCIM exige une licence
/// d'entreprise, absente ici comme sur l'amont deploye.
fn scim_licensed() -> bool {
    false
}

/// Erreur SCIM, au format RFC 7644 : { schemas, detail, status }.
///
/// Le statut est un nombre, comme en amont.
fn scim_error(status: u16, detail: &str) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(json!({
            "schemas": ["urn:ietf:params:scim:api:messages:2.0:Error"],
            "detail": detail,
            "status": status,
        })),
    )
        .into_response()
}

/// Le jeton est-il au format emis par l amont : le prefixe suivi de 64
/// caracteres hexadecimaux minuscules ?
fn is_scim_token(token: &str) -> bool {
    match token.strip_prefix(SCIM_TOKEN_PREFIX) {
        Some(suffix) => {
            suffix.len() == 64
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }
        None => false,
    }
}

/// Verifie le jeton SCIM porte par l en-tete Authorization.
///
/// La chaine de controles est celle de l amont : format de l en-tete, format
/// du jeton, presence du hash stocke, puis verification du hash. Renvoie le
/// hash stocke quand le jeton est valide, ou la reponse d erreur a renvoyer.
fn verify_scim_token(state: &AppState, headers: &HeaderMap) -> Result<String, Response> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let Some(token) = raw.strip_prefix("Bearer ") else {
        return Err(scim_error(401, "Bearer token required"));
    };
    if !is_scim_token(token) {
        return Err(scim_error(401, "Invalid token"));
    }
    let stored = {
        let conn = state
            .db
            .lock()
            .map_err(|_| scim_error(500, "Internal server error"))?;
        conn.query_row(
            "SELECT value FROM settings WHERE key = 'scim_token_hash'",
            [],
            |row| row.get::<_, String>(0),
        )
        .ok()
    };
    let Some(hash) = stored else {
        return Err(scim_error(401, "SCIM not configured"));
    };
    if !auth::verify_password(token, &hash) {
        return Err(scim_error(401, "Invalid token"));
    }
    Ok(hash)
}

/// Garde des routes SCIM : l'authentification se fait par jeton SCIM.
///
/// Le jeton est verifie comme en amont ; la porte enterprise refuse ensuite
/// le provisionnement, faute de licence.
pub async fn scim_guard(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let hash = match verify_scim_token(&state, &headers) {
        Ok(hash) => hash,
        Err(response) => return response,
    };
    // Limite de debit : 1000 requetes par minute et par jeton, comme l amont.
    let key = format!("scim:{}", &hash[..hash.len().min(16)]);
    if state
        .limiter
        .check(&key, SCIM_RATE_LIMIT, Duration::from_secs(60))
        .is_none()
    {
        return scim_error(429, "SCIM rate limit exceeded (1000 req/min)");
    }
    scim_error(403, SCIM_LICENSE_REFUSAL)
}

/// GET /api/v1/settings/{key} : un reglage.
pub async fn setting_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "settings:read") {
        return Err(ApiError::forbidden("Forbidden"));
    }
    let policy = match crate::settings_policy::policy_for(&key) {
        Some(policy) => policy,
        None => {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "NOT_FOUND",
                format!("Setting \"{key}\" not found"),
            ))
        }
    };
    let storage_key = policy
        .storage_key
        .map(|value| value.to_string())
        .unwrap_or_else(|| key.clone());
    let value: Option<String> = {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [&storage_key],
            |row| row.get(0),
        )
        .ok()
    };
    let parsed = value.map(|raw| {
        serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw))
    });
    Ok((
        StatusCode::OK,
        Json(json!({ "key": key, "value": parsed })),
    )
        .into_response())
}
