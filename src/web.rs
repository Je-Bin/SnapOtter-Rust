//! Service du front statique (SPA), aligne sur l'amont
//! (apps/api/src/plugins/static.ts).
//!
//! Le build statique est optionnel : s'il est absent, l'API fonctionne
//! seule. Quand il est present, la racine et les routes de page renvoient
//! index.html, les fichiers sont servis tels quels, les chemins d'asset
//! manquants repondent 404, et les routes `/api/` inconnues repondent une
//! erreur JSON.

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::json;

use crate::db::Db;

/// Ce que le service du front doit savoir de l'authentification.
///
/// `force_login` renvoie le visiteur vers le fournisseur d'identite quand
/// aucune session n'est ouverte : le compte du fournisseur est alors le
/// seul compte de l'application, sans second ecran de connexion.
#[derive(Clone)]
pub struct WebAuth {
    pub force_login: bool,
    pub oidc_enabled: bool,
    pub db: Db,
}

/// Le build statique servi.
#[derive(Clone)]
pub struct WebDist {
    root: PathBuf,
    /// Le contenu d'index.html, avec la balise base corrigee.
    index: String,
    /// Prefixe de deploiement, vide a la racine.
    base_path: String,
    auth: WebAuth,
}

impl WebDist {
    /// Charge le build statique s'il existe.
    ///
    /// La balise `<base href="/"` est remplacee par le prefixe de
    /// deploiement, comme en amont.
    pub fn load(root: impl Into<PathBuf>, base_path: &str, auth: WebAuth) -> Option<Self> {
        let root = root.into();
        let index_path = root.join("index.html");
        let html = std::fs::read_to_string(&index_path).ok()?;
        let prefix = if base_path.is_empty() {
            "/".to_string()
        } else {
            format!("{base_path}/")
        };
        let html = html.replace("<base href=\"/\"", &format!("<base href=\"{prefix}\""));
        Some(Self {
            root,
            index: html,
            base_path: base_path.to_string(),
            auth,
        })
    }

    /// Le routeur qui sert le front.
    pub fn router(&self) -> Router {
        Router::new()
            .route("/", get(index_handler).post(post_root_redirect))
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

    /// Le visiteur doit-il passer par le fournisseur d'identite ?
    ///
    /// La page de connexion reste atteignable : elle porte le formulaire
    /// local, qui sert de repli quand le fournisseur ne repond pas.
    fn must_login(&self, headers: &HeaderMap, path: &str) -> bool {
        if !self.auth.force_login || !self.auth.oidc_enabled {
            return false;
        }
        if path == "/login" {
            return false;
        }
        let Some(token) = crate::api::session_token(headers) else {
            return true;
        };
        crate::auth::user_for_session(&self.auth.db, &token).is_none()
    }
}

/// La racine renvoie index.html.
async fn index_handler(State(state): State<WebDist>, headers: HeaderMap) -> Response {
    if state.must_login(&headers, "/") {
        return login_redirect(&state, "/");
    }
    index_response(&state)
}

/// POST sur la racine : le formulaire de changement de mot de passe est
/// envoye a la racine de l'application, qui le renvoie vers la page.
async fn post_root_redirect(State(state): State<WebDist>) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    if let Ok(value) = header::HeaderValue::from_str(&format!("{}/", state.base_path)) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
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
async fn static_handler(
    State(state): State<WebDist>,
    uri: Uri,
    headers: HeaderMap,
    method: Method,
) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") {
        // L enveloppe d erreur de l'amont porte toujours le requestId.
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
    if let Some(response) = state.file_response(path) {
        return response;
    }
    // Seule une navigation de navigateur veut la coquille : un module
    // manquant repond par une erreur, sinon le navigateur tente de
    // l'executer et complainne ; une reponse HTML a un POST casse le
    // lecture du JSON.
    if method != Method::GET && method != Method::HEAD {
        return not_found_text();
    }
    if is_asset_path(path) {
        return not_found_text();
    }
    if state.must_login(&headers, path) {
        let target = uri
            .path_and_query()
            .map(|value| value.as_str().to_string())
            .unwrap_or_else(|| "/".to_string());
        return login_redirect(&state, &target);
    }
    index_response(&state)
}

/// Un chemin d'asset : ce ne sont pas des liens de page.
fn is_asset_path(path: &str) -> bool {
    if path.starts_with("/assets/") || path.starts_with("/pdfjs/") {
        return true;
    }
    let Some((_, extension)) = path.rsplit_once('.') else {
        return false;
    };
    if extension.contains('/') {
        return false;
    }
    matches!(extension, "js" | "mjs" | "css" | "map" | "wasm")
}

/// La reponse 404 en texte, comme l'amont.
fn not_found_text() -> Response {
    let mut response = "Not found".into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

/// Renvoie le visiteur vers le fournisseur d'identite, en gardant le chemin
/// demande pour le rendre apres la connexion.
fn login_redirect(state: &WebDist, target: &str) -> Response {
    let encoded = utf8_percent_encode(target, NON_ALPHANUMERIC).to_string();
    let location = format!(
        "{}/api/auth/oidc/login?return_to={encoded}",
        state.base_path
    );
    let mut response = StatusCode::FOUND.into_response();
    if let Ok(value) = header::HeaderValue::from_str(&location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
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
