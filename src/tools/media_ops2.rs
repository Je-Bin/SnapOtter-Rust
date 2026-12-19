//! Outils video et audio, deuxieme lot : fusion, compression, vitesse,
//! decoupe, fondu, silences, normalisation.

use serde_json::Value;

use super::media_ops::{
    mp4_timescale_args, probe_media, resolve_encoder, run_ffmpeg, video_codec_args,
    video_content_type, video_encode_args_for_container, MediaInfo,
};
use super::schema::{self, Field, FieldKind};
use super::{ToolContext, ToolError, ToolHandler, ToolOutcome, ToolOutput, ToolResult};

/// Fenetre minimale conservee par une decoupe.
pub const MIN_TRIM_WINDOW_S: f64 = 0.1;

/// Chaine atempo : ffmpeg n'accepte que 0.5 a 100 par filtre.
pub fn build_atempo_chain(factor: f64) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut f = factor;
    while f < 0.5 {
        parts.push("atempo=0.5".to_string());
        f /= 0.5;
    }
    parts.push(format!("atempo={f}"));
    parts.join(",")
}

/// Secondes au format decimal accepte par ffmpeg.
pub fn format_ffmpeg_seconds(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    let mut text = format!("{value:.6}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    if text == "-0" {
        "0".to_string()
    } else {
        text
    }
}

/// Sortie audio conservee : extension, type MIME et arguments d'encodage.
pub struct AudioOutput {
    pub ext: String,
    pub content_type: String,
    pub encode_args: Vec<String>,
}

/// Codec PCM du WAV, en gardant la profondeur de la source.
fn wav_pcm_codec(info: Option<&MediaInfo>) -> String {
    let bits = info.and_then(|i| i.audio_bits_per_sample).unwrap_or(0);
    if bits <= 16 {
        return "pcm_s16le".to_string();
    }
    let float = info
        .and_then(|i| i.audio_sample_fmt.as_deref())
        .map(|fmt| fmt.starts_with("flt") || fmt.starts_with("dbl"))
        .unwrap_or(false);
    if float {
        "pcm_f32le".to_string()
    } else if bits > 24 {
        "pcm_s32le".to_string()
    } else {
        "pcm_s24le".to_string()
    }
}

/// Sortie audio pour une extension source, comme audioOutputFor en amont.
pub fn audio_output_for(src_ext: &str, info: Option<&MediaInfo>) -> AudioOutput {
    let lower = src_ext.to_ascii_lowercase();
    let (ext, content_type) = match lower.as_str() {
        ".wav" => (".wav", "audio/wav"),
        ".ogg" | ".oga" => (".ogg", "audio/ogg"),
        ".flac" => (".flac", "audio/flac"),
        ".m4a" => (".m4a", "audio/mp4"),
        ".aac" => (".aac", "audio/aac"),
        ".opus" => (".opus", "audio/opus"),
        ".aiff" | ".aif" => (".aif", "audio/aiff"),
        _ => (".mp3", "audio/mpeg"),
    };
    let encode_args = match lower.as_str() {
        ".wav" => vec!["-c:a".to_string(), wav_pcm_codec(info)],
        ".aiff" | ".aif" => {
            let codec = wav_pcm_codec(info);
            vec!["-c:a".to_string(), format!("{}be", codec.trim_end_matches("le"))]
        }
        ".ogg" | ".oga" => vec![
            "-c:a".to_string(),
            resolve_encoder("vorbis").unwrap_or_else(|_| "libvorbis".to_string()),
        ],
        ".flac" => vec!["-c:a".to_string(), "flac".to_string()],
        ".opus" => vec![
            "-c:a".to_string(),
            resolve_encoder("opus").unwrap_or_else(|_| "libopus".to_string()),
        ],
        _ => vec![
            "-c:a".to_string(),
            resolve_encoder("mp3").unwrap_or_else(|_| "libmp3lame".to_string()),
            "-b:a".to_string(),
            "192k".to_string(),
        ],
    };
    AudioOutput { ext: ext.to_string(), content_type: content_type.to_string(), encode_args }
}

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

