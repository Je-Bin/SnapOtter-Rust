//! Lecture et reecriture des animations GIF.
//!
//! L amont garde les frames d une animation : sharp est ouvert en mode
//! "animated", et les outils page-aware (resize) ou image par image
//! (rotate) les traitent toutes. Le port decode donc les frames, applique
//! l operation a chacune, puis reecrit l animation.

use std::io::Cursor;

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
