//! Outils CSV : conversion CSV <-> JSON, fusion de CSV.
//!
//! Le contrat reprend les routes csv-json et merge-csvs de l'amont, y
//! compris le renommage des en-tetes dupliques, l'inférence des types et la
//! neutralisation des cellules qui ressemblent a des formules.

use serde_json::{json, Map, Value};

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Delimiteurs candidats, comme le detecte papaparse.
const DELIMITERS: [char; 4] = [',', '\t', '|', ';'];

/// Detecte le delimiteur d'un CSV a partir de la premiere ligne utile.
pub fn detect_delimiter(text: &str) -> char {
    let first = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    let mut best = ',';
    let mut best_count = 0usize;
    for delimiter in DELIMITERS {
        let count = first.matches(delimiter).count();
        if count > best_count {
            best_count = count;
            best = delimiter;
        }
    }
    best
}

/// Retire un BOM eventuel et les lignes vides de tete.
fn clean_input(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Resultat d'un lecture de CSV : en-tetes (renommes si doublons) et lignes.
pub struct ParsedCsv {
    pub fields: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// Lit un CSV avec en-tete, comme papaparse (header: true, skipEmptyLines: true).
pub fn parse_csv_with_header(text: &str) -> Result<ParsedCsv, String> {
    let text = clean_input(text);
    let delimiter = detect_delimiter(text);
    // has_headers(false) : la premiere ligne est traitee ici comme l'en-tete,
    // le lecteur ne doit pas la consommer tout seul.
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter as u8)
        .flexible(true)
        .has_headers(false)
        .from_reader(text.as_bytes());

    let mut raw_fields: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    for record in reader.records() {
        let record = record.map_err(|e| e.to_string())?;
        let values: Vec<String> = record.iter().map(|v| v.to_string()).collect();
        if values.iter().all(|v| v.trim().is_empty()) {
            continue;
        }
        if raw_fields.is_empty() {
            raw_fields = values;
        } else {
            rows.push(values);
        }
    }

    if raw_fields.is_empty() {
        return Err("no header row found".to_string());
    }

    // Les en-tetes dupliques sont renommes name_1, name_2, comme papaparse.
    let mut taken: Vec<String> = Vec::new();
    let mut fields: Vec<String> = Vec::with_capacity(raw_fields.len());
    for field in &raw_fields {
        if !taken.iter().any(|f| f == field) {
            taken.push(field.clone());
            fields.push(field.clone());
            continue;
        }
        let mut suffix = 1usize;
        loop {
            let candidate = format!("{field}_{suffix}");
            if !taken.iter().any(|f| *f == candidate) {
                taken.push(candidate.clone());
                fields.push(candidate);
                break;
            }
            suffix += 1;
        }
    }

    Ok(ParsedCsv { fields, rows })
}

/// Une cellule qui ressemble a une formule est neutralisee par une apostrophe.
fn escape_formula_cell(value: &str) -> String {
    let dangerous = matches!(
        value.chars().next(),
        Some('=') | Some('+') | Some('-') | Some('@') | Some('\t') | Some('\r')
    );
    if !dangerous {
        return value.to_string();
    }
    // Un nombre simple n'est pas une formule.
    let body = value.strip_prefix(['+', '-']).unwrap_or(value);
    let is_number = !body.is_empty()
        && body.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '%' || c == 'e' || c == 'E' || c == '+' || c == '-')
        && body.chars().any(|c| c.is_ascii_digit());
    if is_number {
        value.to_string()
    } else {
        format!("'{value}")
    }
}

/// Serialise des lignes en CSV, avec neutralisation des formules.
pub fn write_csv(rows: &[Vec<String>], columns: &[String], delimiter: char) -> String {
    let mut out = String::new();
    let quote = |value: &str| -> String {
        let value = escape_formula_cell(value);
        if value.contains(delimiter) || value.contains('\n') || value.contains('\r') || value.contains('"') {
            format!("\"{}\"", value.replace('"', "\"\""))
        } else {
            value
        }
    };
    // papaparse n'ajoute pas de fin de ligne apres la derniere ligne.
    let mut lines: Vec<String> = Vec::with_capacity(rows.len() + 1);
    let render = |row: &[String]| -> String {
        let cells: Vec<String> = row.iter().map(|v| quote(v)).collect();
        cells.join(&delimiter.to_string())
    };
    lines.push(render(columns));
    for row in rows {
        lines.push(render(row));
    }
    lines.join("\r\n")
}