/// Extension d'un fichier, point compris.
fn extension_of(filename: &str) -> String {
    match filename.rsplit_once('.') {
        Some((_, ext)) => format!(".{}", ext.to_ascii_lowercase()),
        None => String::new(),
    }
}

/// Rend le media produit par un outil.
fn media_output(filename: &str, content_type: &str, path: &std::path::Path) -> Result<ToolOutcome, ToolError> {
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

/// Outil merge-videos : concatene des videos.
pub struct MergeVideos;

impl ToolHandler for MergeVideos {
    fn id(&self) -> &'static str {
        "merge-videos"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid("Merging needs at least two videos"));
        }
        let mut paths = Vec::new();
        for (index, input) in ctx.inputs.iter().enumerate() {
            paths.push(stage_input(ctx, index, &input.filename, &input.data)?);
        }
        let mut probes = Vec::new();
        for path in &paths {
            probes.push(probe_media(path)?);
        }
        let first = probes
            .first()
            .and_then(|p| p.video_dimensions)
            .ok_or_else(|| ToolError::invalid("First input has no video stream"))?;
        let width = first.0 - (first.0 % 2);
        let height = first.1 - (first.1 % 2);

        let mut parts: Vec<String> = Vec::new();
        let mut refs: Vec<String> = Vec::new();
        for (index, probe) in probes.iter().enumerate() {
            parts.push(format!(
                "[{index}:v]scale={width}:{height}:force_original_aspect_ratio=decrease,\
                 pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1,fps=30[v{index}]"
            ));
            if probe.has_audio {
                parts.push(format!(
                    "[{index}:a]aresample=48000,aformat=channel_layouts=stereo[a{index}]"
                ));
            } else {
                let duration = probe.duration_s.unwrap_or(1.0);
                parts.push(format!(
                    "anullsrc=r=48000:cl=stereo,atrim=duration={}[a{index}]",
                    format_ffmpeg_seconds(duration)
                ));
            }
            refs.push(format!("[v{index}][a{index}]"));
        }
        let filter = format!(
            "{};{}concat=n={}:v=1:a=1[v][a]",
            parts.join(";"),
            refs.join(""),
            paths.len()
        );

        let out_path = ctx.scratch_dir.join("media").join("merged.mp4");
        let mut args: Vec<String> = Vec::new();
        for path in &paths {
            args.push("-i".to_string());
            args.push(path.to_string_lossy().into_owned());
        }
        args.push("-filter_complex".to_string());
        args.push(filter);
        args.push("-map".to_string());
        args.push("[v]".to_string());
        args.push("-map".to_string());
        args.push("[a]".to_string());
        args.extend(video_codec_args("h264", 20)?);
        args.push("-pix_fmt".to_string());
        args.push("yuv420p".to_string());
        args.extend(mp4_timescale_args(".mp4"));
        args.push("-c:a".to_string());
        args.push(resolve_encoder("aac")?);
        args.push("-b:a".to_string());
        args.push("128k".to_string());
        args.push("-movflags".to_string());
        args.push("+faststart".to_string());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output("merged.mp4", "video/mp4", &out_path)
    }
}

/// Outil merge-audio : concatene des fichiers audio.
pub struct MergeAudio;

