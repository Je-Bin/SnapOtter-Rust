//! Routes HTTP.
//!
//! Les chemins et les formes de reponse reprennent ceux de l'amont :
//! /api/auth/login, /api/auth/logout, /api/v1/tools/<section>/<outil>,
//! /api/v1/download/<jobId>/<fichier>, /api/v1/jobs/<id>, /api/v1/health.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Multipart, Path, Request, State};
use axum::middleware::Next;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::app_surface;
use crate::auth::{self, AuthUser};
use crate::config::Config;
use crate::db::Db;
use crate::feature_status;
use crate::jobs::{self, JobRunner};
use crate::permissions;
use crate::security;
use crate::storage::Storage;
use crate::tools::{self, registry::Registry, ToolContext};
use crate::util::{self, percent_encode};

/// Nom du cookie de session, identique a l'amont.
pub const SESSION_COOKIE: &str = "snapotter-session";

/// Outils dont l'amont renvoie le fichier directement, sans job.
const INLINE_TOOLS: [&str; 3] = ["split", "favicon", "bulk-rename"];

/// Etat partage par tous les handlers.
#[derive(Clone)]
pub struct AppState {
    pub cfg: Config,
    pub db: Db,
    pub storage: Arc<Storage>,
    pub registry: Arc<Registry>,
    pub runner: Arc<JobRunner>,
    /// Limite de debit par adresse IP, comme @fastify/rate-limit.
    pub limiter: Arc<security::RateLimiter>,
    /// Configuration OIDC lue au demarrage.
    pub oidc: crate::oidc::OidcSettings,
    /// Instant de demarrage : l administration annonce l uptime, comme
    /// l amont.
    pub started_at: std::time::Instant,
    /// Niveau de journalisation courant : l administration peut le changer a
    /// chaud, et la lecture le renvoie, comme en amont.
    pub log_level: Arc<std::sync::Mutex<String>>,
}

/// Erreur d'API, au format de l'amont : { error, code, requestId }.
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    /// Detail de la cause (message de validation), comme `details` en amont.
    pub details: Option<String>,
    /// Champs additionnels de la reponse (`setting`, ...).
    pub extra: serde_json::Map<String, Value>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            details: None,
            extra: serde_json::Map::new(),
        }
    }

    /// Ajoute un champ a la reponse d'erreur.
    pub fn with_field(mut self, name: &str, value: Value) -> Self {
        self.extra.insert(name.to_string(), value);
        self
    }
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED", "Authentication required")
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "FORBIDDEN", message)
    }
    /// Fonction non implementee dans cette edition (501).
    pub fn not_implemented(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_IMPLEMENTED, "NOT_IMPLEMENTED", message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "NOT_FOUND", message)
    }
    /// Type de contenu refuse : l'amont joint un details identique au
    /// message.
    pub fn unsupported_media_type() -> Self {
        let mut error = Self::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_MEDIA_TYPE",
            "Unsupported Media Type",
        );
        error.details = Some("Unsupported Media Type".to_string());
        error
    }
    /// Envoi qui n'est pas multipart sur une route d'envoi de l'amont :
    /// ces routes repondent 406, message et detail identiques.
    pub fn not_multipart() -> Self {
        let mut error = Self::new(
            StatusCode::NOT_ACCEPTABLE,
            "BAD_REQUEST",
            "the request is not multipart",
        );
        error.details = Some("the request is not multipart".to_string());
        error
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "BAD_REQUEST", message)
    }
    /// Erreur de reglages : l'amont repond { error: "Invalid settings",
    /// details: "<chemin>: <message>" }.
    /// Remplace le code applicatif renvoye (INVALID_SETTINGS, ...).
    pub fn with_code(mut self, code: &str) -> Self {
        self.code = Box::leak(code.to_string().into_boxed_str());
        self
    }

    pub fn invalid_settings(path: Option<&str>, message: &str) -> Self {
        let details = match path {
            Some(path) => format!("{path}: {message}"),
            None => message.to_string(),
        };
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "BAD_REQUEST",
            message: "Invalid settings".to_string(),
            details: Some(details),
            extra: serde_json::Map::new(),
        }
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let request_id =
            security::current_request_id().unwrap_or_else(|| Uuid::new_v4().to_string());
        let mut body = json!({
            "error": self.message,
            "code": self.code,
            "requestId": request_id,
        });
        if let Some(details) = &self.details {
            body["details"] = json!(details);
        }
        for (name, value) in &self.extra {
            body[name] = value.clone();
        }
        (self.status, Json(body)).into_response()
    }
}

/// Extrait l'identifiant d'un outil du chemin d'une requete.
fn tool_id_of(path: &str) -> Option<String> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let index = segments.iter().position(|segment| *segment == "tools")?;
    segments.get(index + 2).map(|value| value.to_string())
}

/// Routes qui n'acceptent qu'un envoi multipart : l'amont repond 406
/// quand le type de contenu n'est pas multipart.
const MULTIPART_ROUTES: [&str; 5] = [
    "/api/v1/upload",
    "/api/v1/preview",
    "/api/v1/preview/generate",
    "/api/v1/files/upload",
    "/api/v1/files/save-result",
];

/// Lit un corps JSON comme l amont.
///
/// L amont reconnait deux types de contenu : application/json et text/plain.
/// Sans type de contenu, le corps est vide et la requete va droit au
/// schema de l outil (400 Invalid settings) ; avec un type inconnu, la
/// requete est refusee d abord (415) ; un corps JSON malforme donne 400
/// Malformed JSON in request body.
pub(crate) fn parse_json_body(
    headers: &HeaderMap,
    body: &axum::body::Bytes,
) -> Result<Value, ApiError> {
    let content_type = content_type_of(headers).unwrap_or_default();
    if content_type.is_empty() {
        let mut error = ApiError::bad_request("Invalid settings");
        error.details = Some("Required".to_string());
        return Err(error);
    }
    if content_type.starts_with("text/plain") {
        // Le corps arrive comme une chaine : le schema de l outil refuse.
        let mut error = ApiError::bad_request("Invalid settings");
        error.details = Some("Expected object, received string".to_string());
        return Err(error);
    }
    if !content_type.starts_with("application/json") && !content_type.contains("+json") {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_MEDIA_TYPE",
            "Unsupported Media Type",
        ));
    }
    if body.is_empty() {
        // Un corps vide est un reglage manquant, pas un corps illisible.
        let mut error = ApiError::bad_request("Invalid settings");
        error.details = Some("Required".to_string());
        return Err(error);
    }
    serde_json::from_slice(body).map_err(|_| ApiError::bad_request("Malformed JSON in request body"))
}
/// Les outils qui recoivent un corps JSON plutot qu'un envoi multipart.
const JSON_TOOLS: [&str; 7] = [
    "qr-generate",
    "barcode-generate",
    "html-to-image",
    "base64",
    "convert-case",
    "aspect-ratio-calculator",
    "proportion-calculator",
];

/// Sous-routes d'outils declarees dans le routeur : l'amont les traite
/// comme des routes multipart.
const TOOL_SUBROUTES: [&str; 7] = [
    "/api/v1/tools/image/gif-tools/info",
    "/api/v1/tools/image/edit-metadata/inspect",
    "/api/v1/tools/image/strip-metadata/inspect",
    "/api/v1/tools/image/image-enhancement/analyze",
    "/api/v1/tools/pdf/pdf-to-image/info",
    "/api/v1/tools/pdf/pdf-to-image/preview",
    "/api/v1/tools/image/optimize-for-web/preview",
];

/// Routes d'envoi de l'application : l'amont repond 406 quand le corps
/// n'est pas un envoi multipart.
const MULTIPART_APP_ROUTES: [&str; 5] = [
    "/api/v1/upload",
    "/api/v1/preview",
    "/api/v1/preview/generate",
    "/api/v1/files/upload",
    "/api/v1/files/save-result",
];

/// Routes de pipeline : l'amont repond 400 quand le corps n'est pas un
/// envoi multipart.
const MULTIPART_PIPELINE_ROUTES: [&str; 2] = [
    "/api/v1/pipeline/execute",
    "/api/v1/pipeline/batch",
];

/// La nature de la route demandee, pour la garde de requete.
enum RequestKind {
    /// Route d'outil : la section et l'outil doivent exister.
    Tool {
        section: String,
        tool_id: String,
        /// L'outil recoit un corps JSON, pas un envoi multipart.
        json: bool,
    },
    /// Route d'envoi : 406 sur un corps qui n'est pas multipart.
    MultipartApp,
    /// Route multipart de pipeline ou sous-route d'outil : 400 sur un corps
    /// qui n'est pas multipart.
    MultipartPipeline,
    /// Route sans garde particuliere.
    Other,
}

