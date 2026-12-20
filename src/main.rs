//! Point d'entree du port Rust de SnapOtter.
//!
//! Un seul binaire remplace l'amont (Node + PostgreSQL 17 + Redis 8 +
//! sidecar Python) : la base tient dans un fichier SQLite, la file de jobs
//! vit dans le processus, et les outils appellent les memes binaires systeme.

mod api;
mod app_surface2;
mod app_surface3;
mod app_surface4;
mod app_surface;
mod auth;
mod config;
mod db;
mod errors;
mod feature_status;
mod files;
mod jobs;
mod mfa;
mod oidc;
mod permissions;
mod security;
mod settings_policy;
mod storage;
mod tools;
mod users;
mod util;
mod web;

use std::sync::Arc;

use api::AppState;
use config::Config;
use jobs::JobRunner;
use storage::Storage;
use tools::registry::Registry;

/// Retient l en-tete Allow que l amont n envoie jamais.
///
/// Axum l ajoute sur les reponses du routeur, apres les couches
/// intermediaires : seule une enveloppe posee autour du routeur peut le
/// retirer.
#[derive(Clone)]
struct SansAllow<S> {
    inner: S,
}

impl<S> tower::Service<axum::extract::Request> for SansAllow<S>
where
    S: tower::Service<axum::extract::Request, Response = axum::response::Response>
        + Clone
        + Send
        + Sync
        + 'static,
    S::Future: Send + 'static,
{
    type Response = axum::response::Response;
    type Error = S::Error;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: axum::extract::Request) -> Self::Future {
        let future = self.inner.call(request);
        Box::pin(async move {
            let mut response = future.await?;
            response.headers_mut().remove(axum::http::header::ALLOW);
            Ok(response)
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cfg = Config::from_env();

    let filter = std::env::var("RUST_LOG")
        .unwrap_or_else(|_| format!("snapotter_rs={},tower_http=info", cfg.log_level));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .with_target(false)
        .try_init();

    let _ = std::fs::create_dir_all(&cfg.data_dir);
    let _ = std::fs::create_dir_all(&cfg.files_dir);
    let _ = std::fs::create_dir_all(&cfg.workspace_dir);

    let db = db::open(&cfg.database_path)?;
    seed_defaults(&db, &cfg);

    let storage = Arc::new(Storage::new(&cfg.files_dir));
    let registry = Arc::new(Registry::load());

    let runner = Arc::new(JobRunner {
        db: db.clone(),
        storage: storage.clone(),
        scratch_root: cfg.workspace_dir.clone(),
        concurrent: cfg.concurrent_jobs,
    });
    tokio::spawn(jobs::run_worker((*runner).clone()));

    let mut oidc_settings = oidc::OidcSettings::from_env();
    if oidc_settings.cookie_secret.is_empty() {
        oidc_settings.cookie_secret = read_setting(&db, "cookie_secret").unwrap_or_default();
    }

    let state = AppState {
        cfg: cfg.clone(),
        db,
        storage,
        registry,
        runner,
        limiter: std::sync::Arc::new(security::RateLimiter::new()),
        oidc: oidc_settings,
        started_at: std::time::Instant::now(),
        log_level: std::sync::Arc::new(std::sync::Mutex::new(
            std::env::var("LOG_LEVEL").unwrap_or_else(|_| "info".to_string()),
        )),
    };
    let app = SansAllow { inner: api::router(state) };

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(
        "snapotter-rs demarre sur {} ({} outils, base {})",
        addr,
        Registry::load().len(),
        cfg.database_path.display()
    );
    axum::serve(
        listener,
        axum::ServiceExt::into_make_service_with_connect_info::<std::net::SocketAddr>(app),
    )
    .await?;
    Ok(())
}

/// Amorce les reglages comme `ensureDefaultSettings` en amont :
/// valeurs par defaut issues de l'environnement, regles de mot de passe,
/// analytique, secret de cookies et identifiant d'instance.
fn ensure_default_settings(conn: &rusqlite::Connection, cfg: &Config) {
    let now = util::now_iso();

    // Valeurs par defaut : inserees si absentes, reparees si invalides.
    let defaults = [
        ("defaultTheme", cfg.default_theme.clone()),
        ("defaultLocale", cfg.default_locale.clone()),
        ("defaultToolView", cfg.default_tool_view.clone()),
    ];
    for (key, value) in defaults {
        let existing: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                rusqlite::params![key],
                |row| row.get(0),
            )
            .ok();
        match existing {
            None => {
                let _ = conn.execute(
                    "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)",
                    rusqlite::params![key, value, now],
                );
            }
            Some(current) => {
                if !setting_value_is_valid(key, &current) {
                    let _ = conn.execute(
                        "UPDATE settings SET value = ?1, updated_at = ?2 WHERE key = ?3",
                        rusqlite::params![value, now, key],
                    );
                }
            }
        }
    }

    // Regles de mot de passe : memes defauts que la migration amont.
    for (key, value) in [
        ("passwordMinLength", "8"),
        ("passwordRequireUppercase", "true"),
        ("passwordRequireLowercase", "true"),
        ("passwordRequireDigit", "true"),
    ] {
        let _ = conn.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO NOTHING",
            rusqlite::params![key, value, now],
        );
    }

    // Analytique : la ligne n'est semee que sur une instance qui demarre
    // avec l'analytique desactivee ; le choix de l'administrateur reste.
    if !cfg.analytics {
        let _ = conn.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES ('analyticsEnabled', 'false', ?1)
             ON CONFLICT(key) DO NOTHING",
            rusqlite::params![now],
        );
    }

    // Secret de cookies : deux UUID concatenes, comme l'amont, qui ne
    // l'ecrit dans les reglages que si l'environnement n'en fournit pas.
    if cfg.cookie_secret.is_empty() {
        let _ = conn.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES ('cookie_secret', ?1, ?2)
             ON CONFLICT(key) DO NOTHING",
            rusqlite::params![format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4()), now],
        );
    }

    // Identifiant d'instance.
    let _ = conn.execute(
        "INSERT INTO settings (key, value, updated_at) VALUES ('instance_id', ?1, ?2)
         ON CONFLICT(key) DO NOTHING",
        rusqlite::params![uuid::Uuid::new_v4().to_string(), now],
    );
}

