//! Outils video, audio et sous-titres supplementaires : filigrane video,
//! WebP et AVIF, reduction de bruit, decoupe audio, images en video, GIF,
//! conversion et incrustation de sous-titres.

use std::io::Write;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::media_ops::{
    audio_content_type, audio_encode_args_for_audio_source, audio_encode_args_for_container,
    base_name, extension_of, media_output, probe_media, run_ffmpeg, stage_input,
    video_content_type, video_encode_args_for_container,
};
use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Champ numerique borne avec valeur par defaut.
fn bounded(name: &'static str, min: f64, max: f64, default: f64) -> Field {
    Field {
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

/// Champ entier borne avec valeur par defaut.
fn bounded_int(name: &'static str, min: f64, max: f64, default: f64) -> Field {
    Field {
        name,
        kind: FieldKind::Number {
            min: Some(min),
            max: Some(max),
            integer: true,
            positive: false,
            default: Some(default),
        },
        required: false,
    }
}

/// Sortie : une archive ZIP.
fn zip_output(filename: &str, data: Vec<u8>) -> Result<ToolOutcome, ToolError> {
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: "application/zip".to_string(),
        data,
        warnings: Vec::new(),
        result: Value::Null,
        extra_files: Vec::new(),
    }))
}

/// La position d'un filigrane video, en coordonnees ffmpeg.
fn drawtext_position(position: &str) -> &'static str {
    match position {
        "tl" => "x=24:y=24",
        "tc" => "x=(w-tw)/2:y=24",
        "tr" => "x=w-tw-24:y=24",
        "l" => "x=24:y=(h-th)/2",
        "c" => "x=(w-tw)/2:y=(h-th)/2",
        "r" => "x=w-tw-24:y=(h-th)/2",
        "bl" => "x=24:y=h-th-24",
        "bc" => "x=(w-tw)/2:y=h-th-24",
        _ => "x=w-tw-24:y=h-th-24",
    }
}

/// La police utilisee pour le texte.
fn font_file() -> String {
    if let Ok(path) = std::env::var("SNAPOTTER_FONT_FILE") {
        if !path.is_empty() {
            return path;
        }
    }
    // ffmpeg a besoin d'un chemin absolu pour drawtext.
    for candidate in [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    ] {
        if std::path::Path::new(candidate).exists() {
            return candidate.to_string();
        }
    }
    "DejaVuSans.ttf".to_string()
}

// ── watermark-video ───────────────────────────────────────────────

/// Outil watermark-video : filigrane texte sur une video.
pub struct WatermarkVideo;

impl ToolHandler for WatermarkVideo {
    fn id(&self) -> &'static str {
        "watermark-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::text_required("text", 200),
            Field::enumeration(
                "position",
                &["tl", "tc", "tr", "l", "c", "r", "bl", "bc", "br"],
                Some("br"),
            ),
            bounded_int("fontSize", 8.0, 120.0, 36.0),
            bounded("opacity", 0.05, 1.0, 0.5),
            Field::hex_color("color", "#ffffff"),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let text = settings
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let position = settings
            .get("position")
            .and_then(|v| v.as_str())
            .unwrap_or("br")
            .to_string();
        let font_size = settings
            .get("fontSize")
            .and_then(|v| v.as_f64())
            .unwrap_or(36.0) as i64;
        let opacity = settings
            .get("opacity")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.5);
        let color = settings
            .get("color")
            .and_then(|v| v.as_str())
            .unwrap_or("#ffffff")
            .to_string();

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        // Le texte passe par un fichier : les signes ne cassent pas le filtre.
        let text_file = ctx.scratch_dir.join("watermark.txt");
        std::fs::write(&text_file, &text).map_err(|e| ToolError::failed(e.to_string()))?;
        // ffmpeg attend la couleur sous la forme 0xRRGGBB@opacite, avec
        // l'opacite en 0..1.
        let ink = format!("{}@{:.2}", color.replace('#', "0x"), opacity);
        let filter = format!(
            "drawtext=fontfile={}:textfile={}:fontsize={}:fontcolor={}:{}:expansion=none",
            font_file(),
            text_file.to_string_lossy(),
            font_size,
            ink,
            drawtext_position(&position),
        );

        let out_name = format!("{base}_watermarked{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            filter,
        ];
        args.extend(video_encode_args_for_container(&extension)?);
        args.extend(audio_encode_args_for_container(&extension)?);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&extension), &out_path)
    }
}

