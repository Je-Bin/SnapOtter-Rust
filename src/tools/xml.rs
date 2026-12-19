//! Conversion JSON <-> XML et tabulation XML -> CSV.
//!
//! L'amont utilise "fast-xml-parser" (analyse et construction) et
//! "papaparse" (CSV). Le port ecrit son propre analyseur XML et son propre
//! generateur XML, et s'aligne sur les memes conventions : les attributs
//! sont prefixes par "@_", le texte par "#text", les valeurs "true"/"false"
//! deviennent des booleens et les valeurs numeriques des nombres.

use serde_json::{Map, Value};

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Profondeur maximale d'imbrication, comme l'amont.
const MAX_NESTED_TAGS: usize = 100;

/// Erreur d'analyse XML, avec la position du probleme.
#[derive(Debug, Clone)]
pub struct XmlError {
    pub message: String,
    pub line: usize,
    pub column: usize,
}

impl std::fmt::Display for XmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (line {}, column {})", self.message, self.line, self.column)
    }
}

/// Element analyse.
#[derive(Debug, Clone)]
struct Element {
    name: String,
    attributes: Vec<(String, String)>,
    children: Vec<Element>,
    text: String,
    line: usize,
    column: usize,
}

/// Analyseur XML minimal : elements, attributs, texte, CDATA, commentaires.
struct Parser<'a> {
    input: &'a [u8],
    position: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Parser { input: input.as_bytes(), position: 0 }
    }

    fn line_column(&self, position: usize) -> (usize, usize) {
        let mut line = 1;
        let mut column = 1;
        for byte in &self.input[..position.min(self.input.len())] {
            if *byte == b'\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        (line, column)
    }

    fn error(&self, message: &str, position: usize) -> XmlError {
        let (line, column) = self.line_column(position);
        XmlError { message: message.to_string(), line, column }
    }

    fn peek(&self) -> Option<u8> {
        self.input.get(self.position).copied()
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.input[self.position..].starts_with(prefix.as_bytes())
    }

    fn skip_whitespace(&mut self) {
        while let Some(byte) = self.peek() {
            if byte.is_ascii_whitespace() {
                self.position += 1;
            } else {
                break;
            }
        }
    }

    /// Analyse le document et rend sa racine.
    fn parse_document(&mut self) -> Result<Element, XmlError> {
        loop {
            self.skip_whitespace();
            if self.starts_with("<?") {
                self.skip_until("?>")?;
            } else if self.starts_with("<!--") {
                self.skip_until("-->")?;
            } else if self.starts_with("<!") {
                self.skip_until(">")?;
            } else {
                break;
            }
        }
        if self.peek() != Some(b'<') {
            return Err(self.error("Invalid XML", self.position));
        }
        let root = self.parse_element(1)?;
        loop {
            self.skip_whitespace();
            if self.position >= self.input.len() {
                break;
            }
            if self.starts_with("<!--") {
                self.skip_until("-->")?;
            } else if self.starts_with("<?") {
                self.skip_until("?>")?;
            } else {
                return Err(self.error("Invalid XML", self.position));
            }
        }
        Ok(root)
    }

    fn skip_until(&mut self, marker: &str) -> Result<(), XmlError> {
        match find(&self.input[self.position..], marker.as_bytes()) {
            Some(offset) => {
                self.position += offset + marker.len();
                Ok(())
            }
            None => Err(self.error("Invalid XML", self.position)),
        }
    }

    /// Analyse un element et son contenu.
    fn parse_element(&mut self, depth: usize) -> Result<Element, XmlError> {
        if depth > MAX_NESTED_TAGS {
            return Err(self.error("Maximum nested tags exceeded", self.position));
        }
        let start = self.position;
        self.position += 1; // '<'
        let name = self.parse_name()?;
        if name.is_empty() {
            return Err(self.error("Invalid XML", start));
        }
        let mut attributes: Vec<(String, String)> = Vec::new();
        loop {
            self.skip_whitespace();
            match self.peek() {
                Some(b'/') => {
                    self.position += 1;
                    if self.peek() != Some(b'>') {
                        return Err(self.error("Invalid XML", self.position));
                    }
                    self.position += 1;
                    let (line, column) = self.line_column(start);
                    return Ok(Element {
                        name,
                        attributes,
                        children: Vec::new(),
                        text: String::new(),
                        line,
                        column,
                    });
                }
                Some(b'>') => {
                    self.position += 1;
                    break;
                }
                Some(_) => {
                    let attribute_name = self.parse_name()?;
                    if attribute_name.is_empty() {
                        return Err(self.error("Invalid XML", self.position));
                    }
                    self.skip_whitespace();
                    if self.peek() != Some(b'=') {
                        return Err(self.error("Invalid XML", self.position));
                    }
                    self.position += 1;
                    self.skip_whitespace();
                    let quote = match self.peek() {
                        Some(q @ (b'"' | b'\'')) => q,
                        _ => return Err(self.error("Invalid XML", self.position)),
                    };
                    self.position += 1;
                    let begin = self.position;
                    while let Some(byte) = self.peek() {
                        if byte == quote {
                            break;
                        }
                        self.position += 1;
                    }
                    if self.peek() != Some(quote) {
                        return Err(self.error("Invalid XML", self.position));
                    }
                    let raw = String::from_utf8_lossy(&self.input[begin..self.position]).to_string();
                    self.position += 1;
                    attributes.push((attribute_name, decode_entities(&raw)));
                }
                None => return Err(self.error("Invalid XML", self.position)),
            }
        }

        let mut children: Vec<Element> = Vec::new();
        let mut text = String::new();
        loop {
            if self.position >= self.input.len() {
                return Err(self.error("Invalid XML", self.position));
            }
            if self.starts_with("</") {
                self.position += 2;
                let closing = self.parse_name()?;
                self.skip_whitespace();
                if self.peek() != Some(b'>') {
                    return Err(self.error("Invalid XML", self.position));
                }
                self.position += 1;
                if closing != name {
                    return Err(self.error("Invalid XML", self.position));
                }
                break;
            }
            if self.starts_with("<![CDATA[") {
                self.position += 9;
                let begin = self.position;
                match find(&self.input[self.position..], b"]]>") {
                    Some(offset) => {
                        text.push_str(&String::from_utf8_lossy(&self.input[begin..begin + offset]));
                        self.position += offset + 3;
                    }
                    None => return Err(self.error("Invalid XML", self.position)),
                }
                continue;
            }
            if self.starts_with("<!--") {
                self.skip_until("-->")?;
                continue;
            }
            if self.starts_with("<?") {
                self.skip_until("?>")?;
                continue;
            }
            if self.peek() == Some(b'<') {
                let child = self.parse_element(depth + 1)?;
                children.push(child);
                continue;
            }
            // Texte.
            let begin = self.position;
            while let Some(byte) = self.peek() {
                if byte == b'<' {
                    break;
                }
                self.position += 1;
            }
            let raw = String::from_utf8_lossy(&self.input[begin..self.position]).to_string();
            text.push_str(&decode_entities(&raw));
        }

        let (line, column) = self.line_column(start);
        Ok(Element { name, attributes, children, text, line, column })
    }

    fn parse_name(&mut self) -> Result<String, XmlError> {
        let begin = self.position;
        while let Some(byte) = self.peek() {
            if byte.is_ascii_alphanumeric()
                || byte == b'_'
                || byte == b'-'
                || byte == b'.'
                || byte == b':'
                || byte >= 0x80
            {
                self.position += 1;
            } else {
                break;
            }
        }
        if self.position == begin {
            return Ok(String::new());
        }
        Ok(String::from_utf8_lossy(&self.input[begin..self.position]).to_string())
    }
}