/// Convertit une cellule CSV en valeur typee (comme inferCsvValue).
pub fn infer_csv_value(value: &str) -> Value {
    if value.is_empty() {
        return Value::Null;
    }
    if value == "true" {
        return Value::Bool(true);
    }
    if value == "false" {
        return Value::Bool(false);
    }
    let is_number = {
        let body = value.strip_prefix('-').unwrap_or(value);
        if body.is_empty() {
            false
        } else {
            let mut parts = body.splitn(2, '.');
            let integer = parts.next().unwrap_or("");
            let fraction = parts.next();
            let integer_ok = !integer.is_empty()
                && integer.chars().all(|c| c.is_ascii_digit())
                && (integer == "0" || !integer.starts_with('0'));
            let fraction_ok = fraction
                .map(|f| !f.is_empty() && f.chars().all(|c| c.is_ascii_digit()))
                .unwrap_or(true);
            integer_ok && fraction_ok
        }
    };
    if !is_number {
        return Value::String(value.to_string());
    }
    match value.parse::<i64>() {
        Ok(number) => return Value::from(number),
        Err(_) => {}
    }
    match value.parse::<f64>() {
        Ok(number) if number.is_finite() => Value::from(number),
        _ => Value::String(value.to_string()),
    }
}

/// Outil csv-json : convertit un CSV en JSON, ou l'inverse.
pub struct CsvJson;

impl ToolHandler for CsvJson {
    fn id(&self) -> &'static str {
        "csv-json"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        // L'instance en service (v2.4.0 du 03/12) n'a pas encore l'option typed :
        // le reglage est recu mais ignore, comme le fait zod sur l'amont.
        let fields = [Field::boolean("pretty", true)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let pretty = settings.get("pretty").and_then(|v| v.as_bool()).unwrap_or(true);

        let input = ctx.input()?;
        let base = input
            .filename
            .rsplit_once('.')
            .map(|(stem, _)| stem.to_string())
            .unwrap_or_else(|| input.filename.clone());
        let lower = input.filename.to_lowercase();
        let text = String::from_utf8_lossy(&input.data).to_string();

        if lower.ends_with(".json") {
            let data: Value = serde_json::from_str(&text).map_err(|e| {
                ToolError::invalid(format!("Not valid JSON: {}", first_line(&e.to_string())))
            })?;
            let rows = json_to_rows(&data)?;
            let csv = rows_to_csv(&rows)?;
            return Ok(ToolOutcome::File(ToolOutput {
                filename: format!("{base}.csv"),
                content_type: "text/csv".to_string(),
                data: csv.into_bytes(),
                warnings: Vec::new(),
            extra_files: Vec::new(),
                result: Value::Null,
            }));
        }

        let parsed = parse_csv_with_header(&text).map_err(|e| {
            ToolError::invalid(format!("CSV parse failed: {e}"))
        })?;
        let mut rows: Vec<Value> = Vec::with_capacity(parsed.rows.len());
        for row in &parsed.rows {
            let mut object = Map::new();
            for (index, field) in parsed.fields.iter().enumerate() {
                let cell = row.get(index).cloned().unwrap_or_default();
                let value = Value::String(cell);
                object.insert(field.clone(), value);
            }
            rows.push(Value::Object(object));
        }
        let json = if pretty {
            serde_json::to_string_pretty(&Value::Array(rows))
        } else {
            serde_json::to_string(&Value::Array(rows))
        }
        .unwrap_or_else(|_| "[]".to_string());

        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}.json"),
            content_type: "application/json".to_string(),
            data: json.into_bytes(),
            warnings: Vec::new(),
            extra_files: Vec::new(),
            result: Value::Null,
        }))
    }
}

