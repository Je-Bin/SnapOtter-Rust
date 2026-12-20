//! Outils video et audio, pilotés par ffmpeg.
//!
//! Les commandes, les encodeurs et la classification des erreurs sont
//! repris de packages/media-engine et de apps/api/src/lib/media-tool.ts de
//! l'instance en service.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use serde_json::{json, Value};

use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Code d'erreur quand le media d'entree est illisible.
pub const MEDIA_UNDECODABLE: &str = "MEDIA_UNDECODABLE";
/// Code d'erreur quand le serveur n'a pas le filtre ou l'encodeur necessaire.
pub const ENGINE_UNAVAILABLE: &str = "ENGINE_UNAVAILABLE";

/// Chemin du binaire ffmpeg.
fn ffmpeg_binary() -> String {
    std::env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".to_string())
}

/// Chemin du binaire ffprobe.
fn ffprobe_binary() -> String {
    std::env::var("FFPROBE_PATH").unwrap_or_else(|_| "ffprobe".to_string())
}

/// Encodeurs disponibles dans la compilation ffmpeg.
fn encoder_names() -> &'static HashSet<String> {
    static NAMES: OnceLock<HashSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let output = Command::new(ffmpeg_binary())
            .arg("-hide_banner")
            .arg("-encoders")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        let mut names = HashSet::new();
        if let Ok(output) = output {
            let text = String::from_utf8_lossy(&output.stdout);
            for line in text.lines() {
                let trimmed = line.trim_start();
                if trimmed.is_empty() || !trimmed.starts_with(|c: char| c.is_ascii_uppercase() || c == '.') {
                    continue;
                }
                let mut parts = trimmed.split_whitespace();
                let flags = parts.next().unwrap_or_default();
                let name = parts.next().unwrap_or_default();
                if flags.len() == 6 && !name.is_empty() {
                    names.insert(name.to_string());
                }
            }
        }
        names
    })
}

/// Encodeur logiciel pour une cible.
fn software_encoder(target: &str) -> &'static str {
    match target {
        "h264" => "libx264",
        "hevc" => "libx265",
        "av1" => "libsvtav1",
        "vp9" => "libvpx-vp9",
        "aac" => "aac",
        "opus" => "libopus",
        "mp3" => "libmp3lame",
        "vorbis" => "libvorbis",
        "theora" => "libtheora",
        "webp" => "libwebp_anim",
        "av1-alpha" => "libaom-av1",
        _ => "aac",
    }
}

/// Encodeur retenu pour une cible, comme resolveEncoder en amont.
pub fn resolve_encoder(target: &str) -> Result<String, ToolError> {
    let names = encoder_names();
    // Une famille materielle peut etre demandee (SNAPOTTER_HW_ACCEL), mais
    // seule si la compilation la contient.
    let accel = std::env::var("SNAPOTTER_HW_ACCEL")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let hardware = match (accel.as_str(), target) {
        ("nvenc", "h264") => Some("h264_nvenc"),
        ("nvenc", "hevc") => Some("hevc_nvenc"),
        ("nvenc", "av1") => Some("av1_nvenc"),
        ("vaapi", "h264") => Some("h264_vaapi"),
        ("vaapi", "hevc") => Some("hevc_vaapi"),
        _ => None,
    };
    if let Some(name) = hardware {
        if names.contains(name) {
            return Ok(name.to_string());
        }
    }
    let software = software_encoder(target);
    if names.is_empty() || names.contains(software) {
        Ok(software.to_string())
    } else {
        Err(ToolError::unsupported(format!(
            "ffmpeg is missing the {software} encoder",
        )))
    }
}

/// Arguments de controle du debit, selon la famille de l'encodeur.
fn rate_control_args(encoder: &str, crf: u32) -> Vec<String> {
    let quality = crf.max(1).to_string();
    if encoder.ends_with("_nvenc") {
        vec![
            "-rc".into(),
            "vbr".into(),
            "-cq".into(),
            quality,
            "-b:v".into(),
            "0".into(),
            "-preset".into(),
            "p5".into(),
        ]
    } else if encoder.ends_with("_vaapi") {
        vec!["-rc_mode".into(), "CQP".into(), "-qp".into(), quality]
    } else {
        vec![
            "-crf".into(),
            crf.to_string(),
            "-preset".into(),
            "medium".into(),
        ]
    }
}