impl RequestKind {
    /// La route attend-elle un envoi multipart ?
    fn expects_multipart(&self) -> bool {
        match self {
            RequestKind::Tool { json, .. } => !json,
            RequestKind::MultipartApp | RequestKind::MultipartPipeline => true,
            RequestKind::Other => false,
        }
    }
}

/// Analyse le chemin d'une requete comme le fait l'amont : la route d'outil
/// est /api/v1/tools/<section>/<outil> (et /lot), les sous-routes d'outils
/// sont declarees explicitement.
fn request_kind(path: &str) -> RequestKind {
    if let Some(rest) = path.strip_prefix("/api/v1/tools/") {
        let segments: Vec<&str> = rest.split('/').filter(|part| !part.is_empty()).collect();
        if segments.len() == 2 {
            return RequestKind::Tool {
                section: segments[0].to_string(),
                tool_id: segments[1].to_string(),
                json: JSON_TOOLS.contains(&segments[1]),
            };
        }
        if segments.len() == 3 && segments[2] == "batch" {
            return RequestKind::Tool {
                section: segments[0].to_string(),
                tool_id: segments[1].to_string(),
                json: false,
            };
        }
        if TOOL_SUBROUTES.contains(&path) {
            return RequestKind::MultipartPipeline;
        }
        return RequestKind::Other;
    }
    if MULTIPART_APP_ROUTES.contains(&path) {
        return RequestKind::MultipartApp;
    }
    if MULTIPART_PIPELINE_ROUTES.contains(&path) {
        return RequestKind::MultipartPipeline;
    }
    RequestKind::Other
}

/// Un type de contenu inconnu est refuse avant meme la resolution de
/// l'outil : l'amont repond 415.
fn unsupported_type_guard(request: &Request, kind: &RequestKind) -> Option<Response> {
    if !kind.expects_multipart() {
        return None;
    }
    let content_type = content_type_of(request.headers()).unwrap_or_default();
    let known = content_type.is_empty()
        || content_type.starts_with("application/json")
        || content_type.contains("+json")
        || content_type.starts_with("text/plain")
        || content_type.starts_with("multipart/form-data");
    if known {
        return None;
    }
    Some(ApiError::unsupported_media_type().into_response())
}

/// Un corps qui n'est pas un envoi multipart est refuse : 406 sur les
/// routes d'envoi de l'amont, 400 sur les routes d'outils et de pipeline.
fn multipart_rejection(request: &Request, kind: &RequestKind) -> Option<Response> {
    if !kind.expects_multipart() {
        return None;
    }
    let content_type = content_type_of(request.headers()).unwrap_or_default();
    if content_type.starts_with("multipart/form-data") {
        return None;
    }
    let error = match kind {
        RequestKind::MultipartApp => ApiError::not_multipart(),
        _ => {
            let mut error = ApiError::bad_request("Failed to parse multipart request");
            error.details = Some("the request is not multipart".to_string());
            error
        }
    };
    Some(error.into_response())
}

/// Le type de contenu d une requete, quand il est present.
fn content_type_of(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string())
}
/// Les routes publiques de l amont (apps/api/src/plugins/auth.ts).
const PUBLIC_PATHS: [&str; 13] = [
    "/api/v1/health",
    "/api/v1/readyz",
    "/api/v1/config/",
    "/api/auth/",
    "/api/v1/download/",
    "/api/v1/jobs/",
    "/api/v1/shares/",
    "/api/docs",
    "/api/v1/openapi.yaml",
    "/api/v1/openapi.json",
    "/api/v1/meme-templates/",
    "/api/v1/sign-pdf-handoff/",
    "/api/v1/scim/",
];

/// Le chemin demande est-il public ? (aucun jeton exige)
fn is_public_path(path: &str) -> bool {
    // Hors API, l amont sert les fichiers du client ; l authentification y
    // est geree par le client.
    if !path.starts_with("/api/") {
        return true;
    }
    PUBLIC_PATHS.iter().any(|prefix| path.starts_with(prefix))
}

/// Le chemin relatif au prefixe de base de l application.
fn relative_path(base: &str, path: &str) -> String {
    if base.is_empty() {
        return path.to_string();
    }
    match path.strip_prefix(base) {
        Some(rest) if rest.starts_with('/') => rest.to_string(),
        _ => path.to_string(),
    }
}

/// Pose les en-tetes de limite de debit, comme @fastify/rate-limit.
fn set_rate_limit_headers(headers: &mut HeaderMap, status: &security::RateStatus) {
    for (name, value) in [
        ("x-ratelimit-limit", status.limit.to_string()),
        ("x-ratelimit-remaining", status.remaining.to_string()),
        ("x-ratelimit-reset", status.reset.to_string()),
    ] {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(axum::http::HeaderName::from_static(name), value);
        }
    }
}

