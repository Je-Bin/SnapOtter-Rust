//! Outils GIF : redimensionnement, optimisation, vitesse, inversion,
//! extraction de frames et rotation.

use std::io::Cursor;

use image::codecs::gif::GifDecoder;
use image::{AnimationDecoder, DynamicImage, ImageFormat};
use serde_json::Value;

use super::schema::{self, Field};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Plafond de frames, comme l'amont.
const MAX_FRAMES: usize = 500;

/// Outil gif-tools : manipule une GIF animee.
pub struct GifTools;

impl ToolHandler for GifTools {
    fn id(&self) -> &'static str {
        "gif-tools"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "mode",
                &["resize", "optimize", "speed", "reverse", "extract", "rotate"],
                Some("resize"),
            ),
            Field::number_bounded_optional("width", 1.0, 16383.0),
            Field::number_bounded_optional("height", 1.0, 16383.0),
            Field::number_bounded_optional("percentage", 1.0, 500.0),
            Field::enumeration("colors", &["2", "4", "16", "256"], Some("256")),
            Field::number_bounded_default("dither", 0.0, 1.0, 1.0),
            Field::number_bounded_default("effort", 1.0, 10.0, 7.0),
            Field::number_bounded_default("speedFactor", 0.1, 10.0, 1.0),
            Field::enumeration("extractMode", &["single", "range", "all"], Some("single")),
            Field::number_bounded_default("frameNumber", 0.0, 100000.0, 0.0),
            Field::number_bounded_default("frameStart", 0.0, 100000.0, 0.0),
            Field::number_bounded_optional("frameEnd", 0.0, 100000.0),
            Field::enumeration("extractFormat", &["png", "webp"], Some("png")),
            Field::enumeration("angle", &["90", "180", "270"], None),
            Field::boolean("flipH", false),
            Field::boolean("flipV", false),
            Field::number_bounded_default("loop", 0.0, 100.0, 0.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let mode = settings
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("resize")
            .to_string();
        let loop_count = settings.get("loop").and_then(|v| v.as_f64()).unwrap_or(0.0) as u16;

        let input = ctx.input()?;
        let base = super::image_ops2::base_name_pub(&input.filename);

        // Les frames et leurs delais.
        let decoder = GifDecoder::new(Cursor::new(input.data.clone()))
            .map_err(|e| ToolError::invalid("GIF input dimensions could not be determined"))?;
        let mut frames: Vec<(image::Delay, DynamicImage)> = Vec::new();
        for frame in decoder.into_frames() {
            let frame = frame
                .map_err(|e| ToolError::invalid(format!("Failed to read the GIF: {e}")))?;
            let delay = frame.delay();
            let buffer = frame.into_buffer();
            frames.push((delay, DynamicImage::ImageRgba8(buffer)));
        }
        if frames.is_empty() {
            return Err(ToolError::invalid(
                "GIF input dimensions could not be determined",
            ));
        }
        if frames.len() > MAX_FRAMES {
            return Err(ToolError::invalid_with_code(
                "TOO_MANY_FRAMES",
                format!("GIF input must not exceed {MAX_FRAMES} frames"),
            ));
        }

        match mode.as_str() {
            "extract" => {
                let extract_mode = settings
                    .get("extractMode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("single")
                    .to_string();
                let format = settings
                    .get("extractFormat")
                    .and_then(|v| v.as_str())
                    .unwrap_or("png")
                    .to_string();
                let (encoded, extension, content_type) = if format == "webp" {
                    (ImageFormat::WebP, "webp", "image/webp")
                } else {
                    (ImageFormat::Png, "png", "image/png")
                };
                if extract_mode == "single" {
                    let index = settings
                        .get("frameNumber")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as usize;
                    if index >= frames.len() {
                        return Err(ToolError::invalid_with_code(
                            "INVALID_SETTINGS",
                            "Requested GIF frame does not exist",
                        ));
                    }
                    let data = super::image_ops2::encode(
                        &frames[index].1,
                        encoded,
                        Some(95),
                    )?;
                    return Ok(ToolOutcome::File(ToolOutput {
                        filename: format!("{base}_frame{index}.{extension}"),
                        content_type: content_type.to_string(),
                        data,
                        warnings: Vec::new(),
                        result: Value::Null,
                        extra_files: Vec::new(),
                    }));
                }
                // Plage ou toutes les frames : une archive.
                let start = if extract_mode == "all" {
                    0
                } else {
                    settings
                        .get("frameStart")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as usize
                };
                let end = if extract_mode == "all" {
                    frames.len() - 1
                } else {
                    settings
                        .get("frameEnd")
                        .and_then(|v| v.as_f64())
                        .map(|v| v as usize)
                        .unwrap_or(frames.len() - 1)
                        .min(frames.len() - 1)
                };
                if start >= frames.len() || end < start {
                    return Err(ToolError::invalid_with_code(
                        "INVALID_SETTINGS",
                        "Requested GIF frame range does not exist",
                    ));
                }
                let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                for index in start..=end {
                    let data = super::image_ops2::encode(&frames[index].1, encoded, Some(95))?;
                    archive
                        .start_file(format!("frame_{index:04}.{extension}"), options)
                        .map_err(|e| ToolError::failed(e.to_string()))?;
                    use std::io::Write;
                    archive
                        .write_all(&data)
                        .map_err(|e| ToolError::failed(e.to_string()))?;
                }
                let cursor = archive
                    .finish()
                    .map_err(|e| ToolError::failed(e.to_string()))?;
                return Ok(ToolOutcome::File(ToolOutput {
                    filename: format!("{base}_frames.zip"),
                    content_type: "application/zip".to_string(),
                    data: cursor.into_inner(),
                    warnings: Vec::new(),
                    result: Value::Null,
                    extra_files: Vec::new(),
                }));
            }
            "optimize" => {
                // La palette et le tramage sont delegates a ImageMagick.
                let colors = settings
                    .get("colors")
                    .and_then(|v| v.as_str())
                    .unwrap_or("256")
                    .to_string();
                let dither = settings.get("dither").and_then(|v| v.as_f64()).unwrap_or(1.0);
                let dir = super::procs::workdir(ctx, "gif");
                let in_path = dir.join("in.gif");
                let out_path = dir.join("out.gif");
                std::fs::write(&in_path, &input.data).map_err(|e| ToolError::failed(e.to_string()))?;
                let binary = super::image_ops2::magick_binary()
                    .ok_or_else(|| super::procs::missing("ImageMagick", "to optimize a GIF"))?;
                let mut command = std::process::Command::new(&binary);
                if binary == "magick" {
                    command.arg("convert");
                }
                command
                    .arg(&in_path)
                    .arg("-colors")
                    .arg(&colors)
                    .arg("-dither")
                    .arg(if dither >= 0.5 {
                        "FloydSteinberg"
                    } else {
                        "None"
                    })
                    .arg("-layers")
                    .arg("Optimize")
                    .arg("-loop")
                    .arg(loop_count.to_string())
                    .arg(&out_path);
                let output = command
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .output()
                    .map_err(|e| ToolError::failed(format!("ImageMagick: {e}")))?;
                let data = std::fs::read(&out_path).ok();
                if !output.status.success() || data.is_none() {
                    return Err(ToolError::unprocessable(
                        "GIF processing failed",
                        String::from_utf8_lossy(&output.stderr)
                            .lines()
                            .last()
                            .unwrap_or("")
                            .trim(),
                    ));
                }
                return Ok(ToolOutcome::File(ToolOutput {
                    filename: format!("{base}_gif-tools.gif"),
                    content_type: "image/gif".to_string(),
                    data: data.unwrap_or_default(),
                    warnings: Vec::new(),
                    result: Value::Null,
                    extra_files: Vec::new(),
                }));
            }
            _ => {}
        }

        // Les autres modes travaillent sur les frames decodees.
        let speed_factor = settings
            .get("speedFactor")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0);
        let source_width = frames[0].1.width();
        let source_height = frames[0].1.height();

        let mut processed: Vec<(image::Delay, DynamicImage)> = Vec::new();
        match mode.as_str() {
            "resize" => {
                let percentage = settings.get("percentage").and_then(|v| v.as_f64());
                let width = settings.get("width").and_then(|v| v.as_f64());
                let height = settings.get("height").and_then(|v| v.as_f64());
                let (target_width, target_height) = match (percentage, width, height) {
                    (Some(percentage), _, _) => (
                        (source_width as f64 * percentage / 100.0).round() as u32,
                        (source_height as f64 * percentage / 100.0).round() as u32,
                    ),
                    (_, Some(width), Some(height)) => {
                        let scale = (width / source_width as f64).min(height / source_height as f64);
                        (
                            (source_width as f64 * scale).round() as u32,
                            (source_height as f64 * scale).round() as u32,
                        )
                    }
                    (_, Some(width), None) => (
                        width.round() as u32,
                        (source_height as f64 * width / source_width as f64).round() as u32,
                    ),
                    (_, None, Some(height)) => (
                        (source_width as f64 * height / source_height as f64).round() as u32,
                        height.round() as u32,
                    ),
                    _ => (source_width, source_height),
                };
                let target_width = target_width.clamp(1, 16383);
                let target_height = target_height.clamp(1, 16383);
                for (delay, frame) in frames {
                    let resized = frame.resize_exact(
                        target_width,
                        target_height,
                        image::imageops::FilterType::Lanczos3,
                    );
                    processed.push((delay, resized));
                }
            }
            "speed" => {
                for (delay, frame) in frames {
                    let (numer, denom) = delay.numer_denom_ms();
                    let millis = numer as f64 / denom.max(1) as f64;
                    let scaled = (millis / speed_factor).round().max(20.0) as u32;
                    processed.push((image::Delay::from_numer_denom_ms(scaled, 1), frame));
                }
            }
            "reverse" => {
                let mut reversed = frames;
                reversed.reverse();
                for (delay, frame) in reversed {
                    let (numer, denom) = delay.numer_denom_ms();
                    let millis = numer as f64 / denom.max(1) as f64;
                    let scaled = if speed_factor != 1.0 {
                        (millis / speed_factor).round().max(20.0) as u32
                    } else {
                        millis as u32
                    };
                    processed.push((image::Delay::from_numer_denom_ms(scaled, 1), frame));
                }
            }
            "rotate" => {
                let angle = settings.get("angle").and_then(|v| v.as_str()).unwrap_or("");
                let flip_h = settings.get("flipH").and_then(|v| v.as_bool()).unwrap_or(false);
                let flip_v = settings.get("flipV").and_then(|v| v.as_bool()).unwrap_or(false);
                for (delay, frame) in frames {
                    let mut image = frame;
                    if !angle.is_empty() {
                        let degrees: i32 = angle.parse().unwrap_or(0);
                        image = image.rotate180();
                        if degrees == 90 {
                            image = rotate_90(image);
                        } else if degrees == 270 {
                            image = rotate_270(image);
                        }
                    }
                    if flip_h {
                        image = image.fliph();
                    }
                    if flip_v {
                        image = image.flipv();
                    }
                    processed.push((delay, image));
                }
            }
            _ => {
                for (delay, frame) in frames {
                    processed.push((delay, frame));
                }
            }
        }

        let width = processed[0].1.width();
        let height = processed[0].1.height();
        // L'encodage passe par la crate "gif" : elle permet de fixer le
        // delai de chaque frame et le nombre de repetitions.
        let mut encoder =
            gif::Encoder::new(Cursor::new(Vec::new()), width as u16, height as u16, &[])
                .map_err(|e| ToolError::failed(e.to_string()))?;
        encoder
            .set_repeat(if loop_count == 0 {
                gif::Repeat::Infinite
            } else {
                gif::Repeat::Finite(loop_count)
            })
            .map_err(|e| ToolError::failed(e.to_string()))?;
        for (delay, image) in &processed {
            let mut buffer = image.to_rgba8().into_raw();
            let mut frame =
                gif::Frame::from_rgba_speed(width as u16, height as u16, &mut buffer, 10);
            let (numer, denom) = delay.numer_denom_ms();
            let millis = numer as f64 / denom.max(1) as f64;
            frame.delay = millis.round().clamp(0.0, u16::MAX as f64) as u16;
            encoder
                .write_frame(&frame)
                .map_err(|e| ToolError::failed(e.to_string()))?;
        }
        let data = encoder
            .into_inner()
            .map_err(|e| ToolError::failed(e.to_string()))?
            .into_inner();

        Ok(ToolOutcome::File(ToolOutput {
            filename: format!("{base}_gif-tools.gif"),
            content_type: "image/gif".to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

/// Rotation de 90 degres (sens horaire).
fn rotate_90(image: DynamicImage) -> DynamicImage {
    let source = image.to_rgba8();
    let (width, height) = (source.width(), source.height());
    let mut target = image::RgbaImage::new(height, width);
    for (x, y, pixel) in source.enumerate_pixels() {
        target.put_pixel(height - 1 - y, x, *pixel);
    }
    DynamicImage::ImageRgba8(target)
}

/// Rotation de 270 degres (sens horaire).
fn rotate_270(image: DynamicImage) -> DynamicImage {
    let source = image.to_rgba8();
    let (width, height) = (source.width(), source.height());
    let mut target = image::RgbaImage::new(height, width);
    for (x, y, pixel) in source.enumerate_pixels() {
        target.put_pixel(y, width - 1 - x, *pixel);
    }
    DynamicImage::ImageRgba8(target)
}