/// Arguments d'encodage video pour une cible et un CRF.
pub fn video_codec_args(target: &str, crf: u32) -> Result<Vec<String>, ToolError> {
    let encoder = resolve_encoder(target)?;
    let mut args = vec!["-c:v".to_string(), encoder.clone()];
    args.extend(rate_control_args(&encoder, crf));
    Ok(args)
}

/// Arguments libvpx-vp9 en qualite constante.
pub fn vp9_encode_args(crf: u32) -> Result<Vec<String>, ToolError> {
    let encoder = resolve_encoder("vp9")?;
    Ok(vec![
        "-c:v".into(),
        encoder,
        "-crf".into(),
        crf.to_string(),
        "-b:v".into(),
        "0".into(),
        "-deadline".into(),
        "good".into(),
        "-cpu-used".into(),
        "4".into(),
        "-row-mt".into(),
        "1".into(),
    ])
}

/// Echelle de temps fixe pour les sorties mp4/mov.
pub fn mp4_timescale_args(ext: &str) -> Vec<String> {
    let lower = ext.to_ascii_lowercase();
    if lower == ".mp4" || lower == ".m4v" || lower == ".mov" {
        vec!["-video_track_timescale".into(), "90000".into()]
    } else {
        Vec::new()
    }
}

/// Arguments d'encodage video valides pour le conteneur de sortie.
pub fn video_encode_args_for_container(ext: &str) -> Result<Vec<String>, ToolError> {
    let lower = ext.to_ascii_lowercase();
    if lower == ".mpg" || lower == ".mpeg" {
        return Ok(vec![
            "-c:v".into(),
            "mpeg2video".into(),
            "-q:v".into(),
            "4".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ]);
    }
    if lower == ".webm" {
        return vp9_encode_args(30);
    }
    if lower == ".ogv" || lower == ".ogg" {
        let encoder = resolve_encoder("theora")?;
        return Ok(vec!["-c:v".into(), encoder, "-q:v".into(), "7".into()]);
    }
    let mut args = video_codec_args("h264", 20)?;
    args.push("-pix_fmt".into());
    args.push("yuv420p".into());
    args.extend(mp4_timescale_args(&lower));
    Ok(args)
}

/// Arguments d'encodage audio valides pour le conteneur de sortie.
pub fn audio_encode_args_for_container(ext: &str) -> Result<Vec<String>, ToolError> {
    let lower = ext.to_ascii_lowercase();
    if lower == ".mpg" || lower == ".mpeg" {
        return Ok(vec!["-c:a".into(), "mp2".into(), "-b:a".into(), "192k".into()]);
    }
    if lower == ".webm" {
        let encoder = resolve_encoder("opus")?;
        return Ok(vec!["-c:a".into(), encoder]);
    }
    if lower == ".ogv" || lower == ".ogg" {
        let encoder = resolve_encoder("vorbis")?;
        return Ok(vec!["-c:a".into(), encoder]);
    }
    let encoder = resolve_encoder("aac")?;
    Ok(vec!["-c:a".into(), encoder])
}

/// Type MIME d'une video, par extension.
pub fn video_content_type(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        ".mp4" | ".m4v" => "video/mp4",
        ".mov" => "video/quicktime",
        ".webm" => "video/webm",
        ".mkv" => "video/x-matroska",
        ".avi" => "video/x-msvideo",
        ".3gp" => "video/3gpg",
        ".flv" => "video/x-flv",
        ".wmv" => "video/x-ms-wmv",
        ".mpg" | ".mpeg" => "video/mpeg",
        ".ts" | ".mts" | ".m2ts" => "video/mp2t",
        ".ogv" => "video/ogg",
        _ => "video/mp4",
    }
}