/// La reponse 429 de l amont.
fn rate_limited_response(request_id: &str, status: &security::RateStatus) -> Response {
    let body = json!({
        "statusCode": 429,
        "error": "Too Many Requests",
        "message": format!("Rate limit exceeded, retry in {}", status.reset),
        "code": "RATE_LIMITED",
        "requestId": request_id,
    });
    let mut response = (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response();
    if let Ok(value) = HeaderValue::from_str(&status.reset.to_string()) {
        response.headers_mut().insert("retry-after", value);
    }
    response
}

/// Les prefixes de routes que l amont sert.
///
/// Une requete sur une route qui n existe pas ne porte pas les en-tetes de
/// debit : le plugin de l amont ne s applique qu aux routes declarees.
fn known_api_path(path: &str) -> bool {
    const PREFIXES: [&str; 24] = [
        "/api/v1/health",
        "/api/v1/readyz",
        "/api/v1/config/",
        "/api/v1/metrics",
        "/api/v1/audit-log",
        "/api/v1/admin/",
        "/api/v1/meme-templates/",
        "/api/v1/scim/",
        "/api/v1/files",
        "/api/v1/pipeline",
        "/api/v1/settings",
        "/api/v1/preferences",
        "/api/v1/api-keys",
        "/api/v1/openapi.",
        "/api/v1/feedback",
        "/api/v1/preview",
        "/api/v1/upload",
        "/api/v1/download/",
        "/api/v1/jobs/",
        "/api/v1/features",
        "/api/v1/shares/",
        "/api/v1/docs",
        "/api/v1/tools/",
        "/api/auth/",
    ];
    PREFIXES.iter().any(|prefix| path.starts_with(prefix))
}

/// La limite de debit d une route, comme l amont.
///
/// Le plugin @fastify/rate-limit porte un plafond par route (celui de
/// RATE_LIMIT_PER_MIN par defaut) et une methode : une requete dont la
/// methode ne correspond pas a la route ne porte pas les en-tetes.
fn rate_limit_of(
    path: &str,
    method: &axum::http::Method,
    cfg: &Config,
) -> Option<(u32, Duration)> {
    let illimite = 50_000u32;
    let minute = Duration::from_secs(60);
    let general = if cfg.rate_limit_per_min == 0 {
        illimite
    } else {
        cfg.rate_limit_per_min
    };
    let post = method == axum::http::Method::POST;
    let get = method == axum::http::Method::GET;

    // Les outils populaires : GET, plafond general.
    if path == "/api/v1/tools/popular" {
        return if get { Some((general, minute)) } else { None };
    }
    // Les routes d outil : POST seulement.
    if path.starts_with("/api/v1/tools/") {
        return if post { Some((general, minute)) } else { None };
    }
    // Les routes a plafond propre.
    if post {
        match path {
            "/api/v1/pipeline/save"
            | "/api/v1/pipeline/execute"
            | "/api/v1/files/upload"
            | "/api/v1/upload"
            | "/api/v1/files/download" => return Some((60, minute)),
            "/api/v1/fetch-urls" => return Some((200, Duration::from_secs(3600))),
        "/api/v1/feedback" => return Some((10, minute)),
            "/api/auth/login" => {
                let max = if cfg.login_attempt_limit == 0 {
                    illimite
                } else {
                    cfg.login_attempt_limit
                };
                return Some((max, minute));
            }
            _ => {}
        }
    }
    if get {
        match path {
            "/api/v1/openapi.yaml" | "/api/v1/openapi.json" => return Some((60, minute)),
            "/api/v1/files" | "/api/v1/pipeline/list" | "/api/v1/settings" => {
                return Some((300, minute))
            }
            _ => {}
        }
    }
    if method == axum::http::Method::DELETE && path == "/api/v1/files" {
        return Some((60, minute));
    }
    // Les autres routes existantes portent le plafond general.
    if known_api_path(path) {
        return Some((general, minute));
    }
    None
}

/// Premiere couche de l amont : identifiant de requete, limite de debit et
/// en-tetes de securite. Ces en-tetes sont poses sur toutes les reponses,
/// y compris celles du repli statique.
async fn security_gate(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let request_id = request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let path = request.uri().path().to_string();
    let relative = relative_path(&state.cfg.base_path, &path);
    // La limite de debit ne s applique qu aux routes qui en declarent une,
    // comme l amont : le plugin n est pas global.
    let mut response = match rate_limit_of(&relative, request.method(), &state.cfg) {
        Some((max, window)) => {
            let key = request
                .extensions()
                .get::<ConnectInfo<std::net::SocketAddr>>()
                .map(|ConnectInfo(addr)| addr.ip().to_string())
                .unwrap_or_else(|| "inconnu".to_string());
            match state.limiter.check(&key, max, window) {
                Some(status) => {
                    let mut response = security::REQUEST_ID
                        .scope(request_id.clone(), next.run(request))
                        .await;
                    set_rate_limit_headers(response.headers_mut(), &status);
                    response
                }
                None => {
                    let status = security::RateStatus {
                        limit: max,
                        remaining: 0,
                        reset: window.as_secs(),
                    };
                    let mut response = rate_limited_response(&request_id, &status);
                    set_rate_limit_headers(response.headers_mut(), &status);
                    response
                }
            }
        }
        None => {
            security::REQUEST_ID
                .scope(request_id.clone(), next.run(request))
                .await
        }
    };
    // Les reponses JSON portent le charset, comme en amont.
    if let Some(content_type) = response.headers_mut().get_mut(header::CONTENT_TYPE) {
        let value = content_type.to_str().unwrap_or_default().to_string();
        if value == "application/json" {
            *content_type = HeaderValue::from_static("application/json; charset=utf-8");
        }
    }
    security::apply_security_headers(&mut response, &request_id, relative.starts_with("/api/docs"));
    // L amont ne renvoie jamais d en-tete Allow sur une route inconnue.
    if response.status() == StatusCode::NOT_FOUND {
        response.headers_mut().remove(header::ALLOW);
    }
    response
}

/// Refuse les outils dont le pack de fonctions n est pas installe, avant
/// meme de lire la requete, et les envois qui ne sont pas multipart.
async fn feature_gate(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_string();
    let relative = relative_path(&state.cfg.base_path, &path);
    let is_post = request.method() == axum::http::Method::POST;
    let kind = if is_post {
        request_kind(&relative)
    } else {
        RequestKind::Other
    };
    // L amont authentifie avant le routage : toute route /api/* non publique
    // exige un jeton, meme si elle n existe pas.
    if !is_public_path(&relative) {
        if let Err(error) = require_user(&state, request.headers()) {
            return error.into_response();
        }
    }
    // Une route d outil doit exister : l amont repond 404 pour un outil ou
    // une section inconnus, quel que soit le type de contenu.
    if let RequestKind::Tool {
        section, tool_id, ..
    } = &kind
    {
        if state
            .registry
            .tool_in_section(section.as_str(), tool_id.as_str())
            .is_none()
        {
            return ApiError::not_found("Not found").into_response();
        }
    }
    // Un type de contenu inconnu est refuse avant la resolution du pack.
    if let Some(response) = unsupported_type_guard(&request, &kind) {
        return response;
    }
    // Un outil dont le pack de fonctions n est pas installe est refuse
    // avant la lecture du corps : c est la reponse 501 de l amont.
    if is_post && !CUSTOM_AI_ROUTES.contains(&relative.as_str()) {
        if let Some(tool_id) = tool_id_of(&relative) {
            if let Some(bundle) = feature_status::bundle_for_tool(&tool_id) {
                if !feature_status::bundle_is_installed(bundle.id) {
                    return feature_status::not_installed_error(bundle).into_response();
                }
            }
        }
    }
    // Un corps qui n est pas un envoi multipart est refuse.
    if let Some(response) = multipart_rejection(&request, &kind) {
        return response;
    }
    let response = next.run(request).await;
    // L amont repond 404 quand la methode ne convient pas ; axum repond 405.
    if response.status() == StatusCode::METHOD_NOT_ALLOWED {
        return ApiError::new(StatusCode::NOT_FOUND, "NOT_FOUND", "Not found").into_response();
    }
    response
}

/// Construit le routeur.
pub fn router(state: AppState) -> Router {
    let base = state.cfg.base_path.clone();
    let mut router = Router::new()
        .route(&format!("{base}/api/v1/health"), get(health))
        .route(&format!("{base}/api/auth/login"), post(login))
        .route(&format!("{base}/api/auth/logout"), post(logout))
        .route(
            &format!("{base}/api/auth/change-password"),
            post(crate::users::change_password),
        )
        // MFA : comme l amont, les routes existent et repondent les memes
        // codes, la licence enterprise n etant pas accordee.
        .route(&format!("{base}/api/auth/mfa/enroll"), post(crate::mfa::enroll))
        .route(&format!("{base}/api/auth/mfa/verify"), post(crate::mfa::verify))
        .route(
            &format!("{base}/api/auth/mfa/enroll-complete"),
            post(crate::mfa::enroll_complete),
        )
        .route(&format!("{base}/api/auth/mfa/complete"), post(crate::mfa::complete))
        .route(&format!("{base}/api/auth/mfa/disable"), post(crate::mfa::disable))
        .route(
            &format!("{base}/api/auth/users/{{id}}/mfa/reset"),
            post(crate::mfa::reset),
        )
        .route(&format!("{base}/api/auth/me"), get(me))
        // Gestion des comptes.
        .route(&format!("{base}/api/auth/users"), get(crate::users::list_users))
        .route(&format!("{base}/api/auth/register"), post(crate::users::register))
        .route(
            &format!("{base}/api/auth/users/{{id}}"),
            axum::routing::put(crate::users::update_user)
                .delete(crate::users::delete_user),
        )
        .route(
            &format!("{base}/api/auth/users/{{id}}/reset-password"),
            post(crate::users::reset_password),
        )
        // Routes d outil qui valident leurs reglages avant le pack de fonctions.
        .route(
            &format!("{base}/api/v1/tools/image/passport-photo/generate"),
            post(passport_photo_generate),
        )
        .route(
            &format!("{base}/api/v1/tools/image/remove-background/effects"),
            post(remove_background_effects),
        )
        .route(&format!("{base}/api/v1/tools/files/base64"), post(json_base64))
        .route(&format!("{base}/api/v1/tools/files/convert-case"), post(json_convert_case))
        .route(
            &format!("{base}/api/v1/tools/image/aspect-ratio-calculator"),
            post(json_aspect_ratio),
        )
        .route(
            &format!("{base}/api/v1/tools/files/proportion-calculator"),
            post(json_proportion),
        )
        // Outils amont qui recoivent un corps JSON et rendent un fichier :
        // qr-generate et barcode-generate.
        .route(&format!("{base}/api/v1/tools/image/qr-generate"), post(json_qr_generate))
        .route(&format!("{base}/api/v1/tools/image/barcode-generate"), post(json_barcode_generate))
        .route(&format!("{base}/api/v1/tools/image/html-to-image"), post(json_html_to_image))
        .route(&format!("{base}/api/v1/tools/{{section}}/{{tool_id}}"), post(run_tool))
        // Sous-routes d outils : inspection, analyse, apercu et lot.
        .route(
            &format!("{base}/api/v1/tools/image/gif-tools/info"),
            post(crate::tools::subroutes::gif_tools_info),
        )
        .route(
            &format!("{base}/api/v1/tools/image/edit-metadata/inspect"),
            post(crate::tools::subroutes::image_metadata_inspect),
        )
        .route(
            &format!("{base}/api/v1/tools/image/strip-metadata/inspect"),
            post(crate::tools::subroutes::strip_metadata_inspect),
        )
        .route(
            &format!("{base}/api/v1/tools/image/image-enhancement/analyze"),
            post(crate::tools::subroutes::enhancement_analysis),
        )
        .route(
            &format!("{base}/api/v1/tools/pdf/pdf-to-image/info"),
            post(crate::tools::subroutes::pdf_to_image_info),
        )
        .route(
            &format!("{base}/api/v1/tools/pdf/pdf-to-image/preview"),
            post(crate::tools::subroutes::pdf_to_image_preview),
        )
        .route(
            &format!("{base}/api/v1/tools/{{section}}/{{tool_id}}/batch"),
            post(crate::tools::subroutes::tool_batch),
        )
        .route(
            &format!("{base}/api/v1/tools/image/optimize-for-web/preview"),
            post(crate::tools::subroutes::optimize_for_web_preview),
        )
        .route(
            &format!("{base}/api/v1/tools/image/svg-to-raster/batch"),
            post(crate::tools::subroutes::svg_to_raster_batch),
        )
        .route(&format!("{base}/api/v1/download/{{job_id}}/{{filename}}"), get(download))
        .route(&format!("{base}/api/v1/jobs/{{job_id}}"), get(job_status))
        .route(
            &format!("{base}/api/v1/jobs/{{job_id}}/progress"),
            get(job_progress),
        )
        // Surface applicative : preferences, reglages, fichiers, cles d'API.
        .route(&format!("{base}/api/auth/oidc/login"), get(crate::oidc::login))
        .route(
            &format!("{base}/api/auth/oidc/callback"),
            get(crate::oidc::callback),
        )
        .route(&format!("{base}/api/v1/config/auth"), get(app_surface::config_auth))
        .route(&format!("{base}/api/v1/config/locale"), get(app_surface::config_locale))
        .route(&format!("{base}/api/auth/session"), get(app_surface::session))
        .route(&format!("{base}/api/v1/features"), get(app_surface::list_features))
        .route(&format!("{base}/api/v1/meme-templates"), get(crate::app_surface2::meme_templates))
        .route(
            &format!("{base}/api/v1/meme-templates/{{folder}}/{{filename}}"),
            get(crate::app_surface2::meme_template_asset),
        )
        .route(&format!("{base}/api/v1/pipeline/tools"), get(crate::app_surface2::pipeline_tools))
        .route(&format!("{base}/api/v1/pipeline/execute"), post(crate::app_surface2::pipeline_execute))
        .route(&format!("{base}/api/v1/pipeline/batch"), post(crate::app_surface2::pipeline_batch))
        .route(
            &format!("{base}/api/v1/roles"),
            get(crate::app_surface3::list_roles_admin).post(crate::app_surface4::roles_create),
        )
        .route(
            &format!("{base}/api/v1/teams"),
            get(crate::app_surface3::list_teams_admin).post(crate::app_surface4::teams_create),
        )
        // Documentation de l'API, outils populaires, pipelines enregistres,
        // administration et edition entreprise.
        .route(&format!("{base}/api/v1/tools/popular"), get(crate::app_surface3::popular_tools))
        .route(&format!("{base}/api/v1/openapi.yaml"), get(crate::app_surface3::openapi_spec))
        .route("/llms.txt", get(crate::app_surface3::llms_txt))
        .route("/llms-full.txt", get(crate::app_surface3::llms_full_txt))
        .route(&format!("{base}/api/v1/pipeline/list"), get(crate::app_surface3::pipeline_list))
        .route(&format!("{base}/api/v1/pipeline/save"), post(crate::app_surface3::pipeline_save))
        .route(&format!("{base}/api/v1/pipeline/{{id}}"), get(crate::app_surface3::pipeline_item))
        .route(&format!("{base}/api/v1/pipeline/{{id}}"), delete(crate::app_surface3::pipeline_delete))
        .route(&format!("{base}/api/v1/settings/{{key}}"), get(crate::app_surface3::setting_item))
        // Routes d administration et d edition entreprise annoncees par
        // l openapi.yaml amont : les pleins pouvoirs d administrateur y sont
        // exiges.
        .route(
            &format!("{base}/api/v1/admin/features/reset"),
            post(crate::app_surface3::features_guard),
        )
        .route(
            &format!("{base}/api/v1/admin/features/import"),
            post(crate::app_surface3::features_guard),
        )
        .route(
            &format!("{base}/api/v1/admin/tools/{{tool_id}}/features/install"),
            post(crate::app_surface3::features_guard),
        )
        .route(
            &format!("{base}/api/v1/roles/{{id}}"),
            put(crate::app_surface4::roles_update).delete(crate::app_surface4::roles_delete),
        )
        .route(
            &format!("{base}/api/v1/teams/{{id}}"),
            put(crate::app_surface4::teams_update).delete(crate::app_surface4::teams_delete),
        )
        .route(
            &format!("{base}/api/v1/enterprise/scim/token"),
            post(crate::app_surface3::create_scim_token)
                .delete(crate::app_surface3::revoke_scim_token),
        )
        .route(
            &format!("{base}/api/v1/enterprise/config/export"),
            get(crate::app_surface3::guard_config_export),
        )
        .route(
            &format!("{base}/api/v1/enterprise/config/import"),
            post(crate::app_surface3::guard_config_import),
        )
        .route(
            &format!("{base}/api/v1/enterprise/audit/export"),
            get(crate::app_surface3::guard_audit_export),
        )
        .route(
            &format!("{base}/api/v1/enterprise/webhooks/{{index}}"),
            put(crate::app_surface3::guard_webhooks)
                .delete(crate::app_surface3::guard_webhooks),
        )
        .route(
            &format!("{base}/api/v1/enterprise/webhooks/{{index}}/test"),
            post(crate::app_surface3::guard_webhooks),
        )
        .route(
            &format!("{base}/api/v1/enterprise/users/{{id}}/export"),
            post(crate::app_surface3::guard_compliance_export),
        )
        .route(
            &format!("{base}/api/v1/enterprise/users/{{id}}/export/{{file_id}}"),
            get(crate::app_surface3::guard_compliance_export),
        )
        .route(
            &format!("{base}/api/v1/enterprise/users/{{id}}/purge"),
            delete(crate::app_surface3::guard_compliance_purge),
        )
        .route(
            &format!("{base}/api/v1/enterprise/teams/{{id}}/purge"),
            delete(crate::app_surface3::guard_compliance_purge),
        )
        .route(&format!("{base}/api/v1/admin/health"), get(crate::app_surface3::admin_health))
        .route(&format!("{base}/api/v1/admin/migrations/pending"), get(crate::app_surface3::admin_migrations))
        .route(&format!("{base}/api/v1/admin/support-bundle"), get(crate::app_surface3::admin_support_bundle))
        .route(&format!("{base}/api/v1/admin/upgrade-check"), get(crate::app_surface3::admin_upgrade_check))
        .route(&format!("{base}/api/v1/admin/features/disk-usage"), get(crate::app_surface3::admin_features_disk_usage))
        .route(&format!("{base}/api/v1/admin/features/{{bundle_id}}/install"), post(crate::app_surface3::admin_feature_install))
        .route(
            &format!("{base}/api/v1/admin/features/{{bundle_id}}/uninstall"),
            post(crate::app_surface3::admin_feature_uninstall)
                .delete(crate::app_surface3::admin_feature_uninstall),
        )
        .route(
            &format!("{base}/api/v1/enterprise/webhooks"),
            get(crate::app_surface3::guard_webhooks)
                .post(crate::app_surface3::guard_webhooks),
        )
        .route(
            &format!("{base}/api/v1/enterprise/legal-hold"),
            get(crate::app_surface3::guard_legal_hold)
                .put(crate::app_surface3::guard_legal_hold),
        )
        .route(
            &format!("{base}/api/v1/enterprise/ip-allowlist"),
            get(crate::app_surface3::guard_ip_allowlist)
                .put(crate::app_surface3::guard_ip_allowlist),
        )
        .route(
            &format!("{base}/api/v1/enterprise/siem/config"),
            get(crate::app_surface3::guard_siem)
                .put(crate::app_surface3::guard_siem),
        )
        // SCIM : toutes les methodes passe par la meme garde, qui verifie le
        // jeton comme en amont.
        .route(
            &format!("{base}/api/v1/scim/v2/Users"),
            get(crate::app_surface3::scim_guard).post(crate::app_surface3::scim_guard),
        )
        .route(
            &format!("{base}/api/v1/scim/v2/Users/{{id}}"),
            get(crate::app_surface3::scim_guard)
                .put(crate::app_surface3::scim_guard)
                .patch(crate::app_surface3::scim_guard)
                .delete(crate::app_surface3::scim_guard),
        )
        .route(
            &format!("{base}/api/v1/scim/v2/Groups/{{id}}"),
            get(crate::app_surface3::scim_guard)
                .put(crate::app_surface3::scim_guard)
                .patch(crate::app_surface3::scim_guard)
                .delete(crate::app_surface3::scim_guard),
        )
        .route(
            &format!("{base}/api/v1/scim/v2/Groups"),
            get(crate::app_surface3::scim_guard).post(crate::app_surface3::scim_guard),
        )
        .route(&format!("{base}/api/v1/scim/v2/ServiceProviderConfig"), get(crate::app_surface3::scim_service_provider))
        .route(&format!("{base}/api/v1/scim/v2/Schemas"), get(crate::app_surface3::scim_schemas))
        .route(&format!("{base}/api/v1/scim/v2/ResourceTypes"), get(crate::app_surface3::scim_resource_types))
        .route(&format!("{base}/api/v1/config/analytics"), get(crate::app_surface2::config_analytics))
        .route(&format!("{base}/api/v1/audit-log"), get(crate::app_surface2::audit_log))
        .route(&format!("{base}/api/v1/metrics"), get(crate::app_surface2::metrics))
        .route(&format!("{base}/api/v1/admin/usage"), get(crate::app_surface2::admin_usage))
        .route(&format!("{base}/api/v1/admin/version"), get(crate::app_surface2::admin_version))
        .route(&format!("{base}/api/v1/admin/log-level"), get(crate::app_surface2::admin_log_level))
        .route(&format!("{base}/api/v1/admin/log-level"), post(crate::app_surface2::set_admin_log_level))
        .route(&format!("{base}/api/v1/admin/latest-release"), get(crate::app_surface2::admin_latest_release))
        .route(
            &format!("{base}/api/v1/admin/backup-status"),
            get(crate::app_surface4::admin_backup_status_get)
                .post(crate::app_surface4::admin_backup_status_post),
        )
        .route(&format!("{base}/api/v1/feedback"), post(crate::app_surface2::feedback))
        .route(&format!("{base}/api/v1/fetch-urls"), post(crate::app_surface2::fetch_urls))
        .route(&format!("{base}/api/v1/preview"), post(crate::app_surface2::preview))
        .route(
            &format!("{base}/api/v1/preview/generate"),
            post(crate::app_surface2::preview_generate),
        )
        .route(&format!("{base}/api/v1/readyz"), get(crate::app_surface2::readyz))
        .route(&format!("{base}/api/v1/jobs/{{job_id}}/cancel"), post(crate::app_surface2::cancel_job))
        .route(
            &format!("{base}/api/v1/preferences"),
            get(app_surface::get_preferences).put(app_surface::put_preferences),
        )
        .route(
            &format!("{base}/api/v1/settings"),
            get(app_surface::get_settings).put(app_surface::put_settings),
        )
        .route(&format!("{base}/api/v1/files"), get(app_surface::list_files))
        // Bibliotheque de fichiers.
        .route(
            &format!("{base}/api/v1/files/upload"),
            post(crate::files::upload_files),
        )
        // Route d envoi historique, servie comme /api/v1/files/upload.
        .route(
            &format!("{base}/api/v1/upload"),
            post(crate::files::upload_files),
        )
        .route(
            &format!("{base}/api/v1/files/save-result"),
            post(crate::files::save_result),
        )
        .route(
            &format!("{base}/api/v1/files/{{id}}"),
            get(crate::files::get_file),
        )
        .route(
            &format!("{base}/api/v1/files/download"),
            post(crate::files::download_files),
        )
        .route(
            &format!("{base}/api/v1/files/{{id}}/download"),
            get(crate::files::download_file),
        )
        .route(
            &format!("{base}/api/v1/files/{{id}}/thumbnail"),
            get(crate::files::thumbnail),
        )
        .route(
            &format!("{base}/api/v1/files/{{id}}/preview"),
            get(crate::files::preview_file),
        )
        .route(
            &format!("{base}/api/v1/files"),
            axum::routing::delete(crate::files::delete_files),
        )
        .route(
            &format!("{base}/api/v1/api-keys"),
            get(app_surface::list_api_keys).post(app_surface::create_api_key),
        )
        .route(
            &format!("{base}/api/v1/api-keys/{{id}}"),
            axum::routing::delete(app_surface::delete_api_key),
        )
        .with_state(state.clone());

    // Le front statique est servi en repli : les routes d'API, qui sont
    // enregistrees plus haut, gardent la priorite.
    let web_root = crate::web::web_dist_dir();
    if crate::web::is_available(&web_root) {
        let web_auth = crate::web::WebAuth {
            force_login: state.oidc.force_login,
            oidc_enabled: state.oidc.enabled,
            db: state.db.clone(),
        };
        if let Some(web) = crate::web::WebDist::load(&web_root, &base, web_auth) {
            router = router.fallback_service(web.router());
        }
    } else {
        tracing::warn!(
            "aucun build statique trouve dans {} : l'API seule est servie",
            web_root.display()
        );
    }
    // Un outil qui exige un pack IA absent refuse la requete avant meme de
    // lire le corps : l'amont repond 501, pas 400. La garde couvre aussi le
    // repli statique, qui repondrait 404 sur ces routes.
    router
        .layer(axum::middleware::from_fn_with_state(state.clone(), feature_gate))
        // La couche de securite est la plus externe : elle pose les
        // en-tetes sur toutes les reponses et compte les requetes /api/.
        .layer(axum::middleware::from_fn_with_state(state.clone(), security_gate))
}

/// Lit le jeton de session : cookie "snapotter-session" ou en-tete Bearer.
pub fn session_token(headers: &HeaderMap) -> Option<String> {
    if let Some(raw) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in raw.split(';') {
            if let Some((name, value)) = part.trim().split_once('=') {
                if name == SESSION_COOKIE && !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    auth::bearer_token(headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()))
}

/// Utilisateur associe a la requete, ou erreur 401.
fn require_user(state: &AppState, headers: &HeaderMap) -> Result<AuthUser, ApiError> {
    let token = session_token(headers).ok_or_else(ApiError::unauthorized)?;
    auth::user_for_session(&state.db, &token)
        .or_else(|| auth::user_for_api_key(&state.db, &token))
        .ok_or_else(|| {
            // Un jeton present mais invalide n'est pas la meme erreur qu'une
            // requete sans jeton : l'amont le dit explicitement.
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "AUTH_REQUIRED",
                "Session expired or invalid",
            )
        })
}

/// Construit un en-tete Set-Cookie de session.
pub fn session_cookie_value(state: &AppState, token: &str, max_age: i64) -> String {
    let path = if state.cfg.base_path.is_empty() {
        "/".to_string()
    } else {
        format!("{}/", state.cfg.base_path)
    };
    format!(
        "{SESSION_COOKIE}={token}; Path={path}; HttpOnly; SameSite=Strict; Max-Age={max_age}"
    )
}

/// GET /api/v1/health : sonde de vie, publique.
async fn health(State(state): State<AppState>) -> Json<Value> {
    let db_ok = {
        let conn = state.db.lock().expect("db");
        conn.query_row("SELECT 1", [], |row| row.get::<_, i64>(0))
            .is_ok()
    };
    Json(json!({
        "status": if db_ok { "healthy" } else { "unhealthy" },
        "version": crate::util::UPSTREAM_VERSION,
    }))
}

/// Lit un corps JSON en tolerant.
///
/// L'amont ne refuse jamais un corps vide ou mal forme par un 415 : la
/// validation du corps vient apres, et repond 400. Le port lit donc le corps
/// lui-meme, comme Fastify.
pub(crate) fn json_body_or_empty(body: &axum::body::Bytes) -> Result<Value, ApiError> {
    if body.is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    serde_json::from_slice(body).map_err(|_| ApiError::bad_request("Malformed JSON in request body"))
}

/// POST /api/auth/login
async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body = json_body_or_empty(&body)?;
    if !state.cfg.auth_enabled {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "AUTH_DISABLED",
            "Authentication is disabled",
        ));
    }
    let username = body
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let password = body
        .get("password")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    if username.is_empty() || password.is_empty() {
        return Err(ApiError::bad_request("username and password are required"));
    }

    let record: Option<(String, Option<String>, String, String, i64)> = {
        let conn = state.db.lock().expect("db");
        conn.query_row(
            "SELECT id, password_hash, role, team, must_change_password
             FROM users WHERE username = ?1",
            rusqlite::params![username],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .ok()
    };

    let Some((id, hash, role, team, must_change)) = record else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "INVALID_CREDENTIALS",
            "Invalid credentials",
        ));
    };
    let Some(hash) = hash else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "INVALID_CREDENTIALS",
            "Invalid credentials",
        ));
    };
    if !auth::verify_password(&password, &hash) {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "INVALID_CREDENTIALS",
            "Invalid credentials",
        ));
    }

    let (token, session_id) = auth::create_session_token();
    let expires_at = util::iso_in(state.cfg.session_duration_hours);
    {
        let conn = state.db.lock().expect("db");
        conn.execute(
            "INSERT INTO sessions (id, user_id, expires_at, created_at, last_activity)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            rusqlite::params![session_id, id, expires_at, util::now_iso()],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    }

    let payload = json!({
        "token": token,
        "user": {
            "id": id,
            "username": username,
            "role": role,
            "mustChangePassword": if state.cfg.skip_must_change_password { false } else { must_change != 0 },
            "permissions": permissions::permissions_for_role(&role),
            "teamName": team,
        },
        "expiresAt": expires_at,
    });

    let mut response = (StatusCode::OK, Json(payload)).into_response();
    let secure = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("https"))
        .unwrap_or(false);
    let mut cookie = session_cookie_value(&state, &token, state.cfg.session_duration_secs());
    if secure {
        cookie.push_str("; Secure");
    }
    if let Ok(value) = header::HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    Ok(response)
}