/// La valeur stockee respecte-t-elle la politique de l'amont pour cette cle ?
fn setting_value_is_valid(key: &str, value: &str) -> bool {
    match key {
        "defaultTheme" => matches!(value, "light" | "dark" | "system"),
        "defaultLocale" => config::SUPPORTED_LOCALES.contains(&value),
        "defaultToolView" => matches!(value, "sidebar" | "fullscreen"),
        _ => true,
    }
}

/// Amorcage : role admin integré et compte admin par defaut.
///
/// Le compte admin n'est cree que si DEFAULT_PASSWORD est fourni et qu'aucun
/// utilisateur n'existe : une instance deja peuplee n'est jamais reecrite.
fn seed_defaults(db: &db::Db, cfg: &Config) {
    let conn = match db.lock() {
        Ok(c) => c,
        Err(_) => return,
    };
    let _ = conn.execute(
        "INSERT OR IGNORE INTO roles (id, name, description, permissions, is_builtin, created_at, updated_at)
         VALUES ('role-admin', 'admin', 'Administrateur', ?1, 1, ?2, ?2)",
        rusqlite::params![
            serde_json::to_string(&permissions::permissions_for_role("admin")).unwrap_or_default(),
            util::now_iso()
        ],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO roles (id, name, description, permissions, is_builtin, created_at, updated_at)
         VALUES ('role-user', 'user', 'Utilisateur', ?1, 1, ?2, ?2)",
        rusqlite::params![
            serde_json::to_string(&permissions::permissions_for_role("user")).unwrap_or_default(),
            util::now_iso()
        ],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO roles (id, name, description, permissions, is_builtin, created_at, updated_at)
         VALUES ('role-editor', 'editor', 'Editeur', ?1, 1, ?2, ?2)",
        rusqlite::params![
            serde_json::to_string(&permissions::permissions_for_role("editor")).unwrap_or_default(),
            util::now_iso()
        ],
    );
    let _ = conn.execute(
        "INSERT OR IGNORE INTO teams (id, name, created_at) VALUES ('default-team-00000000', 'Default', ?1)",
        rusqlite::params![util::now_iso()],
    );

    ensure_default_settings(&conn, cfg);

    let users: i64 = conn
        .query_row("SELECT count(*) FROM users", [], |row| row.get(0))
        .unwrap_or(0);
    if users > 0 {
        return;
    }
    let Some(password) = cfg.default_password.as_ref() else {
        tracing::warn!("aucun utilisateur et DEFAULT_PASSWORD absent : instance vide");
        return;
    };
    let hash = match auth::hash_password(password) {
        Ok(hash) => hash,
        Err(err) => {
            tracing::error!("hachage du mot de passe impossible : {err}");
            return;
        }
    };
    let id = uuid::Uuid::new_v4().to_string();
    let now = util::now_iso();
    let result = conn.execute(
        "INSERT INTO users (id, username, password_hash, role, team, must_change_password,
                            auth_provider, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'admin', 'default-team-00000000', ?4, 'local', ?5, ?5)",
        rusqlite::params![
            id,
            cfg.default_username,
            hash,
            i64::from(!cfg.skip_must_change_password),
            now
        ],
    );
    match result {
        Ok(_) => tracing::info!("compte admin cree (username {})", cfg.default_username),
        Err(err) => tracing::error!("creation du compte admin impossible : {err}"),
    }
}

/// Lit un reglage stocke dans la base.
fn read_setting(db: &db::Db, key: &str) -> Option<String> {
    let conn = db.lock().ok()?;
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        rusqlite::params![key],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

#[cfg(test)]
mod auth_test;
