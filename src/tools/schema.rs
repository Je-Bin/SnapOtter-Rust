//! Validation des reglages d'un outil, equivalente aux schémas zod de l'amont.
//!
//! Chaque outil declare ses reglages comme une liste de champs ; la
//! validation applique les valeurs par defaut, refuse les types et les
//! debordements, et produit les memes messages que zod (le client les affiche
//! tels quels).

use serde_json::{Map, Value};

use super::ToolError;

/// Type et bornes d'un reglage.
#[derive(Debug, Clone)]
pub enum FieldKind {
    /// Nombre, eventuellement borne et/ou entier.
    Number {
        min: Option<f64>,
        max: Option<f64>,
        integer: bool,
        /// Valeur strictement positive (zod .positive()).
        positive: bool,
        default: Option<f64>,
    },
    /// Booleen.
    Bool { default: Option<bool> },
    /// Chaine de caracteres.
    Text {
        min_len: Option<usize>,
        max_len: Option<usize>,
        default: Option<String>,
    },
    /// Liste fermee de valeurs.
    Enum {
        values: &'static [&'static str],
        default: Option<&'static str>,
    },
    /// Couleur hexadecimale (#rrggbb ou #rrggbbaa).
    HexColor { default: Option<&'static str> },
}

/// Champ de reglage.
#[derive(Debug, Clone)]
pub struct Field {
    pub name: &'static str,
    pub kind: FieldKind,
    /// Le reglage est-il obligatoire ?
    pub required: bool,
}

impl Field {
    /// Champ numerique obligatoire.
    pub fn number(name: &'static str) -> Self {
        Self {
            name,
            kind: FieldKind::Number { min: None, max: None, integer: false, positive: false, default: None },
            required: true,
        }
    }

    /// Champ numerique optionnel.
    pub fn number_optional(name: &'static str) -> Self {
        Self { required: false, ..Self::number(name) }
    }

    /// Champ numerique avec bornes.
    pub fn number_bounded(name: &'static str, min: f64, max: f64) -> Self {
        Self {
            name,
            kind: FieldKind::Number { min: Some(min), max: Some(max), integer: false, positive: false, default: None },
            required: true,
        }
    }

    /// Champ numerique avec bornes, facultatif.
    pub fn number_bounded_optional(name: &'static str, min: f64, max: f64) -> Self {
        Self {
            name,
            kind: FieldKind::Number {
                min: Some(min),
                max: Some(max),
                integer: false,
                positive: false,
                default: None,
            },
            required: false,
        }
    }

    /// Champ numerique avec bornes et valeur par defaut.
    ///
    /// Comme `z.number().min(..).max(..).default(..)` en amont : le champ
    /// peut etre absent, la valeur par defaut s'applique alors.
    pub fn number_bounded_default(
        name: &'static str,
        min: f64,
        max: f64,
        default: f64,
    ) -> Self {
        Self {
            name,
            kind: FieldKind::Number {
                min: Some(min),
                max: Some(max),
                integer: false,
                positive: false,
                default: Some(default),
            },
            required: false,
        }
    }

    /// Champ booleen avec valeur par defaut.
    pub fn boolean(name: &'static str, default: bool) -> Self {
        Self {
            name,
            kind: FieldKind::Bool { default: Some(default) },
            required: false,
        }
    }

    /// Champ chaine avec valeur par defaut.
    pub fn text(name: &'static str, default: Option<&str>) -> Self {
        Self {
            name,
            kind: FieldKind::Text {
                min_len: None,
                max_len: None,
                default: default.map(|v| v.to_string()),
            },
            required: false,
        }
    }

    /// Champ couleur : un code hexadecimal, ou le mot "transparent".
    ///
    /// L amont accepte les deux formes sur les decoupes (fond de la forme).
    pub fn hex_or_transparent(name: &'static str, default: &'static str) -> Self {
        Self {
            name,
            kind: FieldKind::Text {
                min_len: None,
                max_len: None,
                default: Some(default.to_string()),
            },
            required: false,
        }
    }

    /// Champ chaine obligatoire.
    pub fn text_required(name: &'static str, max_len: usize) -> Self {
        Self {
            name,
            kind: FieldKind::Text { min_len: Some(1), max_len: Some(max_len), default: None },
            required: true,
        }
    }