/// POST /api/auth/logout
async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(token) = session_token(&headers) {
        let session_id = auth::hash_session_token(&token);
        let conn = state.db.lock().expect("db");
        let _ = conn.execute(
            "DELETE FROM sessions WHERE id = ?1",
            rusqlite::params![session_id],
        );
    }
    let mut response = (StatusCode::OK, Json(json!({ "success": true }))).into_response();
    let mut cookie = session_cookie_value(&state, "", 0);
    cookie.push_str("; Max-Age=0");
    if let Ok(value) = header::HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    Ok(response)
}

/// GET /api/auth/me
async fn me(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let user = require_user(&state, &headers)?;
    Ok(Json(json!({
        "id": user.id,
        "username": user.username,
        "role": user.role,
        "teamName": user.team,
        "mustChangePassword": user.must_change_password,
        "permissions": permissions::permissions_for_role(&user.role),
    })))
}


/// Les deux routes d outil qui valident leurs reglages avant le pack de
/// fonctions : l amont les ecrit a la main, hors de l usine d outils.
const CUSTOM_AI_ROUTES: [&str; 2] = [
    "/api/v1/tools/image/passport-photo/generate",
    "/api/v1/tools/image/remove-background/effects",
];

/// Regles d une route d outil qui valide ses reglages avant le pack.
///
/// L amont a deux routes qui ne passent pas par l usine d outils :
/// "passport-photo/generate" et "remove-background/effects". Elles valident
/// leurs reglages avant de regarder le pack de fonctions, et repondent donc
/// 400 la ou les autres outils IA repondent 501.
async fn custom_ai_route(
    state: AppState,
    headers: HeaderMap,
    mut multipart: Multipart,
    required: &[&str],
) -> Result<Response, ApiError> {
    require_user(&state, &headers)?;
    let mut settings = json!({});
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
    {
        if field.name().unwrap_or_default() == "settings" {
            let text = field
                .text()
                .await
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            if !text.trim().is_empty() {
                settings = serde_json::from_str(&text)
                    .map_err(|e| ApiError::bad_request(format!("Invalid settings: {e}")))?;
            }
        } else {
            let _ = field.bytes().await;
        }
    }
    let missing: Vec<String> = required
        .iter()
        .filter(|name| {
            settings
                .get(**name)
                .and_then(|value| value.as_str())
                .map(|value| value.is_empty())
                .unwrap_or(true)
        })
        .map(|name| format!("{name}: Required"))
        .collect();
    if !missing.is_empty() {
        let mut error = ApiError::bad_request("Invalid settings");
        error.code = "BAD_REQUEST";
        error.details = Some(if missing.len() == 1 {
            "Required".to_string()
        } else {
            missing.join("; ")
        });
        return Err(error);
    }
    // Les reglages sont valides : le pack de fonctions decide maintenant.
    let bundle = feature_status::bundle_for_tool("passport-photo");
    if let Some(bundle) = bundle {
        if !feature_status::bundle_is_installed(bundle.id) {
            return Err(feature_status::not_installed_error(bundle));
        }
    }
    Err(ApiError::new(
        StatusCode::NOT_IMPLEMENTED,
        "TOOL_NOT_IMPLEMENTED",
        "Tool not implemented yet: passport-photo",
    ))
}

