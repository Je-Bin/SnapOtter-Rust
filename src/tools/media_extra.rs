//! Outils video et audio supplementaires : recadrage, cadence, inversion,
//! normalisation, paddings, canaux, hauteur de son, decoupe, remplacement
//! de piste, extraction d'images.
//!
//! Les filtres ffmpeg sont ceux de l'amont, pour que les fichiers produits
//! soient identiques.

use std::io::Write;
use std::path::PathBuf;

use serde_json::Value;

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

/// Les cibles d'aspect et leur dimensions de reference.
fn target_ratio(target: &str) -> (u32, u32) {
    match target {
        "16:9" => (16, 9),
        "9:16" => (9, 16),
        "4:3" => (4, 3),
        "3:4" => (3, 4),
        _ => (1, 1),
    }
}

/// Le canevas qui contient une source dans une cible, comme `canvasFor` en
/// amont : la plus grande dimension est respectee, et les deux dimensions
/// sont rendues paires (les encodeurs video l'exigent).
fn canvas_for(source_width: u32, source_height: u32, ratio_width: u32, ratio_height: u32) -> (u32, u32) {
    let (mut canvas_width, mut canvas_height) =
        if source_width as u64 * ratio_height as u64 >= source_height as u64 * ratio_width as u64 {
            (
                source_width,
                ((source_width as u64 * ratio_height as u64 + ratio_width as u64 / 2)
                    / ratio_width.max(1) as u64) as u32,
            )
        } else {
            (
                ((source_height as u64 * ratio_width as u64 + ratio_height as u64 / 2)
                    / ratio_height.max(1) as u64) as u32,
                source_height,
            )
        };
    canvas_width += canvas_width % 2;
    canvas_height += canvas_height % 2;
    (canvas_width, canvas_height)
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

// ── crop-video ────────────────────────────────────────────────────

/// Outil crop-video : recadre une video.
pub struct CropVideo;

impl ToolHandler for CropVideo {
    fn id(&self) -> &'static str {
        "crop-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field {
                name: "width",
                kind: FieldKind::Number {
                    min: Some(16.0),
                    max: None,
                    integer: true,
                    positive: false,
                    default: None,
                },
                required: true,
            },
            Field {
                name: "height",
                kind: FieldKind::Number {
                    min: Some(16.0),
                    max: None,
                    integer: true,
                    positive: false,
                    default: None,
                },
                required: true,
            },
            bounded_int("x", 0.0, 100_000.0, 0.0),
            bounded_int("y", 0.0, 100_000.0, 0.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let width = settings
            .get("width")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| ToolError::invalid_at("width", "Required"))?;
        let height = settings
            .get("height")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| ToolError::invalid_at("height", "Required"))?;
        let x = settings.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let y = settings.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_cropped{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            format!("crop={width}:{height}:{x}:{y}"),
        ];
        args.extend(video_encode_args_for_container(&extension)?);
        args.push("-c:a".to_string());
        args.push("copy".to_string());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&extension), &out_path)
    }
}

// ── change-fps ────────────────────────────────────────────────────

/// Outil change-fps : change la cadence d'une video.
pub struct ChangeFps;

impl ToolHandler for ChangeFps {
    fn id(&self) -> &'static str {
        "change-fps"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [bounded("fps", 1.0, 120.0, 30.0)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let fps = settings.get("fps").and_then(|v| v.as_f64()).unwrap_or(30.0);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_fps{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            format!("fps={fps}"),
        ];
        args.extend(video_encode_args_for_container(&extension)?);
        args.extend(audio_encode_args_for_container(&extension)?);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&extension), &out_path)
    }
}

// ── reverse-video ─────────────────────────────────────────────────

/// Outil reverse-video : inverse l'image et le son.
pub struct ReverseVideo;

impl ToolHandler for ReverseVideo {
    fn id(&self) -> &'static str {
        "reverse-video"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let out_name = format!("{base}_reversed{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            "reverse".to_string(),
        ];
        if info.has_audio {
            args.push("-af".to_string());
            args.push("areverse".to_string());
            args.extend(video_encode_args_for_container(&extension)?);
            args.extend(audio_encode_args_for_container(&extension)?);
        } else {
            args.push("-an".to_string());
            args.extend(video_encode_args_for_container(&extension)?);
        }
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&extension), &out_path)
    }
}

// ── video-loudnorm ────────────────────────────────────────────────

/// Outil video-loudnorm : normalise le son d'une video.
pub struct VideoLoudnorm;

