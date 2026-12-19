//! Politique des reglages d'instance, alignee sur l'amont
//! (apps/api/src/lib/settings-policy.ts).
//!
//! Chaque cle possede une politique fermee : une autorite de lecture et
//! d'ecriture, un eventuel masquage de la valeur, et un schema de
//! validation. Une cle absente du registre n'est jamais exposee.

use serde_json::{json, Value};

use crate::config::SUPPORTED_LOCALES;

/// Autorite de lecture ou d'ecriture d'un reglage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authority {
    /// Permission ordinaire ("settings:read", "security:manage", ...).
    Permission(&'static str),
    /// Reserve a l'administrateur complet.
    FullAdmin,
    /// Personne : reglage en lecture seule.
    None,
}

/// Schema de validation d'un reglage.
#[derive(Debug, Clone, Copy)]
pub enum Schema {
    Boolean,
    Integer { min: i64, max: i64 },
    FiniteNumber { min_exclusive: f64 },
    Enum(&'static [&'static str]),
    Locale,
    Timestamp,
    BreakGlassUsername,
    BoundedSecret,
    DisabledTools,
}

/// Politique d'un reglage.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub read: Authority,
    pub write: Authority,
    /// La valeur lisible est remplacee par le masque.
    pub redacted: bool,
    /// La valeur est chiffree au repos.
    pub encrypted: bool,
    /// Cle de stockage reelle, quand elle differe de la cle demandee.
    pub storage_key: Option<&'static str>,
    /// Schema de validation de la valeur.
    pub schema: Option<Schema>,
}

const fn general(schema: Schema) -> Policy {
    Policy {
        read: Authority::Permission("settings:read"),
        write: Authority::Permission("settings:write"),
        redacted: false,
        encrypted: false,
        storage_key: None,
        schema: Some(schema),
    }
}

const fn security(schema: Schema) -> Policy {
    Policy {
        read: Authority::Permission("security:manage"),
        write: Authority::Permission("security:manage"),
        redacted: false,
        encrypted: false,
        storage_key: None,
        schema: Some(schema),
    }
}

const fn security_stored(schema: Schema, storage_key: &'static str) -> Policy {
    Policy {
        read: Authority::Permission("security:manage"),
        write: Authority::Permission("security:manage"),
        redacted: false,
        encrypted: false,
        storage_key: Some(storage_key),
        schema: Some(schema),
    }
}

const fn compliance(schema: Schema) -> Policy {
    Policy {
        read: Authority::Permission("compliance:manage"),
        write: Authority::Permission("compliance:manage"),
        redacted: false,
        encrypted: false,
        storage_key: None,
        schema: Some(schema),
    }
}

const fn full_admin_secret(schema: Schema) -> Policy {
    Policy {
        read: Authority::FullAdmin,
        write: Authority::FullAdmin,
        redacted: true,
        encrypted: true,
        storage_key: None,
        schema: Some(schema),
    }
}

const fn readonly(redacted: bool, encrypted: bool) -> Policy {
    Policy {
        read: Authority::FullAdmin,
        write: Authority::None,
        redacted,
        encrypted,
        storage_key: None,
        schema: None,
    }
}

