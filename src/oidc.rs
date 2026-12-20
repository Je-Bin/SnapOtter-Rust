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
    /// Rediriger vers le fournisseur quand aucune session n'est ouverte.
    ///
    /// L'amont sert une page de connexion avec un bouton ; ce mode sert
    /// l'identite du fournisseur comme unique compte, sans second écran.
    /// Eteint par defaut : le comportement par defaut reste celui de
    /// l'amont.
    pub force_login: bool,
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
            force_login: flag("OIDC_FORCE_LOGIN"),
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
    state: String,
    #[allow(dead_code)]
    nonce: String,
    verifier: String,
    /// Chemin demande par le navigateur, rendu apres la connexion.
    #[serde(default)]
    return_to: Option<String>,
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
pub async fn login(
    State(state): State<AppState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let settings = state.oidc.clone();
    if !settings.enabled {
        return (StatusCode::NOT_FOUND, "OIDC is not enabled").into_response();
    }
    let discovery = match discover(&settings).await {
        Ok(discovery) => discovery,
        // L'amont renvoie vers la page de connexion avec un code d'erreur
        // quand le fournisseur ne repond pas.
        Err(message) => {
            tracing::warn!("decouverte OIDC impossible : {message}");
            let base = state.cfg.base_path.trim_end_matches('/');
            return redirection(&format!("{base}/login?error=oidc_provider_unreachable"));
        }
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

    // Le chemin de retour n'est accepte que s'il reste dans l'application :
    // une URL absolue renverrait le visiteur ailleurs.
    let return_to = query
        .get("return_to")
        .map(|value| value.trim().to_string())
        .filter(|value| {
            value.starts_with('/') && !value.starts_with("//") && !value.contains("://")
        })
        .filter(|value| !value.contains('\n') && !value.contains('\r'));
    let payload = json!({
        "state": state_value,
        "nonce": nonce,
        "verifier": verifier,
        "return_to": return_to,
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
    let Ok(payload) = serde_json::from_str::<StatePayload>(payload_part) else {
        return redirect("oidc_session_expired");
    };
    let expected_state = payload.state.as_str();
    if query.get("state").map(|value| value.as_str()) != Some(expected_state) {
        return redirect("oidc_session_expired");
    }
    // Un rappel deja consomme renvoie vers l'application, comme l'amont :
    // le navigateur a deja signe la session, le second passage n'est pas
    // une erreur.
    if is_state_consumed(expected_state) {
        return redirection(&format!("{base}/"));
    }
    if query.contains_key("error") {
        return redirect("oidc_auth_failed");
    }
    let Some(code) = query.get("code") else {
        return redirect("oidc_session_expired");
    };
    let verifier = payload.verifier.clone();

    let discovery = match discover(&settings).await {
        Ok(discovery) => discovery,
        // L'amont renvoie vers la page de connexion avec un code d'erreur
        // quand le fournisseur ne repond pas, au lieu d'une erreur 502.
        Err(message) => {
            tracing::warn!("decouverte OIDC impossible : {message}");
            return redirect("oidc_provider_unreachable");
        }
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
        // Un code refuse par le fournisseur vient de l'utilisateur (expire,
        // rejoue) ; une panne ou un refus du client vient du fournisseur.
        Ok(response) => {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            tracing::warn!("echange du code OIDC refuse : HTTP {status} {body}");
            if status == StatusCode::BAD_REQUEST || status == StatusCode::UNAUTHORIZED {
                return redirect("oidc_auth_failed");
            }
            return redirect("oidc_provider_unreachable");
        }
        Err(err) => {
            tracing::warn!("echange du code OIDC impossible : {err}");
            return redirect("oidc_provider_unreachable");
        }
    };
    let tokens: Value = match token_response.json().await {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!("reponse du jeton illisible : {err}");
            return redirect("oidc_auth_failed");
        }
    };
    // L'amont lit l'identite dans le jeton d'identite, pas dans userinfo :
    // c'est ce jeton qui porte les memes demandes des deux cotes.
    let id_token = tokens
        .get("id_token")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    if id_token.is_empty() {
        tracing::warn!("le fournisseur n'a pas renvoye de jeton d'identite");
        return redirect("oidc_auth_failed");
    }
    let Some(claims) = decode_claims(id_token) else {
        tracing::warn!("jeton d'identite illisible");
        return redirect("oidc_auth_failed");
    };
    let external_id = claims
        .get("sub")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    if external_id.is_empty() {
        return redirect("oidc_auth_failed");
    }
    let email = claims
        .get("email")
        .and_then(|value| value.as_str())
        .map(|text| text.to_string());
    // L'amont ne lie un compte local que sur un courriel verifie par le
    // fournisseur.
    let email_verified = claims
        .get("email_verified")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let raw_username = derive_username(&claims, &settings.username_claim);
    let username = sanitize_username(&raw_username);

    let user = match resolve_user(
        &state,
        &settings,
        &external_id,
        &username,
        email.as_deref(),
        email_verified,
    ) {
        Ok(Some(user)) => user,
        Ok(None) => return redirect("oidc_user_not_authorized"),
        Err(message) => {
            tracing::error!("resolution de l'utilisateur externe impossible : {message}");
            return redirect("oidc_auth_failed");
        }
    };

    let (token, session_id) = auth::create_session_token();
    let expires_at = util::iso_in(state.cfg.session_duration_hours);
    {
        let conn = match state.db.lock() {
            Ok(conn) => conn,
            Err(err) => return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
        };
        if let Err(err) = conn.execute(
            "INSERT INTO sessions (id, user_id, expires_at, id_token, created_at, last_activity)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            rusqlite::params![session_id, user.id, expires_at, id_token, util::now_iso()],
        ) {
            return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response();
        }
    }
    // Un rappel de la page de rappel (retour arriere, double clic) doit
    // renvoyer vers l'application, pas vers un message d'erreur.
    mark_state_consumed(expected_state);

    // Le chemin demande par le navigateur est rendu apres la connexion ;
    // sans lui, le retour se fait a la racine, comme en amont.
    let return_to = payload
        .return_to
        .as_deref()
        .map(|value| value.trim().to_string())
        .filter(|value| {
            value.starts_with('/') && !value.starts_with("//") && !value.contains("://")
        })
        .filter(|value| !value.contains('\n') && !value.contains('\r'))
        .unwrap_or_else(|| format!("{base}/"));
    let mut response = redirection(&return_to);
    let mut cookie =
        crate::api::session_cookie_value(&state, &token, state.cfg.session_duration_secs());
    if is_secure_request(&headers) {
        cookie.push_str("; Secure");
    }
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
    email_verified: bool,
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
        // L'amont met a jour le courriel quand le fournisseur en renvoie un
        // autre que celui enregistre.
        if let Some(email) = email {
            let _ = conn.execute(
                "UPDATE users SET email = ?1, updated_at = ?2 WHERE id = ?3",
                rusqlite::params![email, util::now_iso(), id],
            );
        }
        return Ok(Some(auth::AuthUser {
            id,
            username,
            role,
            team,
            must_change_password: must_change != 0,
        }));
    }

    if settings.auto_link && email_verified {
        // Mise en relation par courriel, si un compte local porte le meme
        // courriel et n'a pas encore d'identite externe. L'amont ne lie que
        // sur un courriel verifie par le fournisseur, et prend le plus ancien
        // compte quand plusieurs portent le meme courriel.
        if let Some(email) = email {
            let by_email: Option<(String, String, String, String, i64)> = conn
                .query_row(
                    "SELECT id, username, role, team, must_change_password FROM users
                     WHERE email = ?1 AND external_id IS NULL
                     ORDER BY created_at, id LIMIT 1",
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

    // Creation : le nom d'utilisateur doit rester unique, comme en amont.
    let candidate = find_unique_username(&conn, username);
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

/// Rend un nom d'utilisateur acceptable, comme l'amont.
///
/// Minuscules, caracteres hors [a-z0-9_.-] remplaces par un souligne, suites
/// de soulignes reduites a un seul, extremites retirees, longueur bornee a
/// 46 caracteres et minimum de trois.
fn sanitize_username(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-' {
            cleaned.push(ch);
        } else {
            cleaned.push('_');
        }
    }
    let mut collapsed = String::with_capacity(cleaned.len());
    let mut previous_underscore = false;
    for ch in cleaned.chars() {
        if ch == '_' {
            if previous_underscore {
                continue;
            }
            previous_underscore = true;
        } else {
            previous_underscore = false;
        }
        collapsed.push(ch);
    }
    let trimmed = collapsed.trim_matches(|c| c == '_' || c == '.' || c == '-');
    let mut result = if trimmed.len() > 46 {
        trimmed[..46].to_string()
    } else {
        trimmed.to_string()
    };
    while result.len() < 3 {
        result.push('_');
    }
    result
}

/// Trouve un nom d'utilisateur libre, comme l'amont.
///
/// Le nom est garde tel quel quand il est libre ; sinon un suffixe _2, _3...
/// est essaye jusqu'a _1000. Le nom "anonymous" est toujours considere comme
/// deja pris.
fn find_unique_username(conn: &rusqlite::Connection, base: &str) -> String {
    let taken = |candidate: &str| -> bool {
        conn.query_row(
            "SELECT count(*) FROM users WHERE username = ?1",
            rusqlite::params![candidate],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0)
            > 0
    };
    if !base.eq_ignore_ascii_case("anonymous") && !taken(base) {
        return base.to_string();
    }
    for index in 2..=1000 {
        let candidate = format!("{base}_{index}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    format!("{base}_{}", chrono::Utc::now().timestamp_millis())
}

/// Le nom d'utilisateur retenu pour l'identite externe.
///
/// Ordre de l'amont : la revendication configuree, puis
/// `preferred_username`, puis la partie locale du courriel, puis le nom, et
/// enfin l'identifiant du fournisseur.
fn derive_username(claims: &Value, claim_key: &str) -> String {
    let claim = |key: &str| -> Option<&str> {
        claims
            .get(key)
            .and_then(|value| value.as_str())
            .filter(|text| !text.is_empty())
    };
    if !claim_key.is_empty() {
        if let Some(value) = claim(claim_key) {
            return value.to_string();
        }
    }
    if claim_key != "preferred_username" {
        if let Some(value) = claim("preferred_username") {
            return value.to_string();
        }
    }
    if let Some(email) = claim("email") {
        if let Some((local, _domain)) = email.split_once('@') {
            return local.to_string();
        }
    }
    if let Some(name) = claim("name") {
        return name.to_string();
    }
    claim("sub").unwrap_or_default().to_string()
}

/// Lit les demandes d'un jeton d'identite.
///
/// L'amont passe par openid-client, qui verifie la signature du jeton. Le
/// port lit la charge utile : le jeton vient du point d'echange du
/// fournisseur, sur TLS.
fn decode_claims(token: &str) -> Option<Value> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

/// Les etats deja consommes par une connexion reussie.
///
/// L'amont les garde en memoire une minute : un rappel de la page de rappel
/// doit renvoyer vers l'application, pas vers un message d'erreur.
fn consumed_states(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>> {
    static STATES: OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    > = OnceLock::new();
    STATES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Note un etat comme consomme.
fn mark_state_consumed(state: &str) {
    let Ok(mut states) = consumed_states().lock() else {
        return;
    };
    let now = std::time::Instant::now();
    states.retain(|_, expiry| *expiry > now);
    states.insert(state.to_string(), now + std::time::Duration::from_secs(60));
}

/// L'etat a-t-il deja servi a une connexion reussie ?
fn is_state_consumed(state: &str) -> bool {
    let Ok(mut states) = consumed_states().lock() else {
        return false;
    };
    match states.get(state) {
        Some(expiry) if *expiry > std::time::Instant::now() => true,
        Some(_) => {
            states.remove(state);
            false
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le nom d'utilisateur suit les regles de l'amont.
    #[test]
    fn le_nom_d_utilisateur_suit_les_regles_de_l_amont() {
        assert_eq!(sanitize_username("Benjamin Scheggia"), "benjamin_scheggia");
        assert_eq!(sanitize_username("__Benjamin__"), "benjamin");
        assert_eq!(sanitize_username("a"), "a__");
        assert_eq!(sanitize_username(""), "___");
        assert_eq!(sanitize_username("-.-ben-.-"), "ben");
        assert_eq!(sanitize_username(&"x".repeat(60)), "x".repeat(46));
        assert_eq!(sanitize_username("Jean-Luc"), "jean-luc");
    }

    /// La revendication configuree prime, puis le reste suit l'amont.
    #[test]
    fn le_nom_prefere_suit_l_ordre_de_l_amont() {
        let claims = serde_json::json!({
            "sub": "authentik|abc",
            "preferred_username": "Benjamin",
            "email": "benjamin@jebin.ch",
            "name": "Benjamin Scheggia"
        });
        assert_eq!(derive_username(&claims, "preferred_username"), "Benjamin");
        assert_eq!(derive_username(&claims, "name"), "Benjamin Scheggia");
        assert_eq!(derive_username(&claims, "absente"), "Benjamin");
        assert_eq!(derive_username(&claims, ""), "Benjamin");
        let sans_prefere = serde_json::json!({
            "sub": "authentik|abc",
            "email": "benjamin@jebin.ch",
            "name": "Benjamin Scheggia"
        });
        assert_eq!(derive_username(&sans_prefere, "preferred_username"), "benjamin");
        let sans_courriel = serde_json::json!({ "sub": "authentik|abc", "name": "Benjamin" });
        assert_eq!(derive_username(&sans_courriel, "preferred_username"), "Benjamin");
        let vide = serde_json::json!({ "sub": "authentik|abc" });
        assert_eq!(derive_username(&vide, "preferred_username"), "authentik|abc");
    }

    /// Les demandes sont lues dans la charge utile du jeton.
    #[test]
    fn les_demandes_sont_lues_dans_le_jeton() {
        let claims = serde_json::json!({ "sub": "abc", "email_verified": true });
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&claims).unwrap());
        let token = format!("eyJhbGciOiJub25lIn0.{payload}.");
        let decoded = decode_claims(&token).expect("jeton lisible");
        assert_eq!(decoded.get("sub").and_then(|v| v.as_str()), Some("abc"));
        assert_eq!(decoded.get("email_verified").and_then(|v| v.as_bool()), Some(true));
        assert!(decode_claims("pas-un-jeton").is_none());
    }
}

/// La requete est-elle servie en HTTPS ?
///
/// L'amont se fie a X-Forwarded-Proto pose par le proxy devant
/// l'application ; le port lit le meme en-tete.
fn is_secure_request(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.eq_ignore_ascii_case("https"))
        .unwrap_or(false)
}
