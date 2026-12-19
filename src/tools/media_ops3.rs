//! Outils video et audio, troisieme lot : GIF, sous-titres, couleur, forme
//! d'onde, sonnerie.

use serde_json::{json, Value};

use super::media_ops::{mp4_timescale_args, probe_media, run_ffmpeg, video_codec_args, vp9_encode_args};
use super::media_ops2::format_ffmpeg_seconds;
use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Ecrit l'entree dans le repertoire de travail et rend son chemin.
fn stage_input(
    ctx: &ToolContext,
    index: usize,
    filename: &str,
    data: &[u8],
) -> Result<std::path::PathBuf, ToolError> {
    let safe: String = filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let dir = ctx.scratch_dir.join("media");
    std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
    let path = dir.join(format!("in-{index}-{safe}"));
    std::fs::write(&path, data).map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(path)
}

/// Nom de base d'un fichier (sans extension).
fn base_name(filename: &str) -> String {
    filename
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| filename.to_string())
}

/// Rend le media produit par un outil.
fn media_output(
    filename: &str,
    content_type: &str,
    path: &std::path::Path,
    result: Value,
) -> Result<ToolOutcome, ToolError> {
    let data = std::fs::read(path).map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: content_type.to_string(),
        data,
        warnings: Vec::new(),
            extra_files: Vec::new(),
        result,
    }))
}

/// Champ numerique borne, avec valeur par defaut.
fn number_field(name: &'static str, min: f64, max: f64, default: f64) -> Field {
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

/// Outil video-to-gif : extrait un GIF d'une video.
pub struct VideoToGif;

impl ToolHandler for VideoToGif {
    fn id(&self) -> &'static str {
        "video-to-gif"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "fps",
                kind: FieldKind::Number {
                    min: Some(1.0),
                    max: Some(30.0),
                    integer: true,
                    positive: false,
                    default: Some(12.0),
                },
                required: false,
            },
            Field {
                name: "width",
                kind: FieldKind::Number {
                    min: Some(64.0),
                    max: Some(1280.0),
                    integer: true,
                    positive: false,
                    default: Some(480.0),
                },
                required: false,
            },
            number_field("startS", 0.0, f64::MAX, 0.0),
            Field {
                name: "durationS",
                kind: FieldKind::Number {
                    min: None,
                    max: Some(60.0),
                    integer: false,
                    positive: true,
                    default: Some(5.0),
                },
                required: false,
            },
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let fps = settings.get("fps").and_then(|v| v.as_f64()).unwrap_or(12.0);
        let width = settings.get("width").and_then(|v| v.as_f64()).unwrap_or(480.0);
        let start_s = settings.get("startS").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let duration_s = settings.get("durationS").and_then(|v| v.as_f64()).unwrap_or(5.0);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        if start_s >= info.duration_s.unwrap_or(f64::INFINITY) {
            return Err(ToolError::invalid("Start is beyond the end of the video"));
        }
        let out_name = format!("{base}.gif");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        run_ffmpeg(&[
            "-fflags".to_string(),
            "+genpts".to_string(),
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-ss".to_string(),
            format_ffmpeg_seconds(start_s),
            "-t".to_string(),
            format_ffmpeg_seconds(duration_s),
            "-vf".to_string(),
            format!(
                "fps={fps},scale={width}:-1:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse"
            ),
            out_path.to_string_lossy().into_owned(),
        ])?;
        media_output(&out_name, "image/gif", &out_path, Value::Null)
    }
}

/// Outil gif-to-video : transforme un GIF en video.
pub struct GifToVideo;

impl ToolHandler for GifToVideo {
    fn id(&self) -> &'static str {
        "gif-to-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration("format", &["mp4", "webm", "mov"], Some("mp4"))];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings.get("format").and_then(|v| v.as_str()).unwrap_or("mp4");

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}.{format}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            "scale=trunc(iw/2)*2:trunc(ih/2)*2".to_string(),
        ];
        if format == "webm" {
            args.extend(vp9_encode_args(32)?);
            args.extend(["-pix_fmt".to_string(), "yuv420p".to_string()]);
        } else {
            args.extend(video_codec_args("h264", 20)?);
            args.extend(["-pix_fmt".to_string(), "yuv420p".to_string()]);
            args.extend(mp4_timescale_args(&format!(".{format}")));
            args.extend(["-movflags".to_string(), "+faststart".to_string()]);
        }
        args.push("-an".to_string());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        let content_type = match format {
            "webm" => "video/webm",
            "mov" => "video/quicktime",
            _ => "video/mp4",
        };
        media_output(&out_name, content_type, &out_path, Value::Null)
    }
}

/// Outil extract-subtitles : extrait la piste de sous-titres.
pub struct ExtractSubtitles;