/// Sortie audio reencodee : extension, type MIME et arguments d encodage,
/// d apres l extension de la source, comme l amont (AUDIO_OUTPUTS).
///
/// L amont ne se contente pas du conteneur : un WAV reste du PCM, un FLAC
/// reste du FLAC, et les sources non reencodables retombent sur le MP3.
pub fn audio_output_for_source(
    ext: &str,
    info: &MediaInfo,
) -> Result<(String, &'static str, Vec<String>), ToolError> {
    let lower = ext.to_ascii_lowercase();
    let (out_ext, content_type, args) = match lower.as_str() {
        ".wav" => (
            ".wav",
            "audio/wav",
            vec!["-c:a".to_string(), wav_pcm_codec(info).to_string()],
        ),
        ".ogg" => {
            let encoder = resolve_encoder("vorbis")?;
            (
                ".ogg",
                "audio/ogg",
                vec!["-c:a".into(), encoder, "-q:a".into(), "6".into()],
            )
        }
        ".opus" => {
            let encoder = resolve_encoder("opus")?;
            (
                ".opus",
                "audio/opus",
                vec!["-c:a".into(), encoder, "-b:a".into(), "128k".into()],
            )
        }
        ".flac" => (".flac", "audio/flac", vec!["-c:a".into(), "flac".into()]),
        ".m4a" => (
            ".m4a",
            "audio/mp4",
            vec!["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()],
        ),
        ".aac" => (
            ".m4a",
            "audio/mp4",
            vec!["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()],
        ),
        ".aiff" | ".aif" => {
            // L'AIFF est en PCM big-endian : la profondeur du WAV, en version be.
            let codec = wav_pcm_codec(info).replace("le", "be");
            (
                if lower == ".aif" { ".aif" } else { ".aiff" },
                "audio/aiff",
                vec!["-c:a".into(), codec],
            )
        }
        _ => {
            let encoder = resolve_encoder("mp3")?;
            (
                ".mp3",
                "audio/mpeg",
                vec!["-c:a".into(), encoder, "-b:a".into(), "192k".into()],
            )
        }
    };
    Ok((out_ext.to_string(), content_type, args))
}

/// Arguments d encodage audio pour une source audio : le codec suit la
/// source, comme l amont (un WAV reste du PCM, un FLAC du FLAC).
pub fn audio_encode_args_for_audio_source(
    ext: &str,
    info: &MediaInfo,
) -> Result<Vec<String>, ToolError> {
    Ok(audio_output_for_source(ext, info)?.2)
}

/// Type MIME d'un audio, par extension.
pub fn audio_content_type(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        ".mp3" => "audio/mpeg",
        ".wav" => "audio/wav",
        ".ogg" => "audio/ogg",
        ".flac" => "audio/flac",
        ".m4a" => "audio/mp4",
        ".aac" => "audio/aac",
        ".aiff" | ".aif" => "audio/aiff",
        ".opus" => "audio/opus",
        _ => "audio/mpeg",
    }
}

/// Execute ffmpeg sur les arguments donnes.
pub fn run_ffmpeg(args: &[String]) -> Result<String, ToolError> {
    let mut command = Command::new(ffmpeg_binary());
    command
        .arg("-hide_banner")
        .arg("-nostdin")
        .arg("-y")
        .args(args)
        .arg("-progress")
        .arg("pipe:1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = match command.output() {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ToolError::unsupported(
                "ffmpeg binary not found (set FFMPEG_PATH or install ffmpeg)",
            ));
        }
        Err(err) => return Err(ToolError::failed(format!("spawn ffmpeg: {err}"))),
    };
    let _stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if output.status.success() {
        return Ok(stderr);
    }
    let lower = stderr.to_lowercase();
    // Un filtre absent est une capacite manquante du serveur, pas un fichier
    // invalide : c'est repondu 503 par l'amont.
    if lower.contains("no such filter:") || lower.contains("filter not found") {
        return Err(ToolError::unsupported(
            "This server's ffmpeg is missing a filter the operation needs",
        ));
    }
    let input_fault = lower.contains("received no packets")
        || lower.contains("invalid data found when processing input")
        || lower.contains("could not find codec parameters")
        || lower.contains("moov atom not found");
    let detail: String = stderr.chars().rev().take(1000).collect::<String>().chars().rev().collect();
    if input_fault {
        return Err(ToolError::invalid_with_code(
            MEDIA_UNDECODABLE,
            format!("ffmpeg failed: {detail}"),
        ));
    }
    Err(ToolError::failed(format!("ffmpeg failed: {detail}")))
}

