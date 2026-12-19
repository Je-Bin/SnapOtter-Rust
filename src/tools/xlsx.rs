//! Conversion CSV <-> XLSX.
//!
//! L'amont ecrit le classeur avec ExcelJS (une seule feuille "Sheet1", sans
//! style ni chaines partagees) et le relit en analysant le XML de la feuille
//! dans le ZIP. Le port ecrit un classeur minimal mais valide, et relit les
//! classeurs produits par Excel comme par l'amont.

use std::io::{Cursor, Read, Write};

use serde_json::Value;

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Feuille unique du classeur produit, comme chez ExcelJS.
const SHEET_NAME: &str = "Sheet1";

/// Ecrit un fichier dans l'archive.
fn add_zip(zip: &mut zip::ZipWriter<Cursor<Vec<u8>>>, name: &str, body: &str) -> Result<(), ToolError> {
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(name, options)
        .map_err(|e| ToolError::failed(e.to_string()))?;
    zip.write_all(body.as_bytes())
        .map_err(|e| ToolError::failed(e.to_string()))
}

/// Colonne d'un reference de cellule ("B12" -> 1).
fn column_index(reference: &str) -> usize {
    let mut index = 0;
    for c in reference.chars() {
        if !c.is_ascii_alphabetic() {
            break;
        }
        index = index * 26 + (c.to_ascii_uppercase() as usize - 'A' as usize + 1);
    }
    index.saturating_sub(1)
}

/// Numero de ligne d'un reference de cellule.
fn row_index(reference: &str) -> usize {
    reference
        .chars()
        .skip_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .parse::<usize>()
        .unwrap_or(1)
}

/// Convertit un numero de serie Excel en date ISO.
fn serial_to_iso(serial: f64, date1904: bool) -> String {
    // Le systeme 1900 compte un faux jour bissextile : l'origine est le
    // 30 decembre 1899. Le systeme 1904 part du 1er janvier 1904.
    let origin_days = if date1904 { 24107.0 } else { 25569.0 };
    let seconds = (serial - origin_days) * 86400.0;
    let days = seconds.floor() / 86400.0;
    let rest = (seconds - days * 86400.0).round() as i64;
    let base = chrono::DateTime::from_timestamp(0, 0)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_default();
    let date = base + chrono::Duration::days(days as i64);
    let stamp = date.format("%Y-%m-%dT%H:%M:%S").to_string();
    if rest == 0 {
        date.format("%Y-%m-%d").to_string()
    } else {
        stamp
    }
}

/// Le style d'une cellule correspond-il a un format de date ?
fn style_is_date(styles: &[String], index: usize) -> bool {
    let style = match styles.get(index) {
        Some(style) => style,
        None => return false,
    };
    let builtin: Vec<u32> = vec![14, 15, 16, 17, 18, 19, 20, 21, 22, 45, 46, 47];
    if let Some(number) = style.strip_prefix("builtin:") {
        if let Ok(id) = number.parse::<u32>() {
            return builtin.contains(&id);
        }
    }
    let lowered = style.to_lowercase();
    lowered.contains('y') || lowered.contains('d') || lowered.contains('h')
}

/// Analyse grossiere d'un XML de feuille : liste des cellules (ligne, colonne,
/// valeur brute, type, style).
fn parse_sheet(xml: &str) -> Vec<(usize, usize, String, String, Option<usize>)> {
    let mut cells: Vec<(usize, usize, String, String, Option<usize>)> = Vec::new();
    let bytes = xml.as_bytes();
    let mut position = 0;
    let mut current: Option<(String, String, Option<usize>)> = None;
    let mut value = String::new();
    let mut in_value = false;
    let mut in_text = false;

    while position < bytes.len() {
        if bytes[position] == b'<' {
            let end = match xml[position..].find('>') {
                Some(offset) => position + offset,
                None => break,
            };
            let tag = &xml[position + 1..end];
            let closing = tag.starts_with('/');
            let name = tag.trim_start_matches('/').split_whitespace().next().unwrap_or("");
            match (closing, name) {
                (false, "c") => {
                    let attributes = tag.trim_start_matches("c");
                    let reference = attribute_value(attributes, "r").unwrap_or_default();
                    let kind = attribute_value(attributes, "t").unwrap_or_default();
                    let style = attribute_value(attributes, "s")
                        .and_then(|v| v.parse::<usize>().ok());
                    current = Some((reference, kind, style));
                    value.clear();
                }
                (false, "v") => {
                    in_value = true;
                    value.clear();
                }
                (false, "t") => {
                    in_text = true;
                    value.clear();
                }
                (true, "v") | (true, "t") => {
                    in_value = false;
                    in_text = false;
                }
                (true, "c") => {
                    if let Some((reference, kind, style)) = current.take() {
                        cells.push((
                            row_index(&reference),
                            column_index(&reference),
                            value.clone(),
                            kind,
                            style,
                        ));
                    }
                    value.clear();
                }
                _ => {}
            }
            position = end + 1;
            continue;
        }
        let end = match xml[position..].find('<') {
            Some(offset) => position + offset,
            None => bytes.len(),
        };
        if in_value || in_text {
            value.push_str(&xml[position..end]);
        }
        position = end;
    }
    cells
}

