//! Generateur de graphiques (barres, courbes, secteurs).
//!
//! L'amont ecrit un SVG a la main puis le rasterise avec sharp (librsvg).
//! Le port produit le meme SVG et le rend avec rsvg-convert, c est a dire
//! la meme bibliotheque, pour un rendu de police identique.

use serde_json::{json, Value};

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Palette de l'amont.
const PALETTE: [&str; 10] = [
    "#4e79a7", "#f28e2b", "#e15759", "#76b7b2", "#59a14f", "#edc948", "#b07aa1", "#ff9da7",
    "#9c755f", "#bab0ac",
];

/// Point de donnee : un libelle et une valeur.
struct Point {
    label: String,
    value: f64,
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

/// Lit un nombre comme l'amont ("1 200", "$40", "85 %", "(500)", "1E+05").
fn numeric_cell(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    let mut text = trimmed.to_string();
    let mut negative = false;
    if text.starts_with('(') && text.ends_with(')') {
        negative = true;
        text = text[1..text.len() - 1].to_string();
    }
    // Les unitesCurrency sont retirees.
    let mut cleaned = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() || c == '.' || c == ',' || c == '-' || c == '+' || c == 'e' || c == 'E' {
            cleaned.push(c);
        } else if c == ' ' || c == '\'' || c == '%' || c == '$' || c == 'R' {
            // Les separateurs de milliers sont supprimes ; le reste est ignore.
            if cleaned.contains('.') || cleaned.contains(',') {
                continue;
            }
        }
    }
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        return None;
    }
    // Le separateur decimal est celui qui apparait en dernier.
    let decimal = if let Some(last_dot) = cleaned.rfind('.') {
        if let Some(last_comma) = cleaned.rfind(',') {
            if last_comma > last_dot {
                Some(',')
            } else {
                Some('.')
            }
        } else {
            Some('.')
        }
    } else if cleaned.contains(',') && cleaned.matches(',').count() == 1 {
        Some(',')
    } else {
        None
    };
    let normalized = match decimal {
        Some(',') => cleaned.replace(',', "."),
        Some('.') => cleaned.clone(),
        _ => cleaned.replace(',', ""),
    };
    let value: f64 = normalized.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some(if negative { -value } else { value })
}

/// Detecte le separateur d'un CSV.
fn detect_delimiter(text: &str) -> u8 {
    let first = text.lines().next().unwrap_or("");
    let mut best = b',';
    let mut count = 0;
    for candidate in [b',', b';', b'\t'] {
        let occurrences = first.bytes().filter(|b| *b == candidate).count();
        if occurrences > count {
            count = occurrences;
            best = candidate;
        }
    }
    best
}

/// Lit un CSV en tableau de cellules.
fn read_csv(text: &str) -> Vec<Vec<String>> {
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(detect_delimiter(text))
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut rows = Vec::new();
    for record in reader.records() {
        if let Ok(record) = record {
            let row: Vec<String> = record.iter().map(|v| v.trim().to_string()).collect();
            if row.iter().any(|cell| !cell.is_empty()) {
                rows.push(row);
            }
        }
    }
    rows
}

