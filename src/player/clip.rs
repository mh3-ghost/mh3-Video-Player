//! GIF export of an A-B range.
//!
//! The frames come from a second `Media` opened just for the export, so the
//! playing file keeps its own decoder and position. The GIF itself is written
//! here: FFmpeg's GIF muxer needs a palette pixel format that not every build
//! carries, and a fixed 256-colour web palette keeps the output small.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Result};

use crate::player::decoder::Media;

/// Longest side of the exported GIF, in pixels.
const MAX_WIDTH: u32 = 640;
/// Frames per second kept in the GIF. GIF delays are whole centiseconds, so
/// this is rounded down to 12.5 fps by the writer.
const CAPTURE_FPS: f64 = 12.0;
/// A range longer than this is refused instead of freezing the player for
/// minutes on a 4K file.
const MAX_RANGE: Duration = Duration::from_secs(120);

pub struct GifInfo {
    pub path: PathBuf,
    pub frames: usize,
    pub width: u32,
    pub height: u32,
}

/// Export `start..end` of `input` as an animated GIF at `output`.
pub fn export_range(input: &str, output: &Path, start: Duration, end: Duration) -> Result<GifInfo> {
    let end = end.max(start);
    let span = end - start;
    if span.is_zero() {
        return Err(anyhow!("the A-B range is empty"));
    }
    if span > MAX_RANGE {
        return Err(anyhow!(
            "the A-B range is longer than {}s",
            MAX_RANGE.as_secs()
        ));
    }

    // No audio output and no hardware decoding: this decoder never touches the
    // playback path.
    let (mut media, info) = Media::open(input, None, false)?;
    let (src_w, src_h) = (info.width, info.height);
    if src_w == 0 || src_h == 0 {
        return Err(anyhow!("this file has no video track"));
    }
    let (out_w, out_h) = fit_width(src_w, src_h, MAX_WIDTH);
    let size = (out_w * out_h) as usize;

    let step = Duration::from_secs_f64(1.0 / CAPTURE_FPS);
    media.seek(start);

    let file = File::create(output)?;
    let mut gif = GifWriter::new(BufWriter::new(file), out_w as u16, out_h as u16)?;
    let mut rgba = vec![0u8; size * 4];
    let mut indices = vec![0u8; size];
    let mut frames = 0usize;
    let mut next_capture = start;

    while let Some(frame) = media.next_video_frame() {
        let pts = frame.pts.unwrap_or(next_capture);
        if pts > end + step {
            break;
        }
        if pts + step < next_capture {
            continue;
        }
        next_capture = pts + step;
        // A frame can change size mid-file; the palette buffer is sized for the
        // first one, so anything else is simply skipped.
        if frame.width != src_w || frame.height != src_h {
            continue;
        }
        downscale(&frame.data, src_w, src_h, out_w, out_h, &mut rgba);
        to_indices(&rgba, &mut indices);
        gif.frame(&indices, frame_delay_ms())?;
        frames += 1;
    }

    if frames == 0 {
        return Err(anyhow!("no frames decoded in that range"));
    }
    gif.finish()?;

    Ok(GifInfo {
        path: output.to_path_buf(),
        frames,
        width: out_w,
        height: out_h,
    })
}

/// Delay of one captured frame in milliseconds.
fn frame_delay_ms() -> u16 {
    (1000.0 / CAPTURE_FPS).round() as u16
}

/// Fit `src` into `max_width`, keeping the aspect ratio and never enlarging.
fn fit_width(src_w: u32, src_h: u32, max_width: u32) -> (u32, u32) {
    if src_w <= max_width {
        return (src_w.max(1), src_h.max(1));
    }
    let out_w = max_width.max(1);
    let out_h = ((src_h as u64 * out_w as u64) / src_w as u64).max(1) as u32;
    (out_w, out_h)
}