/// Recherche un motif dans un tableau d'octets.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// Decode les entites XML.
fn decode_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        rest = &rest[index..];
        if let Some(end) = rest.find(';') {
            let entity = &rest[1..end];
            let decoded = match entity {
                "amp" => Some("&".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" => Some("'".to_string()),
                other => other
                    .strip_prefix('#')
                    .and_then(|digits| {
                        if let Some(hex) = digits.strip_prefix('x').or_else(|| digits.strip_prefix('X')) {
                            u32::from_str_radix(hex, 16).ok()
                        } else {
                            digits.parse::<u32>().ok()
                        }
                    })
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
            };
            match decoded {
                Some(value) => {
                    out.push_str(&value);
                    rest = &rest[end + 1..];
                }
                None => {
                    out.push('&');
                    rest = &rest[1..];
                }
            }
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Convertit un texte en valeur typee, comme le fait l'amont.
fn typed_value(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed == "true" {
        return Value::Bool(true);
    }
    if trimmed == "false" {
        return Value::Bool(false);
    }
    if let Some(number) = strict_number(trimmed) {
        // L'amont ecrit les entiers sans partie decimale.
        if number.fract() == 0.0 && number.abs() < 9.0e15 {
            return Value::from(number as i64);
        }
        return Value::from(number);
    }
    Value::String(raw.to_string())
}

/// Nombre strict : pas de zero initial, pas d'hexadecimal.
fn strict_number(raw: &str) -> Option<f64> {
    if raw.is_empty() {
        return None;
    }
    let mut chars = raw.chars().peekable();
    let mut digits = String::new();
    if matches!(chars.peek(), Some('+') | Some('-')) {
        digits.push(chars.next().unwrap());
    }
    let mut integer = String::new();
    while let Some(c) = chars.peek() {
        if c.is_ascii_digit() {
            integer.push(*c);
            chars.next();
        } else {
            break;
        }
    }
    if integer.len() > 1 && integer.starts_with('0') {
        return None;
    }
    if integer.is_empty() {
        return None;
    }
    digits.push_str(&integer);
    if chars.peek() == Some(&'.') {
        digits.push(chars.next().unwrap());
        let mut fraction = String::new();
        while let Some(c) = chars.peek() {
            if c.is_ascii_digit() {
                fraction.push(*c);
                chars.next();
            } else {
                break;
            }
        }
        if fraction.is_empty() {
            return None;
        }
        digits.push_str(&fraction);
    }
    if matches!(chars.peek(), Some('e') | Some('E')) {
        digits.push(chars.next().unwrap());
        if matches!(chars.peek(), Some('+') | Some('-')) {
            digits.push(chars.next().unwrap());
        }
        let mut exponent = String::new();
        while let Some(c) = chars.peek() {
            if c.is_ascii_digit() {
                exponent.push(*c);
                chars.next();
            } else {
                break;
            }
        }
        if exponent.is_empty() {
            return None;
        }
        digits.push_str(&exponent);
    }
    if chars.next().is_some() {
        return None;
    }
    digits.parse::<f64>().ok()
}

/// Convertit un element analyse en valeur JSON.
fn element_to_value(element: &Element) -> Value {
    let mut map: Map<String, Value> = Map::new();
    for (name, value) in &element.attributes {
        map.insert(format!("@_{name}"), Value::String(value.clone()));
    }
    let has_children = !element.children.is_empty();
    let has_text = !element.text.trim().is_empty();
    if has_children {
        for child in &element.children {
            let value = element_to_value(child);
            match map.get_mut(&child.name) {
                Some(Value::Array(items)) => items.push(value),
                Some(existing) => {
                    let previous = existing.clone();
                    *existing = Value::Array(vec![previous, value]);
                }
                None => {
                    map.insert(child.name.clone(), value);
                }
            }
        }
    }
    if has_text {
        map.insert("#text".to_string(), typed_value(&element.text));
    }
    if map.is_empty() {
        return Value::String(String::new());
    }
    if map.len() == 1 && map.contains_key("#text") {
        return map.remove("#text").unwrap_or(Value::Null);
    }
    Value::Object(map)
}

/// Analyse un document XML et rend sa valeur JSON.
pub fn parse_xml(text: &str) -> Result<Value, XmlError> {
    let mut parser = Parser::new(text);
    let root = parser.parse_document()?;
    // La racine garde son nom, comme le fait l'analyseur de l'amont.
    let mut map = Map::new();
    map.insert(root.name.clone(), element_to_value(&root));
    Ok(Value::Object(map))
}

/// Nom XML valide, comme le teste l'amont.
fn is_xml_name(name: &str) -> bool {
    let mut chars = name.chars();
    let first = match chars.next() {
        Some(c) => c,
        None => return false,
    };
    if !(first.is_alphabetic() || first == '_' || first == ':' || (first as u32) > 0x7f) {
        return false;
    }
    chars.all(|c| {
        c.is_alphanumeric() || c == '_' || c == ':' || c == '-' || c == '.' || (c as u32) > 0x7f
    })
}

/// Rend un nom d'element XML valide, comme le fait l'amont.
fn sanitize_xml_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for (index, c) in name.chars().enumerate() {
        let valid = if index == 0 {
            c.is_alphabetic() || c == '_' || c == ':' || (c as u32) > 0x7f
        } else {
            c.is_alphanumeric() || c == '_' || c == ':' || c == '-' || c == '.' || (c as u32) > 0x7f
        };
        out.push(if valid { c } else { '_' });
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

/// Echappe les caracteres reserves du XML.
fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '>' => out.push_str("&gt;"),
            '<' => out.push_str("&lt;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

/// Echappe le texte d'une valeur JSON.
fn value_to_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Null => Some(String::new()),
        _ => None,
    }
}

/// Construit le XML d'une valeur JSON.
fn build_xml(value: &Value, pretty: bool) -> Result<String, ToolError> {
    let mut out = String::new();
    match value {
        Value::Object(map) => {
            // Racine directe quand l'objet n'a qu'une cle non tableau.
            if map.len() == 1 {
                let (key, child) = map.iter().next().unwrap();
                if !child.is_array() {
                    build_element(&mut out, key, child, 0, pretty)?;
                    if pretty {
                        out.push('\n');
                    }
                    return Ok(out);
                }
            }
            if pretty {
                out.push_str("<root>\n");
            } else {
                out.push_str("<root>");
            }
            if let Value::Array(items) = value {
                for item in items {
                    build_element(&mut out, "item", item, 1, pretty)?;
                }
            }
            if pretty {
                out.push_str("</root>\n");
            } else {
                out.push_str("</root>");
            }
            Ok(out)
        }
        Value::Array(items) => {
            let mut out = String::new();
            if pretty {
                out.push_str("<root>\n");
            } else {
                out.push_str("<root>");
            }
            for item in items {
                build_element(&mut out, "item", item, 1, pretty)?;
            }
            if pretty {
                out.push_str("</root>\n");
            } else {
                out.push_str("</root>");
            }
            Ok(out)
        }
        _ => Err(ToolError::invalid(
            "JSON must be an object or array to convert to XML",
        )),
    }
}

/// Ecrit un element XML.
fn build_element(
    out: &mut String,
    key: &str,
    value: &Value,
    depth: usize,
    pretty: bool,
) -> Result<(), ToolError> {
    let indent = "  ".repeat(depth);
    let name = sanitize_xml_name(key);
    let original = if name == key { None } else { Some(key) };

    match value {
        Value::Array(items) => {
            for item in items {
                build_element(out, key, item, depth, pretty)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            let mut attributes: Vec<(String, String)> = Vec::new();
            let mut children: Vec<(String, &Value)> = Vec::new();
            let mut text: Option<String> = None;
            for (child_key, child_value) in map {
                if let Some(attribute_name) = child_key.strip_prefix("@_") {
                    let scalar = value_to_text(child_value);
                    match scalar {
                        Some(text_value) if is_xml_name(attribute_name) => {
                            attributes.push((attribute_name.to_string(), text_value));
                        }
                        _ => children.push((child_key.clone(), child_value)),
                    }
                    continue;
                }
                if child_key == "#text" {
                    match value_to_text(child_value) {
                        Some(text_value) => text = Some(text_value),
                        None => {
                            return Err(ToolError::invalid_with_code(
                                "INVALID_TEXT_NODE",
                                "JSON \"#text\" values must be text, a number, a boolean or null",
                            ))
                        }
                    }
                    continue;
                }
                children.push((child_key.clone(), child_value));
            }
            if let Some(original) = original {
                attributes.push(("key".to_string(), original.to_string()));
            }
            let attributes_markup: String = attributes
                .iter()
                .map(|(name, value)| format!(" {name}=\"{}\"", escape_xml(value)))
                .collect();
            if children.is_empty() && text.is_none() {
                if pretty {
                    out.push_str(&format!("{indent}<{name}{attributes_markup}/>\n"));
                } else {
                    out.push_str(&format!("<{name}{attributes_markup}/>"));
                }
                return Ok(());
            }
            if pretty {
                out.push_str(&format!("{indent}<{name}{attributes_markup}>\n"));
            } else {
                out.push_str(&format!("<{name}{attributes_markup}>"));
            }
            if let Some(text) = &text {
                if pretty {
                    out.push_str(&format!("{indent}  {}", escape_xml(text)));
                    out.push('\n');
                } else {
                    out.push_str(&escape_xml(text));
                }
            }
            for (child_key, child_value) in children {
                if let Value::Array(items) = child_value {
                    for item in items {
                        build_element(out, child_key.as_str(), item, depth + 1, pretty)?;
                    }
                } else {
                    build_element(out, child_key.as_str(), child_value, depth + 1, pretty)?;
                }
            }
            if pretty {
                out.push_str(&format!("{indent}</{name}>\n"));
            } else {
                out.push_str(&format!("</{name}>"));
            }
            Ok(())
        }
        Value::Null => {
            if pretty {
                out.push_str(&format!("{indent}<{name}/>\n"));
            } else {
                out.push_str(&format!("<{name}/>"));
            }
            Ok(())
        }
        scalar => {
            let text = value_to_text(scalar).unwrap_or_default();
            if pretty {
                out.push_str(&format!("{indent}<{name}>{}</{name}>\n", escape_xml(&text)));
            } else {
                out.push_str(&format!("<{name}>{}</{name}>", escape_xml(&text)));
            }
            Ok(())
        }
    }
}

/// Outil json-xml : convertit un JSON en XML, ou l'inverse.
pub struct JsonXml;

impl ToolHandler for JsonXml {
    fn id(&self) -> &'static str {
        "json-xml"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::boolean("pretty", true)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let pretty = settings
            .get("pretty")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let text = String::from_utf8_lossy(&input.data).to_string();
        let is_xml = input.filename.to_lowercase().ends_with(".xml");

        if is_xml {
            let value = parse_xml(&text).map_err(|err| {
                let detail = err.message.chars().take(200).collect::<String>();
                ToolError::invalid(format!("XML parse failed: {detail}"))
            })?;
            let json = if pretty {
                serde_json::to_string_pretty(&value).unwrap_or_default()
            } else {
                serde_json::to_string(&value).unwrap_or_default()
            };
            Ok(ToolOutcome::File(ToolOutput {
                filename: format!("{base}.json"),
                content_type: "application/json".to_string(),
                data: json.into_bytes(),
                warnings: Vec::new(),
                result: Value::Null,
                extra_files: Vec::new(),
            }))
        } else {
            let value: Value = serde_json::from_str(&text).map_err(|err| {
                let first = err.to_string().lines().next().unwrap_or("").to_string();
                ToolError::invalid(format!("Not valid JSON: {first}"))
            })?;
            let xml = build_xml(&value, pretty)?;
            Ok(ToolOutcome::File(ToolOutput {
                filename: format!("{base}.xml"),
                content_type: "application/xml".to_string(),
                data: xml.into_bytes(),
                warnings: Vec::new(),
                result: Value::Null,
                extra_files: Vec::new(),
            }))
        }
    }
}

/// Aplatit une ligne XML en paires clef/valeur.
fn flatten_row(value: &Value) -> Map<String, Value> {
    let mut row: Map<String, Value> = Map::new();
    if let Some(map) = value.as_object() {
        for (key, item) in map {
            let name = if let Some(attribute) = key.strip_prefix("@_") {
                attribute.to_string()
            } else if key == "#text" {
                "text".to_string()
            } else {
                key.clone()
            };
            let flat = match item {
                Value::Object(_) | Value::Array(_) => Value::String(item.to_string()),
                other => other.clone(),
            };
            // Si un element portent deja ce nom, le texte garde sa clef brute.
            let name = if name == "text" && map.contains_key("text") {
                key.clone()
            } else {
                name
            };
            row.insert(name, flat);
        }
    }
    row
}

/// Cherche le premier tableau d'objets, en profondeur.
fn find_first_array(value: &Value) -> Option<&Vec<Value>> {
    match value {
        Value::Array(items) => {
            if items.first().map(|v| v.is_object()).unwrap_or(false) {
                return Some(items);
            }
            for item in items {
                if let Some(found) = find_first_array(item) {
                    return Some(found);
                }
            }
            None
        }
        Value::Object(map) => {
            for item in map.values() {
                if let Some(found) = find_first_array(item) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Cherche le premier objet "feuille" (toutes ses valeurs scalaires).
fn find_first_record(value: &Value) -> Option<&Map<String, Value>> {
    match value {
        Value::Object(map) => {
            let leaf = !map.is_empty()
                && map.values().all(|v| !v.is_object() && !v.is_array());
            if leaf {
                return Some(map);
            }
            for item in map.values() {
                if let Some(found) = find_first_record(item) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => {
            for item in items {
                if let Some(found) = find_first_record(item) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Outil xml-to-csv : tabule le premier tableau d'objets d'un XML.
pub struct XmlToCsv;

impl ToolHandler for XmlToCsv {
    fn id(&self) -> &'static str {
        "xml-to-csv"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        if input.data.len() > 10 * 1024 * 1024 {
            return Err(ToolError::invalid(
                "File too large for conversion (10 MB limit)",
            ));
        }
        let text = String::from_utf8_lossy(&input.data).to_string();
        let value = parse_xml(&text).map_err(|err| {
            let detail = err.message.chars().take(200).collect::<String>();
            ToolError::invalid(format!("XML parse failed: {detail}"))
        })?;

        let rows: Vec<Map<String, Value>> = match find_first_array(&value) {
            Some(items) => items.iter().map(flatten_row).collect(),
            None => match find_first_record(&value) {
                Some(record) => vec![flatten_row(&Value::Object(record.clone()))],
                None => {
                    return Err(ToolError::invalid(
                        "No repeating elements found to tabulate",
                    ))
                }
            },
        };

        let mut columns: Vec<String> = Vec::new();
        for row in &rows {
            for key in row.keys() {
                if !columns.contains(key) {
                    columns.push(key.clone());
                }
            }
        }

        let mut writer = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer(Vec::new());
        writer
            .write_record(&columns)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        for row in &rows {
            let record: Vec<String> = columns
                .iter()
                .map(|column| match row.get(column) {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(other) => other.to_string(),
                })
                .collect();
            writer
                .write_record(&record)
                .map_err(|e| ToolError::failed(e.to_string()))?;
        }
        let mut data = writer
            .into_inner()
            .map_err(|e| ToolError::failed(e.to_string()))?;
        // PapaParse n'ajoute pas de retour a la ligne final.
        if data.ends_with(b"\r\n") {
            data.truncate(data.len() - 2);
        }

        let base = super::image_ops2::base_name_pub(&input.filename);
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}.csv"),
            content_type: "text/csv".to_string(),
            data,
            warnings: Vec::new(),
            result: serde_json::json!({ "rows": rows.len() }),
            extra_files: Vec::new(),
        }))
    }
}
