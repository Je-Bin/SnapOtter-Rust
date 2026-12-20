//! Surface applicative : equipes, roles, edition entreprise et suivi des
//! sauvegardes.
//!
//! Ces routes sont annoncees par l openapi.yaml amont. Elles repondent le meme
//! code et le meme message que l amont : la permission demandee est verifiee
//! avant tout, comme en amont, et la porte enterprise refuse ensuite les
//! fonctions reservees a l edition sous licence.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::api::{json_body_or_empty, session_token, ApiError, AppState};
use crate::auth::AuthUser;
use crate::permissions;
use crate::util;

/// Longueur maximale d un nom d equipe ou de role, comme l amont.
const NAME_MAX_LENGTH: usize = 50;
/// Plus grand entier accepte par PostgreSQL.
const INTEGER_MAX: i64 = 2_147_483_647;

/// Exige un utilisateur connecte.
fn require_user(state: &AppState, headers: &HeaderMap) -> Result<AuthUser, ApiError> {
    let token = session_token(headers).ok_or_else(ApiError::unauthorized)?;
    crate::auth::user_for_session(&state.db, &token).ok_or_else(ApiError::unauthorized)
}

/// Exige une permission precise, comme l amont : le refus porte le meme
/// message pour toutes les permissions.
fn require_permission(
    state: &AppState,
    headers: &HeaderMap,
    permission: &str,
) -> Result<AuthUser, ApiError> {
    let user = require_user(state, headers)?;
    if !permissions::role_has(&user.role, permission) {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    Ok(user)
}

/// Erreur de validation : le message reunit les problemes, comme l amont.
fn validation_error(messages: Vec<String>) -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "VALIDATION_ERROR",
        messages.join("; "),
    )
}

/// Un nom d equipe ou de role : il est recadre, puis sa longueur est bornee.
fn checked_name(value: Option<&Value>, label: &str) -> Result<String, ApiError> {
    let Some(Value::String(raw)) = value else {
        return Err(validation_error(vec![format!("{label} is required")]));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(validation_error(vec![format!("{label} is required")]));
    }
    if trimmed.chars().count() > NAME_MAX_LENGTH {
        return Err(validation_error(vec![format!(
            "{label} must be {NAME_MAX_LENGTH} characters or fewer"
        )]));
    }
    Ok(trimmed.to_string())
}

/// Un entier positif, comme le schema amont.
fn checked_positive(value: Option<&Value>) -> Result<Option<i64>, ApiError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(raw) if raw > 0 && raw <= INTEGER_MAX => Ok(Some(raw)),
            _ => Err(validation_error(vec![
                "Number must be greater than 0".to_string()
            ])),
        },
        _ => Err(validation_error(vec![
            "Expected number, received other".to_string()
        ])),
    }
}

/// Une cle inconnue dans un corps strict : l amont refuse la requete.
fn reject_unknown_keys(body: &Value, known: &[&str]) -> Result<(), ApiError> {
    let Some(object) = body.as_object() else {
        return Err(validation_error(vec![
            "Expected object, received other".to_string()
        ]));
    };
    let unknown: Vec<String> = object
        .keys()
        .filter(|key| !known.contains(&key.as_str()))
        .map(|key| format!("'{key}'"))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(validation_error(vec![format!(
        "Unrecognized key(s) in object: {}",
        unknown.join(", ")
    )]))
}

/// POST /api/v1/teams : cree une equipe.
pub async fn teams_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "teams:manage")?;
    let body = json_body_or_empty(&body)?;
    reject_unknown_keys(&body, &["name", "storageQuota", "retentionHours"])?;
    let name = checked_name(body.get("name"), "Team name")?;
    let storage_quota = checked_positive(body.get("storageQuota"))?;
    let retention_hours = checked_positive(body.get("retentionHours"))?;

    let id = uuid::Uuid::new_v4().to_string();
    let created_at = util::now_iso();
    {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        // Le nom est unique, sans distinction de casse.
        let existing: Option<String> = conn
            .query_row(
                "SELECT id FROM teams WHERE lower(name) = lower(?1)",
                rusqlite::params![&name],
                |row| row.get(0),
            )
            .ok();
        if existing.is_some() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "CONFLICT",
                "Team name already exists",
            ));
        }
        conn.execute(
            "INSERT INTO teams (id, name, created_at, legal_hold, storage_quota, retention_hours)
             VALUES (?1, ?2, ?3, 0, ?4, ?5)",
            rusqlite::params![id, name, created_at, storage_quota, retention_hours],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "name": name,
            "storageQuota": storage_quota,
            "retentionHours": retention_hours,
        })),
    )
        .into_response())
}

