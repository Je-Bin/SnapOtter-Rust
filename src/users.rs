//! Gestion des comptes : liste, creation, modification, reinitialisation.
//!
//! Les regles d'autorite sont celles de l'amont : un administrateur ne peut
//! gerer que les roles dont les permissions sont un sous-ensemble des
//! siennes, et le dernier administrateur ne peut etre ni retrograde ni
//! supprime.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde_json::{json, Value};

use crate::api::{ApiError, AppState};
use crate::auth;
use crate::permissions;
use crate::util;

/// L'identifiant anonyme de l'amont n'est pas un compte gerable.
const ANONYMOUS_ID: &str = "anonymous";

/// Permissions effectives d'un role, personnalisees comprises.
///
/// La connexion est passee en parametre : ces lectures ne reprennent jamais le
/// verrou de la base. Un `Mutex` standard n est pas reentrant ; un appelant
/// qui le detient deja et le reprendrait bloquerait le serveur entier.
fn role_permissions(conn: &rusqlite::Connection, role: &str) -> Option<Vec<String>> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT permissions FROM roles WHERE name = ?1",
            rusqlite::params![role],
            |row| row.get(0),
        )
        .ok();
    if let Some(raw) = stored {
        if let Ok(values) = serde_json::from_str::<Vec<String>>(&raw) {
            if !values.is_empty() {
                return Some(values);
            }
        }
    }
    let builtin = permissions::permissions_for_role(role);
    if builtin.is_empty() {
        None
    } else {
        Some(builtin)
    }
}

/// Le role existe-t-il ?
fn role_exists(conn: &rusqlite::Connection, role: &str) -> bool {
    if role_permissions(conn, role).is_some() {
        return true;
    }
    conn.query_row(
        "SELECT count(*) FROM roles WHERE name = ?1",
        rusqlite::params![role],
        |row| row.get::<_, i64>(0),
    )
    .map(|count| count > 0)
    .unwrap_or(false)
}

/// L'acteur peut-il gerer les comptes de ce role ?
fn can_manage_role(
    conn: &rusqlite::Connection,
    actor_role: &str,
    target_role: &str,
) -> bool {
    let (Some(actor), Some(target)) = (
        role_permissions(conn, actor_role),
        role_permissions(conn, target_role),
    ) else {
        return false;
    };
    target.iter().all(|permission| actor.contains(permission))
}

/// Nombre d'administrateurs actifs (hors compte anonyme).
fn admin_count(conn: &rusqlite::Connection) -> i64 {
    conn.query_row(
        "SELECT count(*) FROM users WHERE role = 'admin' AND id != ?1",
        rusqlite::params![ANONYMOUS_ID],
        |row| row.get(0),
    )
    .unwrap_or(0)
}

/// Utilisateur de la requete, ou erreur 401.
pub(crate) fn require_user(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<auth::AuthUser, ApiError> {
    let token = crate::api::session_token(headers).ok_or_else(ApiError::unauthorized)?;
    auth::user_for_session(&state.db, &token)
        .or_else(|| auth::user_for_api_key(&state.db, &token))
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "AUTH_REQUIRED",
                "Session expired or invalid",
            )
        })
}

/// Administrateur autorise a gerer les comptes.
pub(crate) fn require_admin(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<auth::AuthUser, ApiError> {
    let user = require_user(state, headers)?;
    if !permissions::role_has(&user.role, "users:manage") {
        return Err(ApiError::forbidden("Insufficient permissions"));
    }
    Ok(user)
}

/// Regles de mot de passe en vigueur, lues dans les reglages.
///
/// Comme les autres lectures de comptes, elle recoit la connexion : le verrou
/// de la base n est jamais repris par un appelant qui le detient deja.
fn password_policy(conn: &rusqlite::Connection) -> auth::PasswordPolicy {
    let read = |key: &str| -> Option<String> {
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            rusqlite::params![key],
            |row| row.get::<_, String>(0),
        )
        .ok()
    };
    let min_length = read("passwordMinLength")
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(auth::DEFAULT_PASSWORD_MIN_LENGTH);
    auth::PasswordPolicy {
        min_length,
        require_uppercase: auth::is_password_rule_enabled(read("passwordRequireUppercase").as_deref()),
        require_lowercase: auth::is_password_rule_enabled(read("passwordRequireLowercase").as_deref()),
        require_digit: auth::is_password_rule_enabled(read("passwordRequireDigit").as_deref()),
        require_special: auth::is_special_rule_enabled(read("passwordRequireSpecial").as_deref()),
    }
}

