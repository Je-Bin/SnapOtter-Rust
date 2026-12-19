//! Capture d'ecran d'une page HTML (Chromium via Playwright, comme l'amont).

use serde_json::{json, Value};

use super::codes::python_script;
use super::procs;
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Outil html-to-image : rend une page HTML en image.
pub struct HtmlToImage;

impl ToolHandler for HtmlToImage {
    fn id(&self) -> &'static str {
        "html-to-image"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let url = ctx.settings.get("url").and_then(|v| v.as_str());
        let html = ctx.settings.get("html").and_then(|v| v.as_str());
        if url.is_some() && html.is_some() {
            return Err(ToolError::invalid_at(
                "url",
                "Provide either url or html, not both",
            ));
        }
        if url.is_none() && html.is_none() {
            return Err(ToolError::invalid_at(
                "url",
                "Either url or html must be provided",
            ));
        }
        let format = ctx
            .settings
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or("png")
            .to_string();
        if !matches!(format.as_str(), "jpg" | "png" | "webp") {
            return Err(ToolError::invalid_at(
                "format",
                "Invalid enum value. Expected 'jpg' | 'png' | 'webp'",
            ));
        }
        let quality = ctx
            .settings
            .get("quality")
            .and_then(|v| v.as_f64())
            .unwrap_or(90.0)
            .clamp(1.0, 100.0) as u32;
        let full_page = ctx
            .settings
            .get("fullPage")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let preset = ctx
            .settings
            .get("devicePreset")
            .and_then(|v| v.as_str())
            .unwrap_or("desktop")
            .to_string();
        let (default_width, default_height, is_mobile) = match preset.as_str() {
            "tablet" => (768.0, 1024.0, false),
            "mobile" => (375.0, 812.0, true),
            "desktop" => (1280.0, 720.0, false),
            _ => (0.0, 0.0, false),
        };
        let width = ctx
            .settings
            .get("viewportWidth")
            .and_then(|v| v.as_f64())
            .unwrap_or(default_width);
        let height = ctx
            .settings
            .get("viewportHeight")
            .and_then(|v| v.as_f64())
            .unwrap_or(default_height);
        let width = if width <= 0.0 { 1280.0 } else { width };
        let height = if height <= 0.0 { 720.0 } else { height };
        if !(320.0..=3840.0).contains(&width) {
            return Err(ToolError::invalid_at(
                "viewportWidth",
                "Number must be greater than or equal to 320",
            ));
        }
        if !(320.0..=2160.0).contains(&height) {
            return Err(ToolError::invalid_at(
                "viewportHeight",
                "Number must be greater than or equal to 320",
            ));
        }

        let script = python_script("html_to_image.py");
        if !script.exists() {
            return Err(ToolError::unsupported(
                "The screenshot service is not available. Chromium is not installed.",
            ));
        }
        let dir = procs::workdir(ctx, "screenshot");
        let extension = if format == "jpg" { "jpg" } else { &format };
        let out_path = dir.join(format!("screenshot.{extension}"));
        let payload = json!({
            "url": url,
            "html": html,
            "out": out_path.to_string_lossy(),
            "format": format,
            "quality": quality,
            "fullPage": full_page,
            "width": width.round(),
            "height": height.round(),
            "isMobile": is_mobile,
        });
        let body = payload.to_string();
        let output = procs::run(
            "/opt/venv/bin/python",
            &[script.to_string_lossy().to_string()],
            Some(body.as_bytes()),
        )?;
        if output.status != 0 {
            let parsed: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
            let detail = parsed
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if detail.contains("Timeout") {
                return Err(ToolError::invalid_with_code(
                    "PAGE_LOAD_TIMEOUT",
                    "Page took too long to load",
                ));
            }
            return Err(ToolError::unprocessable("Screenshot capture failed", detail));
        }
        let data = std::fs::read(&out_path)
            .map_err(|e| ToolError::failed(format!("Screenshot capture failed: {e}")))?;
        let content_type = match format.as_str() {
            "jpg" => "image/jpeg",
            "webp" => "image/webp",
            _ => "image/png",
        };
        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("screenshot.{extension}"),
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result: json!({ "originalSize": 0 }),
            extra_files: Vec::new(),
        }))
    }
}