/// Lit la valeur d'un attribut XML.
fn attribute_value(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(tag[start..end].to_string())
}

/// Chaines partagees d'un classeur.
fn parse_shared_strings(xml: &str) -> Vec<String> {
    let mut strings: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_item = false;
    let mut in_text = false;
    let bytes = xml.as_bytes();
    let mut position = 0;
    while position < bytes.len() {
        if bytes[position] == b'<' {
            let end = match xml[position..].find('>') {
                Some(offset) => position + offset,
                None => break,
            };
            let tag = &xml[position + 1..end];
            let closing = tag.starts_with('/');
            let name = tag.trim_start_matches('/').split_whitespace().next().unwrap_or("");
            match (closing, name) {
                (false, "si") => {
                    in_item = true;
                    current.clear();
                }
                (false, "t") if in_item => {
                    in_text = true;
                }
                (true, "t") => in_text = false,
                (true, "si") => {
                    in_item = false;
                    strings.push(current.clone());
                }
                _ => {}
            }
            position = end + 1;
            continue;
        }
        let end = match xml[position..].find('<') {
            Some(offset) => position + offset,
            None => bytes.len(),
        };
        if in_text {
            current.push_str(&xml[position..end]);
        }
        position = end;
    }
    strings
}

/// Cellules fusionnees d'une feuille.
fn parse_merges(xml: &str) -> Vec<(usize, usize, usize, usize)> {
    let mut merges = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<mergeCell ") {
        let tail = &rest[start..];
        let end = match tail.find('>') {
            Some(offset) => offset,
            None => break,
        };
        let tag = &tail[..end];
        if let Some(reference) = attribute_value(tag, "ref") {
            if let Some((first, last)) = reference.split_once(':') {
                merges.push((
                    row_index(first),
                    column_index(first),
                    row_index(last),
                    column_index(last),
                ));
            }
        }
        rest = &tail[end..];
    }
    merges
}

/// Styles (formats numeriques) d'un classeur.
fn parse_styles(xml: &str) -> Vec<String> {
    let mut styles: Vec<String> = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<cellXfs") {
        let tail = &rest[start..];
        let end = match tail.find("</cellXfs>") {
            Some(offset) => offset,
            None => break,
        };
        let block = &tail[..end];
        let mut current = String::new();
        let mut position = 0;
        let bytes = block.as_bytes();
        while position < bytes.len() {
            if bytes[position] == b'<' {
                let tag_end = match block[position..].find('>') {
                    Some(offset) => position + offset,
                    None => break,
                };
                let tag = &block[position + 1..tag_end];
                if tag.starts_with("xf ") || tag.starts_with("xf/") || tag == "xf" {
                    if let Some(id) = attribute_value(tag, "numFmtId") {
                        current = format!("builtin:{id}");
                    } else {
                        current = String::new();
                    }
                }
                position = tag_end + 1;
                continue;
            }
            position += 1;
        }
        styles.push(current);
        rest = &tail[end..];
        break;
    }
    styles
}

