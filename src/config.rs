//! Configuration runtime, alignee sur les noms de variables de l'amont.
//!
//! Les noms d'environnement sont volontairement les memes que ceux de
//! SnapOtter (Fastify) : un basculement de conteneur ne doit pas demander
//! de reecrire le compose ni les documentations.

use std::env;
use std::path::PathBuf;

/// Langues supportees par l'amont (packages/shared/src/i18n/index.ts).
pub const SUPPORTED_LOCALES: [&str; 21] = [
    "en", "zh-CN", "zh-TW", "ja", "ko", "es", "fr", "it", "pt-BR", "de", "nl", "sv", "ru", "pl", "uk",
    "ar", "tr", "hi", "vi", "id", "th",
];

/// Configuration effective du serveur, lue au demarrage.
#[derive(Clone, Debug)]
pub struct Config {
    pub host: String,
    pub port: u16,
    /// Prefixe d'URL de l'application ("/" par defaut), comme en amont.
    pub base_path: String,
    pub data_dir: PathBuf,
    pub database_path: PathBuf,
    pub files_dir: PathBuf,
    pub workspace_dir: PathBuf,
    pub auth_enabled: bool,
    pub default_username: String,
    pub default_password: Option<String>,
    pub skip_must_change_password: bool,
    /// Nombre maximum de comptes ; 0 signifie aucune limite.
    pub max_users: i64,
    pub session_duration_hours: i64,
    pub concurrent_jobs: usize,
    pub max_upload_size_mb: u64,
    pub max_workspace_size_gb: u64,
    pub file_max_age_hours: u64,
    pub default_locale: String,
    pub default_theme: String,
    /// Vue par defaut des outils : "sidebar" ou "fullscreen".
    pub default_tool_view: String,
    pub telemetry: bool,
    /// "on" ou "off" : l'amont ne seme "analyticsEnabled" que si "off".
    pub analytics: bool,
    /// Secret de signature des cookies ; s'il est absent, il est lu dans
    /// les reglages (comme l'amont).
    pub cookie_secret: String,
    pub log_level: String,
    /// Requetes /api/ par minute et par adresse IP ; 0 signifie illimite.
    pub rate_limit_per_min: u32,
    /// Tentatives de connexion par minute et par adresse IP ; 0 signifie
    /// illimite (30 dans l image amont).
    pub login_attempt_limit: u32,
}

fn env_string(key: &str, fallback: &str) -> String {
    env::var(key).unwrap_or_else(|_| fallback.to_string())
}

fn env_bool(key: &str, fallback: bool) -> bool {
    match env::var(key) {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => fallback,
    }
}

/// Valeur d'environnement contrainte a une liste : hors liste, on retombe
/// sur la valeur par defaut de l'amont.
fn env_enum(key: &str, allowed: &[&str], fallback: &str) -> String {
    let raw = env::var(key).unwrap_or_default();
    let trimmed = raw.trim();
    if allowed.contains(&trimmed) {
        trimmed.to_string()
    } else {
        fallback.to_string()
    }
}

fn env_number<T: std::str::FromStr>(key: &str, fallback: T) -> T {
    env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<T>().ok())
        .unwrap_or(fallback)
}

/// Normalise un prefixe de base : "" ou "/prefix" (sans slash final).
fn normalize_base_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return String::new();
    }
    let with_leading = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    with_leading.trim_end_matches('/').to_string()
}

impl Config {
    /// Lit la configuration depuis l'environnement.
    pub fn from_env() -> Self {
        let data_dir = PathBuf::from(env_string("DATA_DIR", "/data"));
        let database_path = match env::var("DATABASE_PATH") {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
            _ => data_dir.join("snapotter.db"),
        };
        let files_dir = match env::var("FILES_STORAGE_PATH") {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
            _ => data_dir.join("files"),
        };
        let workspace_dir = match env::var("WORKSPACE_DIR") {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
            _ => data_dir.join("workspace"),
        };

        Self {
            host: env_string("HOST", "0.0.0.0"),
            port: env_number("PORT", 1349),
            base_path: normalize_base_path(&env_string("BASE_PATH", "")),
            data_dir,
            database_path,
            files_dir,
            workspace_dir,
            auth_enabled: env_bool("AUTH_ENABLED", true),
            default_username: env_string("DEFAULT_USERNAME", "admin"),
            default_password: env::var("DEFAULT_PASSWORD").ok().filter(|v| !v.is_empty()),
            skip_must_change_password: env_bool("SKIP_MUST_CHANGE_PASSWORD", false),
            max_users: env_number("MAX_USERS", 0),
            session_duration_hours: env_number("SESSION_DURATION_HOURS", 24),
            concurrent_jobs: env_number("CONCURRENT_JOBS", 2).max(1),
            max_upload_size_mb: env_number("MAX_UPLOAD_SIZE_MB", 1024),
            max_workspace_size_gb: env_number("MAX_WORKSPACE_SIZE_GB", 5),
            file_max_age_hours: env_number("FILE_MAX_AGE_HOURS", 24),
            default_locale: env_enum("DEFAULT_LOCALE", &SUPPORTED_LOCALES, "en"),
            default_theme: env_enum("DEFAULT_THEME", &["light", "dark", "system"], "light"),
            default_tool_view: env_enum("DEFAULT_TOOL_VIEW", &["sidebar", "fullscreen"], "sidebar"),
            telemetry: env_bool("SNAPOTTER_TELEMETRY", false),
            analytics: env_string("SNAPOTTER_ANALYTICS_DEFAULT", "on").trim() != "off",
            cookie_secret: env_string("COOKIE_SECRET", ""),
            log_level: env_string("LOG_LEVEL", "info"),
            rate_limit_per_min: env_number("RATE_LIMIT_PER_MIN", 1000),
            login_attempt_limit: env_number("LOGIN_ATTEMPT_LIMIT", 30),
        }
    }

    /// Prefixe complet d'une route API, base comprise.
    pub fn api_path(&self, suffix: &str) -> String {
        format!("{}{}", self.base_path, suffix)
    }

    /// Duree de vie d'une session, en secondes.
    pub fn session_duration_secs(&self) -> i64 {
        self.session_duration_hours.saturating_mul(3600)
    }
}