// ── video-to-webp / video-to-avif ─────────────────────────────────

/// Outil video-to-webp : transforme une video en WebP anime.
pub struct VideoToWebp;

impl ToolHandler for VideoToWebp {
    fn id(&self) -> &'static str {
        "video-to-webp"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            bounded_int("fps", 1.0, 30.0, 12.0),
            bounded_int("width", 16.0, 1920.0, 480.0),
            bounded_int("quality", 1.0, 100.0, 75.0),
            Field::boolean("loop", true),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let fps = settings.get("fps").and_then(|v| v.as_f64()).unwrap_or(12.0) as i64;
        let width = settings.get("width").and_then(|v| v.as_f64()).unwrap_or(480.0) as i64;
        let quality = settings.get("quality").and_then(|v| v.as_f64()).unwrap_or(75.0) as i64;
        let loop_forever = settings.get("loop").and_then(|v| v.as_bool()).unwrap_or(true);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}.webp");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        let args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            format!("fps={fps},scale={width}:-2:flags=lanczos"),
            "-c:v".to_string(),
            "libwebp".to_string(),
            "-quality".to_string(),
            quality.to_string(),
            "-loop".to_string(),
            if loop_forever { "0".to_string() } else { "1".to_string() },
            out_path.to_string_lossy().into_owned(),
        ];
        run_ffmpeg(&args)?;
        media_output(&out_name, "image/webp", &out_path)
    }
}

/// Outil video-to-avif : transforme une video en AVIF anime.
pub struct VideoToAvif;

impl ToolHandler for VideoToAvif {
    fn id(&self) -> &'static str {
        "video-to-avif"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            bounded_int("fps", 1.0, 30.0, 12.0),
            bounded_int("width", 64.0, 1280.0, 480.0),
            bounded("startS", 0.0, 100_000.0, 0.0),
            bounded("durationS", 0.1, 60.0, 5.0),
            bounded_int("quality", 1.0, 100.0, 50.0),
            Field::boolean("loop", true),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let fps = settings.get("fps").and_then(|v| v.as_f64()).unwrap_or(12.0) as i64;
        let width = settings.get("width").and_then(|v| v.as_f64()).unwrap_or(480.0) as i64;
        let start = settings.get("startS").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let duration = settings.get("durationS").and_then(|v| v.as_f64()).unwrap_or(5.0);
        let quality = settings.get("quality").and_then(|v| v.as_f64()).unwrap_or(50.0) as i64;
        let loop_forever = settings.get("loop").and_then(|v| v.as_bool()).unwrap_or(true);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}.avif");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        let args = vec![
            "-ss".to_string(),
            format!("{start}"),
            "-t".to_string(),
            format!("{duration}"),
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            format!("fps={fps},scale={width}:-2:flags=lanczos"),
            "-c:v".to_string(),
            "libaom-av1".to_string(),
            "-crf".to_string(),
            quality.to_string(),
            "-still-picture".to_string(),
            "0".to_string(),
            "-loop".to_string(),
            if loop_forever { "0".to_string() } else { "1".to_string() },
            out_path.to_string_lossy().into_owned(),
        ];
        run_ffmpeg(&args)?;
        media_output(&out_name, "image/avif", &out_path)
    }
}

// ── noise-reduction ───────────────────────────────────────────────

/// Outil noise-reduction : reduit le bruit de fond d'un audio.
pub struct NoiseReduction;