/// Lit une feuille d'un classeur et rend ses lignes.
fn read_sheet(
    archive: &mut zip::ZipArchive<Cursor<Vec<u8>>>,
    sheet_index: usize,
) -> Result<Vec<Vec<String>>, ToolError> {
    let mut shared: Vec<String> = Vec::new();
    if let Ok(mut file) = archive.by_name("xl/sharedStrings.xml") {
        let mut body = String::new();
        let _ = file.read_to_string(&mut body);
        shared = parse_shared_strings(&body);
    }
    let mut styles: Vec<String> = Vec::new();
    if let Ok(mut file) = archive.by_name("xl/styles.xml") {
        let mut body = String::new();
        let _ = file.read_to_string(&mut body);
        styles = parse_styles(&body);
    }
    let date1904 = {
        let mut workbook = String::new();
        match archive.by_name("xl/workbook.xml") {
            Ok(mut file) => {
                let _ = file.read_to_string(&mut workbook);
            }
            Err(_) => {}
        }
        workbook.contains("date1904=\"1\"") || workbook.contains("date1904=\"true\"")
    };

    // Ordre des feuilles : le workbook les declare dans l'ordre.
    let sheet_names = {
        let mut workbook = String::new();
        match archive.by_name("xl/workbook.xml") {
            Ok(mut file) => {
                let _ = file.read_to_string(&mut workbook);
            }
            Err(_) => {}
        }
        let mut names = Vec::new();
        let mut rest = workbook.as_str();
        while let Some(start) = rest.find("<sheet ") {
            let tail = &rest[start..];
            let end = match tail.find('>') {
                Some(offset) => offset,
                None => break,
            };
            if let Some(name) = attribute_value(&tail[..end], "name") {
                names.push(name);
            }
            rest = &tail[end..];
        }
        names
    };
    if sheet_names.len() < sheet_index {
        return Err(ToolError::invalid(format!(
            "Worksheet {sheet_index} not found (workbook has {} sheets)",
            sheet_names.len()
        )));
    }

    let mut sheet_body = String::new();
    let mut found = false;
    for candidate in 1..=sheet_names.len() {
        let path = format!("xl/worksheets/sheet{candidate}.xml");
        if let Ok(mut file) = archive.by_name(&path) {
            if candidate == sheet_index {
                let _ = file.read_to_string(&mut sheet_body);
                found = true;
                break;
            }
        }
    }
    if !found {
        return Err(ToolError::invalid(format!(
            "Worksheet {sheet_index} not found (workbook has {} sheets)",
            sheet_names.len()
        )));
    }

    let cells = parse_sheet(&sheet_body);
    let merges = parse_merges(&sheet_body);

    let mut rows: Vec<Vec<String>> = Vec::new();
    for (row, column, raw, kind, style) in cells {
        if row > 1_048_576 || column > 16_384 {
            return Err(ToolError::invalid(format!(
                "Cell reference past Excel's limits (row {row}, column {}); the file may be corrupt",
                column + 1
            )));
        }
        let value = match kind.as_str() {
            "s" => shared
                .get(raw.parse::<usize>().unwrap_or(usize::MAX))
                .cloned()
                .unwrap_or_default(),
            "b" => {
                if raw == "1" {
                    "true".to_string()
                } else {
                    "false".to_string()
                }
            }
            "str" | "inlineStr" | "e" => raw.clone(),
            "d" => raw.clone(),
            _ => {
                // Valeur numerique : date si le style l'indique.
                if let Ok(number) = raw.parse::<f64>() {
                    let is_date = style
                        .and_then(|index| styles.get(index).cloned())
                        .map(|style| style_is_date(&styles, style_index(&style)))
                        .unwrap_or(false);
                    if is_date {
                        serial_to_iso(number, date1904)
                    } else {
                        raw.clone()
                    }
                } else {
                    raw.clone()
                }
            }
        };
        while rows.len() < row {
            rows.push(Vec::new());
        }
        let line = &mut rows[row - 1];
        while line.len() < column {
            line.push(String::new());
        }
        line.push(value);
    }

    // Les cellules fusionnees repetent la valeur de leur coin.
    for (first_row, first_column, last_row, last_column) in merges.iter().copied() {
        let value = rows
            .get(first_row.saturating_sub(1))
            .and_then(|line| line.get(first_column))
            .cloned()
            .unwrap_or_default();
        for row in first_row..=last_row {
            while rows.len() < row {
                rows.push(Vec::new());
            }
            let line = &mut rows[row - 1];
            for column in first_column..=last_column {
                while line.len() <= column {
                    line.push(String::new());
                }
                line[column] = value.clone();
            }
        }
    }

    // Les lignes vides disparaissent, sauf si une fusion les couvre.
    let covered: Vec<usize> = merges
        .iter()
        .flat_map(|(first_row, _, last_row, _)| *first_row..=*last_row)
        .collect();
    let rows: Vec<Vec<String>> = rows
        .into_iter()
        .enumerate()
        .filter(|(index, line)| !line.iter().all(|cell| cell.is_empty()) || covered.contains(&(index + 1)))
        .map(|(_, line)| line)
        .collect();
    Ok(rows)
}

