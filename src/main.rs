//! Point d'entree du port Rust de SnapOtter.
//!
//! Un seul binaire remplace l'amont (Node + PostgreSQL 17 + Redis 8 +
//! sidecar Python) : la base tient dans un fichier SQLite, la file de jobs
//! vit dans le processus, et les outils appellent les memes binaires systeme.

mod api;
mod auth;
mod config;
mod db;
mod jobs;
mod permissions;
mod storage;
mod tools;
mod util;

use std::sync::Arc;

use api::AppState;
use config::Config;
use jobs::JobRunner;
use storage::Storage;
use tools::registry::Registry;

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

    let state = AppState {
        cfg: cfg.clone(),
        db,
        storage,
        registry,
        runner,
    };
    let app = api::router(state);

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(
        "snapotter-rs demarre sur {} ({} outils, base {})",
        addr,
        Registry::load().len(),
        cfg.database_path.display()
    );
    axum::serve(listener, app).await?;
    Ok(())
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
        "INSERT OR IGNORE INTO teams (id, name, created_at) VALUES ('default-team-00000000', 'Default', ?1)",
        rusqlite::params![util::now_iso()],
    );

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

#[cfg(test)]
mod auth_test;