impl ToolHandler for MergeAudio {
    fn id(&self) -> &'static str {
        "merge-audio"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid("Merging needs at least two audio files"));
        }
        let fields = [Field::enumeration(
            "format",
            &["mp3", "wav", "flac", "m4a"],
            Some("mp3"),
        )];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings.get("format").and_then(|v| v.as_str()).unwrap_or("mp3");

        let mut paths = Vec::new();
        for (index, input) in ctx.inputs.iter().enumerate() {
            paths.push(stage_input(ctx, index, &input.filename, &input.data)?);
        }
        let mut infos = Vec::new();
        for path in &paths {
            infos.push(probe_media(path)?);
        }

        let mut parts: Vec<String> = Vec::new();
        let mut refs: Vec<String> = Vec::new();
        for index in 0..paths.len() {
            parts.push(format!(
                "[{index}:a]aresample=44100,aformat=sample_fmts=fltp:channel_layouts=stereo[a{index}]"
            ));
            refs.push(format!("[a{index}]"));
        }
        let filter = format!(
            "{};\n{}concat=n={}:v=0:a=1[a]",
            parts.join(";"),
            refs.join(""),
            paths.len()
        );

        let out_path = ctx.scratch_dir.join("media").join(format!("merged.{format}"));
        let mut args: Vec<String> = Vec::new();
        for path in &paths {
            args.push("-i".to_string());
            args.push(path.to_string_lossy().into_owned());
        }
        args.push("-filter_complex".to_string());
        args.push(filter);
        args.push("-map".to_string());
        args.push("[a]".to_string());
        match format {
            "wav" => {
                args.push("-c:a".to_string());
                args.push(wav_pcm_codec(infos.first()));
            }
            "flac" => {
                args.push("-c:a".to_string());
                args.push("flac".to_string());
            }
            "m4a" => {
                args.push("-c:a".to_string());
                args.push("aac".to_string());
                args.push("-b:a".to_string());
                args.push("192k".to_string());
            }
            _ => {
                args.push("-c:a".to_string());
                args.push(resolve_encoder("mp3")?);
                args.push("-b:a".to_string());
                args.push("192k".to_string());
            }
        }
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        let content_type = match format {
            "wav" => "audio/wav",
            "flac" => "audio/flac",
            "m4a" => "audio/mp4",
            _ => "audio/mpeg",
        };
        media_output(&format!("merged.{format}"), content_type, &out_path)
    }
}

/// Outil compress-video : recompresse une video.
pub struct CompressVideo;

impl ToolHandler for CompressVideo {
    fn id(&self) -> &'static str {
        "compress-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("quality", &["light", "balanced", "strong"], Some("balanced")),
            Field::enumeration(
                "resolution",
                &["original", "1080p", "720p", "480p"],
                Some("original"),
            ),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let quality = settings.get("quality").and_then(|v| v.as_str()).unwrap_or("balanced");
        let resolution = settings
            .get("resolution")
            .and_then(|v| v.as_str())
            .unwrap_or("original");
        let crf = match quality {
            "light" => 23,
            "strong" => 33,
            _ => 28,
        };

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_compressed.mp4");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec!["-i".to_string(), in_path.to_string_lossy().into_owned()];
        args.extend(video_codec_args("h264", crf)?);
        args.extend(["-pix_fmt".to_string(), "yuv420p".to_string()]);
        args.extend(mp4_timescale_args(".mp4"));
        let height = match resolution {
            "1080p" => Some(1080),
            "720p" => Some(720),
            "480p" => Some(480),
            _ => None,
        };
        if let Some(height) = height {
            args.push("-vf".to_string());
            args.push(format!("scale=-2:'min(ih,{height})'"));
        }
        args.push("-c:a".to_string());
        args.push(resolve_encoder("aac")?);
        args.extend(["-b:a".to_string(), "96k".to_string()]);
        args.extend(["-movflags".to_string(), "+faststart".to_string()]);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, "video/mp4", &out_path)
    }
}
/// Outil audio-speed : change la vitesse d'un audio.
pub struct AudioSpeed;

impl ToolHandler for AudioSpeed {
    fn id(&self) -> &'static str {
        "audio-speed"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field {
            name: "factor",
            kind: FieldKind::Number {
                min: Some(0.25),
                max: Some(4.0),
                integer: false,
                positive: false,
                default: Some(1.5),
            },
            required: false,
        }];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let factor = settings.get("factor").and_then(|v| v.as_f64()).unwrap_or(1.5);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let output = audio_output_for(&orig_ext, Some(&info));
        let out_name = format!("{base}_speed{}", output.ext);
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-af".to_string(),
            build_atempo_chain(factor),
        ];
        args.extend(output.encode_args.clone());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, &output.content_type, &out_path)
    }
}

/// Outil video-speed : change la vitesse d'une video.
pub struct VideoSpeed;