/// Information sur un flux media.
#[derive(Debug, Clone, Default)]
pub struct MediaInfo {
    pub duration_s: Option<f64>,
    pub has_audio: bool,
    pub has_video: bool,
    pub audio_bits_per_sample: Option<u32>,
    /// Nombre de canaux de la piste audio.
    pub audio_channels: Option<u32>,
    pub audio_sample_fmt: Option<String>,
    /// Nom du conteneur tel que ffprobe le rapporte (wav, mp4...).
    pub container: String,
    /// Debit en kbps, arrondi.
    pub bitrate_kbps: Option<i64>,
    /// Etiquettes du conteneur, cles en minuscules.
    pub tags: Vec<(String, String)>,
    /// Dimensions de la premiere piste video.
    pub video_dimensions: Option<(u32, u32)>,
    /// Frequence d'echantillonnage de la piste audio.
    pub audio_sample_rate: Option<u32>,
}

/// Sonde un fichier media avec ffprobe.
pub fn probe_media(path: &Path) -> Result<MediaInfo, ToolError> {
    let output = Command::new(ffprobe_binary())
        .args([
            "-v", "quiet",
            "-print_format", "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                ToolError::unsupported("ffprobe binary not found (set FFPROBE_PATH or install ffmpeg)")
            } else {
                ToolError::failed(format!("spawn ffprobe: {err}"))
            }
        })?;
    if !output.status.success() {
        return Err(ToolError::invalid_with_code(
            MEDIA_UNDECODABLE,
            "The media file could not be read",
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|e| ToolError::failed(format!("ffprobe returned invalid JSON: {e}")))?;
    let mut info = MediaInfo {
        duration_s: parsed
            .get("format")
            .and_then(|f| f.get("duration"))
            .and_then(|d| d.as_str())
            .and_then(|d| d.parse::<f64>().ok()),
        container: parsed
            .get("format")
            .and_then(|f| f.get("format_name"))
            .and_then(|f| f.as_str())
            .unwrap_or("unknown")
            .to_string(),
        bitrate_kbps: parsed
            .get("format")
            .and_then(|f| f.get("bit_rate"))
            .and_then(|b| b.as_str())
            .and_then(|b| b.parse::<f64>().ok())
            .map(|b| (b / 1000.0).round() as i64),
        ..MediaInfo::default()
    };
    if let Some(tags) = parsed
        .get("format")
        .and_then(|f| f.get("tags"))
        .and_then(|t| t.as_object())
    {
        for (key, value) in tags {
            if let Some(text) = value.as_str() {
                if !text.is_empty() {
                    info.tags.push((key.to_lowercase(), text.to_string()));
                }
            }
        }
    }
    if let Some(streams) = parsed.get("streams").and_then(|s| s.as_array()) {
        for stream in streams {
            match stream.get("codec_type").and_then(|c| c.as_str()) {
                Some("audio") => {
                    info.has_audio = true;
                    if info.audio_channels.is_none() {
                        info.audio_channels = stream.get("channels").and_then(|c| c.as_u64()).map(|c| c as u32);
                    }
                    if info.audio_sample_rate.is_none() {
                        info.audio_sample_rate = stream
                            .get("sample_rate")
                            .and_then(|r| r.as_str())
                            .and_then(|r| r.parse().ok());
                    }
                    if info.audio_bits_per_sample.is_none() {
                        info.audio_bits_per_sample = stream
                            .get("bits_per_sample")
                            .and_then(|b| b.as_str())
                            .and_then(|b| b.parse().ok());
                    }
                    if info.audio_sample_fmt.is_none() {
                        info.audio_sample_fmt = stream
                            .get("sample_fmt")
                            .and_then(|f| f.as_str())
                            .map(|f| f.to_string());
                    }
                }
                Some("video") => {
                    info.has_video = true;
                    if info.video_dimensions.is_none() {
                        let width = stream.get("width").and_then(|w| w.as_u64()).unwrap_or(0) as u32;
                        let height = stream.get("height").and_then(|h| h.as_u64()).unwrap_or(0) as u32;
                        info.video_dimensions = Some((width, height));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(info)
}

/// Ecrit l'entree dans le repertoire de travail et rend son chemin.
pub fn stage_input(ctx: &ToolContext, index: usize, filename: &str, data: &[u8]) -> Result<PathBuf, ToolError> {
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
pub fn base_name(filename: &str) -> String {
    filename
        .rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| filename.to_string())
}

/// Extension d'un fichier, point compris.
pub fn extension_of(filename: &str) -> String {
    match filename.rsplit_once('.') {
        Some((_, ext)) => format!(".{}", ext.to_ascii_lowercase()),
        None => String::new(),
    }
}

/// Payload de metadonnees, comme l'amont le rend dans sa reponse.
pub fn metadata_payload(info: &MediaInfo) -> Value {
    let mut tags = serde_json::Map::new();
    for (key, value) in &info.tags {
        tags.insert(key.clone(), Value::String(value.clone()));
    }
    json!({
        "container": info.container,
        "durationS": info.duration_s,
        "bitrateKbps": info.bitrate_kbps,
        "tags": tags,
    })
}

/// Rend le media produit par un outil.
pub fn media_output(filename: &str, content_type: &str, path: &Path) -> Result<ToolOutcome, ToolError> {
    let data = std::fs::read(path).map_err(|e| ToolError::failed(e.to_string()))?;
    Ok(ToolOutcome::File(ToolOutput {
        filename: filename.to_string(),
        content_type: content_type.to_string(),
        data,
        warnings: Vec::new(),
            extra_files: Vec::new(),
        result: Value::Null,
    }))
}

/// Outil convert-video : convertit une video.
pub struct ConvertVideo;

impl ToolHandler for ConvertVideo {
    fn id(&self) -> &'static str {
        "convert-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("format", &["mp4", "mov", "webm", "avi", "mkv"], Some("mp4")),
            Field::enumeration("quality", &["high", "balanced", "small"], Some("balanced")),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings.get("format").and_then(|v| v.as_str()).unwrap_or("mp4");
        let quality = settings.get("quality").and_then(|v| v.as_str()).unwrap_or("balanced");
        let (h264_crf, vp9_crf) = match quality {
            "high" => (18, 24),
            "small" => (28, 40),
            _ => (23, 32),
        };

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}.{format}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let args = match format {
            "webm" => {
                let mut args = vec!["-i".to_string(), in_path.to_string_lossy().into_owned()];
                args.extend(vp9_encode_args(vp9_crf)?);
                args.push("-c:a".into());
                args.push(resolve_encoder("opus")?);
                args.push(out_path.to_string_lossy().into_owned());
                args
            }
            "avi" => {
                let mut args = vec!["-i".to_string(), in_path.to_string_lossy().into_owned()];
                args.extend(video_codec_args("h264", h264_crf)?);
                args.extend(["-pix_fmt".into(), "yuv420p".into()]);
                args.push("-c:a".into());
                args.push(resolve_encoder("mp3")?);
                args.extend(["-b:a".into(), "192k".into()]);
                args.push(out_path.to_string_lossy().into_owned());
                args
            }
            "mkv" => {
                let mut args = vec!["-i".to_string(), in_path.to_string_lossy().into_owned()];
                args.extend(video_codec_args("h264", h264_crf)?);
                args.extend(["-pix_fmt".into(), "yuv420p".into()]);
                args.push("-c:a".into());
                args.push(resolve_encoder("aac")?);
                args.extend(["-b:a".into(), "128k".into()]);
                args.push(out_path.to_string_lossy().into_owned());
                args
            }
            _ => {
                let mut args = vec!["-i".to_string(), in_path.to_string_lossy().into_owned()];
                args.extend(video_codec_args("h264", h264_crf)?);
                args.extend(["-pix_fmt".into(), "yuv420p".into()]);
                args.extend(mp4_timescale_args(&format!(".{format}")));
                args.push("-c:a".into());
                args.push(resolve_encoder("aac")?);
                args.extend(["-b:a".into(), "128k".into()]);
                args.extend(["-movflags".into(), "+faststart".into()]);
                args.push(out_path.to_string_lossy().into_owned());
                args
            }
        };
        run_ffmpeg(&args)?;
        let content_type = match format {
            "mov" => "video/quicktime",
            "webm" => "video/webm",
            "avi" => "video/x-msvideo",
            "mkv" => "video/x-matroska",
            _ => "video/mp4",
        };
        media_output(&out_name, content_type, &out_path)
    }
}

/// Outil resize-video : redimensionne une video.
pub struct ResizeVideo;

impl ToolHandler for ResizeVideo {
    fn id(&self) -> &'static str {
        "resize-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "width",
                kind: FieldKind::Number {
                    min: Some(16.0),
                    max: Some(7680.0),
                    integer: true,
                    positive: false,
                    default: None,
                },
                required: false,
            },
            Field {
                name: "height",
                kind: FieldKind::Number {
                    min: Some(16.0),
                    max: Some(4320.0),
                    integer: true,
                    positive: false,
                    default: None,
                },
                required: false,
            },
            Field::enumeration(
                "preset",
                &["custom", "2160p", "1440p", "1080p", "720p", "480p", "360p"],
                Some("custom"),
            ),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let preset = settings.get("preset").and_then(|v| v.as_str()).unwrap_or("custom");
        let width = settings.get("width").and_then(|v| v.as_f64());
        let height = settings.get("height").and_then(|v| v.as_f64());
        if preset == "custom" && width.is_none() && height.is_none() {
            return Err(ToolError::invalid_at("width", "Set a width, height, or preset"));
        }

        let (w, h) = match preset {
            "2160p" => ("-2".to_string(), "2160".to_string()),
            "1440p" => ("-2".to_string(), "1440".to_string()),
            "1080p" => ("-2".to_string(), "1080".to_string()),
            "720p" => ("-2".to_string(), "720".to_string()),
            "480p" => ("-2".to_string(), "480".to_string()),
            "360p" => ("-2".to_string(), "360".to_string()),
            _ => (
                width.map(|v| v.round().to_string()).unwrap_or_else(|| "-2".into()),
                height.map(|v| v.round().to_string()).unwrap_or_else(|| "-2".into()),
            ),
        };

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_resized{orig_ext}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            format!("scale={w}:{h}:flags=lanczos"),
        ];
        args.extend(video_encode_args_for_container(&orig_ext)?);
        args.extend(["-c:a".into(), "copy".into()]);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&orig_ext), &out_path)
    }
}

