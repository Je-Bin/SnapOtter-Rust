//! Masques vectoriels rendus par librsvg.
//!
//! L amont rend ses masques (cercle de decoupe, coins arrondis) en SVG puis
//! les compose en "dest-in" : c est le rendu de librsvg qui anticrenele le
//! bord de la forme. Le port appelle rsvg-convert, la meme bibliotheque, et
//! obtient le meme masque.

use std::process::Command;

use image::RgbaImage;

use super::ToolError;

/// Rend un SVG avec rsvg-convert.
pub fn render(svg: &str) -> Result<RgbaImage, ToolError> {
    let Some(binary) = super::procs::which("rsvg-convert") else {
        return Err(super::procs::missing("librsvg", "to render the mask"));
    };
    let dir = std::env::temp_dir().join(format!("snapotter-mask-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| ToolError::failed(e.to_string()))?;
    let svg_path = dir.join("mask.svg");
    let png_path = dir.join("mask.png");
    std::fs::write(&svg_path, svg.as_bytes()).map_err(|e| ToolError::failed(e.to_string()))?;
    let status = Command::new(binary)
        .arg("-o")
        .arg(&png_path)
        .arg(&svg_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| ToolError::failed(e.to_string()));
    let data = std::fs::read(&png_path).ok();
    let _ = std::fs::remove_dir_all(&dir);
    if !status.map(|value| value.success()).unwrap_or(false) {
        return Err(ToolError::failed("rsvg-convert could not render the mask"));
    }
    let data = data.ok_or_else(|| ToolError::failed("rsvg-convert did not render the mask"))?;
    super::image_ops2::decode(&data)
        .map(|image| image.to_rgba8())
        .map_err(|e| ToolError::failed(e.to_string()))
}

/// Composition "dest-in" : ne garde que les pixels ou le masque est opaque.
///
/// La composition de libvips travaille en espace premultiplie : la couleur
/// d un pixel devenu transparent est nulle, comme ici.
pub fn apply_mask(image: &mut RgbaImage, mask: &RgbaImage) {
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let mask_alpha = mask.get_pixel(x, y).0[3] as u32;
        let alpha = pixel.0[3] as u32;
        let masked = (alpha * mask_alpha) / 255;
        if masked == 0 {
            pixel.0 = [0, 0, 0, 0];
        } else {
            pixel.0[3] = masked as u8;
        }
    }
}

/// Composition "over" d une couche sur une toile, comme la composition de
/// sharp.
pub fn overlay(canvas: &mut RgbaImage, layer: &RgbaImage, left: i64, top: i64) {
    for (x, y, pixel) in layer.enumerate_pixels() {
        let cx = x as i64 + left;
        let cy = y as i64 + top;
        if cx < 0 || cy < 0 || cx >= canvas.width() as i64 || cy >= canvas.height() as i64 {
            continue;
        }
        let alpha = pixel.0[3] as f32 / 255.0;
        if alpha <= 0.0 {
            continue;
        }
        let base = canvas.get_pixel(cx as u32, cy as u32).0;
        let mut out = [0u8; 4];
        for channel in 0..4 {
            out[channel] = (pixel.0[channel] as f32 * alpha + base[channel] as f32 * (1.0 - alpha))
                .round()
                .clamp(0.0, 255.0) as u8;
        }
        canvas.put_pixel(cx as u32, cy as u32, image::Rgba(out));
    }
}