impl ToolHandler for NoiseReduction {
    fn id(&self) -> &'static str {
        "noise-reduction"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration(
            "strength",
            &["light", "medium", "strong"],
            Some("medium"),
        )];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let strength = settings
            .get("strength")
            .and_then(|v| v.as_str())
            .unwrap_or("medium")
            .to_string();
        let reduction = match strength.as_str() {
            "light" => 6,
            "strong" => 24,
            _ => 12,
        };

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_denoised{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-af".to_string(),
            format!("afftdn=nr={reduction}:nf=-50"),
        ];
        // La source est un son : le codec de sortie suit la source, comme
        // l amont (un WAV reste du PCM).
        args.extend(audio_encode_args_for_audio_source(
            &extension,
            &probe_media(&in_path).unwrap_or_default(),
        )?);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, audio_content_type(&extension), &out_path)
    }
}

// ── split-audio ───────────────────────────────────────────────────

/// Outil split-audio : decoupe un audio en morceaux.
pub struct SplitAudio;

impl ToolHandler for SplitAudio {
    fn id(&self) -> &'static str {
        "split-audio"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("mode", &["time", "parts", "silence"], Some("time")),
            bounded("segmentS", 1.0, 3600.0, 60.0),
            bounded_int("parts", 2.0, 20.0, 2.0),
            bounded("thresholdDb", -80.0, -20.0, -40.0),
            bounded("minSilenceS", 0.1, 10.0, 0.3),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let mode = settings
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("time")
            .to_string();
        let segment = settings.get("segmentS").and_then(|v| v.as_f64()).unwrap_or(60.0);
        let parts = settings.get("parts").and_then(|v| v.as_f64()).unwrap_or(2.0) as i64;
        let threshold = settings.get("thresholdDb").and_then(|v| v.as_f64()).unwrap_or(-40.0);
        let min_silence = settings.get("minSilenceS").and_then(|v| v.as_f64()).unwrap_or(0.3);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let parts_dir = ctx.scratch_dir.join("media").join("parts");
        std::fs::create_dir_all(&parts_dir).map_err(|e| ToolError::failed(e.to_string()))?;

        match mode.as_str() {
            "parts" => {
                let duration = info.duration_s.unwrap_or(0.0);
                let length = if parts > 0 { duration / parts as f64 } else { duration };
                let pattern = parts_dir.join(format!("part-%03d{extension}"));
                run_ffmpeg(&[
                    "-i".to_string(),
                    in_path.to_string_lossy().into_owned(),
                    "-f".to_string(),
                    "segment".to_string(),
                    "-segment_time".to_string(),
                    format!("{length}"),
                    "-reset_timestamps".to_string(),
                    "1".to_string(),
                    "-c".to_string(),
                    "copy".to_string(),
                    pattern.to_string_lossy().into_owned(),
                ])?;
            }
            "silence" => {
                // Les silences sont detectes, puis decoupees a leur milieu.
                let stderr = run_ffmpeg(&[
                    "-i".to_string(),
                    in_path.to_string_lossy().into_owned(),
                    "-af".to_string(),
                    format!("silencedetect=noise={threshold}dB:d={min_silence}"),
                    "-f".to_string(),
                    "null".to_string(),
                    "-".to_string(),
                ])?;
                let mut cuts: Vec<f64> = Vec::new();
                let mut starts: Vec<f64> = Vec::new();
                for line in stderr.lines() {
                    let trimmed = line.trim();
                    if let Some(rest) = trimmed.strip_prefix("silence_start:") {
                        if let Ok(value) = rest.trim().parse::<f64>() {
                            starts.push(value);
                        }
                    } else if let Some(rest) = trimmed.strip_prefix("silence_end:") {
                        if let Ok(value) = rest.trim().parse::<f64>() {
                            if let Some(start) = starts.pop() {
                                cuts.push((start + value) / 2.0);
                            }
                        }
                    }
                }
                if cuts.is_empty() {
                    return Err(ToolError::unprocessable_plain(
                        "No silence found to split at",
                    ));
                }
                cuts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let mut boundaries: Vec<f64> = vec![0.0];
                boundaries.extend(cuts);
                boundaries.push(info.duration_s.unwrap_or(0.0));
                for index in 0..boundaries.len().saturating_sub(1) {
                    let start = boundaries[index];
                    let end = boundaries[index + 1];
                    if end - start <= 0.05 {
                        continue;
                    }
                    let out = parts_dir.join(format!("part-{:03}{extension}", index + 1));
                    run_ffmpeg(&[
                        "-ss".to_string(),
                        format!("{start}"),
                        "-t".to_string(),
                        format!("{}", end - start),
                        "-i".to_string(),
                        in_path.to_string_lossy().into_owned(),
                        "-c".to_string(),
                        "copy".to_string(),
                        out.to_string_lossy().into_owned(),
                    ])?;
                }
            }
            _ => {
                let pattern = parts_dir.join(format!("part-%03d{extension}"));
                run_ffmpeg(&[
                    "-i".to_string(),
                    in_path.to_string_lossy().into_owned(),
                    "-f".to_string(),
                    "segment".to_string(),
                    "-segment_time".to_string(),
                    format!("{segment}"),
                    "-reset_timestamps".to_string(),
                    "1".to_string(),
                    "-c".to_string(),
                    "copy".to_string(),
                    pattern.to_string_lossy().into_owned(),
                ])?;
            }
        }