/// Box-filter the RGBA source down to `out_w * out_h` RGB triples.
fn downscale(src: &[u8], src_w: u32, src_h: u32, out_w: u32, out_h: u32, out: &mut [u8]) {
    if out.len() < (out_w * out_h * 3) as usize || src.len() < (src_w * src_h * 4) as usize {
        return;
    }
    for y in 0..out_h {
        let y0 = (y as u64 * src_h as u64 / out_h as u64) as u32;
        let y1 = ((y + 1) as u64 * src_h as u64).div_ceil(out_h as u64) as u32;
        let y1 = y1.min(src_h).max(y0 + 1);
        for x in 0..out_w {
            let x0 = (x as u64 * src_w as u64 / out_w as u64) as u32;
            let x1 = ((x + 1) as u64 * src_w as u64).div_ceil(out_w as u64) as u32;
            let x1 = x1.min(src_w).max(x0 + 1);
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for sy in y0..y1 {
                let row = (sy as usize * src_w as usize) * 4;
                for sx in x0..x1 {
                    let i = row + sx as usize * 4;
                    r += src[i] as u32;
                    g += src[i + 1] as u32;
                    b += src[i + 2] as u32;
                    n += 1;
                }
            }
            let n = n.max(1);
            let o = ((y as usize * out_w as usize) + x as usize) * 3;
            out[o] = (r / n) as u8;
            out[o + 1] = (g / n) as u8;
            out[o + 2] = (b / n) as u8;
        }
    }
}

/// Number of greys in the palette, after the 6x6x6 colour cube.
pub const GREYS: u16 = 40;
/// Entries in the 6x6x6 colour cube.
pub const CUBE: u16 = 216;

fn cube_level(v: u8) -> u8 {
    // 0..255 split into six even bands; the band centre is what the cube holds.
    (v as u16 * 6 / 256) as u8
}

/// Map RGB pixels to palette indices: near-greys use the grey ramp, everything
/// else the 6x6x6 cube.
fn to_indices(rgb: &[u8], out: &mut [u8]) {
    let pixels = out.len().min(rgb.len() / 3);
    for i in 0..pixels {
        let (r, g, b) = (rgb[i * 3], rgb[i * 3 + 1], rgb[i * 3 + 2]);
        let spread = r.max(g).max(b) as i16 - r.min(g).min(b) as i16;
        out[i] = if spread <= 12 {
            let grey = (r as u16 + g as u16 + b as u16) / 3;
            CUBE as u8 + ((grey as u32 * GREYS as u32 / 256) as u8).min(GREYS as u8 - 1)
        } else {
            let (rl, gl, bl) = (cube_level(r), cube_level(g), cube_level(b));
            rl * 36 + gl * 6 + bl
        };
    }
}

fn palette() -> [u8; 768] {
    let mut table = [0u8; 768];
    for r in 0..6u16 {
        for g in 0..6u16 {
            for b in 0..6u16 {
                let i = ((r * 36 + g * 6 + b) * 3) as usize;
                table[i] = (r * 51) as u8;
                table[i + 1] = (g * 51) as u8;
                table[i + 2] = (b * 51) as u8;
            }
        }
    }
    for i in 0..GREYS {
        let v = (i as u32 * 255 / (GREYS as u32 - 1)) as u8;
        let o = ((CUBE + i) * 3) as usize;
        table[o] = v;
        table[o + 1] = v;
        table[o + 2] = v;
    }
    table
}

struct GifWriter<W: Write> {
    out: W,
    width: u16,
    height: u16,
}

impl<W: Write> GifWriter<W> {
    fn new(mut out: W, width: u16, height: u16) -> Result<Self> {
        out.write_all(b"GIF89a")?;
        out.write_all(&width.to_le_bytes())?;
        out.write_all(&height.to_le_bytes())?;
        // Global colour table, 8 bits per channel, 256 entries.
        out.write_all(&[0xF7, 0x00, 0x00])?;
        out.write_all(&palette())?;
        // NETSCAPE2.0 loop forever.
        out.write_all(&[
            0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0',
            0x03, 0x01, 0x00, 0x00, 0x00,
        ])?;
        Ok(Self { out, width, height })
    }

