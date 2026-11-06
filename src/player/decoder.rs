//! Media container + decoders.
//!
//! `Media` owns the ffmpeg demuxer and both decoders (video and audio). It hands
//! out decoded frames together with their presentation timestamp so the player
//! can decide *when* to show them instead of showing them as fast as the CPU
//! can decode.

use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, Result};

use ffmpeg_next::codec::decoder::Video as VideoDecoder;
use ffmpeg_next::codec::decoder::Audio as AudioDecoder;
use ffmpeg_next::format::context::Input;
use ffmpeg_next::media::Type;
use ffmpeg_next::software::resampling::Context as ResampleContext;
use ffmpeg_next::software::scaling::{Context as ScalingContext, Flags as ScalingFlags};
use ffmpeg_next::util::channel_layout::ChannelLayout;
use ffmpeg_next::util::format::{Pixel, Sample};
use ffmpeg_next::util::frame::{Audio as AudioFrame, Video as RawVideoFrame};
use ffmpeg_next::ffi::av_frame_get_buffer;
use ffmpeg_next::{Packet, Rational};

/// Target sample format handed to the audio device.
pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;

/// One decoded picture, RGBA8, tightly packed (`width * height * 4` bytes).
pub struct DecodedVideo {
    pub pts: Duration,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Decoded interleaved `f32` samples for both channels.
pub struct DecodedAudio {
    pub pts: Duration,
    pub samples: Vec<f32>,
}

#[derive(Clone)]
pub struct MediaInfo {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub duration: Duration,
    pub frame_rate: f64,
    pub video_codec: String,
    pub audio_codec: String,
    pub has_audio: bool,
}

pub struct Media {
    input: Input,
    video: Option<VideoStream>,
    audio: Option<AudioStream>,
    duration: Duration,
    /// Demuxer position of the last packet we read, used for EOF detection.
    eof: bool,
}

struct VideoStream {
    index: usize,
    decoder: VideoDecoder,
    scaler: Scaler,
    /// The scaler's output configuration; `run` rejects a frame that does not
    /// match it exactly, so these must be used when allocating the output.
    scaler_format: Pixel,
    scaler_w: u32,
    scaler_h: u32,
    time_base: Rational,
    width: u32,
    height: u32,
}

struct AudioStream {
    index: usize,
    decoder: AudioDecoder,
    resampler: ResampleContext,
    time_base: Rational,
    /// A decoded-and-resampled audio frame we are handing out sample by sample.
    pending: Option<(Duration, Vec<f32>)>,
}

/// `ffmpeg-next` does not mark its scaling context `Send`, but `sws_*` is safe
/// to use from a single thread that owns the context, which is how the decode
/// thread uses it.
struct Scaler(ScalingContext);

unsafe impl Send for Scaler {}

impl std::ops::Deref for Scaler {
    type Target = ScalingContext;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Scaler {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Media {
    pub fn open(path: &str) -> Result<(Self, MediaInfo)> {
        ffmpeg_next::init().map_err(|e| anyhow!("ffmpeg init failed: {e}"))?;

        let input = ffmpeg_next::format::input(&Path::new(path))
            .map_err(|e| anyhow!("failed to open {path}: {e}"))?;

        let duration = {
            let d = input.duration();
            if d > 0 {
                Duration::from_micros((d.max(0) as u64).saturating_mul(1_000_000) / 1_000_000)
            } else {
                Duration::ZERO
            }
        };

        // ---- video ----
        let (video, vinfo) = match input.streams().best(Type::Video) {
            Some(stream) => {
                let index = stream.index();
                let time_base = stream.time_base();
                let params = stream.parameters();
                let ctx = ffmpeg_next::codec::context::Context::from_parameters(params)
                    .map_err(|e| anyhow!("video codec context: {e}"))?;
                let decoder = ctx
                    .decoder()
                    .video()
                    .map_err(|e| anyhow!("no video decoder: {e}"))?;
                let width = decoder.width();
                let height = decoder.height();
                let scaler = Scaler(ScalingContext::get(
                    decoder.format(),
                    width,
                    height,
                    Pixel::RGBA,
                    width,
                    height,
                    ScalingFlags::BILINEAR,
                )
                .map_err(|e| anyhow!("scaler: {e}"))?);
                let codec = ffmpeg_next::codec::decoder::find(decoder.id())
                    .map(|c| c.name().to_string())
                    .unwrap_or_else(|| format!("{:?}", decoder.id()));
                let fps = {
                    let r = stream.avg_frame_rate();
                    if r.numerator() > 0 && r.denominator() > 0 {
                        r.numerator() as f64 / r.denominator() as f64
                    } else {
                        0.0
                    }
                };
                (
                    Some(VideoStream {
                        index,
                        decoder,
                        scaler,
                        scaler_format: Pixel::RGBA,
                        scaler_w: width,
                        scaler_h: height,
                        time_base,
                        width,
                        height,
                    }),
                    (width, height, codec, fps),
                )
            }
            None => (None, (0, 0, String::new(), 0.0)),
        };

        // ---- audio ----
        let (audio, audio_codec) = match input.streams().best(Type::Audio) {
            Some(stream) => {
                let index = stream.index();
                let time_base = stream.time_base();
                let params = stream.parameters();
                let ctx = ffmpeg_next::codec::context::Context::from_parameters(params)
                    .map_err(|e| anyhow!("audio codec context: {e}"))?;
                let decoder = ctx
                    .decoder()
                    .audio()
                    .map_err(|e| anyhow!("no audio decoder: {e}"))?;
                let resampler = ResampleContext::get(
                    decoder.format(),
                    decoder.channel_layout(),
                    decoder.rate(),
                    Sample::F32(ffmpeg_next::util::format::sample::Type::Packed),
                    ChannelLayout::STEREO,
                    AUDIO_RATE,
                )
                .map_err(|e| anyhow!("resampler: {e}"))?;
                let codec = ffmpeg_next::codec::decoder::find(decoder.id())
                    .map(|c| c.name().to_string())
                    .unwrap_or_else(|| format!("{:?}", decoder.id()));
                (
                    Some(AudioStream {
                        index,
                        decoder,
                        resampler,
                        time_base,
                        pending: None,
                    }),
                    codec,
                )
            }
            None => (None, String::new()),
        };

        if video.is_none() && audio.is_none() {
            return Err(anyhow!("no decodable stream in {path}"));
        }

        let info = MediaInfo {
            path: path.to_string(),
            width: vinfo.0,
            height: vinfo.1,
            duration,
            frame_rate: vinfo.3,
            video_codec: vinfo.2,
            audio_codec,
            has_audio: audio.is_some(),
        };

        Ok((
            Self {
                input,
                video,
                audio,
                duration,
                eof: false,
            },
            info,
        ))
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }

    pub fn dimensions(&self) -> (u32, u32) {
        self.video
            .as_ref()
            .map(|v| (v.width, v.height))
            .unwrap_or((0, 0))
    }

    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    /// Seek to `target`. Returns the position actually reached (keyframe based
    /// for video, exact for audio-only files).
    pub fn seek(&mut self, target: Duration) -> Duration {
        let Some(video) = self.video.as_ref() else {
            return self.seek_raw(target);
        };
        // Seek in the video stream's own time base.
        let tb = video.time_base;
        let ts = (target.as_secs_f64() / tb.denominator() as f64 * tb.numerator() as f64) as i64;
        let ts = ts.max(0);
        if self
            .input
            .seek(ts, ts.saturating_sub(1)..i64::MAX)
            .is_err()
        {
            // Some containers only accept a plain timestamp.
            let _ = self.input.seek(ts, ..);
        }
        self.flush();
        self.eof = false;
        target
    }

    fn seek_raw(&mut self, target: Duration) -> Duration {
        let ts = (target.as_secs_f64() * 1_000_000.0) as i64;
        let _ = self.input.seek(ts, ts.saturating_sub(1)..i64::MAX);
        self.flush();
        self.eof = false;
        target
    }

    /// Drop every buffered packet/frame after a seek.
    fn flush(&mut self) {
        if let Some(v) = self.video.as_mut() {
            v.decoder.flush();
        }
        if let Some(a) = self.audio.as_mut() {
            a.decoder.flush();
            a.pending = None;
        }
    }

    /// Read the next packet and push it into the matching decoder.
    /// Returns `false` when the container is exhausted.
    fn pump(&mut self) -> bool {
        loop {
            let mut packet = Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) => {}
                Err(_) => {
                    self.eof = true;
                    return false;
                }
            }
            let idx = packet.stream();
            if let Some(v) = self.video.as_mut() {
                if idx == v.index {
                    if v.decoder.send_packet(&packet).is_ok() {
                        return true;
                    }
                    continue;
                }
            }
            if let Some(a) = self.audio.as_mut() {
                if idx == a.index {
                    if a.decoder.send_packet(&packet).is_ok() {
                        return true;
                    }
                    continue;
                }
            }
        }
    }