/// Premiere ligne d'un message d'erreur.
fn first_line(message: &str) -> String {
    message.lines().next().unwrap_or(message).to_string()
}

/// Normalise un JSON en lignes de CSV.
pub fn json_to_rows(data: &Value) -> Result<Vec<Map<String, Value>>, ToolError> {
    let rows: Vec<Map<String, Value>> = match data {
        Value::Array(items) => {
            let mut rows = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::Object(map) => rows.push(map.clone()),
                    _ => {
                        return Err(ToolError::invalid(
                            "JSON rows must be objects",
                        ))
                    }
                }
            }
            rows
        }
        Value::Object(map) => {
            if map.len() == 1 {
                if let Some(Value::Array(items)) = map.values().next() {
                    let mut rows = Vec::with_capacity(items.len());
                    for item in items {
                        match item {
                            Value::Object(row) => rows.push(row.clone()),
                            _ => {
                                return Err(ToolError::invalid(
                                    "JSON rows must be objects",
                                ))
                            }
                        }
                    }
                    rows
                } else {
                    object_to_rows(map)
                }
            } else if map.is_empty() {
                return Err(ToolError::invalid(
                    "JSON input has no rows to convert to CSV (the array is empty)",
                ));
            } else {
                return Err(ToolError::invalid(
                    "JSON object has several keys; wrap the rows in an array",
                ));
            }
        }
        _ => {
            return Err(ToolError::invalid(
                r#"JSON input must be an array of objects, an object wrapping one (like {"data": [...]}), or a flat object of key/value pairs"#,
            ))
        }
    };
    Ok(rows)
}

/// Transforme un objet plat en lignes cle/valeur.
fn object_to_rows(map: &Map<String, Value>) -> Vec<Map<String, Value>> {
    map.iter()
        .map(|(key, value)| {
            let mut row = Map::new();
            row.insert(key.clone(), value.clone());
            row
        })
        .collect()
}

/// Serialise des lignes JSON en CSV, colonnes = union des cles.
pub fn rows_to_csv(rows: &[Map<String, Value>]) -> Result<String, ToolError> {
    let mut columns: Vec<String> = Vec::new();
    for row in rows {
        for key in row.keys() {
            if !columns.contains(key) {
                columns.push(key.clone());
            }
        }
    }
    if columns.is_empty() {
        return Err(ToolError::invalid(
            "JSON rows have no fields, so there are no CSV columns to write",
        ));
    }
    let mut lines: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    for row in rows {
        let mut line = Vec::with_capacity(columns.len());
        for column in &columns {
            let cell = match row.get(column) {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(text)) => text.clone(),
                Some(Value::Object(_)) | Some(Value::Array(_)) => {
                    serde_json::to_string(row.get(column).unwrap_or(&Value::Null))
                        .unwrap_or_default()
                }
                Some(other) => other.to_string(),
            };
            line.push(cell);
        }
        lines.push(line);
    }
    Ok(write_csv(&lines, &columns, ','))
}

/// Outil merge-csvs : fusionne plusieurs CSV.
pub struct MergeCsvs;

impl ToolHandler for MergeCsvs {
    fn id(&self) -> &'static str {
        "merge-csvs"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid("Merging needs at least two CSV files"));
        }
        let first = &ctx.inputs[0];
        let first_text = String::from_utf8_lossy(&first.data).to_string();
        let parsed = parse_csv_with_header(&first_text).map_err(|e| {
            ToolError::invalid(format!("CSV parse failed: {e}"))
        })?;
        let fields = parsed.fields.clone();
        let delimiter = detect_delimiter(&first_text);
        let mut rows = parsed.rows.clone();

        for input in ctx.inputs.iter().skip(1) {
            let text = String::from_utf8_lossy(&input.data).to_string();
            let other = parse_csv_with_header(&text).map_err(|e| {
                ToolError::invalid(format!(
                    "CSV parse failed in {}: {}",
                    input.filename, e
                ))
            })?;
            let same = other.fields.len() == fields.len()
                && other.fields.iter().all(|f| fields.contains(f));
            if !same {
                return Err(ToolError::invalid(format!(
                    "{} has different columns",
                    input.filename
                )));
            }
            rows.extend(other.rows);
        }

        let csv = write_csv(&rows, &fields, delimiter);
        let base = first
            .filename
            .rsplit_once('.')
            .map(|(stem, _)| stem.to_string())
            .unwrap_or_else(|| first.filename.clone());
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}.csv"),
            content_type: "text/csv".to_string(),
            data: csv.into_bytes(),
            warnings: Vec::new(),
            extra_files: Vec::new(),
            result: Value::Null,
        }))
    }
}