    fn frame(&mut self, indices: &[u8], delay_ms: u16) -> Result<()> {
        if indices.len() != self.width as usize * self.height as usize {
            return Err(anyhow!("frame does not match the GIF size"));
        }
        let delay_cs = ((delay_ms as u32 + 5) / 10).clamp(2, 100) as u16;
        // Graphic control extension: disposal "do not dispose", the delay, then
        // no transparent index.
        let d = delay_cs.to_le_bytes();
        self.out
            .write_all(&[0x21, 0xF9, 0x04, 0x04, d[0], d[1], 0x00, 0x00])?;
        // Image descriptor.
        self.out.write_all(&[0x2C])?;
        self.out.write_all(&0u16.to_le_bytes())?;
        self.out.write_all(&0u16.to_le_bytes())?;
        self.out.write_all(&self.width.to_le_bytes())?;
        self.out.write_all(&self.height.to_le_bytes())?;
        self.out.write_all(&[0x00])?;
        // LZW image data in 255-byte sub-blocks.
        self.out.write_all(&[8])?;
        let data = lzw_encode(indices, 8);
        for chunk in data.chunks(255) {
            self.out.write_all(&[chunk.len() as u8])?;
            self.out.write_all(chunk)?;
        }
        self.out.write_all(&[0x00])?;
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.out.write_all(&[0x3B])?;
        self.out.flush()?;
        Ok(())
    }
}

struct BitWriter {
    out: Vec<u8>,
    cur: u32,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            cur: 0,
            bits: 0,
        }
    }

    fn write(&mut self, code: u32, size: u32) {
        self.cur |= code << self.bits;
        self.bits += size;
        while self.bits >= 8 {
            self.out.push((self.cur & 0xFF) as u8);
            self.cur >>= 8;
            self.bits -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.out.push((self.cur & 0xFF) as u8);
        }
        self.out
    }
}

