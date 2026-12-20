//! Flux OIDC (OpenID Connect) : connexion via un fournisseur externe.
//!
//! L'amont utilise la bibliotheque openid-client : decouverte du fournisseur,
//! PKCE (S256), echange du code contre un jeton, lecture du userinfo, puis
//! creation ou mise en relation de l'utilisateur local.

use std::sync::OnceLock;

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::AppState;
use crate::auth;
use crate::util;

/// Une redirection 302, comme celle de l amont.
///
/// Fastify repond 302 a une redirection ; la redirection d'axum est un 303,
/// que le front et les tests de contrat ne reconnaissent pas.
fn redirection(url: &str) -> Response {
    let mut response = StatusCode::FOUND.into_response();
    if let Ok(value) = header::HeaderValue::from_str(url) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
}

/// Configuration OIDC, lue dans l'environnement.
#[derive(Debug, Clone, Default)]
pub struct OidcSettings {
    pub enabled: bool,
    pub issuer_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub scopes: String,
    pub provider_name: String,
    pub username_claim: String,
    pub auto_create: bool,
    pub auto_link: bool,
    pub default_role: String,
    pub external_url: String,
    pub cookie_secret: String,
}

impl OidcSettings {
    /// Lit la configuration OIDC de l'environnement.
    pub fn from_env() -> Self {
        let flag = |key: &str| {
            std::env::var(key)
                .map(|value| value.trim().eq_ignore_ascii_case("true"))
                .unwrap_or(false)
        };
        Self {
            enabled: flag("OIDC_ENABLED"),
            issuer_url: std::env::var("OIDC_ISSUER_URL").unwrap_or_default().trim().to_string(),
            client_id: std::env::var("OIDC_CLIENT_ID").unwrap_or_default().trim().to_string(),
            client_secret: std::env::var("OIDC_CLIENT_SECRET").unwrap_or_default().trim().to_string(),
            scopes: std::env::var("OIDC_SCOPES").unwrap_or_default(),
            provider_name: std::env::var("OIDC_PROVIDER_NAME").unwrap_or_default(),
            username_claim: std::env::var("OIDC_USERNAME_CLAIM").unwrap_or_default(),
            auto_create: flag("OIDC_AUTO_CREATE_USERS"),
            auto_link: flag("OIDC_AUTO_LINK_USERS"),
            default_role: std::env::var("OIDC_DEFAULT_ROLE").unwrap_or_default(),
            external_url: std::env::var("EXTERNAL_URL").unwrap_or_default().trim().to_string(),
            cookie_secret: std::env::var("COOKIE_SECRET").unwrap_or_default(),
        }
    }
}

/// Points d'interet du fournisseur, tires de la decouverte.
#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
}

/// Decouverte du fournisseur, mise en cache comme l'amont.
async fn discover(settings: &OidcSettings) -> Result<Discovery, String> {
    static CACHE: OnceLock<tokio::sync::Mutex<Option<(String, Discovery)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| tokio::sync::Mutex::new(None));
    let mut guard = cache.lock().await;
    if let Some((issuer, discovery)) = guard.as_ref() {
        if issuer == &settings.issuer_url {
            return Ok(discovery.clone());
        }
    }
    let url = format!(
        "{}/.well-known/openid-configuration",
        settings.issuer_url.trim_end_matches('/')
    );
    let response = reqwest::Client::new()
        .get(&url)
        .send()
        .await
        .map_err(|err| format!("decouverte OIDC impossible : {err}"))?;
    if !response.status().is_success() {
        return Err(format!("decouverte OIDC refusee : HTTP {}", response.status()));
    }
    let discovery: Discovery = response
        .json()
        .await
        .map_err(|err| format!("decouverte OIDC illisible : {err}"))?;
    *guard = Some((settings.issuer_url.clone(), discovery.clone()));
    Ok(discovery)
}

/// Charge utile du cookie d'etat OIDC.
#[derive(Debug, Clone, Deserialize)]
struct StatePayload {
    #[allow(dead_code)]
    state: String,
    #[allow(dead_code)]
    nonce: String,
    verifier: String,
}

/// Signe une valeur de cookie (HMAC-SHA256, comme le signCookie de l'amont).
fn sign(value: &str, secret: &str) -> String {
    if secret.is_empty() {
        return value.to_string();
    }
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .expect("HMAC accepte une cle de toute longueur");
    mac.update(value.as_bytes());
    let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{value}.{signature}")
}

/// Verifie la signature d'une valeur de cookie.
fn verify(value: &str, secret: &str) -> bool {
    if secret.is_empty() {
        return true;
    }
    let Some((payload, _signature)) = value.rsplit_once('.') else {
        return false;
    };
    sign(payload, secret) == value
}

/// Un jeton aleatoire en base64url (etat, nonce, verificateur PKCE).
fn random_token(bytes: usize) -> String {
    use rand::RngCore;
    let mut buffer = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut buffer);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buffer)
}