    /// Champ enumere avec valeur par defaut.
    pub fn enumeration(name: &'static str, values: &'static [&'static str], default: Option<&'static str>) -> Self {
        Self {
            name,
            kind: FieldKind::Enum { values, default },
            required: false,
        }
    }

    /// Champ couleur hexadecimale avec valeur par defaut.
    pub fn hex_color(name: &'static str, default: &'static str) -> Self {
        Self {
            name,
            kind: FieldKind::HexColor { default: Some(default) },
            required: false,
        }
    }
}

/// Nom du type JSON d'une valeur, comme le rapporte zod.
fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Valide les reglages et renvoie les valeurs effectives (defauts appliques).
pub fn validate(settings: &Value, fields: &[Field]) -> Result<Map<String, Value>, ToolError> {
    let mut out = Map::new();
    for field in fields {
        let present = settings.get(field.name);
        match (&field.kind, present) {
            (_, None) | (_, Some(Value::Null)) => {
                if field.required {
                    return Err(ToolError::invalid_at(field.name, "Required"));
                }
                if let Some(value) = default_of(field) {
                    out.insert(field.name.to_string(), value);
                }
            }
            (FieldKind::Number { min, max, integer, positive, .. }, Some(value)) => {
                let number = value.as_f64().ok_or_else(|| {
                    ToolError::invalid_at(
                        field.name,
                        format!("Expected number, received {}", json_type(value)),
                    )
                })?;
                if !number.is_finite() {
                    return Err(ToolError::invalid_at(field.name, "Number must be finite"));
                }
                if *integer && number.fract() != 0.0 {
                    return Err(ToolError::invalid_at(field.name, "Expected integer, received float"));
                }
                if *positive && number <= 0.0 {
                    return Err(ToolError::invalid_at(
                        field.name,
                        "Number must be greater than 0",
                    ));
                }
                if let Some(max) = max {
                    if number > *max {
                        return Err(ToolError::invalid_at(
                            field.name,
                            format!("Number must be less than or equal to {}", *max as i64),
                        ));
                    }
                }
                if let Some(min) = min {
                    if number < *min {
                        return Err(ToolError::invalid_at(
                            field.name,
                            format!("Number must be greater than or equal to {}", *min as i64),
                        ));
                    }
                }
                out.insert(field.name.to_string(), Value::from(number));
            }
            (FieldKind::Bool { .. }, Some(value)) => {
                let flag = value.as_bool().ok_or_else(|| {
                    ToolError::invalid_at(
                        field.name,
                        format!("Expected boolean, received {}", json_type(value)),
                    )
                })?;
                out.insert(field.name.to_string(), Value::Bool(flag));
            }
            (FieldKind::Text { min_len, max_len, .. }, Some(value)) => {
                let text = value.as_str().ok_or_else(|| {
                    ToolError::invalid_at(
                        field.name,
                        format!("Expected string, received {}", json_type(value)),
                    )
                })?;
                if let Some(min) = min_len {
                    if text.chars().count() < *min {
                        return Err(ToolError::invalid_at(
                            field.name,
                            format!("String must contain at least {} character(s)", min),
                        ));
                    }
                }
                if let Some(max) = max_len {
                    if text.chars().count() > *max {
                        return Err(ToolError::invalid_at(
                            field.name,
                            format!("String must contain at most {} character(s)", max),
                        ));
                    }
                }
                out.insert(field.name.to_string(), Value::String(text.to_string()));
            }
            (FieldKind::Enum { values, .. }, Some(value)) => {
                let text = value.as_str().ok_or_else(|| {
                    ToolError::invalid_at(
                        field.name,
                        format!("Expected string, received {}", json_type(value)),
                    )
                })?;
                if !values.contains(&text) {
                    let expected = values
                        .iter()
                        .map(|v| format!("'{v}'"))
                        .collect::<Vec<String>>()
                        .join(" | ");
                    return Err(ToolError::invalid_at(
                        field.name,
                        format!("Invalid enum value. Expected {expected}, received '{text}'"),
                    ));
                }
                out.insert(field.name.to_string(), Value::String(text.to_string()));
            }
            (FieldKind::HexColor { .. }, Some(value)) => {
                let text = value.as_str().ok_or_else(|| {
                    ToolError::invalid_at(
                        field.name,
                        format!("Expected string, received {}", json_type(value)),
                    )
                })?;
                if !is_hex_color(text) {
                    return Err(ToolError::invalid_at(field.name, "Invalid hex color"));
                }
                out.insert(field.name.to_string(), Value::String(text.to_string()));
            }
        }
    }
    Ok(out)
}

/// Valeur par defaut d'un champ, si elle existe.
fn default_of(field: &Field) -> Option<Value> {
    match &field.kind {
        FieldKind::Number { default, .. } => default.map(|v| Value::from(v)),
        FieldKind::Bool { default } => default.map(|v| Value::Bool(v)),
        FieldKind::Text { default, .. } => default.clone().map(Value::String),
        FieldKind::Enum { default, .. } => default.map(|v| Value::String(v.to_string())),
        FieldKind::HexColor { default } => default.map(|v| Value::String(v.to_string())),
    }
}

/// Une couleur hexadecimale est valide si elle fait 6 ou 8 chiffres hex.
pub fn is_hex_color(value: &str) -> bool {
    let hex = value.strip_prefix('#').unwrap_or(value);
    (hex.len() == 6 || hex.len() == 8) && hex.chars().all(|c| c.is_ascii_hexdigit())
}