/// Ecrit un classeur minimal (une feuille, chaines en ligne).
fn write_xlsx(rows: &[Vec<String>]) -> Result<Vec<u8>, ToolError> {
    let mut sheet = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>",
    );
    for (row_index, row) in rows.iter().enumerate() {
        sheet.push_str(&format!("<row r=\"{}\"", row_index + 1));
        for (column_index, cell) in row.iter().enumerate() {
            let reference = format!("{}{}", column_name(column_index), row_index + 1);
            if cell.is_empty() {
                continue;
            }
            if cell.parse::<f64>().is_ok() && !cell.starts_with('0') || cell == "0" {
                sheet.push_str(&format!("<c r=\"{reference}\"><v>{}</v></c>", escape_xml(cell)));
            } else {
                sheet.push_str(&format!(
                    "<c r=\"{reference}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
                    escape_xml(cell)
                ));
            }
        }
        sheet.push_str("</row>");
    }
    sheet.push_str("</sheetData></worksheet>");

    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/></Types>";
    let root_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>";
    let workbook = format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets><sheet name=\"{SHEET_NAME}\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>");
    let workbook_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/></Relationships>";

    let buffer = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(buffer);
    add_zip(&mut zip, "[Content_Types].xml", content_types)?;
    add_zip(&mut zip, "_rels/.rels", root_rels)?;
    add_zip(&mut zip, "xl/workbook.xml", &workbook)?;
    add_zip(&mut zip, "xl/_rels/workbook.xml.rels", workbook_rels)?;
    add_zip(&mut zip, "xl/worksheets/sheet1.xml", &sheet)?;
    let cursor = zip
        .finish()
        .map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(cursor.into_inner())
}

/// Index de style dans la liste des styles.
fn style_index(style: &str) -> usize {
    style
        .strip_prefix("builtin:")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
}

/// Nom de colonne a partir de son index ("A", "B", ..., "AA").
fn column_name(index: usize) -> String {
    let mut name = String::new();
    let mut current = index + 1;
    while current > 0 {
        let remainder = (current - 1) % 26;
        name.insert(0, (b'A' + remainder as u8) as char);
        current = (current - 1) / 26;
    }
    name
}

/// Echappe le XML.
fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Detecte le separateur d'un CSV, comme le fait PapaParse.
fn detect_delimiter(text: &str) -> u8 {
    let first_line = text.lines().next().unwrap_or("");
    let mut best = b',';
    let mut best_count = 0;
    for candidate in [b',', b';', b'\t', b'|'] {
        let count = first_line.bytes().filter(|b| *b == candidate).count();
        if count > best_count {
            best_count = count;
            best = candidate;
        }
    }
    best
}

/// Outil csv-excel : convertit un CSV en XLSX, ou l'inverse.
pub struct CsvExcel;

impl ToolHandler for CsvExcel {
    fn id(&self) -> &'static str {
        "csv-excel"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::number_bounded_default("sheet", 1.0, 65535.0, 1.0)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let sheet = settings.get("sheet").and_then(|v| v.as_f64()).unwrap_or(1.0) as usize;

        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);
        let lower = input.filename.to_lowercase();

        if lower.ends_with(".xlsx") {
            let cursor = Cursor::new(input.data.clone());
            let mut archive = zip::ZipArchive::new(cursor)
                .map_err(|e| ToolError::invalid(format!("Not a readable XLSX file: {e}")))?;
            let rows = read_sheet(&mut archive, sheet)?;
            let mut writer = csv::WriterBuilder::new()
                .terminator(csv::Terminator::CRLF)
                .from_writer(Vec::new());
            for row in rows {
                writer
                    .write_record(&row)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
            }
            let data = writer
                .into_inner()
                .map_err(|e| ToolError::failed(e.to_string()))?;
            return Ok(ToolOutcome::File(ToolOutput {
                filename: format!("{base}.csv"),
                content_type: "text/csv".to_string(),
                data,
                warnings: Vec::new(),
                result: Value::Null,
                extra_files: Vec::new(),
            }));
        }

        let text = String::from_utf8_lossy(&input.data).to_string();
        if text.trim().is_empty() {
            return Err(ToolError::invalid("CSV parse failed: The file has no rows"));
        }
        let delimiter = detect_delimiter(&text);
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .has_headers(false)
            .flexible(true)
            .from_reader(text.as_bytes());
        let mut rows: Vec<Vec<String>> = Vec::new();
        for record in reader.records() {
            match record {
                Ok(record) => rows.push(record.iter().map(|v| v.to_string()).collect()),
                Err(err) => {
                    return Err(ToolError::invalid(format!("CSV parse failed: {err}")));
                }
            }
        }
        if rows.is_empty() {
            return Err(ToolError::invalid("CSV parse failed: The file has no rows"));
        }
        let data = write_xlsx(&rows)?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}.xlsx"),
            content_type: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                .to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}