/// Corps d'erreur d'un mot de passe trop faible, comme en amont.
fn weak_password_error(failure: &auth::PasswordFailure) -> ApiError {
    let mut error = ApiError::new(StatusCode::BAD_REQUEST, "VALIDATION_ERROR", &failure.message);
    error.extra.insert("rule".to_string(), json!(failure.rule));
    error.extra.insert(
        "rules".to_string(),
        json!(failure.rules.iter().map(|rule| json!(rule)).collect::<Vec<Value>>()),
    );
    if let Some(min_length) = failure.min_length {
        error.extra.insert("minLength".to_string(), json!(min_length));
    }
    if let Some(max_length) = failure.max_length {
        error.extra.insert("maxLength".to_string(), json!(max_length));
    }
    error
}

/// GET /api/auth/users : la liste des comptes.
pub async fn list_users(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    require_admin(&state, &headers)?;
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let mut stmt = conn
        .prepare(
            "SELECT u.id, u.username, u.role, u.team, u.auth_provider, u.email,
                    u.external_id, u.password_hash, u.created_at
             FROM users u WHERE u.id != ?1",
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let rows = stmt
        .query_map(rusqlite::params![ANONYMOUS_ID], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, String>(8)?,
            ))
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let mut teams: Vec<(String, String)> = Vec::new();
    {
        let mut team_stmt = conn
            .prepare("SELECT id, name FROM teams")
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let team_rows = team_stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(|e| ApiError::internal(e.to_string()))?;
        for team in team_rows {
            let (id, name) = team.map_err(|e| ApiError::internal(e.to_string()))?;
            teams.push((id, name));
        }
    }

    let mut users = Vec::new();
    for row in rows {
        let (id, username, role, team, provider, email, external_id, password, created_at) =
            row.map_err(|e| ApiError::internal(e.to_string()))?;
        let team_name = teams
            .iter()
            .find(|(team_id, _)| *team_id == team)
            .map(|(_, name)| name.clone())
            .unwrap_or(team);
        let provider = provider.unwrap_or_else(|| "local".to_string());
        users.push(json!({
            "id": id,
            "username": username,
            "role": role,
            "team": team_name,
            "authProvider": provider,
            "email": email,
            "hasLocalPassword": password.map(|hash| !hash.is_empty()).unwrap_or(false),
            "hasOidcLink": provider == "oidc" && external_id.map(|value| !value.is_empty()).unwrap_or(false),
            "createdAt": created_at,
        }));
    }

    Ok(axum::Json(json!({
        "users": users,
        "maxUsers": state.cfg.max_users,
    }))
    .into_response())
}