/// Outil rotate-video : tourne ou retourne une video.
pub struct RotateVideo;

impl ToolHandler for RotateVideo {
    fn id(&self) -> &'static str {
        "rotate-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration(
            "transform",
            &["cw90", "ccw90", "180", "hflip", "vflip"],
            None,
        )];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let transform = settings
            .get("transform")
            .and_then(|v| v.as_str())
            .unwrap_or("cw90");
        let filter = match transform {
            "cw90" => "transpose=1",
            "ccw90" => "transpose=2",
            "180" => "transpose=1,transpose=1",
            "hflip" => "hflip",
            "vflip" => "vflip",
            _ => "transpose=1",
        };

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_rotated{orig_ext}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            filter.to_string(),
        ];
        args.extend(video_encode_args_for_container(&orig_ext)?);
        args.extend(["-c:a".into(), "copy".into()]);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&orig_ext), &out_path)
    }
}

/// Outil mute-video : retire la piste audio.
pub struct MuteVideo;

impl ToolHandler for MuteVideo {
    fn id(&self) -> &'static str {
        "mute-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_muted{orig_ext}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        run_ffmpeg(&[
            "-i".into(),
            in_path.to_string_lossy().into_owned(),
            "-c".into(),
            "copy".into(),
            "-an".into(),
            out_path.to_string_lossy().into_owned(),
        ])?;
        media_output(&out_name, video_content_type(&orig_ext), &out_path)
    }
}