/// POST /api/v1/tools/image/passport-photo/generate : la phase 2.
async fn passport_photo_generate(
    State(state): State<AppState>,
    headers: HeaderMap,
    multipart: Multipart,
) -> Result<Response, ApiError> {
    custom_ai_route(state, headers, multipart, &["filename"]).await
}

/// POST /api/v1/tools/image/remove-background/effects : la phase 2.
async fn remove_background_effects(
    State(state): State<AppState>,
    headers: HeaderMap,
    multipart: Multipart,
) -> Result<Response, ApiError> {
    custom_ai_route(state, headers, multipart, &["jobId", "filename"]).await
}
/// POST /api/v1/tools/<section>/<outil>
async fn run_tool(
    State(state): State<AppState>,
    Path((section, tool_id)): Path<(String, String)>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    let tool = state
        .registry
        .tool_in_section(&section, &tool_id)
        .cloned()
        .ok_or_else(|| ApiError::not_found("Not found"))?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    // Un outil qui exige un pack IA absent refuse la requete avant meme de la
    // lire : c'est la reponse 501 FEATURE_NOT_INSTALLED de l'amont.
    if let Some(bundle) = feature_status::bundle_for_tool(&tool.id) {
        if !feature_status::bundle_is_installed(bundle.id) {
            return Err(feature_status::not_installed_error(bundle));
        }
    }
    let Some(handler) = tools::handler(&tool.id) else {
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "TOOL_NOT_IMPLEMENTED",
            format!("Tool not implemented yet: {}", tool.id),
        ));
    };

    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    // Le nom du champ multipart compte pour quelques outils (le filigrane
    // image doit arriver dans le champ "watermark").
    let mut file_fields: Vec<String> = Vec::new();
    let mut settings = json!({});
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if name == "settings" {
            let text = field
                .text()
                .await
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            if !text.trim().is_empty() {
                settings = serde_json::from_str(&text)
                    .map_err(|e| ApiError::bad_request(format!("Invalid settings: {e}")))?;
            }
        } else if field.file_name().is_some() {
            // Toute partie fichier est une entree, quel que soit son nom :
            // les outils multi-entrees (merge-csvs, collage) envoient plusieurs
            // fichiers dans la meme requete.
            let filename = field
                .file_name()
                .map(|n| util::sanitize_filename(n))
                .unwrap_or_else(|| "file".to_string());
            let data = field
                .bytes()
                .await
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            file_fields.push(name.clone());
            files.push((filename, data.to_vec()));
        } else {
            let _ = field.bytes().await;
        }
    }

    if files.is_empty() {
        return Err(ApiError::bad_request("No file provided"));
    }

    // watermark-image : le filigrane est le champ "watermark", l'image de
    // fond n'importe quel autre champ.
    if tool.id == "watermark-image" {
        let mut order: Vec<usize> = (0..files.len()).collect();
        order.sort_by_key(|index| if file_fields[*index] == "watermark" { 1 } else { 0 });
        let sorted_files: Vec<(String, Vec<u8>)> = order.iter().map(|i| files[*i].clone()).collect();
        files = sorted_files;
    }

    // Un preset verrouille des reglages (le format de sortie d'une conversion,
    // le mode de compression) : ils priment sur la demande du client.
    settings = tools::presets::apply_locked(&tool.id, &settings);

    // Les outils de fichier et de document refusent une extension qu'ils
    // n'acceptent pas (415), comme l'amont.
    if matches!(tool.modality.as_str(), "file" | "document") && !tool.accepted_inputs.is_empty() {
        for (filename, _) in &files {
            let ext = match filename.rsplit_once('.') {
                Some((_, ext)) => format!(".{}", ext.to_lowercase()),
                None => String::new(),
            };
            if !tool.accepted_inputs.contains(&ext) {
                return Err(ApiError::new(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "UNSUPPORTED_FILE_TYPE",
                    format!("Unsupported file type \"{}\" for this tool", ext),
                ));
            }
        }
    }

    let job_id = Uuid::new_v4().to_string();
    let original_size: usize = files.iter().map(|(_, data)| data.len()).sum();

    // Les entrees sont conservees : un job en attente les relit apres un
    // redemarrage, et un job synchrone les expose au telechargement.
    let mut input_refs = Vec::new();
    for (filename, data) in &files {
        let path = state
            .storage
            .write_input(&job_id, filename, data)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        input_refs.push(jobs::InputRef {
            filename: filename.clone(),
            path: path.to_string_lossy().to_string(),
            size: data.len() as u64,
        });
    }

    let inputs: Vec<tools::ToolInput> = files
        .iter()
        .zip(file_fields.iter())
        .map(|((filename, data), field)| tools::ToolInput {
            filename: filename.clone(),
            data: data.clone(),
            field: field.clone(),
        })
        .collect();

    if tool.is_fast() {
        let scratch_dir = state.cfg.workspace_dir.join(&job_id);
        let _ = std::fs::create_dir_all(&scratch_dir);
        let ctx = ToolContext {
            job_id: job_id.clone(),
            inputs,
            settings: settings.clone(),
            scratch_dir,
            base_path: state.cfg.base_path.clone(),
            report: Box::new(|_percent, _stage| {}),
        };
        let outcome = handler.run(&ctx).map_err(|err| match err.kind {
            tools::ToolErrorKind::InvalidInput => {
                if let Some(path) = err.path.as_deref() {
                    ApiError::invalid_settings(Some(path), &err.message)
                } else if let Some(code) = err.code.as_deref() {
                    // Erreur d'entree applicative : { error, code }, comme
                    // ToolInputError en amont.
                    ApiError::new(StatusCode::BAD_REQUEST, "INVALID_SETTINGS", err.message)
                        .with_code(code)
                } else {
                    ApiError::bad_request(err.message)
                }
            }
            tools::ToolErrorKind::Unsupported => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "FEATURE_UNAVAILABLE",
                err.message,
            ),
            tools::ToolErrorKind::Failed => {
                // L'amont repond 422 "Processing failed" a toute erreur de
                // traitement, avec la cause dans les details.
                let mut error = ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "UNPROCESSABLE_ENTITY",
                    "Processing failed",
                );
                error.details = Some(crate::errors::friendly_error(&err.message));
                error
            }
            tools::ToolErrorKind::Unprocessable => {
                let mut error = ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "UNPROCESSABLE_ENTITY",
                    err.message,
                );
                error.details = err.details;
                if let Some(code) = err.code.as_deref() {
                    error = error.with_code(code);
                }
                error
            }
        })?;

        // Certains outils (base64, convert-case) repondent par un JSON direct,
        // sans fichier a telecharger.
        let output = match outcome {
            tools::ToolOutcome::Json(value) => {
                return Ok((StatusCode::OK, Json(value)).into_response());
            }
            tools::ToolOutcome::JsonWithFile { payload, file } => {
                // Le fichier est stocke pour etre telecharge, la reponse est
                // le JSON de l'outil (lecture de codes-barres).
                state
                    .storage
                    .write_job_output(&job_id, &file.filename, &file.data)
                    .map_err(|e| ApiError::internal(e.to_string()))?;
                let outputs = json!([{
                    "name": file.filename,
                    "size": file.data.len(),
                    "contentType": file.content_type,
                }]);
                let _ = jobs::create_job(
                    &state.db,
                    &job_id,
                    Some(&user.id),
                    &tool.id,
                    &settings,
                    &input_refs,
                );
                let _ = jobs::finish_job(
                    &state.db,
                    &job_id,
                    jobs::STATUS_COMPLETED,
                    Some(&outputs),
                    None,
                    Some(file.data.len() as i64),
                    None,
                );
                return Ok((StatusCode::OK, Json(payload)).into_response());
            }
            tools::ToolOutcome::File(output) => output,
        };

        // Quelques outils de l'amont renvoient le fichier directement, sans
        // job : le client recoit alors les octets dans la reponse.
        if INLINE_TOOLS.contains(&tool.id.as_str()) {
            let mut response = output.data.clone().into_response();
            let content_type = header::HeaderValue::from_str(&output.content_type)
                .unwrap_or_else(|_| header::HeaderValue::from_static("application/octet-stream"));
            response.headers_mut().insert(header::CONTENT_TYPE, content_type);
            let disposition = format!("attachment; filename=\"{}\"", output.filename);
            if let Ok(value) = header::HeaderValue::from_str(&disposition) {
                response.headers_mut().insert(header::CONTENT_DISPOSITION, value);
            }
            return Ok(response);
        }

        state
            .storage
            .write_job_output(&job_id, &output.filename, &output.data)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        // Les fichiers supplementaires (une page par PDF rendu...) sont
        // ecrits dans le meme dossier du job.
        for (name, data) in &output.extra_files {
            let _ = state.storage.write_job_output(&job_id, name, data);
        }

        let outputs = json!([{
            "name": output.filename,
            "size": output.data.len(),
            "contentType": output.content_type,
        }]);
        let _ = jobs::create_job(&state.db, &job_id, Some(&user.id), &tool.id, &settings, &input_refs);
        let _ = jobs::finish_job(
            &state.db,
            &job_id,
            jobs::STATUS_COMPLETED,
            Some(&outputs),
            None,
            Some(output.data.len() as i64),
            None,
        );

        let base = &state.cfg.base_path;
        let download_url = format!(
            "{base}/api/v1/download/{job_id}/{}",
            percent_encode(&output.filename)
        );
        // Apercu : les PDF ne s'affichent pas dans un navigateur (première
        // page en PNG), les videos ont besoin d'une image de couverture (WebP).
        // Les routes personnalisees de l'amont (image-to-pdf, pdf-to-image)
        // n'en produisent pas.
        let base_id = tools::presets::find(&tool.id)
            .map(|preset| preset.base.clone())
            .unwrap_or_else(|| tool.id.clone());
        let custom_route = matches!(base_id.as_str(), "image-to-pdf" | "pdf-to-image");
        let preview_url = if output.content_type == "application/pdf" && !custom_route {
            let scratch = state.cfg.workspace_dir.join(format!("preview-{job_id}"));
            match tools::preview::pdf_first_page_preview(&output.data, &scratch) {
                Some(png) => {
                    let _ = state.storage.write_job_output(&job_id, "preview.png", &png);
                    Some(format!("{base}/api/v1/download/{job_id}/preview.png"))
                }
                None => None,
            }
        } else if output.content_type.starts_with("video/") {
            let scratch = state.cfg.workspace_dir.join(format!("preview-{job_id}"));
            match tools::preview::video_poster_preview(&output.data, &scratch) {
                Some(webp) => {
                    let _ = state.storage.write_job_output(&job_id, "preview.webp", &webp);
                    Some(format!("{base}/api/v1/download/{job_id}/preview.webp"))
                }
                None => None,
            }
        } else {
            None
        };
        // Meme forme que l'amont : jobId, downloadUrl, originalSize, processedSize,
        // puis les champs optionnels (warnings) et le resultPayload de l'outil.
        let mut payload = json!({
            "jobId": job_id,
            "downloadUrl": download_url,
            "originalSize": original_size,
            "processedSize": output.data.len(),
        });
        if let Some(preview_url) = preview_url {
            payload["previewUrl"] = json!(preview_url);
        }
        if let Some(extra) = output.result.as_object() {
            for (key, value) in extra {
                payload[key] = value.clone();
            }
        }
        if !output.warnings.is_empty() {
            payload["warnings"] = json!(output.warnings);
        }
        Ok((StatusCode::OK, Json(payload)).into_response())
    } else {
        jobs::create_job(&state.db, &job_id, Some(&user.id), &tool.id, &settings, &input_refs)
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let base = state.cfg.base_path.clone();
        Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "jobId": job_id,
                "async": true,
                "statusUrl": format!("{base}/api/v1/jobs/{job_id}"),
                "progressUrl": format!("{base}/api/v1/jobs/{job_id}/progress"),
            })),
        )
            .into_response())
    }
}