/// POST /api/auth/register : cree un compte.
pub async fn register(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    // L'amont verifie l'authentification avant de lire le corps : une
    // requete sans jeton repond 401, pas 415.
    let admin = require_admin(&state, &headers)?;
    let body = crate::api::json_body_or_empty(&body)?;
    let username = body.get("username").and_then(|v| v.as_str()).unwrap_or("");
    let password = body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    if username.is_empty() || password.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "Username and password are required",
        ));
    }
    if let Some(message) = auth::validate_username(username) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            message,
        ));
    }
    // Le verrou de la base est pris une fois pour toute la route : les
    // lectures qui suivent l utilisent, sans jamais le reprendre.
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let policy = password_policy(&conn);
    if let Some(failure) = auth::validate_password_strength(password, policy) {
        return Err(weak_password_error(&failure));
    }

    // Role : role integre, ou role personnalise existant.
    let role = match body.get("role").and_then(|v| v.as_str()) {
        Some(requested) if !requested.is_empty() => {
            if !["admin", "editor", "user"].contains(&requested) && !role_exists(&conn, requested) {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "UNKNOWN_ROLE",
                    "Role not found",
                ));
            }
            requested.to_string()
        }
        _ => "user".to_string(),
    };
    if !can_manage_role(&conn, &admin.role, &role) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ESCALATION_DENIED",
            "Cannot create a user beyond your role authority",
        ));
    }

    // Equipe : l'amont recoit un nom, pas un identifiant.
    let (team_id, team_name) = match body.get("team").and_then(|v| v.as_str()) {
        Some(requested) => {
            let requested = requested.trim();
            if requested.is_empty() {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "UNKNOWN_TEAM",
                    "Team not found",
                ));
            }
            match find_team(&conn, requested) {
                Some(team) => team,
                None => {
                    return Err(ApiError::new(
                        StatusCode::BAD_REQUEST,
                        "UNKNOWN_TEAM",
                        "Team not found",
                    ))
                }
            }
        }
        None => default_team(&conn),
    };

    let existing: i64 = conn
        .query_row(
            "SELECT count(*) FROM users WHERE username = ?1",
            rusqlite::params![username],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if existing > 0 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "CONFLICT",
            "Username already exists",
        ));
    }
    if state.cfg.max_users > 0 {
        let count: i64 = conn
            .query_row("SELECT count(*) FROM users", [], |row| row.get(0))
            .unwrap_or(0);
        if count >= state.cfg.max_users {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "USER_LIMIT_REACHED",
                format!("User limit reached ({} max)", state.cfg.max_users),
            ));
        }
    }

    let hash = auth::hash_password(&auth::normalize_password(password))
        .map_err(|e| ApiError::internal(e))?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = util::now_iso();
    let inserted = conn.execute(
        "INSERT INTO users (id, username, password_hash, role, team, must_change_password,
                            auth_provider, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, 'local', ?6, ?6)
         ON CONFLICT(username) DO NOTHING",
        rusqlite::params![id, username, hash, role, team_id, now],
    );
    match inserted {
        Ok(1) => Ok((
            StatusCode::CREATED,
            axum::Json(json!({
                "id": id,
                "username": username,
                "role": role,
                "team": team_name,
            })),
        )
            .into_response()),
        Ok(_) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "CONFLICT",
            "Username already exists",
        )),
        Err(err) => Err(ApiError::internal(err.to_string())),
    }
}