        // Les morceaux sont rassemblees dans une archive ZIP.
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&parts_dir)
            .map_err(|e| ToolError::failed(e.to_string()))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_file())
            .collect();
        entries.sort();
        for path in entries {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "part".to_string());
            let data = std::fs::read(&path).map_err(|e| ToolError::failed(e.to_string()))?;
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            archive
                .start_file(name, options)
                .map_err(|e| ToolError::failed(e.to_string()))?;
            archive
                .write_all(&data)
                .map_err(|e| ToolError::failed(e.to_string()))?;
        }
        let cursor = archive
            .finish()
            .map_err(|e| ToolError::failed(e.to_string()))?;
        zip_output(&format!("{base}_parts.zip"), cursor.into_inner())
    }
}

// ── images-to-video ───────────────────────────────────────────────

/// Outil images-to-video : assemble des images en video.
pub struct ImagesToVideo;

impl ToolHandler for ImagesToVideo {
    fn id(&self) -> &'static str {
        "images-to-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            bounded("secondsPerImage", 0.5, 10.0, 2.0),
            Field::enumeration("resolution", &["1080p", "720p", "square"], Some("720p")),
            bounded_int("fps", 10.0, 60.0, 30.0),
            Field::enumeration("outputFormat", &["mp4", "gif", "webp"], Some("mp4")),
            bounded_int("frameDelayMs", 20.0, 10_000.0, 500.0),
            bounded_int("loop", 0.0, 100.0, 0.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let seconds = settings
            .get("secondsPerImage")
            .and_then(|v| v.as_f64())
            .unwrap_or(2.0);
        let resolution = settings
            .get("resolution")
            .and_then(|v| v.as_str())
            .unwrap_or("720p")
            .to_string();
        let fps = settings.get("fps").and_then(|v| v.as_f64()).unwrap_or(30.0) as i64;
        let output_format = settings
            .get("outputFormat")
            .and_then(|v| v.as_str())
            .unwrap_or("mp4")
            .to_string();
        let frame_delay = settings
            .get("frameDelayMs")
            .and_then(|v| v.as_f64())
            .unwrap_or(500.0) as i64;
        let loop_count = settings.get("loop").and_then(|v| v.as_f64()).unwrap_or(0.0) as i64;

        if ctx.inputs.len() < 2 {
            return Err(ToolError::unprocessable_plain(
                "Provide at least two images",
            ));
        }
        let (width, height) = match resolution.as_str() {
            "1080p" => (1920u32, 1080u32),
            "square" => (1080, 1080),
            _ => (1280, 720),
        };

        let mut args: Vec<String> = Vec::new();
        let mut paths: Vec<PathBuf> = Vec::new();
        for index in 0..ctx.inputs.len() {
            let input = &ctx.inputs[index];
            let path = stage_input(ctx, index, &input.filename, &input.data)?;
            args.push("-loop".to_string());
            args.push("1".to_string());
            args.push("-t".to_string());
            args.push(format!("{seconds}"));
            args.push("-i".to_string());
            args.push(path.to_string_lossy().into_owned());
            paths.push(path);
        }
        // Chaque image est mise a l'echelle puis concatenee.
        let mut parts: Vec<String> = Vec::new();
        let mut refs: Vec<String> = Vec::new();
        for index in 0..paths.len() {
            parts.push(format!(
                "[{index}:v]scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1[v{index}]"
            ));
            refs.push(format!("[v{index}]"));
        }
        let filter = format!(
            "{};{}concat=n={}:v=1:a=0[v]",
            parts.join(";"),
            refs.join(""),
            paths.len()
        );
        args.push("-filter_complex".to_string());
        args.push(filter);
        args.push("-map".to_string());
        args.push("[v]".to_string());
        args.push("-r".to_string());
        args.push(fps.to_string());

        let (out_name, content_type) = match output_format.as_str() {
            "gif" => ("slideshow.gif".to_string(), "image/gif"),
            "webp" => ("slideshow.webp".to_string(), "image/webp"),
            _ => ("slideshow.mp4".to_string(), "video/mp4"),
        };
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        args.extend(video_encode_args_for_container(".mp4")?);
        args.push("-pix_fmt".to_string());
        args.push("yuv420p".to_string());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        let _ = (frame_delay, loop_count);
        media_output(&out_name, content_type, &out_path)
    }
}