/// Registre ferme des reglages connus de l'amont.
pub static POLICIES: &[(&str, Policy)] = &[
    ("defaultTheme", general(Schema::Enum(&["light", "dark", "system"]))),
    ("defaultLocale", general(Schema::Locale)),
    ("defaultToolView", general(Schema::Enum(&["sidebar", "fullscreen"]))),
    ("fileUploadLimitMb", general(Schema::FiniteNumber { min_exclusive: 0.0 })),
    ("tempFileMaxAgeHours", general(Schema::FiniteNumber { min_exclusive: 0.0 })),
    ("startupCleanup", general(Schema::Boolean)),
    ("analyticsEnabled", general(Schema::Boolean)),
    ("jobsRetentionDays", general(Schema::Integer { min: 0, max: i64::MAX })),
    ("disabledTools", general(Schema::DisabledTools)),
    ("enableExperimentalTools", general(Schema::Boolean)),
    ("rateLimitPerUser", general(Schema::Integer { min: 0, max: i64::MAX })),
    (
        "maxConcurrentJobsPerUser",
        general(Schema::Integer { min: 0, max: i64::MAX }),
    ),
    ("feedback.install.submittedAt", general(Schema::Timestamp)),
    ("feedback.install.snoozedUntil", general(Schema::Timestamp)),
    ("feedback.install.dismissedAt", general(Schema::Timestamp)),
    ("onboarding.usageSurvey.answeredAt", general(Schema::Timestamp)),
    ("onboarding.usageSurvey.dismissedAt", general(Schema::Timestamp)),
    ("sqlite_import.dismissedAt", general(Schema::Timestamp)),
    ("loginAttemptLimit", security(Schema::Integer { min: 1, max: i64::MAX })),
    (
        "loginThrottleMaxFailures",
        security(Schema::Integer { min: 0, max: i64::MAX }),
    ),
    (
        "loginThrottleWindowSeconds",
        security(Schema::Integer { min: 1, max: i64::MAX }),
    ),
    (
        "sessionIdleTimeoutMinutes",
        security(Schema::Integer { min: 0, max: i64::MAX }),
    ),
    (
        "maxSessionsPerUser",
        security(Schema::Integer { min: 0, max: i64::MAX }),
    ),
    (
        "mfaPolicy",
        security(Schema::Enum(&["optional", "admins_only", "required"])),
    ),
    ("ssoEnforcement", security(Schema::Boolean)),
    ("ssoBreakGlassUsername", security(Schema::BreakGlassUsername)),
    ("passwordMinLength", security(Schema::Integer { min: 1, max: 128 })),
    ("passwordRequireUppercase", security(Schema::Boolean)),
    ("passwordRequireLowercase", security(Schema::Boolean)),
    ("passwordRequireDigit", security(Schema::Boolean)),
    (
        "passwordRequireNumber",
        security_stored(Schema::Boolean, "passwordRequireDigit"),
    ),
    ("passwordRequireSpecial", security(Schema::Boolean)),
    (
        "auditRetentionDays",
        compliance(Schema::Integer { min: 0, max: i64::MAX }),
    ),
    (
        "auditArchiveMonths",
        compliance(Schema::Integer { min: 0, max: i64::MAX }),
    ),
    ("auditToolOperations", compliance(Schema::Boolean)),
    ("tamperResistantAudit", compliance(Schema::Boolean)),
    ("oidc_client_secret", full_admin_secret(Schema::BoundedSecret)),
    ("saml_idp_certificate", full_admin_secret(Schema::BoundedSecret)),
    ("siem_webhook_auth", full_admin_secret(Schema::BoundedSecret)),
    ("cookie_secret", readonly(true, true)),
    ("instance_id", readonly(false, false)),
    ("sqlite_import", readonly(false, false)),
    ("onboarding.firstProcessedAt", readonly(false, false)),
    ("scim_token_hash", readonly(true, true)),
    ("siem_config", readonly(true, false)),
    ("webhook_destinations", readonly(true, false)),
    ("ipAllowlist", readonly(false, false)),
    ("backup_last_completed", readonly(false, false)),
    ("audit_archival_state", readonly(false, false)),
    ("siem_last_forwarded_at", readonly(false, false)),
    ("siem_consecutive_failures", readonly(false, false)),
];

/// Politique d'une cle, ou None si la cle n'est pas enregistree.
pub fn policy_for(key: &str) -> Option<&'static Policy> {
    POLICIES
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, policy)| policy)
}

/// L'autorite donne-t-elle acces ?
pub fn has_authority(authority: Authority, permissions: &[String], full_admin: bool) -> bool {
    match authority {
        Authority::None => false,
        Authority::FullAdmin => full_admin,
        Authority::Permission(name) => permissions.iter().any(|held| held == name),
    }
}

/// Resultat de la preparation d'une valeur d'ecriture.
pub enum Prepared {
    /// Valeur acceptee, avec la cle de stockage reelle.
    Ok { key: String, value: String },
    /// Cle inconnue du registre.
    Unknown { key: String },
    /// Valeur refusee par le schema.
    Invalid { key: String, details: Vec<Value> },
}

