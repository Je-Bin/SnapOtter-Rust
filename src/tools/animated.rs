//! Lecture et reecriture des animations GIF.
//!
//! L amont garde les frames d une animation : sharp est ouvert en mode
//! "animated", et les outils page-aware (resize) ou image par image
//! (rotate) les traitent toutes. Le port decode donc les frames, applique
//! l operation a chacune, puis reecrit l animation.

use std::io::Cursor;
use std::path::PathBuf;
use std::process::Command;

use image::{codecs::gif::GifDecoder, AnimationDecoder, Delay, DynamicImage};

use super::ToolError;

/// Une animation : ses frames, leurs delais, et le nombre de repetitions.
pub struct Animation {
    pub frames: Vec<(Delay, DynamicImage)>,
    pub repeat: u16,
}

/// Lit les frames d un GIF anime.
///
/// Rend None si l entree n est pas un GIF ou n a qu une frame : le tool
/// travaille alors sur l image seule, comme l amont pour une image fixe.
pub fn read_gif(data: &[u8]) -> Option<Animation> {
    let decoder = GifDecoder::new(Cursor::new(data.to_vec())).ok()?;
    let repeat = loop_count(data);
    let mut frames = Vec::new();
    for frame in decoder.into_frames() {
        let frame = frame.ok()?;
        let delay = frame.delay();
        let buffer = frame.into_buffer();
        frames.push((delay, DynamicImage::ImageRgba8(buffer)));
    }
    if frames.len() < 2 {
        return None;
    }
    Some(Animation { frames, repeat })
}

/// Nombre de repetitions d une animation GIF.
///
/// Il est porte par l extension NETSCAPE2.0 ; 0 signifie une repetition
/// infinie, comme dans le fichier lui-meme.
fn loop_count(data: &[u8]) -> u16 {
    let mut pos = 13usize; // en-tete GIF + ecran logique
    while pos + 6 <= data.len() {
        if data[pos] != 0x21 {
            break;
        }
        // Extension : le bloc graphique 0xF9 n en est pas une.
        let marqueur = data.get(pos + 2..pos + 11);
        if data[pos + 1] == 0xFF && marqueur == Some(b"NETSCAPE2.0".as_slice()) {
            return u16::from_le_bytes([data[pos + 12], data[pos + 13]]);
        }
        pos += 2;
        while pos < data.len() && data[pos] != 0 {
            pos += 1 + data[pos] as usize;
        }
        pos += 1;
    }
    0
}