    /// Next decoded video frame, if the decoder has one ready.
    pub fn next_video_frame(&mut self) -> Option<DecodedVideo> {
        loop {
            let Some(v) = self.video.as_mut() else {
                return None;
            };

            let mut raw = RawVideoFrame::empty();
            let got = v.decoder.receive_frame(&mut raw).is_ok();
            if got {
                let pts = frame_pts(raw.timestamp(), v.time_base);
                let format = v.scaler_format;
                let (out_w, out_h) = (v.scaler_w, v.scaler_h);
                let mut rgba = RawVideoFrame::empty();
                rgba.set_format(format);
                rgba.set_width(out_w);
                rgba.set_height(out_h);
                unsafe {
                    // Allocate with swscale's own output geometry: by default it
                    // aligns rows, so `av_frame_get_buffer` with only the view
                    // size can hand back a layout `sws_scale` refuses
                    // (`Error::InputChanged` / `OutputChanged`).
                    let frame = rgba.as_mut_ptr();
                    if av_frame_get_buffer(frame, 32) < 0 {
                        continue;
                    }
                }
                let run_res = v.scaler.run(&raw, &mut rgba);
                if run_res.is_ok() {
                    let w = rgba.width();
                    let h = rgba.height();
                    let stride = rgba.stride(0);
                    let row_bytes = (w as usize) * 4;
                    // `Frame::data(0)` returns a slice sized by the frame buffer
                    // pool, which can be wildly larger than the image (or zero
                    // for freshly allocated frames). Rebuild it from the raw
                    // pointers so the slice covers exactly what swscale wrote.
                    let src = unsafe {
                        let linesize = rgba.stride(0);
                        let ptr = (*rgba.as_ptr()).data[0];
                        if ptr.is_null() || linesize <= 0 {
                            std::slice::from_raw_parts(std::ptr::NonNull::<u8>::dangling().as_ptr(), 0)
                        } else {
                            std::slice::from_raw_parts(ptr, linesize * h as usize)
                        }
                    };
                    // The scaler pads each row to `linesize`; copy row by row
                    // into a tightly packed buffer so egui/wgpu get a valid
                    // image with no uninitialised padding.
                    let mut data = vec![0u8; row_bytes * h as usize];
                    for y in 0..h as usize {
                        let src_start = y * stride;
                        let dst_start = y * row_bytes;
                        if src_start + row_bytes > src.len() {
                            break;
                        }
                        data[dst_start..dst_start + row_bytes]
                            .copy_from_slice(&src[src_start..src_start + row_bytes]);
                    }
                    return Some(DecodedVideo {
                        pts,
                        width: w,
                        height: h,
                        data,
                    });
                }
                continue;
            }

            if self.eof {
                return None;
            }
            if !self.pump() {
                // Container done: drain whatever the decoder still holds.
                if let Some(v) = self.video.as_mut() {
                    let _ = v.decoder.send_eof();
                }
                self.eof = true;
            }
        }
    }