/// GET /api/v1/download/<jobId>/<fichier>
async fn download(
    State(state): State<AppState>,
    Path((job_id, filename)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let filename = util::sanitize_filename(&filename);
    let data = state
        .storage
        .read_job_output(&job_id, &filename)
        .map_err(|_| ApiError::not_found("File not found"))?;
    let content_type = mime_guess::from_path(&filename)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_string();
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, content_type)],
        data,
    )
        .into_response())
}

/// GET /api/v1/jobs/<id>/progress : le flux d avancement (SSE).
///
/// L amont envoie une trame par changement d etat, un battement de coeur
/// toutes les 20 secondes, et ferme le flux sur un etat terminal.
async fn job_progress(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(job_id): Path<String>,
) -> Result<Response, ApiError> {
    require_user(&state, &headers)?;
    // Un job inconnu n'est pas une erreur : le flux s'ouvre et se ferme
    // sans trame, comme en amont.
    let current = jobs::job_state(&state.db, &job_id);
    let (sender, receiver) = tokio::sync::mpsc::channel::<String>(8);
    let stream_state = state.clone();
    let stream_job = job_id.clone();
    tokio::spawn(async move {
        let Some(current) = current else {
            return;
        };
        let mut last = current.to_string();
        let mut ticks: u64 = 0;
        let _ = sender.send(last.clone()).await;
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            ticks += 1;
            let Some(state_value) = jobs::job_state(&stream_state.db, &stream_job) else {
                break;
            };
            let frame = state_value.to_string();
            if frame != last {
                last = frame.clone();
                if sender.send(frame).await.is_err() {
                    break;
                }
            } else if ticks % 40 == 0 {
                if sender.send("{\"type\":\"heartbeat\"}".to_string()).await.is_err() {
                    break;
                }
            }
            if jobs::job_is_terminal(&state_value) {
                break;
            }
        }
    });
    let body = axum::body::Body::from_stream(JobProgressStream { receiver });
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::CONNECTION, "keep-alive"),
            (axum::http::header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        body,
    )
        .into_response())
}