/// Outil volume-adjust : regle le volume.
pub struct VolumeAdjust;

impl ToolHandler for VolumeAdjust {
    fn id(&self) -> &'static str {
        "volume-adjust"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field {
            name: "gainDb",
            kind: FieldKind::Number {
                min: Some(-30.0),
                max: Some(30.0),
                integer: false,
                positive: false,
                default: Some(3.0),
            },
            required: false,
        }];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let gain = settings.get("gainDb").and_then(|v| v.as_f64()).unwrap_or(3.0);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        // La resolution de la source est conservee, comme l amont.
        let info = probe_media(&in_path).unwrap_or_default();
        let (out_ext, content_type, encode_args) = audio_output_for_source(&orig_ext, &info)?;
        let out_name = format!("{base}_volume{out_ext}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-af".to_string(),
            format!("volume={gain}dB"),
        ];
        args.extend(encode_args);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, content_type, &out_path)
    }
}

/// Outil extract-audio : extrait la piste audio.
pub struct ExtractAudio;

impl ToolHandler for ExtractAudio {
    fn id(&self) -> &'static str {
        "extract-audio"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration("format", &["mp3", "wav", "m4a", "ogg"], Some("mp3"))];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings.get("format").and_then(|v| v.as_str()).unwrap_or("mp3");

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        if !info.has_audio {
            return Err(ToolError::invalid_with_code(
                "NO_AUDIO_TRACK",
                "This file has no audio track",
            ));
        }
        let out_name = format!("{base}.{format}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec!["-i".to_string(), in_path.to_string_lossy().into_owned(), "-vn".to_string()];
        match format {
            "mp3" => {
                args.push("-c:a".into());
                args.push(resolve_encoder("mp3")?);
                args.extend(["-b:a".into(), "192k".into()]);
            }
            "wav" => {
                args.push("-c:a".into());
                args.push(wav_pcm_codec(&info).to_string());
            }
            "m4a" => {
                args.push("-c:a".into());
                args.push("aac".into());
                args.extend(["-b:a".into(), "192k".into()]);
            }
            _ => {
                args.push("-c:a".into());
                args.push(resolve_encoder("vorbis")?);
                args.extend(["-q:a".into(), "5".into()]);
            }
        }
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        let content_type = match format {
            "wav" => "audio/wav",
            "m4a" => "audio/mp4",
            "ogg" => "audio/ogg",
            _ => "audio/mpeg",
        };
        media_output(&out_name, content_type, &out_path)
    }
}

