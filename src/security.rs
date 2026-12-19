//! En-tetes de securite et limite de debit, alignes sur l'amont.
//!
//! L'amont (Fastify) pose sur toutes les reponses les en-tetes de
//! securite de `apps/api/src/index.ts` et de `apps/api/src/lib/csp.ts`, et
//! compte les requetes `/api/` avec @fastify/rate-limit.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderValue};
use axum::response::Response;

/// Origines analytics et de collecte d'erreurs autorisees par la CSP.
const POSTHOG_ORIGINS: [&str; 2] = [
    "https://us.i.posthog.com",
    "https://us-assets.i.posthog.com",
];
const SENTRY_ORIGINS: [&str; 1] = ["https://*.ingest.us.sentry.io"];

/// Fenetre de la limite de debit, comme l'amont ("1 minute").
const WINDOW: Duration = Duration::from_secs(60);

/// Plafond utilise quand la limite est desactivee (0), comme l'amont.
pub const UNLIMITED_MAX: u32 = 50_000;

tokio::task_local! {
    /// Identifiant de la requete en cours : il alimente l'en-tete
    /// x-request-id et le corps des erreurs, comme en amont.
    pub static REQUEST_ID: String;
}

/// L'identifiant de la requete en cours, quand la requete passe par la
/// couche de securite.
pub fn current_request_id() -> Option<String> {
    REQUEST_ID.try_with(|id| id.clone()).ok()
}

/// La CSP de l'amont (apps/api/src/lib/csp.ts).
pub fn content_security_policy(is_docs: bool) -> String {
    let connect_src = [
        "'self'".to_string(),
        "blob:".to_string(),
        "data:".to_string(),
        POSTHOG_ORIGINS[0].to_string(),
        POSTHOG_ORIGINS[1].to_string(),
        SENTRY_ORIGINS[0].to_string(),
    ]
    .join(" ");
    let font_src = "'self' data:";
    let script_src = if is_docs {
        "'self' 'unsafe-inline' https://us-assets.i.posthog.com"
    } else {
        "'self' https://us-assets.i.posthog.com"
    };
    if is_docs {
        return format!(
            "default-src 'self'; script-src {script_src}; style-src 'self' 'unsafe-inline'; \
img-src 'self' blob: data:; media-src 'self' blob:; connect-src {connect_src}; \
font-src {font_src}; object-src 'none'; base-uri 'self'; form-action 'self'"
        );
    }
    format!(
        "default-src 'self'; script-src {script_src}; style-src 'self' 'unsafe-inline'; \
img-src 'self' blob: data:; media-src 'self' blob:; connect-src {connect_src}; \
font-src {font_src}; object-src 'none'; frame-ancestors 'none'; base-uri 'self'; \
form-action 'self'"
    )
}

/// Pose les en-tetes de securite de l'amont sur une reponse.
pub fn apply_security_headers(response: &mut Response, request_id: &str, is_docs: bool) {
    let headers = response.headers_mut();
    insert(headers, "x-request-id", request_id);
    insert(headers, "x-content-type-options", "nosniff");
    insert(headers, "x-frame-options", "DENY");
    insert(headers, "x-xss-protection", "0");
    insert(headers, "referrer-policy", "strict-origin-when-cross-origin");
    insert(
        headers,
        "permissions-policy",
        "camera=(), microphone=(), geolocation=()",
    );
    insert(
        headers,
        "strict-transport-security",
        "max-age=31536000; includeSubDomains",
    );
    insert(
        headers,
        "content-security-policy",
        &content_security_policy(is_docs),
    );
}

fn insert(headers: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(axum::http::HeaderName::from_static(name), value);
    }
}

/// L'etat de la limite de debit pour une reponse.
#[derive(Debug, Clone, Copy)]
pub struct RateStatus {
    pub limit: u32,
    pub remaining: u32,
    /// Secondes avant le renouvellement de la fenetre.
    pub reset: u64,
}

/// Limite de debit par adresse IP, comme @fastify/rate-limit.
#[derive(Debug)]
pub struct RateLimiter {
    buckets: Mutex<HashMap<String, (Instant, u32, u32)>>,
}

impl RateLimiter {
    /// Le limiteur ; chaque route fournit son propre plafond et sa fenetre.
    pub fn new() -> Self {
        Self {
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Compte une requete et renvoie l etat de la limite, ou None quand la
    /// limite est atteinte.
    ///
    /// Chaque route a son propre plafond et sa propre fenetre : l amont
    /// declare ces limites route par route.
    pub fn check(&self, key: &str, max: u32, window: Duration) -> Option<RateStatus> {
        let mut buckets = match self.buckets.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let now = Instant::now();
        // Les fenetres expirees sont retirees : la table ne grossit pas.
        buckets.retain(|_, (started, _, _)| now.duration_since(*started) < window);
        let bucket_key = format!("{key}|{max}|{}", window.as_secs());
        let entry = buckets.entry(bucket_key).or_insert((now, max, 0u32));
        if now.duration_since(entry.0) >= window {
            entry.0 = now;
            entry.2 = 0;
        }
        entry.2 += 1;
        let count = entry.2;
        let reset = window
            .as_secs()
            .saturating_sub(now.duration_since(entry.0).as_secs())
            .max(1);
        if count > max {
            return None;
        }
        Some(RateStatus {
            limit: max,
            remaining: max - count,
            reset,
        })
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}