    /// Next block of decoded, resampled stereo `f32` samples.
    pub fn next_audio_block(&mut self) -> Option<DecodedAudio> {
        loop {
            {
                let Some(a) = self.audio.as_mut() else {
                    return None;
                };
                if let Some((pts, samples)) = a.pending.take() {
                    return Some(DecodedAudio { pts, samples });
                }
            }

            let mut raw = AudioFrame::empty();
            let got = self
                .audio
                .as_mut()
                .map(|a| a.decoder.receive_frame(&mut raw).is_ok())
                .unwrap_or(false);
            if got {
                let a = self.audio.as_mut().unwrap();
                let pts = frame_pts(raw.timestamp(), a.time_base);
                let mut out = AudioFrame::empty();
                if a.resampler.run(&raw, &mut out).is_ok() {
                    let samples = audio_frame_to_f32(&out);
                    if samples.is_empty() {
                        continue;
                    }
                    return Some(DecodedAudio { pts, samples });
                }
                continue;
            }

            if self.eof {
                return None;
            }
            if !self.pump() {
                if let Some(a) = self.audio.as_mut() {
                    let _ = a.decoder.send_eof();
                }
                self.eof = true;
            }
        }
    }

    pub fn is_eof(&self) -> bool {
        self.eof
    }
}

fn frame_pts(ts: Option<i64>, time_base: Rational) -> Duration {
    let ts = ts.unwrap_or(0);
    let den = time_base.denominator().max(1) as f64;
    let secs = (ts as f64 * time_base.numerator() as f64) / den;
    if secs.is_finite() && secs > 0.0 {
        Duration::from_secs_f64(secs)
    } else {
        Duration::ZERO
    }
}

fn audio_frame_to_f32(frame: &AudioFrame) -> Vec<f32> {
    let samples = frame.samples();
    if samples == 0 {
        return Vec::new();
    }
    // The resampler is configured for packed f32 stereo, so plane 0 holds
    // interleaved samples.
    let bytes = frame.data(0);
    let usable = (samples * AUDIO_CHANNELS as usize * 4).min(bytes.len());
    let mut out = Vec::with_capacity(usable / 4);
    let mut i = 0;
    while i + 4 <= usable {
        out.push(f32::from_ne_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]));
        i += 4;
    }
    out
}