/// Extrait les points d'un CSV : colonne de valeurs et colonne de libelles.
fn points_from_csv(text: &str) -> Result<(Vec<Point>, usize), ToolError> {
    let rows = read_csv(text);
    if rows.is_empty() {
        return Err(ToolError::invalid_with_code(
            "CHART_DATA_INVALID",
            "No data points found in input",
        ));
    }
    let columns = rows.iter().map(|row| row.len()).max().unwrap_or(0);
    // Une colonne est numerique quand plus de la moitie de ses cellules le sont.
    let mut numeric_flags = vec![false; columns];
    for column in 0..columns {
        let cells: Vec<&String> = rows
            .iter()
            .filter_map(|row| row.get(column))
            .filter(|cell| !cell.is_empty())
            .collect();
        if cells.is_empty() {
            continue;
        }
        let numeric = cells
            .iter()
            .filter(|cell| numeric_cell(cell).is_some())
            .count();
        numeric_flags[column] = numeric as f64 / cells.len() as f64 > 0.5;
    }
    // La colonne de valeurs est la plus a droite parmi celles sans negatif.
    let mut value_column: Option<usize> = None;
    for (column, flag) in numeric_flags.iter().enumerate().rev() {
        if !*flag {
            continue;
        }
        let negative = rows.iter().filter_map(|row| row.get(column)).any(|cell| {
            numeric_cell(cell).map(|v| v < 0.0).unwrap_or(false)
        });
        if !negative {
            value_column = Some(column);
            break;
        }
    }
    if value_column.is_none() {
        for (column, flag) in numeric_flags.iter().enumerate().rev() {
            if *flag {
                value_column = Some(column);
                break;
            }
        }
    }
    let value_column = match value_column {
        Some(column) => column,
        None => {
            let names: Vec<String> = rows
                .first()
                .map(|row| row.iter().map(|cell| cell.clone()).collect())
                .unwrap_or_default();
            return Err(ToolError::invalid_with_code(
                "CHART_DATA_INVALID",
                if names.is_empty() {
                    "Chart Maker needs a numeric column to plot, and none of these have numbers.".to_string()
                } else {
                    format!(
                        "Chart Maker needs a numeric column to plot, and none of these have numbers: {}.",
                        names.join(", ")
                    )
                },
            ));
        }
    };
    // La colonne de libelles est la plus a gauche non numerique.
    let label_column = numeric_flags
        .iter()
        .enumerate()
        .find(|(_, flag)| !**flag)
        .map(|(column, _)| column);

    let mut points = Vec::new();
    let mut skipped = 0;
    for (index, row) in rows.iter().enumerate() {
        let cell = match row.get(value_column) {
            Some(cell) if !cell.is_empty() => cell,
            _ => {
                if index > 0 {
                    skipped += 1;
                }
                continue;
            }
        };
        let value = match numeric_cell(cell) {
            Some(value) => value,
            None => {
                // La premiere ligne sans nombre est un en-tete : elle ne
                // compte pas comme une ligne illisible.
                if index > 0 {
                    skipped += 1;
                }
                continue;
            }
        };
        let label = match label_column {
            Some(column) => row.get(column).cloned().unwrap_or_default(),
            None => (index + 1).to_string(),
        };
        points.push(Point { label, value });
    }
    if points.is_empty() {
        return Err(ToolError::invalid_with_code(
            "CHART_DATA_INVALID",
            "No data points found in input",
        ));
    }
    Ok((points, skipped))
}