impl ToolHandler for VideoSpeed {
    fn id(&self) -> &'static str {
        "video-speed"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "factor",
                kind: FieldKind::Number {
                    min: Some(0.25),
                    max: Some(4.0),
                    integer: false,
                    positive: false,
                    default: Some(2.0),
                },
                required: false,
            },
            Field::boolean("keepPitch", true),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let factor = settings.get("factor").and_then(|v| v.as_f64()).unwrap_or(2.0);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_speed{orig_ext}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let info = probe_media(&in_path)?;
        let keep_pitch = settings.get("keepPitch").and_then(|v| v.as_bool()).unwrap_or(true);
        let mut args: Vec<String> = vec!["-i".to_string(), in_path.to_string_lossy().into_owned()];
        if info.has_audio {
            // La hauteur de pitch est conservee par defaut (atempo) ; sinon la
            // vitesse change aussi le timbre.
            let sample_rate = info.audio_sample_rate.unwrap_or(48000);
            let audio_chain = if keep_pitch {
                build_atempo_chain(factor)
            } else {
                format!("asetrate={sample_rate}*{factor},aresample={sample_rate}")
            };
            args.push("-filter_complex".to_string());
            args.push(format!(
                "[0:v]setpts=PTS/{factor}[v];[0:a]{audio_chain}[a]"
            ));
            args.push("-map".to_string());
            args.push("[v]".to_string());
            args.push("-map".to_string());
            args.push("[a]".to_string());
            args.extend(video_encode_args_for_container(&orig_ext)?);
            args.extend(super::media_ops::audio_encode_args_for_container(&orig_ext)?);
        } else {
            args.push("-vf".to_string());
            args.push(format!("setpts=PTS/{factor}"));
            args.extend(video_encode_args_for_container(&orig_ext)?);
        }
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&orig_ext), &out_path)
    }
}

/// Outil reverse-audio : inverse un audio.
pub struct ReverseAudio;

impl ToolHandler for ReverseAudio {
    fn id(&self) -> &'static str {
        "reverse-audio"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let output = audio_output_for(&orig_ext, Some(&info));
        let out_name = format!("{base}_reversed{}", output.ext);
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-af".to_string(),
            "areverse".to_string(),
        ];
        args.extend(output.encode_args.clone());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, &output.content_type, &out_path)
    }
}

/// Outil normalize-audio : normalise le niveau d'un audio.
pub struct NormalizeAudio;

impl ToolHandler for NormalizeAudio {
    fn id(&self) -> &'static str {
        "normalize-audio"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let output = audio_output_for(&orig_ext, Some(&info));
        let out_name = format!("{base}_normalized{}", output.ext);
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        let sample_rate = info.audio_sample_rate.unwrap_or(44100);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-af".to_string(),
            format!("loudnorm=I=-16:TP=-1.5:LRA=11,aresample={sample_rate}"),
        ];
        args.extend(output.encode_args.clone());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, &output.content_type, &out_path)
    }
}

/// Outil silence-removal : retire les silences.
pub struct SilenceRemoval;

impl ToolHandler for SilenceRemoval {
    fn id(&self) -> &'static str {
        "silence-removal"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "thresholdDb",
                kind: FieldKind::Number {
                    min: Some(-80.0),
                    max: Some(-20.0),
                    integer: false,
                    positive: false,
                    default: Some(-50.0),
                },
                required: false,
            },
            Field {
                name: "minSilenceS",
                kind: FieldKind::Number {
                    min: Some(0.1),
                    max: Some(5.0),
                    integer: false,
                    positive: false,
                    default: Some(0.5),
                },
                required: false,
            },
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let threshold = settings.get("thresholdDb").and_then(|v| v.as_f64()).unwrap_or(-50.0);
        let min_silence = settings.get("minSilenceS").and_then(|v| v.as_f64()).unwrap_or(0.5);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let output = audio_output_for(&orig_ext, Some(&info));
        let out_name = format!("{base}_nosilence{}", output.ext);
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let chain = format!(
            "silenceremove=start_periods=1:start_threshold={threshold}dB:start_silence=0.1             :stop_periods=-1:stop_threshold={threshold}dB:stop_duration={min_silence}"
        );
        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-af".to_string(),
            chain,
        ];
        args.extend(output.encode_args.clone());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, &output.content_type, &out_path)
    }
}