impl ToolHandler for VideoLoudnorm {
    fn id(&self) -> &'static str {
        "video-loudnorm"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        // loudnorm travaille en interne a 192 kHz : la frequence source est
        // restituee, sinon l'audio gonfle.
        let rate = info.audio_sample_rate.unwrap_or(48_000);
        let out_name = format!("{base}_loudnorm{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-af".to_string(),
            format!("loudnorm=I=-16:TP=-1.5:LRA=11,aresample={rate}"),
            "-c:v".to_string(),
            "copy".to_string(),
        ];
        args.extend(audio_encode_args_for_container(&extension)?);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&extension), &out_path)
    }
}

// ── aspect-pad (video) ────────────────────────────────────────────

/// Outil aspect-pad : complete une video jusqu'a un format donne.
pub struct AspectPad;

impl ToolHandler for AspectPad {
    fn id(&self) -> &'static str {
        "aspect-pad"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "target",
                &["16:9", "9:16", "1:1", "4:3", "3:4"],
                Some("9:16"),
            ),
            Field::hex_color("color", "#000000"),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let target = settings
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or("9:16")
            .to_string();
        let color = settings
            .get("color")
            .and_then(|v| v.as_str())
            .unwrap_or("#000000")
            .trim_start_matches('#')
            .to_string();

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let (source_width, source_height) = info.video_dimensions.unwrap_or((0, 0));
        let (ratio_width, ratio_height) = target_ratio(&target);
        let (canvas_width, canvas_height) =
            canvas_for(source_width, source_height, ratio_width, ratio_height);

        let out_name = format!("{base}_padded{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-vf".to_string(),
            format!(
                "pad={canvas_width}:{canvas_height}:(ow-iw)/2:(oh-ih)/2:color=0x{color}"
            ),
        ];
        args.extend(video_encode_args_for_container(&extension)?);
        args.push("-c:a".to_string());
        args.push("copy".to_string());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&extension), &out_path)
    }
}

// ── blur-pad (video) ──────────────────────────────────────────────

/// Outil blur-pad : complete une video sur un fond flou.
pub struct BlurPad;

impl ToolHandler for BlurPad {
    fn id(&self) -> &'static str {
        "blur-pad"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration(
                "target",
                &["16:9", "9:16", "1:1", "4:3", "3:4"],
                Some("16:9"),
            ),
            bounded("blur", 2.0, 50.0, 20.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let target = settings
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or("16:9")
            .to_string();
        let blur = settings.get("blur").and_then(|v| v.as_f64()).unwrap_or(20.0);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let (source_width, source_height) = info.video_dimensions.unwrap_or((0, 0));
        let (ratio_width, ratio_height) = target_ratio(&target);
        let (canvas_width, canvas_height) =
            canvas_for(source_width, source_height, ratio_width, ratio_height);

        let filter = format!(
            "[0:v]split[bg][fg];[bg]scale={canvas_width}:{canvas_height}:force_original_aspect_ratio=increase,crop={canvas_width}:{canvas_height},gblur=sigma={blur}[b];[b][fg]overlay=(W-w)/2:(H-h)/2[v]"
        );
        let out_name = format!("{base}_blurpad{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);
        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-filter_complex".to_string(),
            filter,
            "-map".to_string(),
            "[v]".to_string(),
            "-map".to_string(),
            "0:a?".to_string(),
        ];
        args.extend(video_encode_args_for_container(&extension)?);
        args.push("-c:a".to_string());
        args.push("copy".to_string());
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&extension), &out_path)
    }
}

// ── audio-channels ────────────────────────────────────────────────

/// Outil audio-channels : convertit les canaux audio.
pub struct AudioChannels;

