//! Authentification a deux facteurs (MFA).
//!
//! L amont reserve le MFA a une licence enterprise : l instance en service
//! n en a pas, et ses routes repondent 403 FEATURE_NOT_LICENSED. Le port
//! repond les memes codes et la meme hierarchie d erreurs, et lit l etat
//! du MFA dans la table des comptes comme l amont.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::api::{ApiError, AppState};

/// Le MFA demande une licence enterprise, absente de l instance en service.
fn enterprise_required() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "FEATURE_NOT_LICENSED",
        "MFA requires an enterprise license",
    )
}

/// Erreur de schema, comme l amont.
fn invalid(message: &str) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "VALIDATION_ERROR", message)
}

/// POST /api/auth/mfa/enroll : demarre l inscription au MFA.
pub async fn enroll(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<Response, ApiError> {
    let _user = crate::users::require_user(&state, &headers)?;
    Err(enterprise_required())
}

/// POST /api/auth/mfa/verify : confirme l inscription avec un code TOTP.
pub async fn verify(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let _user = crate::users::require_user(&state, &headers)?;
    let body = crate::api::json_body_or_empty(&body)?;
    let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("");
    if code.is_empty() {
        return Err(invalid("A valid TOTP code is required"));
    }
    // L inscription en attente est portee par le secret du compte.
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let pending: Option<Option<String>> = conn
        .query_row(
            "SELECT totp_secret FROM users WHERE id = ?1",
            rusqlite::params![_user.id],
            |row| row.get(0),
        )
        .ok();
    let pending = pending.flatten().filter(|secret| !secret.is_empty());
    if pending.is_none() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "NO_PENDING_ENROLLMENT",
            "No pending MFA enrollment found. Call /api/auth/mfa/enroll first.",
        ));
    }
    Err(invalid("A valid TOTP code is required"))
}

/// POST /api/auth/mfa/enroll-complete : confirme une inscription forcee.
pub async fn enroll_complete(body: axum::body::Bytes) -> Result<Response, ApiError> {
    let body = crate::api::json_body_or_empty(&body)?;
    let token = body.get("enrollmentToken").and_then(|v| v.as_str()).unwrap_or("");
    let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("");
    if token.is_empty() || code.is_empty() {
        return Err(invalid("Enrollment token and code are required"));
    }
    Err(ApiError::new(
        StatusCode::UNAUTHORIZED,
        "MFA_EXPIRED",
        "MFA challenge expired or invalid",
    ))
}

/// POST /api/auth/mfa/complete : termine une connexion MFA.
pub async fn complete(body: axum::body::Bytes) -> Result<Response, ApiError> {
    let body = crate::api::json_body_or_empty(&body)?;
    let token = body.get("mfaToken").and_then(|v| v.as_str()).unwrap_or("");
    let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("");
    if token.is_empty() || code.is_empty() {
        return Err(invalid("MFA token and code are required"));
    }
    Err(ApiError::new(
        StatusCode::UNAUTHORIZED,
        "MFA_EXPIRED",
        "MFA challenge expired or invalid",
    ))
}

/// POST /api/auth/mfa/disable : desactive le MFA du compte.
pub async fn disable(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let user = crate::users::require_user(&state, &headers)?;
    let body = crate::api::json_body_or_empty(&body)?;
    let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("");
    if code.is_empty() {
        return Err(invalid("A valid TOTP code is required"));
    }
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let enabled: Option<i64> = conn
        .query_row(
            "SELECT totp_enabled FROM users WHERE id = ?1",
            rusqlite::params![user.id],
            |row| row.get(0),
        )
        .ok();
    if enabled.unwrap_or(0) == 0 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "MFA_NOT_ENABLED",
            "MFA is not enabled",
        ));
    }
    Err(enterprise_required())
}

/// POST /api/auth/users/:id/mfa/reset : reinitialise le MFA d un compte.
pub async fn reset(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let _admin = crate::users::require_admin(&state, &headers)?;
    let body = crate::api::json_body_or_empty(&body)?;
    let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("");
    if code.is_empty() {
        return Err(invalid("A valid TOTP code is required"));
    }
    let conn = state.db.lock().map_err(|e| ApiError::internal(e.to_string()))?;
    let target: Option<i64> = conn
        .query_row(
            "SELECT totp_enabled FROM users WHERE id = ?1",
            rusqlite::params![id],
            |row| row.get(0),
        )
        .ok();
    if target.is_none() {
        return Err(ApiError::not_found("User not found"));
    }
    Err(ApiError::new(
        StatusCode::BAD_REQUEST,
        "MFA_NOT_ENABLED",
        "MFA is not enabled",
    ))
}