/// Outil fade-audio : fondu au debut et a la fin.
pub struct FadeAudio;

impl ToolHandler for FadeAudio {
    fn id(&self) -> &'static str {
        "fade-audio"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "fadeInS",
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: Some(30.0),
                    integer: false,
                    positive: false,
                    default: Some(1.0),
                },
                required: false,
            },
            Field {
                name: "fadeOutS",
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: Some(30.0),
                    integer: false,
                    positive: false,
                    default: Some(1.0),
                },
                required: false,
            },
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let fade_in = settings.get("fadeInS").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let fade_out = settings.get("fadeOutS").and_then(|v| v.as_f64()).unwrap_or(1.0);
        if fade_in < 0.000001 && fade_out < 0.000001 {
            return Err(ToolError::invalid_at(
                "fadeInS",
                "Set a fade-in or fade-out of at least one microsecond",
            ));
        }

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let output = audio_output_for(&orig_ext, Some(&info));
        let out_name = format!("{base}_fade{}", output.ext);
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut chain: Vec<String> = Vec::new();
        if fade_in >= 0.000001 {
            chain.push(format!(
                "afade=t=in:st=0:d={}",
                format_ffmpeg_seconds(fade_in)
            ));
        }
        if fade_out >= 0.000001 {
            let duration = info.duration_s.unwrap_or(0.0);
            let start = (duration - fade_out).max(0.0);
            chain.push(format!(
                "afade=t=out:st={}:d={}",
                format_ffmpeg_seconds(start),
                format_ffmpeg_seconds(fade_out)
            ));
        }

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-af".to_string(),
            chain.join(","),
        ];
        args.extend(output.encode_args.clone());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, &output.content_type, &out_path)
    }
}

/// Reglages de decoupe partages par trim-video et trim-audio.
#[derive(Debug, Clone, Copy, Default)]
pub struct TrimSettings {
    pub range: bool,
    pub start_s: f64,
    pub end_s: Option<f64>,
    pub cut_start_s: f64,
    pub cut_end_s: f64,
}

/// Valide les reglages de decoupe, comme checkTrimMode en amont.
pub fn validate_trim(settings: &serde_json::Map<String, Value>) -> Result<TrimSettings, ToolError> {
    let mode = settings
        .get("mode")
        .and_then(|v| v.as_str())
        .unwrap_or("range");
    let start_s = settings.get("startS").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let end_s = settings.get("endS").and_then(|v| v.as_f64());
    let cut_start_s = settings.get("cutStartS").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let cut_end_s = settings.get("cutEndS").and_then(|v| v.as_f64()).unwrap_or(0.0);

    if mode == "ends" {
        if end_s.is_some() || start_s != 0.0 {
            return Err(ToolError::invalid_at(
                "mode",
                "startS and endS only apply to mode \"range\"; use cutStartS and cutEndS",
            ));
        }
        if cut_start_s + cut_end_s <= 0.0 {
            return Err(ToolError::invalid_at(
                "cutStartS",
                "Set a time to cut from at least one end",
            ));
        }
        return Ok(TrimSettings {
            range: false,
            start_s: 0.0,
            end_s: None,
            cut_start_s,
            cut_end_s,
        });
    }

    if cut_start_s != 0.0 || cut_end_s != 0.0 {
        return Err(ToolError::invalid_at(
            "mode",
            "cutStartS and cutEndS only apply to mode \"ends\"",
        ));
    }
    let Some(end_s) = end_s else {
        return Err(ToolError::invalid_at("endS", "End is required"));
    };
    if end_s <= start_s {
        return Err(ToolError::invalid_at("endS", "End must be after start"));
    }
    if end_s - start_s < MIN_TRIM_WINDOW_S - 1e-9 {
        return Err(ToolError::invalid_at(
            "endS",
            format!("Trim window must be at least {MIN_TRIM_WINDOW_S} seconds"),
        ));
    }
    Ok(TrimSettings {
        range: true,
        start_s,
        end_s: Some(end_s),
        cut_start_s,
        cut_end_s,
    })
}

