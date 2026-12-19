//! Service du front statique (SPA), aligne sur l'amont
//! (apps/api/src/plugins/static.ts).
//!
//! Le build statique estoptionnel : s'il est absent, l'API fonctionne
//! seule. Quand il est present, la racine et les routes de page renvoient
//! index.html, les fichiers sont servis tels quels, et les routes `/api/`
//! inconnues repondent une erreur JSON.

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_json::json;

/// Le build statique servi.
#[derive(Clone)]
pub struct WebDist {
    root: PathBuf,
    /// Le contenu d'index.html, avec la balise base corrigee.
    index: String,
}

impl WebDist {
    /// Charge le build statique s'il existe.
    ///
    /// La balise `<base href="/"` est remplacee par le prefixe de
    /// deploiement, comme en amont.
    pub fn load(root: impl Into<PathBuf>, base_path: &str) -> Option<Self> {
        let root = root.into();
        let index_path = root.join("index.html");
        let html = std::fs::read_to_string(&index_path).ok()?;
        let prefix = if base_path.is_empty() {
            "/".to_string()
        } else {
            format!("{base_path}/")
        };
        let html = html.replace("<base href=\"/\"", &format!("<base href=\"{prefix}\""));
        Some(Self { root, index: html })
    }

    /// Le routeur qui sert le front.
    pub fn router(&self) -> Router {
        Router::new()
            .route("/", get(index_handler))
            .route("/index.html", get(index_handler))
            .fallback(static_handler)
            .with_state(self.clone())
    }

    /// Sert un fichier du build, ou index.html pour une route de page.
    fn file_response(&self, path: &str) -> Option<Response> {
        // Un chemin qui sort du repertoire est refuse.
        let relative = path.trim_start_matches('/');
        if relative.is_empty() {
            return None;
        }
        if relative.split('/').any(|part| part == ".." || part == ".") {
            return None;
        }
        let candidate = self.root.join(relative);
        if !candidate.is_file() {
            return None;
        }
        let data = std::fs::read(&candidate).ok()?;
        let content_type = mime_guess::from_path(&candidate)
            .first_raw()
            .unwrap_or("application/octet-stream")
            .to_string();
        let mut response = data.into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_str(&content_type).unwrap_or(header::HeaderValue::from_static(
                "application/octet-stream",
            )),
        );
        // Les fichiers a contenu sont servis sans cache ; les ressources
        // versionnees par leur nom peuvent etre mises en cache longtemps.
        let cache = if relative.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        if let Ok(value) = header::HeaderValue::from_str(cache) {
            response.headers_mut().insert(header::CACHE_CONTROL, value);
        }
        Some(response)
    }
}

/// La racine renvoie index.html.
async fn index_handler(State(state): State<WebDist>) -> Response {
    index_response(&state)
}

/// La reponse d'index.html.
fn index_response(state: &WebDist) -> Response {
    let mut response = state.index.clone().into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-cache"));
    response
}

/// Sert les fichiers du build ; les routes de page retombent sur index.html.
async fn static_handler(State(state): State<WebDist>, uri: Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") {
        // L enveloppe d erreur de l amont porte toujours le requestId.
        let request_id = crate::security::current_request_id()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        return (
            StatusCode::NOT_FOUND,
            axum::Json(
                json!({ "error": "Not found", "code": "NOT_FOUND", "requestId": request_id }),
            ),
        )
            .into_response();
    }
    match state.file_response(path) {
        Some(response) => response,
        None => index_response(&state),
    }
}

/// Le repertoire du build statique, tel que configure.
pub fn web_dist_dir() -> PathBuf {
    match std::env::var("WEB_DIST_DIR") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => PathBuf::from("/usr/local/share/snapotter-web"),
    }
}

/// Le build statique est-il present ?
pub fn is_available(root: &Path) -> bool {
    root.join("index.html").is_file()
}