/// GIF-flavoured LZW (variable code width, LSB-first, clear code first).
fn lzw_encode(indices: &[u8], min_code_size: u8) -> Vec<u8> {
    let clear = 1u32 << min_code_size;
    let eoi = clear + 1;
    let mut code_size = min_code_size as u32 + 1;
    let mut next_code = eoi + 1;
    let mut dict: HashMap<(u32, u8), u32> = HashMap::new();
    let mut bits = BitWriter::new();
    bits.write(clear, code_size);

    let mut prefix: Option<u32> = None;
    for &index in indices {
        match prefix {
            None => prefix = Some(index as u32),
            Some(p) => {
                if let Some(&code) = dict.get(&(p, index)) {
                    prefix = Some(code);
                } else {
                    bits.write(p, code_size);
                    dict.insert((p, index), next_code);
                    next_code += 1;
                    if next_code == (1 << code_size) + 1 && code_size < 12 {
                        code_size += 1;
                    }
                    if next_code >= 4095 {
                        bits.write(clear, code_size);
                        dict.clear();
                        next_code = eoi + 1;
                        code_size = min_code_size as u32 + 1;
                    }
                    prefix = Some(index as u32);
                }
            }
        }
    }
    if let Some(p) = prefix {
        bits.write(p, code_size);
    }
    bits.write(eoi, code_size);
    bits.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_width_keeps_the_aspect_ratio_and_never_enlarges() {
        assert_eq!(fit_width(3840, 2160, 640), (640, 360));
        assert_eq!(fit_width(640, 480, 640), (640, 480));
        assert_eq!(fit_width(320, 240, 640), (320, 240));
        assert_eq!(fit_width(1000, 1, 640), (640, 1));
    }

    #[test]
    fn palette_holds_the_cube_then_the_grey_ramp() {
        let table = palette();
        // Cube entry (1, 2, 3) -> (51, 102, 153).
        let i = (36 + 2 * 6 + 3) * 3;
        assert_eq!(&table[i..i + 3], &[51, 102, 153]);
        // First and last grey.
        assert_eq!(&table[648..651], &[0, 0, 0]);
        assert_eq!(&table[765..768], &[255, 255, 255]);
    }

    #[test]
    fn near_greys_go_to_the_grey_ramp_and_colours_to_the_cube() {
        let rgb = [40u8, 40, 40, 200, 10, 10];
        let mut out = [0u8; 2];
        to_indices(&rgb, &mut out);
        assert!(out[0] >= CUBE as u8, "grey landed in the cube");
        assert!(out[1] < CUBE as u8, "red landed in the grey ramp");
    }

    #[test]
    fn lzw_output_round_trips_through_a_gif_decoder() {
        // A tiny image plus a long run: covers the literal path, dictionary
        // hits and the code-width growth.
        let mut indices: Vec<u8> = (0..64u32).map(|i| (i % 7) as u8).collect();
        indices.extend(std::iter::repeat_n(3u8, 4000));
        let data = lzw_encode(&indices, 8);
        assert_eq!(decode_gif_lzw(&data, 8, indices.len()), indices);
    }

    #[test]
    fn downscale_averages_the_source_blocks() {
        // 2x2 source of two colours -> one output pixel of their average.
        let mut src = Vec::new();
        for _ in 0..2 {
            src.extend_from_slice(&[255, 0, 0, 255, 0, 0, 255, 255]);
        }
        let mut out = [0u8; 3];
        downscale(&src, 2, 2, 1, 1, &mut out);
        assert_eq!(out, [127, 0, 127]);
    }

    #[test]
    fn a_written_gif_decodes_with_ffmpeg() {
        // Two frames, 4x4, written through the real writer, then read back with
        // FFmpeg's GIF decoder so the file is checked by something else than the
        // code that produced it.
        let dir = std::env::temp_dir().join("mh3-gif-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frames.gif");
        let (w, h) = (16u16, 16u16);
        {
            let file = File::create(&path).unwrap();
            let mut gif = GifWriter::new(BufWriter::new(file), w, h).unwrap();
            for colour in [CUBE as u8, 0u8] {
                let indices = vec![colour; w as usize * h as usize];
                gif.frame(&indices, 100).unwrap();
            }
            gif.finish().unwrap();
        }

        crate::player::init_ffmpeg().unwrap();
        let mut ictx = ffmpeg_next::format::input(&path).unwrap();
        let stream = ictx
            .streams()
            .best(ffmpeg_next::media::Type::Video)
            .unwrap();
        let stream_index = stream.index();
        let ctx =
            ffmpeg_next::codec::context::Context::from_parameters(stream.parameters()).unwrap();
        let mut dec = ctx.decoder().video().unwrap();
        let mut frames = 0;
        let mut first = Vec::new();
        for (s, packet) in ictx.packets() {
            if s.index() != stream_index {
                continue;
            }
            if dec.send_packet(&packet).is_err() {
                continue;
            }
            let mut frame = ffmpeg_next::util::frame::Video::empty();
            while dec.receive_frame(&mut frame).is_ok() {
                if frames == 0 {
                    first.clear();
                    for y in 0..frame.height() {
                        let row = frame.data(0);
                        let stride = frame.stride(0);
                        first.extend_from_slice(
                            &row[y as usize * stride..][..frame.width() as usize],
                        );
                    }
                }
                frames += 1;
            }
        }
        assert!(frames >= 2, "only {frames} frames decoded");
        let _ = std::fs::remove_file(&path);
    }

    /// Minimal GIF LZW decoder used only to prove the encoder above.
    fn decode_gif_lzw(data: &[u8], min_code_size: u8, pixels: usize) -> Vec<u8> {
        let clear = 1u32 << min_code_size;
        let eoi = clear + 1;
        let mut code_size = min_code_size as u32 + 1;
        let mut dict: Vec<Vec<u8>> = Vec::new();
        let reset = |dict: &mut Vec<Vec<u8>>| {
            dict.clear();
            for i in 0..clear {
                dict.push(vec![i as u8]);
            }
            dict.push(Vec::new());
            dict.push(Vec::new());
        };
        reset(&mut dict);
        let (mut bit, mut out) = (0usize, Vec::new());
        let mut prev: Option<u32> = None;
        loop {
            let mut code = 0u32;
            for i in 0..code_size {
                let byte = (bit / 8, bit % 8);
                if byte.0 >= data.len() {
                    return out;
                }
                code |= (((data[byte.0] >> byte.1) & 1) as u32) << i;
                bit += 1;
            }
            if code == clear {
                reset(&mut dict);
                code_size = min_code_size as u32 + 1;
                prev = None;
                continue;
            }
            if code == eoi {
                break;
            }
            let entry = if (code as usize) < dict.len() {
                dict[code as usize].clone()
            } else if let Some(p) = prev {
                let mut e = dict[p as usize].clone();
                e.push(dict[p as usize][0]);
                e
            } else {
                break;
            };
            out.extend_from_slice(&entry);
            if let Some(p) = prev {
                let mut e = dict[p as usize].clone();
                e.push(entry[0]);
                dict.push(e);
                if dict.len() == (1 << code_size) as usize && code_size < 12 {
                    code_size += 1;
                }
            }
            prev = Some(code);
            if out.len() >= pixels {
                break;
            }
        }
        out
    }
}
