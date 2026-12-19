//! Base SQLite : schema, migrations et acces.
//!
//! L'amont stocke dans PostgreSQL 17 (JSONB, enum, timestamptz) et pilote les
//! jobs avec Redis/BullMQ. Le port Rust tient dans un seul fichier SQLite en
//! mode WAL : le schema ci-dessous reprend table par table le schema de
//! production releve sur l'instance en service (pg_dump du 19/12/2026),
//! PostgreSQL vers SQLite.

use rusqlite::Connection;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Connexion SQLite partagee. SQLite serialise les ecritures de toute facon ;
/// on serialise l'acces Rust pour eviter les "database is locked" en WAL.
pub type Db = Arc<Mutex<Connection>>;

/// Schema de reference, version 1.
///
/// L'ID de migration est stocke dans schema_migrations : le demarrage applique
/// les migrations manquantes dans l'ordre, une transaction par migration.
const MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_initial",
        r#"
CREATE TABLE users (
    id                  TEXT PRIMARY KEY,
    username            TEXT NOT NULL UNIQUE,
    password_hash       TEXT,
    role                TEXT NOT NULL DEFAULT 'user',
    team                TEXT NOT NULL DEFAULT 'default-team-00000000',
    must_change_password INTEGER NOT NULL DEFAULT 1,
    auth_provider       TEXT NOT NULL DEFAULT 'local',
    external_id         TEXT,
    email               TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    legal_hold          INTEGER NOT NULL DEFAULT 0,
    storage_used        INTEGER NOT NULL DEFAULT 0,
    storage_quota       INTEGER,
    totp_secret         TEXT,
    totp_enabled        INTEGER NOT NULL DEFAULT 0,
    recovery_codes_hash TEXT,
    scim_external_id    TEXT
);
CREATE UNIQUE INDEX users_auth_provider_external_id_unique
    ON users (auth_provider, external_id) WHERE external_id IS NOT NULL;
CREATE UNIQUE INDEX users_scim_external_id_unique
    ON users (scim_external_id) WHERE scim_external_id IS NOT NULL;

CREATE TABLE sessions (
    id            TEXT PRIMARY KEY,
    user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at    TEXT NOT NULL,
    id_token      TEXT,
    created_at    TEXT NOT NULL,
    last_activity TEXT
);
CREATE INDEX sessions_user_id_idx ON sessions (user_id);

CREATE TABLE api_keys (
    id         TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    key_hash   TEXT NOT NULL,
    key_prefix TEXT,
    name       TEXT NOT NULL DEFAULT 'Default API Key',
    permissions TEXT,
    created_at TEXT NOT NULL,
    last_used_at TEXT,
    expires_at TEXT
);
CREATE INDEX api_keys_key_prefix_idx ON api_keys (key_prefix);
CREATE INDEX api_keys_user_id_idx ON api_keys (user_id);

CREATE TABLE roles (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL UNIQUE,
    description   TEXT NOT NULL DEFAULT '',
    permissions   TEXT NOT NULL,
    is_builtin    INTEGER NOT NULL DEFAULT 0,
    created_by    TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL,
    tool_permissions TEXT
);

CREATE TABLE teams (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    legal_hold      INTEGER NOT NULL DEFAULT 0,
    storage_quota   INTEGER,
    retention_hours INTEGER
);
CREATE UNIQUE INDEX teams_name_lower_unique ON teams (lower(name));

CREATE TABLE settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE user_preferences (
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    key        TEXT NOT NULL,
    value      TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (user_id, key)
);

CREATE TABLE user_files (
    id            TEXT PRIMARY KEY,
    user_id       TEXT REFERENCES users(id) ON DELETE CASCADE,
    original_name TEXT NOT NULL,
    stored_name   TEXT NOT NULL,
    mime_type     TEXT NOT NULL,
    size          INTEGER NOT NULL,
    width         INTEGER,
    height        INTEGER,
    version       INTEGER NOT NULL DEFAULT 1,
    parent_id     TEXT,
    tool_chain    TEXT,
    created_at    TEXT NOT NULL
);
CREATE INDEX user_files_user_id_idx ON user_files (user_id);

CREATE TABLE jobs (
    id           TEXT PRIMARY KEY,
    type         TEXT NOT NULL,
    status       TEXT NOT NULL DEFAULT 'queued',
    settings     TEXT,
    created_at   TEXT NOT NULL,
    completed_at TEXT,
    user_id      TEXT REFERENCES users(id) ON DELETE SET NULL,
    tool_id      TEXT,
    pool         TEXT,
    attempts     INTEGER NOT NULL DEFAULT 0,
    input_refs   TEXT,
    output_refs  TEXT,
    bytes_in     INTEGER,
    bytes_out    INTEGER,
    duration_ms  INTEGER,
    started_at   TEXT,
    error        TEXT,
    progress     TEXT,
    delete_after TEXT
);
CREATE INDEX jobs_status_idx ON jobs (status);
CREATE INDEX jobs_created_at_idx ON jobs (created_at);
CREATE INDEX jobs_user_id_idx ON jobs (user_id);

CREATE TABLE pipelines (
    id          TEXT PRIMARY KEY,
    user_id     TEXT REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    description TEXT,
    steps       TEXT NOT NULL,
    created_at  TEXT NOT NULL
);

CREATE TABLE audit_log (
    id             TEXT PRIMARY KEY,
    actor_id       TEXT REFERENCES users(id) ON DELETE SET NULL,
    actor_username TEXT NOT NULL,
    action         TEXT NOT NULL,
    target_type    TEXT,
    target_id      TEXT,
    details        TEXT,
    ip_address     TEXT,
    created_at     TEXT NOT NULL,
    integrity      TEXT,
    request_id     TEXT
);
CREATE INDEX audit_log_action_idx ON audit_log (action);
CREATE INDEX audit_log_actor_id_idx ON audit_log (actor_id);
CREATE INDEX audit_log_created_at_idx ON audit_log (created_at);
"#,
    ),
];

/// Ouvre la base, applique le schema et renvoie la connexion partagee.
pub fn open(path: &Path) -> rusqlite::Result<Db> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = Connection::open(path)?;
    // WAL : lectures concurrentes pendant l'ecriture d'un job, et le fichier
    // survit a un kill -9 sans corruption.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    migrate(&conn)?;
    Ok(Arc::new(Mutex::new(conn)))
}

/// Applique les migrations manquantes.
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            id         TEXT PRIMARY KEY,
            applied_at TEXT NOT NULL DEFAULT (datetime('now'))
        );",
    )?;
    for (id, sql) in MIGRATIONS {
        let applied: i64 = conn.query_row(
            "SELECT count(*) FROM schema_migrations WHERE id = ?1",
            [id],
            |row| row.get(0),
        )?;
        if applied > 0 {
            continue;
        }
        conn.execute_batch("BEGIN")?;
        match conn.execute_batch(sql) {
            Ok(()) => {
                conn.execute("INSERT INTO schema_migrations (id) VALUES (?1);", [id])?;
                conn.execute_batch("COMMIT")?;
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(err);
            }
        }
    }
    Ok(())
}