/// DELETE /api/v1/teams/{id} : supprime une equipe vide.
pub async fn teams_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "teams:manage")?;
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let name: Option<String> = conn
        .query_row(
            "SELECT name FROM teams WHERE id = ?1",
            rusqlite::params![&id],
            |row| row.get(0),
        )
        .ok();
    let Some(name) = name else {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "NOT_FOUND", "Team not found"));
    };
    if name == "Default" {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "Cannot delete the Default team",
        ));
    }
    let members: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM users WHERE team = ?1 AND id <> 'anonymous'",
            rusqlite::params![&id],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if members > 0 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "Cannot delete a team that has members",
        ));
    }
    conn.execute("DELETE FROM teams WHERE id = ?1", rusqlite::params![&id])
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((StatusCode::OK, Json(json!({ "ok": true }))).into_response())
}

/// POST /api/v1/roles : cree un role personnalise.
pub async fn roles_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let user = require_permission(&state, &headers, "security:manage")?;
    let body = json_body_or_empty(&body)?;
    reject_unknown_keys(&body, &["name", "description", "permissions", "toolPermissions"])?;
    let name = checked_name(body.get("name"), "Role name")?;
    let description = body
        .get("description")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let granted = match body.get("permissions") {
        Some(Value::Array(list)) if !list.is_empty() => list
            .iter()
            .filter_map(|value| value.as_str().map(|text| text.to_string()))
            .collect::<Vec<String>>(),
        _ => {
            return Err(validation_error(vec![
                "At least one permission is required".to_string()
            ]))
        }
    };
    // Seules les permissions connues sont acceptees.
    let known = permissions::all_permissions();
    let invalid: Vec<String> = granted
        .iter()
        .filter(|permission| !known.contains(permission))
        .cloned()
        .collect();
    if !invalid.is_empty() {
        return Err(validation_error(vec![format!(
            "Invalid permissions: {}",
            invalid.join(", ")
        )]));
    }
    // Un role ne peut pas depasser l autorite de celui qui le cree.
    let held = permissions::permissions_for_role(&user.role);
    if granted.iter().any(|permission| !held.contains(permission)) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ESCALATION_DENIED",
            "Cannot create a role beyond your role authority",
        ));
    }
    let tool_permissions = body.get("toolPermissions").cloned();

    let id = uuid::Uuid::new_v4().to_string();
    let now = util::now_iso();
    {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        let existing: Option<String> = conn
            .query_row(
                "SELECT id FROM roles WHERE name = ?1",
                rusqlite::params![&name],
                |row| row.get(0),
            )
            .ok();
        if existing.is_some() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "CONFLICT",
                "Role name already exists",
            ));
        }
        conn.execute(
            "INSERT INTO roles (id, name, description, permissions, is_builtin, created_by,
                                created_at, updated_at, tool_permissions)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                id,
                name,
                description,
                serde_json::to_string(&granted).unwrap_or_else(|_| "[]".to_string()),
                user.id,
                now,
                now,
                tool_permissions
                    .as_ref()
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "null".to_string()),
            ],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "name": name,
            "description": description,
            "permissions": granted,
            "toolPermissions": tool_permissions,
            "isBuiltin": false,
        })),
    )
        .into_response())
}

/// DELETE /api/v1/roles/{id} : supprime un role personnalise et reaffecte ses
/// membres au role "user".
pub async fn roles_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let user = require_permission(&state, &headers, "security:manage")?;
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let role: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT name, permissions, is_builtin FROM roles WHERE id = ?1",
            rusqlite::params![&id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok();
    let Some((name, stored, is_builtin)) = role else {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "NOT_FOUND", "Role not found"));
    };
    if is_builtin != 0 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "Cannot delete built-in roles",
        ));
    }
    // Le role supprime ne doit pas depasser l autorite de l appelant.
    let granted: Vec<String> = serde_json::from_str(&stored).unwrap_or_default();
    let held = permissions::permissions_for_role(&user.role);
    if granted.iter().any(|permission| !held.contains(permission)) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ESCALATION_DENIED",
            "Cannot manage a role beyond your role authority",
        ));
    }
    let reassigned: Vec<(String, String)> = {
        let mut statement = conn
            .prepare("SELECT id, username FROM users WHERE role = ?1")
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let rows = statement
            .query_map(rusqlite::params![&name], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| ApiError::internal(e.to_string()))?;
        rows.filter_map(|row| row.ok()).collect()
    };
    conn.execute(
        "UPDATE users SET role = 'user' WHERE role = ?1",
        rusqlite::params![&name],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;
    conn.execute("DELETE FROM roles WHERE id = ?1", rusqlite::params![&id])
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let reassigned_users: Vec<Value> = reassigned
        .into_iter()
        .map(|(user_id, username)| json!({ "id": user_id, "username": username }))
        .collect();
    Ok((
        StatusCode::OK,
        Json(json!({ "ok": true, "reassignedUsers": reassigned_users })),
    )
        .into_response())
}