/// Outil yaml-json : convertit un YAML en JSON, ou l'inverse.
pub struct YamlJson;

impl ToolHandler for YamlJson {
    fn id(&self) -> &'static str {
        "yaml-json"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let base = input
            .filename
            .rsplit_once('.')
            .map(|(stem, _)| stem.to_string())
            .unwrap_or_else(|| input.filename.clone());
        let lower = input.filename.to_lowercase();
        let text = String::from_utf8_lossy(&input.data).to_string();

        if lower.ends_with(".json") {
            let data: Value = serde_json::from_str(&text).map_err(|e| {
                ToolError::invalid(format!("Not valid JSON: {}", first_line(&e.to_string())))
            })?;
            let yaml = super::yaml_style::to_js_yaml(&data);
            return Ok(ToolOutcome::File(ToolOutput {
                filename: format!("{base}.yaml"),
                content_type: "text/yaml".to_string(),
                data: yaml.into_bytes(),
                warnings: Vec::new(),
            extra_files: Vec::new(),
                result: Value::Null,
            }));
        }

        let parsed: Value = serde_yaml::from_str(&text).map_err(|e| {
            ToolError::invalid(format!("Not valid YAML: {}", first_line(&e.to_string())))
        })?;
        let json = serde_json::to_string_pretty(&parsed).unwrap_or_else(|_| "null".to_string());
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}.json"),
            content_type: "application/json".to_string(),
            data: json.into_bytes(),
            warnings: Vec::new(),
            extra_files: Vec::new(),
            result: Value::Null,
        }))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lit_un_csv_avec_entete() {
        let text = "nom,age,ville,note\nAlice,30,Geneve,0012\nBob,25,Lausanne,-3.5\n";
        let parsed = parse_csv_with_header(text).expect("parse");
        assert_eq!(
            parsed.fields,
            vec!["nom".to_string(), "age".to_string(), "ville".to_string(), "note".to_string()]
        );
        assert_eq!(parsed.rows.len(), 2);
        assert_eq!(parsed.rows[0][0], "Alice");
    }

    #[test]
    fn renomme_les_entetes_dupliques() {
        let text = "a,b,a\n1,2,3\n";
        let parsed = parse_csv_with_header(text).expect("parse");
        assert_eq!(
            parsed.fields,
            vec!["a".to_string(), "b".to_string(), "a_1".to_string()]
        );
    }

    #[test]
    fn detecte_le_delimiteur() {
        assert_eq!(detect_delimiter("a,b,c\n1,2,3\n"), ',');
        assert_eq!(detect_delimiter("a\tb\tc\n1\t2\t3\n"), '\t');
        assert_eq!(detect_delimiter("a;b;c\n"), ';');
    }

    #[test]
    fn neutralise_les_formules() {
        assert_eq!(escape_formula_cell("=HYPERLINK(\"x\")"), "'=HYPERLINK(\"x\")");
        assert_eq!(escape_formula_cell("-3.5"), "-3.5");
        assert_eq!(escape_formula_cell("normal"), "normal");
    }

    #[test]
    fn infere_les_types() {
        assert_eq!(infer_csv_value("30"), Value::from(30));
        assert_eq!(infer_csv_value("0012"), Value::String("0012".to_string()));
        assert_eq!(infer_csv_value("-3.5"), Value::from(-3.5));
        assert_eq!(infer_csv_value("true"), Value::Bool(true));
        assert_eq!(infer_csv_value(""), Value::Null);
    }
}