impl ToolHandler for ExtractSubtitles {
    fn id(&self) -> &'static str {
        "extract-subtitles"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration("format", &["srt", "vtt", "ass"], Some("srt"))];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings.get("format").and_then(|v| v.as_str()).unwrap_or("srt");

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}.{format}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let result = run_ffmpeg(&[
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-map".to_string(),
            "0:s:0".to_string(),
            out_path.to_string_lossy().into_owned(),
        ]);
        if let Err(err) = result {
            let detail = err.message.to_lowercase();
            if detail.contains("subtitle encoding currently only possible") {
                return Err(ToolError::invalid_with_code(
                    "SUBTITLE_OCR_REQUIRED",
                    "Image-based subtitle tracks cannot be converted to text subtitles without OCR",
                ));
            }
            if detail.contains("matches no streams") || detail.contains("does not contain any stream") {
                return Err(ToolError::invalid("No subtitle track found in this video"));
            }
            return Err(err);
        }
        let content_type = match format {
            "vtt" => "text/vtt",
            "ass" => "text/x-ssa",
            _ => "application/x-subrip",
        };
        media_output(&out_name, content_type, &out_path, Value::Null)
    }
}

/// Outil video-color : reglages de couleur d'une video.
pub struct VideoColor;

impl ToolHandler for VideoColor {
    fn id(&self) -> &'static str {
        "video-color"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            number_field("brightness", -1.0, 1.0, 0.0),
            number_field("contrast", 0.0, 4.0, 1.0),
            number_field("saturation", 0.0, 3.0, 1.0),
            number_field("gamma", 0.1, 10.0, 1.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let brightness = settings.get("brightness").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let contrast = settings.get("contrast").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let saturation = settings.get("saturation").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let gamma = settings.get("gamma").and_then(|v| v.as_f64()).unwrap_or(1.0);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_color.mp4");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            format!("eq=brightness={brightness}:contrast={contrast}:saturation={saturation}:gamma={gamma}"),
        ];
        args.extend(video_codec_args("h264", 20)?);
        args.extend(["-pix_fmt".to_string(), "yuv420p".to_string()]);
        args.extend(mp4_timescale_args(".mp4"));
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, "video/mp4", &out_path, Value::Null)
    }
}

/// Outil waveform-image : dessine la forme d'onde d'un audio.
pub struct WaveformImage;

impl ToolHandler for WaveformImage {
    fn id(&self) -> &'static str {
        "waveform-image"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            number_field("width", 256.0, 3840.0, 1024.0),
            number_field("height", 64.0, 1080.0, 256.0),
            Field {
                name: "color",
                kind: schema::FieldKind::Text {
                    min_len: None,
                    max_len: None,
                    default: Some("#4f46e5".to_string()),
                },
                required: false,
            },
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let width = settings.get("width").and_then(|v| v.as_f64()).unwrap_or(1024.0);
        let height = settings.get("height").and_then(|v| v.as_f64()).unwrap_or(256.0);
        let color = settings
            .get("color")
            .and_then(|v| v.as_str())
            .unwrap_or("#4f46e5")
            .replace('#', "0x");

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_waveform.png");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        run_ffmpeg(&[
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-filter_complex".to_string(),
            format!("showwavespic=s={width}x{height}:colors={color}"),
            "-frames:v".to_string(),
            "1".to_string(),
            out_path.to_string_lossy().into_owned(),
        ])?;
        media_output(&out_name, "image/png", &out_path, Value::Null)
    }
}

/// Outil ringtone-maker : decoupe une sonnerie.
pub struct RingtoneMaker;

impl ToolHandler for RingtoneMaker {
    fn id(&self) -> &'static str {
        "ringtone-maker"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            number_field("startS", 0.0, f64::MAX, 0.0),
            number_field("durationS", 1.0, 30.0, 30.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let start_s = settings.get("startS").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let duration_s = settings.get("durationS").and_then(|v| v.as_f64()).unwrap_or(30.0);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        if start_s >= info.duration_s.unwrap_or(f64::INFINITY) {
            return Err(ToolError::invalid("Start is beyond the end of the audio"));
        }
        let out_name = format!("{base}.m4r");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        run_ffmpeg(&[
            "-ss".to_string(),
            format_ffmpeg_seconds(start_s),
            "-t".to_string(),
            format_ffmpeg_seconds(duration_s),
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vn".to_string(),
            "-c:a".to_string(),
            "aac".to_string(),
            "-b:a".to_string(),
            "192k".to_string(),
            "-f".to_string(),
            "ipod".to_string(),
            out_path.to_string_lossy().into_owned(),
        ])?;
        media_output(&out_name, "audio/mp4", &out_path, Value::Null)
    }
}