/// Transforme les trames du flux en trames SSE.
struct JobProgressStream {
    receiver: tokio::sync::mpsc::Receiver<String>,
}

impl futures_core::Stream for JobProgressStream {
    type Item = Result<axum::body::Bytes, std::io::Error>;

    fn poll_next(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.receiver.poll_recv(cx) {
            std::task::Poll::Ready(Some(frame)) => {
                std::task::Poll::Ready(Some(Ok(axum::body::Bytes::from(format!(
                    "data: {frame}\n\n"
                )))))
            }
            std::task::Poll::Ready(None) => std::task::Poll::Ready(None),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}
/// GET /api/v1/jobs/<id>
async fn job_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(job_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_user(&state, &headers)?;
    jobs::job_state(&state.db, &job_id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("Job not found"))
}

/// Outil JSON qui rend un fichier : qr-generate (corps JSON).
async fn json_qr_generate(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body = parse_json_body(&headers, &body)?;
    run_json_file_tool(state, headers, "qr-generate", body).await
}

/// Outil JSON qui rend un fichier : barcode-generate (corps JSON).
async fn json_barcode_generate(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body = parse_json_body(&headers, &body)?;
    run_json_file_tool(state, headers, "barcode-generate", body).await
}

/// Outil JSON qui rend un fichier : html-to-image (corps JSON).
async fn json_html_to_image(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body = parse_json_body(&headers, &body)?;
    run_json_file_tool(state, headers, "html-to-image", body).await
}

/// Execute un outil dont le contrat est un corps JSON et dont le resultat est
/// un fichier (QR, codes-barres) : la reponse porte l'URL de telechargement.
async fn run_json_file_tool(
    state: AppState,
    headers: HeaderMap,
    tool_id: &str,
    body: Value,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let Some(handler) = tools::handler(tool_id) else {
        return Err(ApiError::not_found(format!("Unknown tool: {tool_id}")));
    };
    let job_id = Uuid::new_v4().to_string();
    let scratch_dir = state.cfg.workspace_dir.join(&job_id);
    let _ = std::fs::create_dir_all(&scratch_dir);
    let ctx = tools::ToolContext {
        job_id: job_id.clone(),
        inputs: Vec::new(),
        settings: body.clone(),
        scratch_dir,
        base_path: state.cfg.base_path.clone(),
        report: Box::new(|_percent, _stage| {}),
    };
    let outcome = handler.run(&ctx).map_err(|err| match err.kind {
        tools::ToolErrorKind::InvalidInput => {
            if let Some(path) = err.path.as_deref() {
                ApiError::invalid_settings(Some(path), &err.message)
            } else if let Some(code) = err.code.as_deref() {
                ApiError::new(StatusCode::BAD_REQUEST, "INVALID_SETTINGS", err.message)
                    .with_code(code)
            } else {
                ApiError::bad_request(err.message)
            }
        }
        tools::ToolErrorKind::Unsupported => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "FEATURE_UNAVAILABLE",
            err.message,
        ),
        tools::ToolErrorKind::Failed => ApiError::internal(err.message),
        tools::ToolErrorKind::Unprocessable => {
            let mut error = ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "UNPROCESSABLE_ENTITY",
                err.message,
            );
            error.details = err.details;
            error
        }
    })?;
    let tools::ToolOutcome::File(output) = outcome else {
        return Err(ApiError::internal("This tool answers with a file"));
    };
    state
        .storage
        .write_job_output(&job_id, &output.filename, &output.data)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let outputs = json!([{
        "name": output.filename,
        "size": output.data.len(),
        "contentType": output.content_type,
    }]);
    let _ = jobs::create_job(
        &state.db,
        &job_id,
        Some(&user.id),
        tool_id,
        &body,
        &[],
    );
    let _ = jobs::finish_job(
        &state.db,
        &job_id,
        jobs::STATUS_COMPLETED,
        Some(&outputs),
        None,
        Some(output.data.len() as i64),
        None,
    );
    let base = &state.cfg.base_path;
    let download_url = format!(
        "{base}/api/v1/download/{job_id}/{}",
        percent_encode(&output.filename)
    );
    Ok((
        StatusCode::OK,
        Json(json!({
            "jobId": job_id,
            "downloadUrl": download_url,
            "originalSize": 0,
            "processedSize": output.data.len(),
        })),
    )
        .into_response())
}