/// Codec PCM pour un WAV, en gardant la resolution de la source.
fn wav_pcm_codec(info: &MediaInfo) -> &'static str {
    let bits = info.audio_bits_per_sample.unwrap_or(0);
    if bits <= 16 {
        return "pcm_s16le";
    }
    let float = info
        .audio_sample_fmt
        .as_deref()
        .map(|fmt| fmt.starts_with("flt") || fmt.starts_with("dbl"))
        .unwrap_or(false);
    if float {
        "pcm_f32le"
    } else if bits > 24 {
        "pcm_s32le"
    } else {
        "pcm_s24le"
    }
}

/// Outil convert-audio : convertit un fichier audio.
pub struct ConvertAudio;

impl ToolHandler for ConvertAudio {
    fn id(&self) -> &'static str {
        "convert-audio"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("format", &["mp3", "wav", "ogg", "flac", "m4a"], Some("mp3")),
            Field {
                name: "bitrateKbps",
                kind: FieldKind::Number {
                    min: Some(32.0),
                    max: Some(320.0),
                    integer: true,
                    positive: false,
                    default: Some(192.0),
                },
                required: false,
            },
            Field {
                name: "sampleRate",
                kind: FieldKind::Number {
                    min: None,
                    max: None,
                    integer: true,
                    positive: false,
                    default: None,
                },
                required: false,
            },
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings.get("format").and_then(|v| v.as_str()).unwrap_or("mp3");
        let bitrate = settings.get("bitrateKbps").and_then(|v| v.as_f64()).unwrap_or(192.0);
        let sample_rate = settings.get("sampleRate").and_then(|v| v.as_f64()).map(|v| v as u32);
        if let Some(rate) = sample_rate {
            if !matches!(rate, 8000 | 16000 | 22050 | 32000 | 44100 | 48000 | 96000) {
                return Err(ToolError::invalid_at(
                    "sampleRate",
                    "must be one of 8000, 16000, 22050, 32000, 44100, 48000, 96000",
                ));
            }
            if format == "mp3" {
                if rate == 96000 {
                    return Err(ToolError::invalid_at(
                        "sampleRate",
                        "MP3 output supports sample rates up to 48000 Hz",
                    ));
                }
                let cap = mp3_bitrate_cap(rate);
                if let Some(cap) = cap {
                    if bitrate > cap as f64 {
                        return Err(ToolError::invalid_at(
                            "bitrateKbps",
                            format!("MP3 at {rate} Hz supports at most {cap} kbps"),
                        ));
                    }
                }
            }
        }

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let out_name = format!("{base}.{format}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec!["-i".to_string(), in_path.to_string_lossy().into_owned(), "-vn".to_string()];
        match format {
            "mp3" => {
                args.push("-c:a".into());
                args.push(resolve_encoder("mp3")?);
                args.extend(["-b:a".into(), format!("{bitrate}k").into()]);
            }
            "wav" => {
                args.push("-c:a".into());
                args.push(wav_pcm_codec(&info).to_string());
            }
            "ogg" => {
                args.push("-c:a".into());
                args.push(resolve_encoder("vorbis")?);
                args.extend(["-q:a".into(), "5".into()]);
            }
            "flac" => {
                args.push("-c:a".into());
                args.push("flac".into());
            }
            _ => {
                args.push("-c:a".into());
                args.push(resolve_encoder("aac")?);
                args.extend(["-b:a".into(), format!("{bitrate}k").into()]);
            }
        }
        if let Some(rate) = sample_rate {
            args.push("-ar".into());
            args.push(rate.to_string());
        }
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        let content_type = match format {
            "wav" => "audio/wav",
            "ogg" => "audio/ogg",
            "flac" => "audio/flac",
            "m4a" => "audio/mp4",
            _ => "audio/mpeg",
        };
        media_output(&out_name, content_type, &out_path)
    }
}