/// Cherche une equipe par son nom, puis par son identifiant.
fn find_team(conn: &rusqlite::Connection, requested: &str) -> Option<(String, String)> {
    let by_name: Option<(String, String)> = conn
        .query_row(
            "SELECT id, name FROM teams WHERE name = ?1",
            rusqlite::params![requested],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    if by_name.is_some() {
        return by_name;
    }
    conn.query_row(
        "SELECT id, name FROM teams WHERE id = ?1",
        rusqlite::params![requested],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .ok()
}

/// Equipe par defaut de l'instance.
fn default_team(conn: &rusqlite::Connection) -> (String, String) {
    find_team(conn, "Default").unwrap_or_else(|| {
        (
            "default-team-00000000".to_string(),
            "Default".to_string(),
        )
    })
}

/// PUT /api/auth/users/:id : change le role et/ou l'equipe d'un compte.
pub async fn update_user(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    // L'amont verifie l'authentification avant de lire le corps.
    let admin = require_admin(&state, &headers)?;
    let body = crate::api::json_body_or_empty(&body)?;
    if id == ANONYMOUS_ID {
        return Err(ApiError::not_found("User not found"));
    }
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let current: Option<(String, String)> = conn
        .query_row(
            "SELECT role, team FROM users WHERE id = ?1",
            rusqlite::params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    let Some((current_role, _current_team)) = current else {
        return Err(ApiError::not_found("User not found"));
    };
    if !can_manage_role(&conn, &admin.role, &current_role) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ESCALATION_DENIED",
            "Cannot manage a user beyond your role authority",
        ));
    }

    let mut new_role: Option<String> = None;
    if let Some(requested) = body.get("role").and_then(|v| v.as_str()) {
        if !["admin", "editor", "user"].contains(&requested) && !role_exists(&conn, requested) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "UNKNOWN_ROLE",
                "Role not found",
            ));
        }
        if !can_manage_role(&conn, &admin.role, requested) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "ESCALATION_DENIED",
                "Cannot assign a role beyond your role authority",
            ));
        }
        if id == admin.id && requested != current_role {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "SELF_DEMOTE",
                "Cannot remove your own admin role",
            ));
        }
        new_role = Some(requested.to_string());
    }

    let mut new_team: Option<String> = None;
    if let Some(requested) = body.get("team").and_then(|v| v.as_str()) {
        let requested = requested.trim();
        if requested.is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "UNKNOWN_TEAM",
                "Team not found",
            ));
        }
        match find_team(&conn, requested) {
            Some((team_id, _)) => new_team = Some(team_id),
            None => {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "UNKNOWN_TEAM",
                    "Team not found",
                ))
            }
        }
    }

    // Le dernier administrateur ne peut pas etre retrograde.
    if let Some(role) = &new_role {
        if role != "admin" && current_role == "admin" && admin_count(&conn) <= 1 {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "LAST_ADMIN",
                "Cannot demote the last admin",
            ));
        }
    }

    let role_changed = new_role.as_ref().map(|role| role != &current_role).unwrap_or(false);
    let now = util::now_iso();
    if let Some(role) = &new_role {
        conn.execute(
            "UPDATE users SET role = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![role, now, id],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    if let Some(team) = &new_team {
        conn.execute(
            "UPDATE users SET team = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![team, now, id],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    // Un changement de role invalide les sessions : les permissions changent.
    if role_changed {
        let _ = conn.execute(
            "DELETE FROM sessions WHERE user_id = ?1",
            rusqlite::params![id],
        );
    }
    Ok(axum::Json(json!({ "ok": true })).into_response())
}

/// POST /api/auth/change-password : change le mot de passe du compte connecte.
///
/// L amont exige le mot de passe actuel, applique la meme politique de mot de
/// passe que la creation de compte, puis revoque les autres sessions et les
/// cles d API du compte.
pub async fn change_password(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let body = crate::api::json_body_or_empty(&body)?;
    let current_password = body
        .get("currentPassword")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let new_password = body
        .get("newPassword")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if current_password.is_empty() || new_password.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "Current password and new password are required",
        ));
    }
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let stored: Option<Option<String>> = conn
        .query_row(
            "SELECT password_hash FROM users WHERE id = ?1",
            rusqlite::params![user.id],
            |row| row.get(0),
        )
        .ok();
    let Some(password_hash) = stored else {
        return Err(ApiError::not_found("User not found"));
    };
    let Some(password_hash) = password_hash.filter(|hash| !hash.is_empty()) else {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "OIDC_NO_PASSWORD",
            "Password changes are managed by your identity provider.",
        ));
    };
    let policy = password_policy(&conn);
    if let Some(failure) = auth::validate_password_strength(new_password, policy) {
        return Err(weak_password_error(&failure));
    }
    if !auth::verify_password(current_password, &password_hash) {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "INVALID_PASSWORD",
            "Current password is incorrect",
        ));
    }
    let hash = auth::hash_password(&auth::normalize_password(new_password))
        .map_err(|e| ApiError::internal(e))?;
    conn.execute(
        "UPDATE users SET password_hash = ?1, must_change_password = 0, updated_at = ?2
         WHERE id = ?3",
        rusqlite::params![hash, util::now_iso(), user.id],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;
    // Les autres sessions du compte et ses cles d API sont revoques ; la
    // session courante reste valide.
    if let Some(token) = crate::api::session_token(&headers) {
        let session_id = auth::hash_session_token(&token);
        let _ = conn.execute(
            "DELETE FROM sessions WHERE user_id = ?1 AND id != ?2",
            rusqlite::params![user.id, session_id],
        );
    }
    let _ = conn.execute(
        "DELETE FROM api_keys WHERE user_id = ?1",
        rusqlite::params![user.id],
    );
    Ok(axum::Json(json!({ "ok": true })).into_response())
}