/// Extrait les points d'un JSON.
fn points_from_json(text: &str) -> Result<(Vec<Point>, usize), ToolError> {
    let value: Value = serde_json::from_str(text).map_err(|err| {
        ToolError::invalid_with_code(
            "CHART_DATA_INVALID",
            format!("This file starts like JSON but does not parse: {err}"),
        )
    })?;
    let shapes = "Chart Maker reads JSON as an array of objects ([{\"label\": \"Q1\", \"value\": 12}]), an object of name to number ({\"Q1\": 12}), or an array wrapped in a single property ({\"data\": [...]}).";
    // {"data": [...]} : un tableau dans une seule propriete.
    let array = match &value {
        Value::Array(items) => Some(items.clone()),
        Value::Object(map) => {
            if map.len() == 1 {
                map.values()
                    .next()
                    .and_then(|v| v.as_array())
                    .cloned()
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(items) = array {
        let mut points = Vec::new();
        let mut skipped = 0;
        for item in &items {
            let object = match item.as_object() {
                Some(object) => object,
                None => {
                    skipped += 1;
                    continue;
                }
            };
            if let Some(raw) = object.get("value") {
                let value = match raw.as_f64() {
                    Some(value) => value,
                    None => {
                        return Err(ToolError::invalid_with_code(
                            "CHART_DATA_INVALID",
                            format!(
                                "Chart Maker needs every \"value\" to be a number, and {} is not.",
                                raw
                            ),
                        ))
                    }
                };
                let label = object
                    .get("label")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                points.push(Point { label, value });
                continue;
            }
            // Sinon : l'union des cles forme un tableau de valeurs.
            let mut labels: Vec<String> = Vec::new();
            let mut values: Vec<f64> = Vec::new();
            for (key, raw) in object {
                match raw.as_f64() {
                    Some(number) => {
                        labels.push(key.clone());
                        values.push(number);
                    }
                    None => skipped += 1,
                }
            }
            for (label, value) in labels.into_iter().zip(values) {
                points.push(Point { label, value });
            }
        }
        if points.is_empty() {
            return Err(ToolError::invalid_with_code(
                "CHART_DATA_INVALID",
                "No data points found in input",
            ));
        }
        return Ok((points, skipped));
    }
    // Objet nom -> nombre.
    if let Value::Object(map) = &value {
        let mut points = Vec::new();
        for (key, raw) in map {
            match raw.as_f64() {
                Some(number) => points.push(Point {
                    label: key.clone(),
                    value: number,
                }),
                None => {
                    return Err(ToolError::invalid_with_code(
                        "CHART_DATA_INVALID",
                        shapes.to_string(),
                    ))
                }
            }
        }
        if points.is_empty() {
            return Err(ToolError::invalid_with_code(
                "CHART_DATA_INVALID",
                "No data points found in input",
            ));
        }
        return Ok((points, 0));
    }
    Err(ToolError::invalid_with_code(
        "CHART_DATA_INVALID",
        shapes.to_string(),
    ))
}

/// Construit le SVG du graphique.
fn render_svg(kind: &str, title: &str, width: u32, height: u32, points: &[Point]) -> String {
    let top = if title.is_empty() { 20 } else { 40 };
    let right = 20;
    let bottom = 60;
    let left = 50;
    let plot_width = (width as i64 - left as i64 - right as i64).max(1) as f64;
    let plot_height = (height as i64 - top as i64 - bottom as i64).max(1) as f64;
    let max_value = points
        .iter()
        .map(|point| point.value)
        .fold(1.0f64, f64::max)
        .max(1.0);

    let mut svg = String::new();
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">"
    ));
    svg.push_str("<rect width=\"100%\" height=\"100%\" fill=\"white\"/>");
    if !title.is_empty() {
        svg.push_str(&format!(
            "<text x=\"{}\" y=\"24\" text-anchor=\"middle\" font-size=\"14\" font-weight=\"bold\">{}</text>",
            width / 2,
            escape_xml(title)
        ));
    }
    svg.push_str(&format!(
        "<line x1=\"{left}\" y1=\"{top}\" x2=\"{left}\" y2=\"{}\" stroke=\"#333\" stroke-width=\"1\"/>",
        top as i64 + plot_height as i64
    ));

    match kind {
        "line" => {
            let count = points.len().max(1);
            let coordinates: Vec<(f64, f64)> = points
                .iter()
                .enumerate()
                .map(|(index, point)| {
                    let x = left as f64 + (index as f64 / (count - 1).max(1) as f64) * plot_width;
                    let y = top as f64 + plot_height - (point.value / max_value) * plot_height;
                    (x, y)
                })
                .collect();
            let path: Vec<String> = coordinates
                .iter()
                .map(|(x, y)| format!("{x:.2},{y:.2}"))
                .collect();
            svg.push_str(&format!(
                "<polyline fill=\"none\" stroke=\"{}\" stroke-width=\"2\" points=\"{}\"/>",
                PALETTE[0],
                path.join(" ")
            ));
            for (x, y) in &coordinates {
                svg.push_str(&format!(
                    "<circle cx=\"{x:.2}\" cy=\"{y:.2}\" r=\"3\" fill=\"{}\"/>",
                    PALETTE[0]
                ));
            }
        }
        "pie" => {
            let cx = width as f64 / 2.0 - 60.0;
            let cy = height as f64 / 2.0 + if title.is_empty() { 0.0 } else { 10.0 };
            let radius = cx.min(cy) - 30.0;
            let total: f64 = points.iter().map(|point| point.value).sum::<f64>().abs().max(1.0);
            let mut angle = -std::f64::consts::PI / 2.0;
            for (index, point) in points.iter().enumerate() {
                let fraction = (point.value / total).clamp(0.0, 1.0);
                let sweep = fraction * std::f64::consts::TAU;
                let end = angle + sweep;
                let x1 = cx + radius * angle.cos();
                let y1 = cy + radius * angle.sin();
                let x2 = cx + radius * end.cos();
                let y2 = cy + radius * end.sin();
                let large = if fraction > 0.5 { 1 } else { 0 };
                svg.push_str(&format!(
                    "<path d=\"M {cx:.2},{cy:.2} L {x1:.2},{y1:.2} A {radius:.2},{radius:.2} 0 {large} 1 {x2:.2},{y2:.2} Z\" fill=\"{}\"/>",
                    PALETTE[index % PALETTE.len()]
                ));
                angle = end;
            }
            for (index, point) in points.iter().enumerate() {
                svg.push_str(&format!(
                    "<rect x=\"{:.2}\" y=\"{}\" width=\"10\" height=\"10\" fill=\"{}\"/>",
                    cx + radius + 30.0,
                    40 + index * 18,
                    PALETTE[index % PALETTE.len()]
                ));
                svg.push_str(&format!(
                    "<text x=\"{:.2}\" y=\"{}\" font-size=\"10\">{}</text>",
                    cx + radius + 45.0,
                    49 + index * 18,
                    escape_xml(&point.label)
                ));
            }
        }
        _ => {
            let count = points.len().max(1) as f64;
            let bar_width = plot_width / count;
            for (index, point) in points.iter().enumerate() {
                let x = left as f64 + index as f64 * bar_width + bar_width * 0.1;
                let bar_height = (point.value / max_value) * plot_height;
                let y = top as f64 + plot_height - bar_height;
                svg.push_str(&format!(
                    "<rect x=\"{x:.2}\" y=\"{y:.2}\" width=\"{:.2}\" height=\"{bar_height:.2}\" fill=\"{}\"/>",
                    bar_width * 0.8,
                    PALETTE[index % PALETTE.len()]
                ));
            }
        }
    }

    // Les libelles des abscisses (barres et courbes).
    if kind != "pie" {
        let count = points.len().max(1) as f64;
        let bar_width = plot_width / count;
        for (index, point) in points.iter().enumerate() {
            let x = left as f64 + index as f64 * bar_width + bar_width / 2.0;
            let y = top as f64 + plot_height + 14.0;
            if points.len() > 8 {
                svg.push_str(&format!(
                    "<text x=\"{x:.2}\" y=\"{y:.2}\" font-size=\"10\" text-anchor=\"end\" transform=\"rotate(-45,{x:.2},{y:.2})\">{}</text>",
                    escape_xml(&point.label)
                ));
            } else {
                svg.push_str(&format!(
                    "<text x=\"{x:.2}\" y=\"{y:.2}\" font-size=\"10\" text-anchor=\"middle\">{}</text>",
                    escape_xml(&point.label)
                ));
            }
        }
    }
    svg.push_str("</svg>");
    svg
}

/// Outil chart-maker : produit un graphique en PNG.
pub struct ChartMaker;

impl ToolHandler for ChartMaker {
    fn id(&self) -> &'static str {
        "chart-maker"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("kind", &["bar", "line", "pie"], Some("bar")),
            Field {
                name: "title",
                kind: schema::FieldKind::Text {
                    min_len: None,
                    max_len: Some(120),
                    default: None,
                },
                required: false,
            },
            Field::number_bounded_default("width", 320.0, 2048.0, 960.0),
            Field::number_bounded_default("height", 240.0, 1536.0, 540.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let kind = settings
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("bar")
            .to_string();
        let title = settings
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let width = settings.get("width").and_then(|v| v.as_f64()).unwrap_or(960.0) as u32;
        let height = settings.get("height").and_then(|v| v.as_f64()).unwrap_or(540.0) as u32;

        let input = ctx.input()?;
        let text = String::from_utf8_lossy(&input.data).trim_start_matches('\u{feff}').to_string();
        let (points, skipped) = if text.trim_start().starts_with('[')
            || text.trim_start().starts_with('{')
        {
            points_from_json(&text)?
        } else {
            points_from_csv(&text)?
        };
        if points.len() > 100 {
            return Err(ToolError::invalid_with_code(
                "CHART_DATA_INVALID",
                "Too many data points (max 100)",
            ));
        }
        if points.iter().any(|point| point.value < 0.0) {
            return Err(ToolError::invalid_with_code(
                "CHART_DATA_INVALID",
                "Chart values must be zero or greater",
            ));
        }

        let svg = render_svg(&kind, &title, width, height, &points);
        let dir = super::procs::workdir(ctx, "chart");
        let svg_path = dir.join("chart.svg");
        let out_path = dir.join("chart.png");
        std::fs::write(&svg_path, svg.as_bytes()).map_err(|e| ToolError::failed(e.to_string()))?;
        // L amont rasterise le SVG avec librsvg (sharp s appuie dessus) ;
        // rsvg-convert utilise la meme bibliotheque, donc le meme rendu de
        // police. ImageMagick ne sert que de repli.
        let output = match super::procs::which("rsvg-convert") {
            Some(binary) => std::process::Command::new(binary)
                .arg("-o")
                .arg(&out_path)
                .arg(&svg_path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .output()
                .map_err(|e| ToolError::failed(format!("rsvg-convert: {e}")))?,
            None => {
                let binary = super::image_ops2::magick_binary().ok_or_else(|| {
                    super::procs::missing("librsvg", "to render the chart")
                })?;
                let mut command = std::process::Command::new(&binary);
                if binary == "magick" {
                    command.arg("convert");
                }
                command
                    .arg("-background")
                    .arg("white")
                    .arg("-density")
                    .arg("96")
                    .arg(&svg_path)
                    .arg("-resize")
                    .arg(format!("{width}x{height}"))
                    // Le PNG garde son canal alpha, comme la sortie de l amont.
                    .arg(&out_path);
                command
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .output()
                    .map_err(|e| ToolError::failed(format!("ImageMagick: {e}")))?
            }
        };
        let data = std::fs::read(&out_path).ok();
        if !output.status.success() || data.is_none() {
            return Err(ToolError::unprocessable(
                "Chart rendering failed",
                String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .last()
                    .unwrap_or("")
                    .trim(),
            ));
        }
        // Le PNG de l amont garde un canal alpha (sharp rend toujours en
        // RGBA) : le port fait de meme, que le rasteriseur l'ait ecrit en
        // RVB ou en RGBA.
        let data = match data {
            Some(bytes) => {
                let rendered = image::load_from_memory(&bytes).map_err(|e| {
                    ToolError::unprocessable("Chart rendering failed", e.to_string())
                })?;
                let mut encoded = Vec::new();
                image::DynamicImage::ImageRgba8(rendered.to_rgba8())
                    .write_to(&mut std::io::Cursor::new(&mut encoded), image::ImageFormat::Png)
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                Some(encoded)
            }
            None => None,
        };

        let base = super::image_ops2::base_name_pub(&input.filename);
        let mut result = Value::Null;
        if skipped > 0 {
            result = json!({
                "chartRows": { "charted": points.len(), "skipped": skipped }
            });
        }
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}_chart.png"),
            content_type: "image/png".to_string(),
            data: data.unwrap_or_default(),
            warnings: Vec::new(),
            result,
            extra_files: Vec::new(),
        }))
    }
}