/// Fenetre absolue a conserver, comme resolveTrimWindow en amont.
pub fn resolve_trim_window(
    settings: &TrimSettings,
    duration_s: f64,
    noun: &str,
) -> Result<(f64, f64), ToolError> {
    let (start, end) = if !settings.range {
        let end = duration_s - settings.cut_end_s;
        if end <= settings.cut_start_s {
            return Err(ToolError::invalid(format!(
                "Cutting {}s from the start and {}s from the end means nothing of the {noun} is left",
                settings.cut_start_s, settings.cut_end_s
            )));
        }
        (settings.cut_start_s, end)
    } else {
        if settings.start_s >= duration_s {
            return Err(ToolError::invalid(format!(
                "Start is beyond the end of the {noun}"
            )));
        }
        (
            settings.start_s,
            settings.end_s.unwrap_or(duration_s).min(duration_s),
        )
    };
    if end - start < MIN_TRIM_WINDOW_S - 1e-9 {
        return Err(ToolError::invalid(format!(
            "Less than {MIN_TRIM_WINDOW_S} seconds of the {noun} is left to keep"
        )));
    }
    Ok((start, end))
}

/// Champs de reglages communs a trim-video et trim-audio.
pub fn trim_fields() -> Vec<Field> {
    vec![
        Field::enumeration("mode", &["range", "ends"], Some("range")),
        Field {
            name: "startS",
            kind: FieldKind::Number {
                min: Some(0.0),
                max: None,
                integer: false,
                positive: false,
                default: Some(0.0),
            },
            required: false,
        },
        Field {
            name: "endS",
            kind: FieldKind::Number {
                min: Some(0.000001),
                max: None,
                integer: false,
                positive: false,
                default: None,
            },
            required: false,
        },
        Field {
            name: "cutStartS",
            kind: FieldKind::Number {
                min: Some(0.0),
                max: None,
                integer: false,
                positive: false,
                default: Some(0.0),
            },
            required: false,
        },
        Field {
            name: "cutEndS",
            kind: FieldKind::Number {
                min: Some(0.0),
                max: None,
                integer: false,
                positive: false,
                default: Some(0.0),
            },
            required: false,
        },
    ]
}

/// Outil trim-audio : decoupe un audio.
pub struct TrimAudio;

impl ToolHandler for TrimAudio {
    fn id(&self) -> &'static str {
        "trim-audio"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let settings = schema::validate(&ctx.settings, &trim_fields())?;
        let trim = validate_trim(&settings)?;

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let Some(duration) = info.duration_s else {
            return Err(ToolError::invalid("Could not determine audio duration"));
        };
        let (start, end) = resolve_trim_window(&trim, duration, "audio")?;
        let out_name = format!("{base}_trimmed{orig_ext}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        run_ffmpeg(&[
            "-ss".to_string(),
            format_ffmpeg_seconds(start),
            "-to".to_string(),
            format_ffmpeg_seconds(end),
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-c".to_string(),
            "copy".to_string(),
            out_path.to_string_lossy().into_owned(),
        ])?;
        media_output(&out_name, super::media_ops::audio_content_type(&orig_ext), &out_path)
    }
}

/// Outil trim-video : decoupe une video.
pub struct TrimVideo;

impl ToolHandler for TrimVideo {
    fn id(&self) -> &'static str {
        "trim-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let mut fields = trim_fields();
        fields.push(Field::boolean("precise", false));
        let settings = schema::validate(&ctx.settings, &fields)?;
        let trim = validate_trim(&settings)?;

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let orig_ext = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let Some(duration) = info.duration_s else {
            return Err(ToolError::invalid("Could not determine video duration"));
        };
        let (start, end) = resolve_trim_window(&trim, duration, "video")?;
        let out_name = format!("{base}_trimmed{orig_ext}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        // Decoupe cote sortie : la coupe est exacte au lieu de dependre
        // des images cles (l'amont atteint la meme borne par sa copie rapide).
        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-ss".to_string(),
            format_ffmpeg_seconds(start),
            "-t".to_string(),
            format_ffmpeg_seconds(end - start),
        ];
        args.extend(video_encode_args_for_container(&orig_ext)?);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&orig_ext), &out_path)
    }
}
