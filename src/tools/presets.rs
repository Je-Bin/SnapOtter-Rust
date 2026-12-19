//! Presets de conversion et de compression.
//!
//! L'amont derive plus de 130 outils de quelques outils de base : un preset
//! verrouille des reglages (par exemple le format de sortie) et restreint les
//! entrees acceptees. La table est extraite du depot amont et versionnee ici.

use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{Map, Value};

/// Un preset : un identifiant, un outil de base, des reglages verrouilles.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub id: String,
    pub base: String,
    #[serde(default)]
    pub locked: Map<String, Value>,
    #[serde(default)]
    pub source_inputs: Vec<String>,
}

/// Les deux tables de presets.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Presets {
    pub conversion_presets: Vec<Preset>,
    pub compress_presets: Vec<Preset>,
}

const PRESETS_JSON: &str = include_str!("presets.json");

/// Table des presets, chargee une fois.
pub fn presets() -> &'static Presets {
    static PRESETS: OnceLock<Presets> = OnceLock::new();
    PRESETS.get_or_init(|| {
        serde_json::from_str(PRESETS_JSON).expect("table de presets invalide")
    })
}

/// Retrouve un preset par son identifiant.
pub fn find(id: &str) -> Option<&'static Preset> {
    let table = presets();
    table
        .conversion_presets
        .iter()
        .chain(table.compress_presets.iter())
        .find(|preset| preset.id == id)
}

/// Applique les reglages verrouilles d'un preset sur les reglages demandes.
///
/// Les reglages verrouilles priment : c'est ce qui fait de "jpg-to-png"
/// une conversion en PNG, quelle que soit la demande du client.
pub fn apply_locked(id: &str, settings: &Value) -> Value {
    let Some(preset) = find(id) else {
        return settings.clone();
    };
    let mut merged = match settings {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    for (key, value) in &preset.locked {
        merged.insert(key.clone(), value.clone());
    }
    Value::Object(merged)
}

/// Nombre total de presets connus.
pub fn count() -> usize {
    let table = presets();
    table.conversion_presets.len() + table.compress_presets.len()
}