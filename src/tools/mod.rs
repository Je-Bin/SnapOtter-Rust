//! Cadre d'execution des outils.
//!
//! L'amont factorise ses 320 routes d'outils dans une fabrique unique
//! (createToolRoute) : multipart (fichier + JSON de reglages), validation des
//! reglages, resolution du format de sortie, job, progression, telechargement.
//! Le port Rust garde la meme decomposition : chaque outil est un gestionnaire
//! qui recoit un contexte et rend un resultat.

pub mod image_ops;
pub mod registry;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

/// Fichier d'entree d'un outil.
#[derive(Debug, Clone)]
pub struct ToolInput {
    pub filename: String,
    pub data: Vec<u8>,
}

/// Contexte d'execution.
pub struct ToolContext {
    /// Identifiant du job (les sorties sont servies depuis /api/v1/download/<jobId>/).
    pub job_id: String,
    /// Fichiers d'entree, dans l'ordre d'arrivee.
    pub inputs: Vec<ToolInput>,
    /// Reglages de l'outil, deja valides.
    pub settings: Value,
    /// Repertoire de travail jetable du job.
    pub scratch_dir: PathBuf,
    /// Rapporte la progression (pourcentage, etape optionnelle).
    pub report: Box<dyn Fn(u8, Option<&str>) + Send + Sync>,
}

impl ToolContext {
    /// Premier fichier d'entree (la plupart des outils n'en acceptent qu'un).
    pub fn input(&self) -> Result<&ToolInput, ToolError> {
        self.inputs.first().ok_or_else(|| {
            ToolError::invalid("Aucun fichier recu")
        })
    }
}

/// Resultat d'un outil.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
    /// Avertissements non bloquants affiches a cote du resultat.
    pub warnings: Vec<String>,
    /// Champs additionnels fusionnes dans la reponse JSON de l'outil.
    pub result: Value,
}

/// Nature d'une erreur d'outil.
#[derive(Debug, Clone)]
pub enum ToolErrorKind {
    /// Entree invalide : reponse 400.
    InvalidInput,
    /// Dependance absente ou outil desactive : reponse 503/501.
    Unsupported,
    /// Echec d'execution : reponse 500.
    Failed,
}

/// Erreur d'un outil.
#[derive(Debug, Clone)]
pub struct ToolError {
    pub kind: ToolErrorKind,
    pub message: String,
}

impl ToolError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self { kind: ToolErrorKind::InvalidInput, message: message.into() }
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self { kind: ToolErrorKind::Unsupported, message: message.into() }
    }
    pub fn failed(message: impl Into<String>) -> Self {
        Self { kind: ToolErrorKind::Failed, message: message.into() }
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ToolError {}

/// Resultat d'un handler d'outil.
pub type ToolResult = Result<ToolOutput, ToolError>;

/// Gestionnaire d'un outil.
pub trait ToolHandler: Send + Sync {
    /// Identifiant de l'outil (celui du catalogue).
    fn id(&self) -> &'static str;

    /// Execute l'outil.
    fn run(&self, ctx: &ToolContext) -> ToolResult;
}

/// Trouve le gestionnaire d'un outil par son identifiant.
pub fn handler(id: &str) -> Option<Arc<dyn ToolHandler>> {
    match id {
        "resize" => Some(Arc::new(image_ops::Resize)),
        "convert" => Some(Arc::new(image_ops::Convert)),
        _ => None,
    }
}

/// Lecture d'un reglage numerique, avec bornes.
pub fn number_setting(settings: &Value, key: &str) -> Result<Option<f64>, ToolError> {
    match settings.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => {
            let v = n.as_f64().ok_or_else(|| ToolError::invalid(format!("{key} must be a number")))?;
            if !v.is_finite() {
                return Err(ToolError::invalid(format!("{key} must be a finite number")));
            }
            Ok(Some(v))
        }
        Some(_) => Err(ToolError::invalid(format!("{key} must be a number"))),
    }
}

/// Lecture d'un reglage booleen.
pub fn bool_setting(settings: &Value, key: &str, fallback: bool) -> Result<bool, ToolError> {
    match settings.get(key) {
        None | Some(Value::Null) => Ok(fallback),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(ToolError::invalid(format!("{key} must be a boolean"))),
    }
}

/// Lecture d'un reglage texte.
pub fn string_setting(settings: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match settings.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ToolError::invalid(format!("{key} must be a string"))),
    }
}

/// Reglage enumere : la valeur doit appartenir a la liste.
pub fn enum_setting(
    settings: &Value,
    key: &str,
    allowed: &[&str],
    fallback: &str,
) -> Result<String, ToolError> {
    match settings.get(key) {
        None | Some(Value::Null) => Ok(fallback.to_string()),
        Some(Value::String(s)) => {
            if allowed.contains(&s.as_str()) {
                Ok(s.clone())
            } else {
                Err(ToolError::invalid(format!(
                    "{key} must be one of: {}",
                    allowed.join(", ")
                )))
            }
        }
        Some(_) => Err(ToolError::invalid(format!("{key} must be a string"))),
    }
}