/// Lit un cookie dans les en-tetes.
fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let part = part.trim();
        if let Some((key, value)) = part.split_once('=') {
            if key.trim() == name {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// Encode une composante d'URL.
fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            b' ' => out.push_str("%20"),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// GET /api/auth/oidc/login : redirige vers le fournisseur.
pub async fn login(State(state): State<AppState>) -> Response {
    let settings = state.oidc.clone();
    if !settings.enabled {
        return (StatusCode::NOT_FOUND, "OIDC is not enabled").into_response();
    }
    let discovery = match discover(&settings).await {
        Ok(discovery) => discovery,
        Err(message) => return (StatusCode::BAD_GATEWAY, message).into_response(),
    };

    let state_value = random_token(24);
    let nonce = random_token(24);
    let verifier = random_token(48);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        <sha2::Sha256 as sha2::Digest>::digest(verifier.as_bytes()),
    );
    let redirect_uri = format!(
        "{}/api/auth/oidc/callback",
        settings.external_url.trim_end_matches('/')
    );

    let separator = if discovery.authorization_endpoint.contains('?') { '&' } else { '?' };
    let url = format!(
        "{}{separator}response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&nonce={}&code_challenge={}&code_challenge_method=S256",
        discovery.authorization_endpoint,
        urlencode(&settings.client_id),
        urlencode(&redirect_uri),
        urlencode(&settings.scopes),
        urlencode(&state_value),
        urlencode(&nonce),
        urlencode(&challenge),
    );

    let payload = json!({
        "state": state_value,
        "nonce": nonce,
        "verifier": verifier,
    })
    .to_string();
    let cookie = sign(&payload, &settings.cookie_secret);
    let path = format!("{}/api/auth/oidc", state.cfg.base_path);
    let header_value = format!(
        "oidc-state={cookie}; Path={path}; HttpOnly; SameSite=Lax; Max-Age=600"
    );
    let mut response = redirection(&url);
    if let Ok(value) = header::HeaderValue::from_str(&header_value) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// GET /api/auth/oidc/callback : echange le code contre une session.
pub async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let settings = state.oidc.clone();
    if !settings.enabled {
        return (StatusCode::NOT_FOUND, "OIDC is not enabled").into_response();
    }
    // L amont renvoie vers la page de connexion quand l etat OIDC est absent,
    // invalide ou incoherent ; le port fait de meme.
    let base = state.cfg.base_path.trim_end_matches('/');
    let redirect = |code: &str| redirection(&format!("{base}/login?error={code}"));
    let Some(cookie) = cookie_value(&headers, "oidc-state") else {
        return redirect("oidc_session_expired");
    };
    if !verify(&cookie, &settings.cookie_secret) {
        return redirect("oidc_session_expired");
    }
    let payload_part = cookie.split_once('.').map(|(value, _)| value).unwrap_or(&cookie);
    let Ok(payload) = serde_json::from_str::<Value>(payload_part) else {
        return redirect("oidc_session_expired");
    };
    let expected_state = payload.get("state").and_then(|value| value.as_str()).unwrap_or_default();
    if query.get("state").map(|value| value.as_str()) != Some(expected_state) {
        return redirect("oidc_session_expired");
    }
    if query.contains_key("error") {
        return redirect("oidc_auth_failed");
    }
    let Some(code) = query.get("code") else {
        return redirect("oidc_session_expired");
    };
    let verifier = payload
        .get("verifier")
        .and_then(|value| value.as_str())
        .unwrap_or_default();

    let discovery = match discover(&settings).await {
        Ok(discovery) => discovery,
        Err(message) => return (StatusCode::BAD_GATEWAY, message).into_response(),
    };
    let redirect_uri = format!(
        "{}/api/auth/oidc/callback",
        settings.external_url.trim_end_matches('/')
    );
    let client = reqwest::Client::new();
    let token_response = client
        .post(&discovery.token_endpoint)
        .form(&[
            ("grant_type", "authorization_code".to_string()),
            ("code", code.clone()),
            ("redirect_uri", redirect_uri),
            ("client_id", settings.client_id.clone()),
            ("client_secret", settings.client_secret.clone()),
            ("code_verifier", verifier.to_string()),
        ])
        .send()
        .await;
    let token_response = match token_response {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("Echange du code OIDC refuse : HTTP {}", response.status()),
            )
                .into_response();
        }
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("Echange du code OIDC impossible : {err}"),
            )
                .into_response();
        }
    };
    let tokens: Value = match token_response.json().await {
        Ok(value) => value,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("Reponse du jeton illisible : {err}"),
            )
                .into_response();
        }
    };
    let access_token = tokens
        .get("access_token")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    if access_token.is_empty() {
        return (StatusCode::BAD_GATEWAY, "Jeton d'acces absent").into_response();
    }

    let userinfo: Value = match client
        .get(&discovery.userinfo_endpoint)
        .bearer_auth(access_token)
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => match response.json().await {
            Ok(value) => value,
            Err(err) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    format!("Reponse userinfo illisible : {err}"),
                )
                    .into_response();
            }
        },
        Ok(response) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("Lecture userinfo refusee : HTTP {}", response.status()),
            )
                .into_response();
        }
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("Lecture userinfo impossible : {err}"),
            )
                .into_response();
        }
    };

    let external_id = userinfo
        .get("sub")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    if external_id.is_empty() {
        return (StatusCode::BAD_GATEWAY, "Identifiant externe absent").into_response();
    }
    let email = userinfo
        .get("email")
        .and_then(|value| value.as_str())
        .map(|text| text.to_string());
    let claim = if settings.username_claim.is_empty() {
        "preferred_username"
    } else {
        settings.username_claim.as_str()
    };
    let username = userinfo
        .get(claim)
        .and_then(|value| value.as_str())
        .map(|text| text.to_string())
        .or_else(|| {
            email
                .as_deref()
                .map(|mail| mail.split('@').next().unwrap_or(mail).to_string())
        })
        .unwrap_or_else(|| format!("user-{}", &external_id[..external_id.len().min(12)]));

    let user = match resolve_user(&state, &settings, &external_id, &username, email.as_deref()) {
        Ok(Some(user)) => user,
        Ok(None) => {
            return (
                StatusCode::FORBIDDEN,
                "Aucun utilisateur pour cette identite",
            )
                .into_response();
        }
        Err(message) => return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response(),
    };

    let (token, session_id) = auth::create_session_token();
    let expires_at = util::iso_in(state.cfg.session_duration_hours);
    {
        let conn = match state.db.lock() {
            Ok(conn) => conn,
            Err(err) => return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
        };
        if let Err(err) = conn.execute(
            "INSERT INTO sessions (id, user_id, expires_at, created_at, last_activity)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            rusqlite::params![session_id, user.id, expires_at, util::now_iso()],
        ) {
            return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
        }
    }

    let mut response = redirection("/");
    let cookie = crate::api::session_cookie_value(&state, &token, state.cfg.session_duration_secs());
    if let Ok(value) = header::HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// Retrouve, lie ou cree l'utilisateur correspondant a une identite externe.
