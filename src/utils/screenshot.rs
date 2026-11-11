//! Saving the current picture to disk as a PNG.
//!
//! The container, the CRC and the scanline filters are written here; only the
//! deflate stream comes from a crate (`miniz_oxide`, pure Rust, two small
//! dependencies) so no image-decoding stack is pulled in just to save a frame.

use std::path::{Path, PathBuf};

use miniz_oxide::deflate::compress_to_vec_zlib;

/// Write `rgba` (tightly packed, `width * height * 4` bytes) next to `stem` as
/// a PNG and return the file that was created.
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

    let filtered = filter_scanlines(width as usize, height as usize, rgba);
    let compressed = compress_to_vec_zlib(&filtered, 6);

    let mut out = Vec::with_capacity(compressed.len() + 96);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let mut ihdr = [0u8; 13];
    ihdr[..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // truecolour RGB, no alpha: video frames are opaque
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &compressed);
    chunk(&mut out, b"IEND", &[]);

    let path = free_path(dir, stem);
    std::fs::write(&path, &out)?;
    Ok(path)
}

/// Convert RGBA rows to RGB and prefix each with the filter that compresses it
/// best, which is what makes a PNG of a video frame a few hundred kilobytes
/// instead of several megabytes.
fn filter_scanlines(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
    const BPP: usize = 3;
    let row_len = width * BPP;
    let mut filtered = Vec::with_capacity((row_len + 1) * height);
    let mut prev = vec![0u8; row_len];
    let mut row = vec![0u8; row_len];
    let mut candidate = vec![0u8; row_len];
    let mut best = vec![0u8; row_len];

    for y in 0..height {
        let src = &rgba[y * width * 4..];
        for x in 0..width {
            row[x * BPP] = src[x * 4];
            row[x * BPP + 1] = src[x * 4 + 1];
            row[x * BPP + 2] = src[x * 4 + 2];
        }

        // "Minimum sum of absolute differences" is the heuristic libpng
        // documents: small residual bytes mean better deflate output.
        let mut best_filter = 0u8;
        let mut best_score = u64::MAX;
        for filter in [0u8, 1, 2, 4] {
            let mut score = 0u64;
            for i in 0..row_len {
                let left = if i >= BPP { row[i - BPP] } else { 0 };
                let up = prev[i];
                let up_left = if i >= BPP { prev[i - BPP] } else { 0 };
                let value = match filter {
                    1 => row[i].wrapping_sub(left),
                    2 => row[i].wrapping_sub(up),
                    4 => row[i].wrapping_sub(paeth(left, up, up_left)),
                    _ => row[i],
                };
                candidate[i] = value;
                score += (value as i8).unsigned_abs() as u64;
            }
            if score < best_score {
                best_score = score;
                best_filter = filter;
                best.copy_from_slice(&candidate);
            }
        }

        filtered.push(best_filter);
        filtered.extend_from_slice(&best);
        prev.copy_from_slice(&row);
    }
    filtered
}

fn paeth(left: u8, up: u8, up_left: u8) -> u8 {
    let p = left as i16 + up as i16 - up_left as i16;
    let pa = (p - left as i16).abs();
    let pb = (p - up as i16).abs();
    let pc = (p - up_left as i16).abs();
    if pa <= pb && pa <= pc {
        left
    } else if pb <= pc {
        up
    } else {
        up_left
    }
}

/// Length, type, payload, CRC — the shape of every PNG chunk.
fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc_table() -> &'static [u32; 256] {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        table
    })
}

fn crc32(data: &[u8]) -> u32 {
    let table = crc_table();
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = table[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// `<dir>\<stem>_frame_001.png`, bumping the counter until the name is free.
fn free_path(dir: &Path, stem: &str) -> PathBuf {
    (1..=9999)
        .map(|n| dir.join(format!("{stem}_frame_{n:03}.png")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| dir.join(format!("{stem}_frame.png")))
}
