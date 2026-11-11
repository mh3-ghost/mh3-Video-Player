//! Saving the current picture to disk.
//!
//! Written as an uncompressed 24-bit BMP: no encoder crate, no allocation per
//! pixel, and every viewer on Windows opens it.

use std::path::{Path, PathBuf};

/// Write `rgba` (tightly packed, `width * height * 4` bytes) next to `stem` as
/// a BMP and return the file that was created.
pub fn save_frame(
    dir: &Path,
    stem: &str,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(width > 0 && height > 0, "the picture is empty");
    let pixels = width as usize * height as usize;
    anyhow::ensure!(rgba.len() >= pixels * 4, "the picture buffer is too small");

    // Rows are padded to a 4-byte boundary, and stored bottom-up.
    let stride = (width as usize * 3).div_ceil(4) * 4;
    let image_bytes = stride * height as usize;
    let file_bytes = 54 + image_bytes;

    let mut out = Vec::with_capacity(file_bytes);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_bytes as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved
    out.extend_from_slice(&54u32.to_le_bytes()); // pixel data offset
    out.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER size
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(image_bytes as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 dpi
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    for y in (0..height as usize).rev() {
        let row = &rgba[y * width as usize * 4..];
        let start = out.len();
        out.reserve(stride);
        for x in 0..width as usize {
            let px = &row[x * 4..x * 4 + 4];
            // BMP is BGR.
            out.push(px[2]);
            out.push(px[1]);
            out.push(px[0]);
        }
        out.resize(start + stride, 0);
    }

    let path = free_path(dir, stem);
    std::fs::write(&path, &out)?;
    Ok(path)
}

/// `<dir>\<stem>_frame_001.bmp`, bumping the counter until the name is free.
fn free_path(dir: &Path, stem: &str) -> PathBuf {
    (1..=9999)
        .map(|n| dir.join(format!("{stem}_frame_{n:03}.bmp")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| dir.join(format!("{stem}_frame.bmp")))
}