/// Outil JSON : base64 (corps JSON, reponse JSON).
async fn json_base64(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body = parse_json_body(&headers, &body)?;
    run_json_tool(state, headers, "base64", body).await
}

/// Outil JSON : aspect-ratio-calculator (corps JSON, reponse JSON).
async fn json_aspect_ratio(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body = parse_json_body(&headers, &body)?;
    run_json_tool(state, headers, "aspect-ratio-calculator", body).await
}

/// Outil JSON : proportion-calculator (corps JSON, reponse JSON).
async fn json_proportion(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body = parse_json_body(&headers, &body)?;
    run_json_tool(state, headers, "proportion-calculator", body).await
}

/// Outil JSON : convert-case (corps JSON, reponse JSON).
async fn json_convert_case(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body = parse_json_body(&headers, &body)?;
    run_json_tool(state, headers, "convert-case", body).await
}

/// Execute un outil dont le contrat est JSON (corps JSON, reponse JSON).
async fn run_json_tool(
    state: AppState,
    headers: HeaderMap,
    tool_id: &str,
    body: Value,
) -> Result<Response, ApiError> {
    let user = require_user(&state, &headers)?;
    if !permissions::role_has(&user.role, "tools:use") {
        return Err(ApiError::forbidden("Missing permission: tools:use"));
    }
    let Some(handler) = tools::handler(tool_id) else {
        return Err(ApiError::not_found(format!("Unknown tool: {tool_id}")));
    };
    let scratch_dir = state.cfg.workspace_dir.join(format!("json-{tool_id}"));
    let ctx = ToolContext {
        job_id: Uuid::new_v4().to_string(),
        inputs: Vec::new(),
        settings: body,
        scratch_dir,
        base_path: state.cfg.base_path.clone(),
        report: Box::new(|_percent, _stage| {}),
    };
    let outcome = handler.run(&ctx).map_err(|err| match err.kind {
        tools::ToolErrorKind::InvalidInput => {
            if let Some(path) = err.path.as_deref() {
                ApiError::invalid_settings(Some(path), &err.message)
            } else if let Some(code) = err.code.as_deref() {
                ApiError::new(StatusCode::BAD_REQUEST, "BAD_REQUEST", err.message)
                    .with_code(code)
            } else {
                ApiError::bad_request(err.message)
            }
        }
        tools::ToolErrorKind::Unsupported => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "FEATURE_UNAVAILABLE",
            err.message,
        ),
        tools::ToolErrorKind::Failed => ApiError::internal(err.message),
        tools::ToolErrorKind::Unprocessable => {
            let mut error = ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "UNPROCESSABLE_ENTITY",
                err.message,
            );
            error.details = err.details;
            error
        }
    })?;
    match outcome {
        tools::ToolOutcome::Json(value) => Ok((StatusCode::OK, Json(value)).into_response()),
        tools::ToolOutcome::JsonWithFile { payload, .. } => {
            Ok((StatusCode::OK, Json(payload)).into_response())
        }
        tools::ToolOutcome::File(_) => Err(ApiError::internal(
            "This tool answers with JSON, not a file",
        )),
    }
}