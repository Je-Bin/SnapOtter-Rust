//! Generation des apercus (preview) des sorties non affichables par un
//! navigateur, comme en amont (apps/api/src/modality/preview.ts).

use std::path::Path;
use std::process::{Command, Stdio};

/// Chemin d'un binaire, surchargeable par variable d'environnement
/// comme en amont (QPDF_PATH, GS_PATH...).
fn binary(env_key: &str, fallback: &str) -> String {
    std::env::var(env_key).unwrap_or_else(|_| fallback.to_string())
}

/// Premiere page d'un PDF rendue en PNG par Ghostscript.
///
/// Meme commande que l'amont : png16m a 96 points par pouce.
pub fn pdf_first_page_preview(buffer: &[u8], scratch_dir: &Path) -> Option<Vec<u8>> {
    let gs = binary("GS_PATH", "gs");
    std::fs::create_dir_all(scratch_dir).ok()?;
    let input = scratch_dir.join("preview-in.pdf");
    let output = scratch_dir.join("preview-page1.png");
    std::fs::write(&input, buffer).ok()?;
    let result = Command::new(&gs)
        .args([
            "-dSAFER",
            "-dBATCH",
            "-dNOPAUSE",
            "-dFirstPage=1",
            "-dLastPage=1",
            "-sDEVICE=png16m",
            "-r96",
        ])
        .arg(format!("-sOutputFile={}", output.to_string_lossy()))
        .arg(&input)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match result {
        Ok(status) if status.success() => std::fs::read(&output).ok(),
        _ => None,
    }
}

/// Apercu d'un format image non affichable par un navigateur (TIFF, HEIF...)
/// : conversion en WebP par ImageMagick.
pub fn image_preview(buffer: &[u8], scratch_dir: &Path) -> Option<Vec<u8>> {
    let magick = binary("MAGICK_PATH", "magick");
    std::fs::create_dir_all(scratch_dir).ok()?;
    let input = scratch_dir.join("preview-in.img");
    let output = scratch_dir.join("preview.webp");
    std::fs::write(&input, buffer).ok()?;
    let status = Command::new(&magick)
        .arg(&input)
        .arg(format!("{}[0]", output.to_string_lossy()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => std::fs::read(&output).ok(),
        _ => None,
    }
}

/// Une image de couverture pour une video, en WebP.
pub fn video_poster_preview(buffer: &[u8], scratch_dir: &Path) -> Option<Vec<u8>> {
    let ffmpeg = binary("FFMPEG_PATH", "ffmpeg");
    std::fs::create_dir_all(scratch_dir).ok()?;
    let input = scratch_dir.join("preview-in.mp4");
    let output = scratch_dir.join("preview.webp");
    std::fs::write(&input, buffer).ok()?;
    // Meme commande que l'amont : premiere image, largeur 480, WebP.
    let status = Command::new(&ffmpeg)
        .args(["-hide_banner", "-nostdin", "-y", "-ss", "0", "-i"])
        .arg(&input)
        .args(["-frames:v", "1", "-vf", "scale=480:-2"])
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => std::fs::read(&output).ok(),
        _ => None,
    }
}