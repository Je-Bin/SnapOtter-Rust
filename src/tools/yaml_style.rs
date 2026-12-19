use serde_json::{Map, Value};

/// Serialise une valeur JSON en YAML, au format de js-yaml (l'amont).
///
/// js-yaml indent les elements de liste de deux espaces sous leur cle, et
/// n'ecrit une chaine entre apostrophes que si le style simple est impossible.
pub fn to_js_yaml(value: &Value) -> String {
    let mut out = String::new();
    match value {
        Value::Object(map) if map.is_empty() => out.push_str("{}\n"),
        Value::Array(items) if items.is_empty() => out.push_str("[]\n"),
        Value::Object(map) => emit_mapping(map, 0, &mut out),
        Value::Array(items) => emit_sequence(items, 0, &mut out),
        other => {
            out.push_str(&yaml_scalar(other));
            out.push('\n');
        }
    }
    out
}

/// Ecrit un objet YAML a l'indentation demandee.
fn emit_mapping(map: &Map<String, Value>, indent: usize, out: &mut String) {
    for (key, value) in map {
        let prefix = " ".repeat(indent);
        out.push_str(&prefix);
        out.push_str(&yaml_key(key));
        out.push(':');
        match value {
            Value::Object(inner) if inner.is_empty() => {
                out.push_str(" {}\n");
            }
            Value::Array(items) if items.is_empty() => {
                out.push_str(" []\n");
            }
            Value::Object(inner) => {
                out.push('\n');
                emit_mapping(inner, indent + 2, out);
            }
            Value::Array(items) => {
                out.push('\n');
                emit_sequence(items, indent + 2, out);
            }
            scalar => {
                out.push(' ');
                out.push_str(&yaml_scalar(scalar));
                out.push('\n');
            }
        }
    }
}

/// Ecrit une liste YAML a l'indentation demandee.
fn emit_sequence(items: &[Value], indent: usize, out: &mut String) {
    for item in items {
        let prefix = " ".repeat(indent);
        match item {
            Value::Object(map) if map.is_empty() => {
                out.push_str(&format!("{prefix}- {{}}\n"));
            }
            Value::Array(inner) if inner.is_empty() => {
                out.push_str(&format!("{prefix}- []\n"));
            }
            Value::Object(map) => {
                out.push_str(&format!("{prefix}- "));
                let mut first = true;
                for (key, value) in map {
                    if !first {
                        out.push_str(&" ".repeat(indent + 2));
                    }
                    first = false;
                    out.push_str(&yaml_key(key));
                    out.push(':');
                    match value {
                        Value::Object(inner) if inner.is_empty() => {
                            out.push_str(" {}\n");
                        }
                        Value::Array(nested) if nested.is_empty() => {
                            out.push_str(" []\n");
                        }
                        Value::Object(inner) => {
                            out.push('\n');
                            emit_mapping(inner, indent + 4, out);
                        }
                        Value::Array(nested) => {
                            out.push('\n');
                            emit_sequence(nested, indent + 4, out);
                        }
                        scalar => {
                            out.push(' ');
                            out.push_str(&yaml_scalar(scalar));
                            out.push('\n');
                        }
                    }
                }
            }
            Value::Array(inner) => {
                out.push_str(&format!("{prefix}-\n"));
                emit_sequence(inner, indent + 2, out);
            }
            scalar => {
                out.push_str(&format!("{prefix}- {}\n", yaml_scalar(scalar)));
            }
        }
    }
}

/// Cle YAML : entre apostrophes si le style simple est impossible.
fn yaml_key(key: &str) -> String {
    yaml_string(key)
}

/// Valeur YAML simple.
fn yaml_scalar(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => yaml_string(text),
        other => other.to_string(),
    }
}

/// Chaine YAML : style simple si possible, apostrophes sinon.
fn yaml_string(text: &str) -> String {
    if needs_quotes(text) {
        format!("'{}'", text.replace('\'', "''"))
    } else {
        text.to_string()
    }
}

/// Une chaine doit-elle etre quotee ?
fn needs_quotes(text: &str) -> bool {
    if text.is_empty() {
        return true;
    }
    if text.trim() != text {
        return true;
    }
    if text.contains('\n') || text.contains('\r') || text.contains('\t') {
        return true;
    }
    let first = text.chars().next().unwrap_or(' ');
    if "-?:,[]{}#&*!|>'\"%@`".contains(first) {
        return true;
    }
    if text.contains(": ") || text.contains(" #") || text.ends_with(':') {
        return true;
    }
    // Une chaine qui ressemble a un nombre, un booleen ou null doit etre quotee.
    matches!(text, "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off")
        || text.parse::<f64>().is_ok()
}