impl ToolHandler for AudioChannels {
    fn id(&self) -> &'static str {
        "audio-channels"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [Field::enumeration(
            "mode",
            &["stereo-to-mono", "mono-to-stereo", "swap"],
            None,
        )];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let mode = settings
            .get("mode")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::invalid_at("mode", "Required"))?
            .to_string();

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let info = probe_media(&in_path)?;
        let channels = info.audio_channels.unwrap_or(0);
        // Echange de canaux et stereo vers mono demandent une entree stereo.
        if (mode == "stereo-to-mono" || mode == "swap") && channels < 2 {
            return Err(ToolError::unprocessable_plain(
                "This mode needs a stereo input",
            ));
        }
        let out_name = format!("{base}_channels{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec!["-i".to_string(), in_path.to_string_lossy().into_owned()];
        match mode.as_str() {
            "stereo-to-mono" => {
                args.push("-ac".to_string());
                args.push("1".to_string());
            }
            "mono-to-stereo" => {
                args.push("-ac".to_string());
                args.push("2".to_string());
            }
            _ => {
                args.push("-af".to_string());
                args.push("pan=stereo|c0=c1|c1=c0".to_string());
            }
        }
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

// ── pitch-shift ───────────────────────────────────────────────────

/// Outil pitch-shift : transpose le son sans changer la duree.
pub struct PitchShift;

impl ToolHandler for PitchShift {
    fn id(&self) -> &'static str {
        "pitch-shift"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [bounded("semitones", -12.0, 12.0, 0.0)];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let semitones = settings
            .get("semitones")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let ratio = format!("{:.6}", 2f64.powf(semitones / 12.0));

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let extension = extension_of(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let out_name = format!("{base}_pitch{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-af".to_string(),
            format!("rubberband=pitch={ratio},aresample"),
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

// ── replace-audio ─────────────────────────────────────────────────

/// Outil replace-audio : remplace la piste audio d'une video.
pub struct ReplaceAudio;

impl ToolHandler for ReplaceAudio {
    fn id(&self) -> &'static str {
        "replace-audio"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        if ctx.inputs.len() < 2 {
            return Err(ToolError::invalid(
                "replace-audio needs a video and an audio file",
            ));
        }
        let video = &ctx.inputs[0];
        let audio = &ctx.inputs[1];
        let base = base_name(&video.filename);
        let extension = extension_of(&video.filename);
        let in_path = stage_input(ctx, 0, &video.filename, &video.data)?;
        let audio_path = stage_input(ctx, 1, &audio.filename, &audio.data)?;
        let out_name = format!("{base}_newaudio{extension}");
        let out_path = ctx.scratch_dir.join("media").join(&out_name);

        let mut args = vec![
            "-i".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-i".to_string(),
            audio_path.to_string_lossy().into_owned(),
            "-map".to_string(),
            "0:v".to_string(),
            "-map".to_string(),
            "1:a".to_string(),
        ];
        args.extend(video_encode_args_for_container(&extension)?);
        args.extend(audio_encode_args_for_container(&extension)?);
        args.push(out_path.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;
        media_output(&out_name, video_content_type(&extension), &out_path)
    }
}

// ── video-to-frames ───────────────────────────────────────────────

/// Outil video-to-frames : extrait les images d'une video.
pub struct VideoToFrames;

impl ToolHandler for VideoToFrames {
    fn id(&self) -> &'static str {
        "video-to-frames"
    }

    fn run(&self, ctx: &ToolContext) -> ToolResult {
        let fields = [
            Field::enumeration("format", &["png", "jpg", "webp"], Some("png")),
            bounded("fps", 0.1, 60.0, 1.0),
            bounded("everyN", 1.0, 1000.0, 1.0),
        ];
        let settings = schema::validate(&ctx.settings, &fields)?;
        let format = settings
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or("png")
            .to_string();
        let fps = settings.get("fps").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let every = settings.get("everyN").and_then(|v| v.as_f64()).unwrap_or(1.0);

        let input = ctx.input()?;
        let base = base_name(&input.filename);
        let in_path = stage_input(ctx, 0, &input.filename, &input.data)?;
        let frames_dir = ctx.scratch_dir.join("media").join("frames");
        std::fs::create_dir_all(&frames_dir).map_err(|e| ToolError::failed(e.to_string()))?;
        let pattern = frames_dir.join(format!("frame-%06d.{format}"));

        let mut args = vec!["-i".to_string(), in_path.to_string_lossy().into_owned()];
        if every > 1.0 {
            args.push("-vf".to_string());
            args.push(format!(r"select=not(mod(n\,{every}))"));
        } else {
            args.push("-vf".to_string());
            args.push(format!("fps={fps}"));
        }
        args.push(pattern.to_string_lossy().into_owned());
        run_ffmpeg(&args)?;

        // Les images sont rassemblees dans une archive ZIP.
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&frames_dir)
            .map_err(|e| ToolError::failed(e.to_string()))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_file())
            .collect();
        entries.sort();
        for path in entries {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "frame".to_string());
            let data = std::fs::read(&path).map_err(|e| ToolError::failed(e.to_string()))?;
            let options =
                zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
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
        zip_output(&format!("{base}_frames.zip"), cursor.into_inner())
    }
}