/// Debit maximal d'un MP3 selon la frequence d'echantillonnage.
fn mp3_bitrate_cap(rate: u32) -> Option<u32> {
    match rate {
        8000 => Some(160),
        16000 => Some(320),
        22050 => Some(320),
        32000 => Some(320),
        44100 => Some(320),
        48000 => Some(320),
        _ => None,
    }
}

/// Outil video-metadata : retire les etiquettes d'une video.
pub struct VideoMetadata;

impl ToolHandler for VideoMetadata {
    fn id(&self) -> &'static str {
        "video-metadata"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_clean{orig_ext}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        run_ffmpeg(&[
            "-i".into(),
            in_path.to_string_lossy().into_owned(),
            "-map".into(),
            "0".into(),
            "-map_metadata".into(),
            "-1".into(),
            "-c".into(),
            "copy".into(),
            out_path.to_string_lossy().into_owned(),
        ])?;
        let out_info = probe_media(&out_path)?;
        let mut outcome = media_output(&out_name, video_content_type(&orig_ext), &out_path)?;
        if let ToolOutcome::File(file) = &mut outcome {
            file.result = json!({ "metadata": metadata_payload(&out_info) });
        }
        Ok(outcome)
    }
}

/// Outil audio-metadata : nettoie ou pose les etiquettes d'un audio.
pub struct AudioMetadata;

impl ToolHandler for AudioMetadata {
    fn id(&self) -> &'static str {
        "audio-metadata"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::boolean("strip", false),
            Field::text("title", None),
            Field::text("artist", None),
            Field::text("album", None),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let strip = settings.get("strip").and_then(|v| v.as_bool()).unwrap_or(false);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_metadata{orig_ext}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec!["-i".to_string(), in_path.to_string_lossy().into_owned()];
        if strip {
            args.extend(["-map_metadata".into(), "-1".into()]);
        }
        for key in ["title", "artist", "album"] {
            if let Some(value) = settings.get(key).and_then(|v| v.as_str()) {
                args.push("-metadata".into());
                args.push(format!("{key}={value}"));
            }
        }
        args.extend(["-c".into(), "copy".into()]);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        let out_info = probe_media(&out_path)?;
        let mut outcome = media_output(&out_name, audio_content_type(&orig_ext), &out_path)?;
        if let ToolOutcome::File(file) = &mut outcome {
            file.result = json!({ "metadata": metadata_payload(&out_info) });
        }
        Ok(outcome)
    }
}