fn resolve_user(
    state: &AppState,
    settings: &OidcSettings,
    external_id: &str,
    username: &str,
    email: Option<&str>,
) -> Result<Option<auth::AuthUser>, String> {
    let conn = state.db.lock().map_err(|e| e.to_string())?;
    let existing: Option<(String, String, String, String, i64)> = conn
        .query_row(
            "SELECT id, username, role, team, must_change_password FROM users
             WHERE auth_provider = 'oidc' AND external_id = ?1",
            rusqlite::params![external_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            },
        )
        .ok();
    if let Some((id, username, role, team, must_change)) = existing {
        return Ok(Some(auth::AuthUser {
            id,
            username,
            role,
            team,
            must_change_password: must_change != 0,
        }));
    }

    if settings.auto_link {
        // Mise en relation par courriel, si un compte local porte le meme
        // courriel et n'a pas encore d'identite externe.
        if let Some(email) = email {
            let by_email: Option<(String, String, String, String, i64)> = conn
                .query_row(
                    "SELECT id, username, role, team, must_change_password FROM users
                     WHERE email = ?1 AND external_id IS NULL",
                    rusqlite::params![email],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, i64>(4)?,
                        ))
                    },
                )
                .ok();
            if let Some((id, username, role, team, must_change)) = by_email {
                let _ = conn.execute(
                    "UPDATE users SET external_id = ?1, auth_provider = 'oidc' WHERE id = ?2",
                    rusqlite::params![external_id, id],
                );
                return Ok(Some(auth::AuthUser {
                    id,
                    username,
                    role,
                    team,
                    must_change_password: must_change != 0,
                }));
            }
        }
    }

    if !settings.auto_create {
        return Ok(None);
    }

    // Creation : le nom d'utilisateur doit rester unique.
    let mut candidate = sanitize_username(username);
    let mut suffix = 1usize;
    loop {
        let taken: i64 = conn
            .query_row(
                "SELECT count(*) FROM users WHERE username = ?1",
                rusqlite::params![candidate],
                |row| row.get(0),
            )
            .unwrap_or(0);
        if taken == 0 {
            break;
        }
        suffix += 1;
        candidate = format!("{}{suffix}", sanitize_username(username));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let role = if settings.default_role.is_empty() {
        "user"
    } else {
        settings.default_role.as_str()
    };
    let now = util::now_iso();
    conn.execute(
        "INSERT INTO users (id, username, email, auth_provider, external_id, role, team,
         must_change_password, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'oidc', ?4, ?5, 'default-team-00000000', 0, ?6, ?6)",
        rusqlite::params![id, candidate, email, external_id, role, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(Some(auth::AuthUser {
        id,
        username: candidate,
        role: role.to_string(),
        team: "default-team-00000000".to_string(),
        must_change_password: false,
    }))
}

/// Rend un nom d'utilisateur acceptable.
fn sanitize_username(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.').to_string();
    if trimmed.is_empty() {
        "utilisateur".to_string()
    } else {
        trimmed
    }
}