/// PUT /api/v1/enterprise/ip-allowlist : la liste blanche d adresses.
pub async fn enterprise_ip_allowlist_put(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "security:manage")?;
    Err(ApiError::forbidden(
        "IP allowlisting requires an enterprise license with the ip_allowlist feature",
    ))
}

/// PUT /api/v1/enterprise/legal-hold : le gel legal.
pub async fn enterprise_legal_hold_put(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "compliance:manage")?;
    Err(ApiError::forbidden(
        "Legal hold requires an enterprise license with the legal_hold feature",
    ))
}

/// PUT /api/v1/enterprise/siem/config : la configuration SIEM.
pub async fn enterprise_siem_config_put(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "webhooks:manage")?;
    Err(ApiError::forbidden(
        "SIEM forwarding requires an enterprise license with the siem_forwarding feature",
    ))
}

/// POST /api/v1/enterprise/webhooks : cree une destination de webhook.
pub async fn enterprise_webhooks_create(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "webhooks:manage")?;
    Err(ApiError::forbidden(
        "Webhook management requires a license with the admin_alerts and webhooks features",
    ))
}

/// DELETE /api/v1/enterprise/webhooks/{index} : retire une destination.
pub async fn enterprise_webhooks_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(_index): Path<String>,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "webhooks:manage")?;
    Err(ApiError::forbidden(
        "Webhook management requires a license with the admin_alerts and webhooks features",
    ))
}

/// POST /api/v1/admin/backup-status : note la fin d une sauvegarde.
pub async fn admin_backup_status_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "system:health")?;
    let body = json_body_or_empty(&body)?;
    let kind = body
        .get("type")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string());
    let Some(kind) = kind else {
        let mut error = validation_error(vec!["type: Required".to_string()]);
        error.details = Some("type: Required".to_string());
        return Err(error);
    };
    let size_bytes = match body.get("sizeBytes") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::Number(number)) => match number.as_i64() {
            Some(raw) if raw >= 0 => Value::from(raw),
            _ => {
                let mut error = validation_error(vec![
                    "sizeBytes: Number must be greater than or equal to 0".to_string()
                ]);
                error.details =
                    Some("sizeBytes: Number must be greater than or equal to 0".to_string());
                return Err(error);
            }
        },
        Some(_) => {
            let mut error = validation_error(vec![
                "sizeBytes: Expected number, received other".to_string()
            ]);
            error.details = Some("sizeBytes: Expected number, received other".to_string());
            return Err(error);
        }
    };
    let notes = body
        .get("notes")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    let timestamp = util::now_iso();
    let payload = json!({
        "timestamp": timestamp,
        "type": kind,
        "sizeBytes": size_bytes,
        "notes": notes,
    })
    .to_string();
    {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        conn.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES ('backup_last_completed', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            rusqlite::params![payload, timestamp],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "success": true, "timestamp": timestamp })),
    )
        .into_response())
}

/// GET /api/v1/admin/backup-status : la derniere sauvegarde connue.
pub async fn admin_backup_status_get(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_permission(&state, &headers, "system:health")?;
    let stored: Option<String> = {
        let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
        conn.query_row(
            "SELECT value FROM settings WHERE key = 'backup_last_completed'",
            [],
            |row| row.get(0),
        )
        .ok()
    };
    let record = stored.and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let Some(record) = record else {
        return Ok((
            StatusCode::OK,
            Json(json!({ "lastBackup": null, "status": "critical", "ageHours": null })),
        )
            .into_response());
    };
    let timestamp = record
        .get("timestamp")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    let age_hours = match chrono::DateTime::parse_from_rfc3339(&timestamp) {
        Ok(parsed) => {
            let age_ms = (chrono::Utc::now() - parsed.with_timezone(&chrono::Utc))
                .num_milliseconds()
                .max(0);
            ((age_ms as f64) / 3_600_000.0 * 10.0).round() / 10.0
        }
        Err(_) => 0.0,
    };
    let status = if age_hours < 24.0 {
        "ok"
    } else if age_hours < 48.0 {
        "warning"
    } else {
        "critical"
    };
    Ok((
        StatusCode::OK,
        Json(json!({
            "lastBackup": record,
            "status": status,
            "ageHours": age_hours,
        })),
    )
        .into_response())
}