/// Lit les frames d un WebP animate.
///
/// La crate "image" ne decode pas les WebP page par page : ImageMagick
/// extrait les frames composees (une animation WebP ne stocke souvent que
/// la partie changee de chaque frame) et leurs delais.
pub fn read_webp(data: &[u8]) -> Option<Animation> {
    let binary = super::image_ops2::magick_binary()?;
    let dir = std::env::temp_dir().join(format!("snapotter-webp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).ok()?;
    let input = dir.join("in.webp");
    std::fs::write(&input, data).ok()?;
    let extracted = Command::new(&binary)
        .arg("convert")
        .arg("-coalesce")
        .arg(&input)
        .arg(dir.join("f_%04d.png"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !extracted {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    let delays = frame_delays(&binary, &input);
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().map(|ext| ext == "png").unwrap_or(false))
        .collect();
    paths.sort();
    let mut frames = Vec::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let Ok(image) = super::image_ops2::decode(&bytes) else {
            continue;
        };
        let millis = delays.get(index).copied().unwrap_or(100);
        frames.push((delay_from_millis(millis), image));
    }
    let _ = std::fs::remove_dir_all(&dir);
    if frames.len() < 2 {
        return None;
    }
    Some(Animation { frames, repeat: 0 })
}

/// Delais de chaque frame, en millisecondes.
fn frame_delays(binary: &str, input: &std::path::Path) -> Vec<u16> {
    let Ok(output) = Command::new(binary)
        .arg("identify")
        .arg("-format")
        .arg("%T ")
        .arg(input)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .filter_map(|value| value.parse::<u16>().ok())
        .collect()
}

/// Un delai en millisecondes.
fn delay_from_millis(millis: u16) -> Delay {
    Delay::from_numer_denom_ms(millis as u32, 1)
}

/// Ecrit une animation WebP.
pub fn write_webp(animation: &Animation) -> Result<Vec<u8>, ToolError> {
    let Some(binary) = super::image_ops2::magick_binary() else {
        return Err(super::procs::missing("ImageMagick", "to write the animation"));
    };
    let dir = std::env::temp_dir().join(format!("snapotter-webp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
    let mut frames = Vec::with_capacity(animation.frames.len());
    for (index, (_delay, image)) in animation.frames.iter().enumerate() {
        let path = dir.join(format!("f_{index:04}.png"));
        let mut png = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| ToolError::failed(e.to_string()))?;
        std::fs::write(&path, &png).map_err(|e| ToolError::failed(e.to_string()))?;
        frames.push(path);
    }
    let output_path = dir.join("out.webp");
    let mut command = Command::new(&binary);
    if binary == "magick" {
        command.arg("convert");
    }
    command.arg("-loop").arg("0").arg("-quality").arg("95");
    for (delay, _image) in &animation.frames {
        let (numer, denom) = delay.numer_denom_ms();
        let millis = numer as f64 / denom.max(1) as f64;
        command.arg("-delay").arg(millis.round().max(0.0).to_string());
    }
    for path in &frames {
        command.arg(path);
    }
    command.arg(&output_path);
    let status = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| ToolError::failed(e.to_string()))?;
    let data = std::fs::read(&output_path).ok();
    let _ = std::fs::remove_dir_all(&dir);
    if !status.success() {
        return Err(ToolError::failed("ImageMagick could not write the animation"));
    }
    data.ok_or_else(|| ToolError::failed("ImageMagick did not write the animation"))
}
/// Une animation chargee, et le format dans lequel elle doit etre reecrite.
pub struct Loaded {
    pub animation: Animation,
    pub webp: bool,
}

/// Charge une animation, GIF ou WebP.
pub fn read(data: &[u8]) -> Option<Loaded> {
    if let Some(animation) = read_gif(data) {
        return Some(Loaded {
            animation,
            webp: false,
        });
    }
    read_webp(data).map(|animation| Loaded { animation, webp: true })
}

/// Ecrit une animation dans le format d ou elle vient.
pub fn write(loaded: &Loaded) -> Result<Vec<u8>, ToolError> {
    if loaded.webp {
        write_webp(&loaded.animation)
    } else {
        write_gif(&loaded.animation)
    }
}

/// Ecrit une animation GIF.
///
/// La palette est refaite a chaque frame, comme l amont (sharp est configure
/// avec reuse: false pour les GIF).
pub fn write_gif(animation: &Animation) -> Result<Vec<u8>, ToolError> {
    let Some((_delay, first)) = animation.frames.first() else {
        return Err(ToolError::invalid("GIF input dimensions could not be determined"));
    };
    let width = first.width() as u16;
    let height = first.height() as u16;
    let mut encoder =
        gif::Encoder::new(Cursor::new(Vec::new()), width, height, &[])
            .map_err(|e| ToolError::failed(e.to_string()))?;
    encoder
        .set_repeat(if animation.repeat == 0 {
            gif::Repeat::Infinite
        } else {
            gif::Repeat::Finite(animation.repeat)
        })
        .map_err(|e| ToolError::failed(e.to_string()))?;
    for (delay, image) in &animation.frames {
        let mut buffer = image.to_rgba8().into_raw();
        let mut frame = gif::Frame::from_rgba_speed(width, height, &mut buffer, 10);
        let (numer, denom) = delay.numer_denom_ms();
        let millis = numer as f64 / denom.max(1) as f64;
        frame.delay = millis.round().clamp(0.0, u16::MAX as f64) as u16;
        encoder
            .write_frame(&frame)
            .map_err(|e| ToolError::failed(e.to_string()))?;
    }
    Ok(encoder
        .into_inner()
        .map_err(|e| ToolError::failed(e.to_string()))?
        .into_inner())
}