// ── gif-webp ──────────────────────────────────────────────────────

/// Outil gif-webp : convertit un GIF en WebP et reciproquement.
pub struct GifWebp;

impl ToolHandler for GifWebp {
    fn id(&self) -> &'static str {
        "gif-webp"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            bounded_int("quality", 1.0, 100.0, 80.0),
            Field::boolean("lossless", false),
            bounded_int("resizePercent", 10.0, 100.0, 100.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let quality = settings.get("quality").and_then(|v| v.as_f64()).unwrap_or(80.0) as i64;
        let lossless = settings
            .get("lossless")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let resize = settings
            .get("resizePercent")
            .and_then(|v| v.as_f64())
            .unwrap_or(100.0) as i64;

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename).to_lowercase();
        let is_gif = extension == ".gif";
        let is_webp = extension == ".webp";
        if !is_gif && !is_webp {
            return Err(ToolError::invalid_with_code(
                "BAD_REQUEST",
                "Only GIF and WebP inputs are supported",
            ));
        }
        let target = if is_gif { "webp" } else { "gif" };
        let out_name = format!("{base}.{target}");

        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let mut args: Vec<String> = Vec::new();
        if resize < 100 {
            args.push("-resize".to_string());
            args.push(format!("{resize}%"));
        }
        if target == "webp" {
            args.push("-quality".to_string());
            args.push(quality.to_string());
            if lossless {
                args.push("-define".to_string());
                args.push("webp:lossless=true".to_string());
            }
        }
        let data = super::image_extra::magick_run(&in_path, &args, target)?;
        Ok(ToolOutcome::File(ToolOutput {
            filename: out_name,
            content_type: if target == "webp" {
                "image/webp".to_string()
            } else {
                "image/gif".to_string()
            },
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

// ── convert-subtitles ─────────────────────────────────────────────

/// Outil convert-subtitles : convertit un fichier de sous-titres.
pub struct ConvertSubtitles;

impl ToolHandler for ConvertSubtitles {
    fn id(&self) -> &'static str {
        "convert-subtitles"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("format", &["srt", "vtt", "ass"], Some("srt")),
            Field::enumeration(
                "encoding",
                &[
                    "auto",
                    "utf-8",
                    "windows-1252",
                    "windows-1250",
                    "windows-1251",
                    "windows-1256",
                    "iso-8859-2",
                    "gb18030",
                    "big5",
                    "shift_jis",
                    "euc-kr",
                ],
                Some("auto"),
            ),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or("srt")
            .to_string();

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}.{format}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        run_ffmpeg(&[
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            out_path.to_string_lossy().into_owned(),
        ])?;
        let data = std::fs::read(&out_path).map_err(|e| ToolError::failed(e.to_string()))?;
        let content_type = match format.as_str() {
            "vtt" => "text/vtt",
            "ass" => "text/x-ssa",
            _ => "application/x-subrip",
        };
        Ok(ToolOutcome::File(ToolOutput {
            filename: out_name,
            content_type: content_type.to_string(),
            data,
            warnings: Vec::new(),
            result: Value::Null,
            extra_files: Vec::new(),
        }))
    }
}

// ── embed-subtitles ───────────────────────────────────────────────

/// Outil embed-subtitles : incruste une piste de sous-titres.
pub struct EmbedSubtitles;

impl ToolHandler for EmbedSubtitles {
    fn id(&self) -> &'static str {
        "embed-subtitles"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::text("language", Some("eng"))];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let language = settings
            .get("language")
            .and_then(|v| v.as_str())
            .unwrap_or("eng")
            .to_string();
        if language.len() != 3 || !language.chars().all(|c| c.is_ascii_lowercase()) {
            return Err(ToolError::invalid_at("language", "Language must be three lowercase letters"));
        }
        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid("A video and a subtitle file are required"));
        }
        let video = &ctx.inputs[0];
        let subtitles = &ctx.inputs[1];
        let base = base_name(&video.filename);
        let extension = extension_of(&video.filename);
        let in_path = stage_input(ctx, 0, &video.filename, &video.data)?;
        let sub_path = stage_input(ctx, 1, &subtitles.filename, &subtitles.data)?;
        let out_name = format!("{base}_subs{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        let to_mp4 = matches!(extension.to_lowercase().as_str(), ".mp4" | ".m4v");

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-i".to_string(),
            sub_path.to_string_lossy().into_owned(),
            "-map".to_string(),
            "0".to_string(),
            "-map".to_string(),
            "1".to_string(),
            "-c:v".to_string(),
            "copy".to_string(),
            "-c:s".to_string(),
            if to_mp4 { "mov_text" } else { "srt" }.to_string(),
            "-metadata:s:s:0".to_string(),
            format!("language={language}"),
        ];
        if !to_mp4 {
            args.push("-map".to_string());
            args.push("0:t?".to_string());
        }
        args.extend(audio_encode_args_for_container(&extension)?);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&extension), &out_path)
    }
}

// ── burn-subtitles ────────────────────────────────────────────────

/// Outil burn-subtitles : incruste les sous-titres dans l'image.
pub struct BurnSubtitles;

impl ToolHandler for BurnSubtitles {
    fn id(&self) -> &'static str {
        "burn-subtitles"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [bounded_int("fontSize", 8.0, 72.0, 24.0)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let font_size = settings
            .get("fontSize")
            .and_then(|v| v.as_f64())
            .unwrap_or(24.0) as i64;

        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid("A video and a subtitle file are required"));
        }
        let video = &ctx.inputs[0];
        let subtitles = &ctx.inputs[1];
        let base = base_name(&video.filename);
        let extension = extension_of(&video.filename);
        let in_path = stage_input(ctx, 0, &video.filename, &video.data)?;
        let sub_path = stage_input(ctx, 1, &subtitles.filename, &subtitles.data)?;
        let out_name = format!("{base}_burned{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let filter = format!(
            "subtitles={}:force_style='FontSize={font_size}'",
            sub_path.to_string_lossy()
        );
        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            filter,
        ];
        args.extend(video_encode_args_for_container(&extension)?);
        args.extend(audio_encode_args_for_container(&extension)?);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&extension), &out_path)
    }
}