/// Valide une valeur contre le schema de sa cle.
pub fn prepare(key: &str, value: &Value) -> Prepared {
    let Some(policy) = policy_for(key) else {
        return Prepared::Unknown {
            key: key.to_string(),
        };
    };
    let storage_key = policy.storage_key.unwrap_or(key).to_string();
    let Some(schema) = policy.schema else {
        let serialized = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        return Prepared::Ok {
            key: storage_key,
            value: serialized,
        };
    };
    match validate(schema, value) {
        Ok(text) => Prepared::Ok {
            key: storage_key,
            value: text,
        },
        Err(details) => Prepared::Invalid {
            key: key.to_string(),
            details,
        },
    }
}

/// Erreur de validation, au format zod (code, chemin, message).
fn issue(code: &str, key: &str, message: String) -> Value {
    json!({ "code": code, "path": [key], "message": message })
}

/// Valide une valeur contre un schema.
fn validate(schema: Schema, value: &Value) -> Result<String, Vec<Value>> {
    match schema {
        Schema::Boolean => match value {
            Value::Bool(flag) => Ok(flag.to_string()),
            Value::String(text) if text == "true" || text == "false" => Ok(text.clone()),
            _ => Err(vec![issue(
                "invalid_type",
                "",
                "Invalid input: expected boolean".to_string(),
            )]),
        },
        Schema::Integer { min, max } => {
            let number = match value {
                Value::Number(number) => number.as_f64(),
                Value::String(text) => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        return Err(vec![issue(
                            "too_small",
                            "",
                            "Must not be empty".to_string(),
                        )]);
                    }
                    trimmed.parse::<f64>().ok()
                }
                _ => None,
            };
            let Some(number) = number else {
                return Err(vec![issue(
                    "invalid_type",
                    "",
                    "Expected number, received string".to_string(),
                )]);
            };
            if number.fract() != 0.0 || !number.is_finite() {
                return Err(vec![issue(
                    "invalid_type",
                    "",
                    "Must be an integer".to_string(),
                )]);
            }
            if number < min as f64 {
                return Err(vec![issue(
                    "too_small",
                    "",
                    format!("Must be at least {min}"),
                )]);
            }
            if number > max as f64 {
                return Err(vec![issue(
                    "too_big",
                    "",
                    format!("Must be at most {max}"),
                )]);
            }
            Ok(format!("{}", number as i64))
        }
        Schema::FiniteNumber { min_exclusive } => {
            let number = match value {
                Value::Number(number) => number.as_f64(),
                Value::String(text) => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        return Err(vec![issue(
                            "too_small",
                            "",
                            "Must not be empty".to_string(),
                        )]);
                    }
                    trimmed.parse::<f64>().ok()
                }
                _ => None,
            };
            let Some(number) = number else {
                return Err(vec![issue(
                    "invalid_type",
                    "",
                    "Expected number, received string".to_string(),
                )]);
            };
            if !number.is_finite() {
                return Err(vec![issue(
                    "invalid_type",
                    "",
                    "Must be a finite number".to_string(),
                )]);
            }
            if number <= min_exclusive {
                return Err(vec![issue(
                    "too_small",
                    "",
                    format!("Must be greater than {min_exclusive}"),
                )]);
            }
            Ok(format!("{}", number))
        }
        Schema::Enum(options) => {
            let Value::String(text) = value else {
                return Err(vec![issue(
                    "invalid_type",
                    "",
                    format!(
                        "Invalid input: expected one of {}",
                        options
                            .iter()
                            .map(|option| format!("'{option}'"))
                            .collect::<Vec<String>>()
                            .join(" | ")
                    ),
                )]);
            };
            if options.contains(&text.as_str()) {
                Ok(text.clone())
            } else {
                Err(vec![issue(
                    "invalid_enum_value",
                    "",
                    format!(
                        "Invalid enum value. Expected {}, received '{text}'",
                        options
                            .iter()
                            .map(|option| format!("'{option}'"))
                            .collect::<Vec<String>>()
                            .join(" | ")
                    ),
                )])
            }
        }
        Schema::Locale => {
            let Value::String(text) = value else {
                return Err(vec![issue(
                    "invalid_type",
                    "",
                    "Invalid input: expected string".to_string(),
                )]);
            };
            if SUPPORTED_LOCALES.contains(&text.as_str()) {
                Ok(text.clone())
            } else {
                Err(vec![issue(
                    "custom",
                    "",
                    "Must be a supported locale".to_string(),
                )])
            }
        }
        Schema::Timestamp => {
            let Value::String(text) = value else {
                return Err(vec![issue(
                    "invalid_type",
                    "",
                    "Invalid input: expected string".to_string(),
                )]);
            };
            match chrono::DateTime::parse_from_rfc3339(text) {
                Ok(parsed) => Ok(parsed
                    .with_timezone(&chrono::Utc)
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
                Err(_) => Err(vec![issue(
                    "custom",
                    "",
                    "Must be an ISO-8601 timestamp".to_string(),
                )]),
            }
        }
        Schema::BreakGlassUsername => {
            let Value::String(text) = value else {
                return Err(vec![issue(
                    "invalid_type",
                    "",
                    "Invalid input: expected string".to_string(),
                )]);
            };
            let valid = text.is_empty()
                || (text.len() >= 3
                    && text.len() <= 50
                    && text
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-'));
            if valid {
                Ok(text.clone())
            } else {
                Err(vec![issue(
                    "custom",
                    "",
                    "Must be empty or a valid username".to_string(),
                )])
            }
        }
        Schema::BoundedSecret => {
            let Value::String(text) = value else {
                return Err(vec![issue(
                    "invalid_type",
                    "",
                    "Invalid input: expected string".to_string(),
                )]);
            };
            if text.len() > 65_536 {
                Err(vec![issue(
                    "too_big",
                    "",
                    "String must contain at most 65536 character(s)".to_string(),
                )])
            } else {
                Ok(text.clone())
            }
        }
        Schema::DisabledTools => {
            // L'amont accepte un tableau, ou sa forme JSON textuelle.
            let parsed = match value {
                Value::Array(_) => value.clone(),
                Value::String(text) => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        return Err(vec![issue(
                            "invalid_type",
                            "",
                            "Invalid input: expected array".to_string(),
                        )]);
                    }
                    match serde_json::from_str::<Value>(trimmed) {
                        Ok(parsed @ Value::Array(_)) => parsed,
                        _ => {
                            return Err(vec![issue(
                                "invalid_type",
                                "",
                                "Invalid input: expected array".to_string(),
                            )])
                        }
                    }
                }
                _ => {
                    return Err(vec![issue(
                        "invalid_type",
                        "",
                        "Invalid input: expected array".to_string(),
                    )])
                }
            };
            let items = parsed.as_array().cloned().unwrap_or_default();
            if items.len() > 5000 {
                return Err(vec![issue(
                    "too_big",
                    "",
                    "Array must contain at most 5000 element(s)".to_string(),
                )]);
            }
            for item in &items {
                let Value::String(text) = item else {
                    return Err(vec![issue(
                        "invalid_type",
                        "",
                        "Invalid input: expected string".to_string(),
                    )]);
                };
                if text.is_empty() || text.len() > 200 {
                    return Err(vec![issue(
                        "too_small",
                        "",
                        "String must contain between 1 and 200 character(s)".to_string(),
                    )]);
                }
            }
            Ok(Value::Array(items).to_string())
        }
    }
}

/// La valeur contient-elle une balise HTML ? L'amont refuse de tels reglages.
pub fn contains_html_tag(text: &str) -> bool {
    let bytes: Vec<char> = text.chars().collect();
    for (index, character) in bytes.iter().enumerate() {
        if *character != '<' {
            continue;
        }
        let next = bytes.get(index + 1).copied().unwrap_or(' ');
        if next.is_ascii_alphabetic() || next == '/' || next == '!' || next == '?' {
            return true;
        }
    }
    false
}
