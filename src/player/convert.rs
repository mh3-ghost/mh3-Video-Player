//! Reusable CPU video conversion buffers.

use anyhow::{anyhow, Result};
use ffmpeg_next::ffi::av_frame_get_buffer;
use ffmpeg_next::software::scaling::{Context, Flags};
use ffmpeg_next::util::format::Pixel;
use ffmpeg_next::util::frame::Video;

pub(super) struct Converter {
    pub format: Pixel,
    width: u32,
    height: u32,
    planar: Option<(Context, Video)>,
    scaler: Context,
    rgba: Video,
}

impl Converter {
    pub fn new(format: Pixel, width: u32, height: u32) -> Result<Self> {
        // swscale's planar YUV420P -> RGBA path has SIMD implementations that
        // its direct NV12 -> RGBA path does not use in the Windows build.
        // Splitting the UV plane preserves its samples and enables that path.
        let planar = if format == Pixel::NV12 {
            Some((
                Context::get(
                    format,
                    width,
                    height,
                    Pixel::YUV420P,
                    width,
                    height,
                    Flags::POINT,
                )?,
                allocate_frame(Pixel::YUV420P, width, height)?,
            ))
        } else {
            None
        };
        let input = if planar.is_some() {
            Pixel::YUV420P
        } else {
            format
        };
        Ok(Self {
            format,
            width,
            height,
            planar,
            scaler: Context::get(
                input,
                width,
                height,
                Pixel::RGBA,
                width,
                height,
                Flags::BILINEAR,
            )?,
            rgba: allocate_frame(Pixel::RGBA, width, height)?,
        })
    }

    pub fn matches(&self, format: Pixel, width: u32, height: u32) -> bool {
        (self.format, self.width, self.height) == (format, width, height)
    }

    pub fn run(&mut self, source: &Video) -> Result<&Video> {
        if let Some((splitter, planar)) = self.planar.as_mut() {
            splitter.run(source, planar)?;
            self.scaler.run(planar, &mut self.rgba)?;
        } else {
            self.scaler.run(source, &mut self.rgba)?;
        }
        Ok(&self.rgba)
    }
}

fn allocate_frame(format: Pixel, width: u32, height: u32) -> Result<Video> {
    let mut frame = Video::empty();
    frame.set_format(format);
    frame.set_width(width);
    frame.set_height(height);
    // SAFETY: this new frame owns its buffers. swscale expects FFmpeg's
    // aligned rows and padding, including for odd video dimensions.
    let result = unsafe { av_frame_get_buffer(frame.as_mut_ptr(), 32) };
    if result < 0 {
        return Err(anyhow!(
            "video buffer allocation: {}",
            ffmpeg_next::Error::from(result)
        ));
    }
    Ok(frame)
}

/// Copy only visible RGBA pixels. `extend_from_slice` initializes the output
/// directly, avoiding a separate zero-fill of every 4K frame.
pub(super) fn pack_rgba(frame: &Video) -> Vec<u8> {
    let row_bytes = frame.width() as usize * 4;
    let stride = frame.stride(0);
    let height = frame.height() as usize;
    let mut data = Vec::with_capacity(row_bytes * height);
    for y in 0..height {
        // SAFETY: the RGBA frame was allocated by av_frame_get_buffer above.
        // Each row contains width * 4 initialized pixels; padding is omitted.
        let row = unsafe {
            std::slice::from_raw_parts((*frame.as_ptr()).data[0].add(y * stride), row_bytes)
        };
        data.extend_from_slice(row);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compare the whole-plane copy with the row-by-row copy the function used
    /// before. Manual run:
    /// `cargo test --release -- --ignored --nocapture benchmark_pack_rgba`
    #[test]
    #[ignore = "manual benchmark"]
    fn benchmark_pack_rgba() {
        use std::time::Instant;
        let (width, height) = (3840u32, 2160u32);
        let Ok(mut frame) = allocate_frame(Pixel::RGBA, width, height) else {
            return;
        };
        let row_bytes = width as usize * 4;
        let stride = frame.stride(0);
        for y in 0..height as usize {
            frame.data_mut(0)[y * stride..y * stride + row_bytes].fill(0x40);
        }

        let passes = 20;
        let started = Instant::now();
        let mut sink = 0usize;
        for _ in 0..passes {
            sink += pack_rgba(&frame).len();
        }
        let whole = started.elapsed().as_secs_f64() / passes as f64 * 1000.0;

        let started = Instant::now();
        for _ in 0..passes {
            let mut data = Vec::with_capacity(row_bytes * height as usize);
            for y in 0..height as usize {
                // SAFETY: allocated by av_frame_get_buffer, rows initialized above.
                let row = unsafe {
                    std::slice::from_raw_parts((*frame.as_ptr()).data[0].add(y * stride), row_bytes)
                };
                data.extend_from_slice(row);
            }
            sink += data.len();
        }
        let rows = started.elapsed().as_secs_f64() / passes as f64 * 1000.0;
        println!(
            "4K RGBA pack, {passes} passes ({sink} bytes):\n  whole plane {whole:.2} ms/frame\n  row by row  {rows:.2} ms/frame"
        );
    }

    #[test]
    fn nv12_conversion_matches_planar_colors_and_reuses_buffers() -> Result<()> {
        for (width, height) in [(32, 18), (33, 19), (1, 1)] {
            let mut nv12 = allocate_frame(Pixel::NV12, width, height)?;
            let mut yuv = allocate_frame(Pixel::YUV420P, width, height)?;
            let mut fast = Converter::new(Pixel::NV12, width, height)?;
            let mut reference = Converter::new(Pixel::YUV420P, width, height)?;
            let mut output_pointer = None;
            for phase in [0, 37, 91] {
                for y in 0..height as usize {
                    for x in 0..width as usize {
                        let value = 32 + ((x * 3 + y * 5 + phase) % 190) as u8;
                        let n = y * nv12.stride(0) + x;
                        let p = y * yuv.stride(0) + x;
                        nv12.data_mut(0)[n] = value;
                        yuv.data_mut(0)[p] = value;
                    }
                }
                for y in 0..height.div_ceil(2) as usize {
                    for x in 0..width.div_ceil(2) as usize {
                        let u = 70 + ((x + phase) % 80) as u8;
                        let v = 90 + ((y + phase) % 80) as u8;
                        let n = y * nv12.stride(1) + x * 2;
                        let p = y * yuv.stride(1) + x;
                        let q = y * yuv.stride(2) + x;
                        nv12.data_mut(1)[n..n + 2].copy_from_slice(&[u, v]);
                        yuv.data_mut(1)[p] = u;
                        yuv.data_mut(2)[q] = v;
                    }
                }
                let converted = fast.run(&nv12)?;
                let pointer = unsafe { (*converted.as_ptr()).data[0] };
                if let Some(previous) = output_pointer {
                    assert_eq!(pointer, previous);
                }
                output_pointer = Some(pointer);
                let actual = pack_rgba(converted);
                let expected = pack_rgba(reference.run(&yuv)?);
                assert_eq!(actual.len(), width as usize * height as usize * 4);
                assert_eq!(actual, expected, "color mismatch at {width}x{height}");
            }
        }
        Ok(())
    }
}
