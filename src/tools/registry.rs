//! Catalogue des outils : metadonnees extraites de l'amont.
//!
//! Le JSON est versionne dans le depot (genere par tools/extract-registry.mts)
//! pour que la construction Rust n'ait besoin ni de Node ni du depot amont.

use serde::Deserialize;

/// Metadonnees d'un outil, telles que l'amont les publie.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub icon: String,
    pub modality: String,
    pub section: String,
    pub route: String,
    pub api_path: String,
    pub accepted_inputs: Vec<String>,
    pub output_modality: Option<String>,
    pub execution_hint: String,
    pub max_input_size_mb: Option<u64>,
    pub shortcut: Option<String>,
    pub disabled: bool,
    pub experimental: bool,
    pub keywords: Vec<String>,
}

impl Tool {
    /// L'outil est-il rapide (execution synchrone) ou long (file d'attente) ?
    pub fn is_fast(&self) -> bool {
        self.execution_hint == "fast"
    }
}

/// Section de presentation (image, video, audio, pdf, files).
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Section {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub color: String,
    pub order: i64,
}

/// Catalogue complet.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Registry {
    pub upstream_version: Option<String>,
    pub sections: Vec<Section>,
    pub categories: Vec<serde_json::Value>,
    pub social_media_presets: Vec<serde_json::Value>,
    pub limits: serde_json::Value,
    pub tools: Vec<Tool>,
}

const REGISTRY_JSON: &str = include_str!("registry.json");

impl Registry {
    /// Charge le catalogue embarque.
    pub fn load() -> Self {
        serde_json::from_str(REGISTRY_JSON).expect("registre des outils invalide")
    }

    /// Retrouve un outil par son identifiant.
    pub fn tool(&self, id: &str) -> Option<&Tool> {
        self.tools.iter().find(|t| t.id == id)
    }

    /// Retrouve un outil par sa section et son identifiant.
    pub fn tool_in_section(&self, section: &str, id: &str) -> Option<&Tool> {
        self.tools
            .iter()
            .find(|t| t.section == section && t.id == id)
    }

    /// Nombre total d'outils declares.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Le catalogue est-il vide (jamais attendu) ?
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }
}