/// POST /api/auth/users/:id/reset-password : reinitialise un mot de passe.
pub async fn reset_password(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    // L'amont verifie l'authentification avant de lire le corps.
    let admin = require_admin(&state, &headers)?;
    let body = crate::api::json_body_or_empty(&body)?;
    if id == ANONYMOUS_ID {
        return Err(ApiError::not_found("User not found"));
    }
    let new_password = body
        .get("newPassword")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if new_password.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "New password is required",
        ));
    }
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let target: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT role, password_hash FROM users WHERE id = ?1",
            rusqlite::params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    let Some((role, password_hash)) = target else {
        return Err(ApiError::not_found("User not found"));
    };
    if !can_manage_role(&conn, &admin.role, &role) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ESCALATION_DENIED",
            "Cannot manage a user beyond your role authority",
        ));
    }
    let Some(stored) = password_hash.filter(|hash| !hash.is_empty()) else {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "OIDC_NO_PASSWORD",
            "Cannot reset password for OIDC user.",
        ));
    };
    let _ = stored;
    let policy = password_policy(&conn);
    if let Some(failure) = auth::validate_password_strength(new_password, policy) {
        return Err(weak_password_error(&failure));
    }
    let hash = auth::hash_password(&auth::normalize_password(new_password))
        .map_err(|e| ApiError::internal(e))?;
    conn.execute(
        "UPDATE users SET password_hash = ?1, must_change_password = 1, updated_at = ?2
         WHERE id = ?3",
        rusqlite::params![hash, util::now_iso(), id],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;
    // Mot de passe change : sessions et cles d'API du compte sont revoquees.
    let _ = conn.execute(
        "DELETE FROM sessions WHERE user_id = ?1",
        rusqlite::params![id],
    );
    let _ = conn.execute(
        "DELETE FROM api_keys WHERE user_id = ?1",
        rusqlite::params![id],
    );
    Ok(axum::Json(json!({ "ok": true })).into_response())
}

/// DELETE /api/auth/users/:id : supprime un compte.
pub async fn delete_user(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    let admin = require_admin(&state, &headers)?;
    if id == ANONYMOUS_ID {
        return Err(ApiError::not_found("User not found"));
    }
    if id == admin.id {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "SELF_DELETE",
            "Cannot delete your own account",
        ));
    }
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let target: Option<String> = conn
        .query_row(
            "SELECT role FROM users WHERE id = ?1",
            rusqlite::params![id],
            |row| row.get(0),
        )
        .ok();
    let Some(role) = target else {
        return Err(ApiError::not_found("User not found"));
    };
    if !can_manage_role(&conn, &admin.role, &role) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ESCALATION_DENIED",
            "Cannot manage a user beyond your role authority",
        ));
    }
    if role == "admin" && admin_count(&conn) <= 1 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "LAST_ADMIN",
            "Cannot delete the last admin",
        ));
    }
    // Les fichiers de la bibliotheque sont supprimes avant le compte.
    let files: Vec<(String, Option<String>)> = {
        let mut stmt = conn
            .prepare("SELECT id, stored_name FROM user_files WHERE user_id = ?1")
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let rows = stmt
            .query_map(rusqlite::params![id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let mut list = Vec::new();
        for file in rows {
            list.push(file.map_err(|e| ApiError::internal(e.to_string()))?);
        }
        list
    };
    for (file_id, stored_name) in files {
        let _ = file_id;
        let _ = state.storage.delete_library_file(stored_name.as_deref());
    }
    let _ = conn.execute(
        "DELETE FROM sessions WHERE user_id = ?1",
        rusqlite::params![id],
    );
    let _ = conn.execute(
        "DELETE FROM api_keys WHERE user_id = ?1",
        rusqlite::params![id],
    );
    conn.execute("DELETE FROM users WHERE id = ?1", rusqlite::params![id])
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(axum::Json(json!({ "ok": true })).into_response())
}
