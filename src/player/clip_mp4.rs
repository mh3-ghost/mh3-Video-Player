//! MP4 export of an A-B range.
//!
//! The decoded frames go back through a H.264 encoder (libx264) and the audio
//! through the native AAC encoder, so the cut is exact: the first frame of the
//! file is the marked A position, not the keyframe before it. The export reads
//! its own `Media`, so the file being played keeps its decoder and position.

use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, Result};
use ffmpeg_next as ffmpeg;
use ffmpeg_next::codec::{self, encoder};
use ffmpeg_next::format::Pixel;
use ffmpeg_next::util::format::Sample;
use ffmpeg_next::util::frame;
use ffmpeg_next::{format, ChannelLayout, Rational};

use crate::player::clip::GifInfo;
use crate::player::decoder::Media;

const AUDIO_RATE: u32 = 48_000;
const AUDIO_CHANNELS: u16 = 2;
const AAC_FRAME_SAMPLES: usize = 1024;

/// Decode `input` between `start` and `end` and write it as an MP4 file.
pub fn export_mp4(input: &str, output: &Path, start: Duration, end: Duration) -> Result<GifInfo> {
    if end <= start {
        return Err(anyhow!("the A-B range is empty"));
    }
    ffmpeg::init().map_err(|e| anyhow!("ffmpeg init failed: {e}"))?;
    let (mut media, info) = Media::open(input, Some((AUDIO_RATE, AUDIO_CHANNELS)), false)?;

    // 4:2:0 H.264 needs even dimensions on both axes.
    let width = (info.width & !1).max(2);
    let height = (info.height & !1).max(2);
    let fps = if info.frame_rate > 1.0 {
        info.frame_rate
    } else {
        30.0
    };

    let mut octx = format::output(output).map_err(|e| anyhow!("cannot create {output:?}: {e}"))?;
    let global_header = octx.format().flags().contains(format::Flags::GLOBAL_HEADER);

    let (mut video_encoder, video_pixel) = open_video_encoder(width, height, fps, global_header)?;
    {
        let mut stream = octx.add_stream_with(&video_encoder)?;
        stream.set_time_base(Rational(1, 1000));
    }

    let mut audio_encoder = if info.has_audio {
        let acodec = encoder::find(codec::Id::AAC)
            .ok_or_else(|| anyhow!("this build has no AAC encoder"))?;
        let mut stream = octx.add_stream(acodec)?;
        let mut enc = codec::context::Context::new_with_codec(acodec)
            .encoder()
            .audio()?;
        enc.set_rate(AUDIO_RATE as i32);
        enc.set_channel_layout(ChannelLayout::STEREO);
        enc.set_format(Sample::F32(ffmpeg_next::format::sample::Type::Planar));
        enc.set_time_base(Rational(1, AUDIO_RATE as i32));
        enc.set_bit_rate(192_000);
        if global_header {
            enc.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let enc = enc
            .open()
            .map_err(|e| anyhow!("AAC failed to start: {e}"))?;
        stream.set_time_base(Rational(1, AUDIO_RATE as i32));
        stream.set_parameters(&enc);
        Some(enc)
    } else {
        None
    };

    let mut opts = ffmpeg_next::Dictionary::new();
    opts.set("movflags", "+faststart");
    octx.write_header_with(opts)
        .map_err(|e| anyhow!("cannot write the MP4 header: {e}"))?;

    let start_s = start.as_secs_f64();
    let end_s = end.as_secs_f64();
    media.seek(start);

    let mut scaler = ffmpeg_next::software::scaling::Context::get(
        Pixel::RGBA,
        info.width,
        info.height,
        video_pixel,
        width,
        height,
        ffmpeg_next::software::scaling::Flags::BICUBIC,
    )
    .map_err(|e| anyhow!("RGBA to YUV conversion: {e}"))?;

    let mut frames = 0usize;
    let mut first_pts: Option<f64> = None;
    let mut audio_pending: Vec<f32> = Vec::new();
    let mut audio_pts: i64 = 0;
    let mut idle_rounds = 0;
    // Both streams may stop reading as soon as they pass the end of the range,
    // so a long source is not decoded to the last frame.
    let mut video_done = !media.has_video();
    let mut audio_done = audio_encoder.is_none();
    let mut audio_taken: i64 = 0;
    let audio_wanted = ((end_s - start_s) * AUDIO_RATE as f64).round() as i64;

    loop {
        let mut progressed = false;

        if let Some(decoded) = media.next_video_frame() {
            progressed = true;
            let pts = decoded
                .pts
                .map(|d| d.as_secs_f64())
                .filter(|s| *s >= 0.0)
                .unwrap_or(start_s);
            if pts > end_s {
                video_done = true;
            }
            if pts >= start_s - 0.001 && pts <= end_s {
                let base = *first_pts.get_or_insert(pts);
                let ms = ((pts - base) * 1000.0).round().max(0.0) as i64;
                let mut src = frame::Video::new(Pixel::RGBA, decoded.width, decoded.height);
                copy_rgba(&decoded.data, decoded.width, decoded.height, &mut src);
                src.set_pts(Some(ms));
                let mut dst = frame::Video::new(video_pixel, width, height);
                scaler
                    .run(&src, &mut dst)
                    .map_err(|e| anyhow!("frame conversion: {e}"))?;
                dst.set_pts(Some(ms));
                send_video(&mut video_encoder, &dst, &mut octx, 0)?;
                frames += 1;
            }
        }

        if let Some(encoder) = audio_encoder.as_mut() {
            if let Some(block) = media.next_audio_block() {
                progressed = true;
                let block_start = block.pts.map(|d| d.as_secs_f64()).unwrap_or(-1.0);
                let block_len = block.samples.len() / AUDIO_CHANNELS as usize;
                // Keep only the part of the block inside the range.
                let skip = if block_start >= 0.0 {
                    (((start_s - block_start) * AUDIO_RATE as f64).max(0.0) as usize).min(block_len)
                } else {
                    0
                };
                let keep = if block_start >= 0.0 {
                    (((end_s - block_start) * AUDIO_RATE as f64).max(0.0) as usize)
                        .min(block_len)
                        .saturating_sub(skip)
                } else {
                    block_len.saturating_sub(skip)
                };
                audio_taken += keep as i64;
                if block_start >= end_s || audio_taken >= audio_wanted {
                    audio_done = true;
                }
                let from = skip * AUDIO_CHANNELS as usize;
                audio_pending.extend_from_slice(&block.samples[from..from + keep * 2]);
                while audio_pending.len() >= AAC_FRAME_SAMPLES * AUDIO_CHANNELS as usize {
                    let chunk: Vec<f32> = audio_pending
                        .drain(..AAC_FRAME_SAMPLES * AUDIO_CHANNELS as usize)
                        .collect();
                    let mut af = frame::Audio::new(
                        Sample::F32(ffmpeg_next::format::sample::Type::Planar),
                        AAC_FRAME_SAMPLES,
                        ChannelLayout::STEREO,
                    );
                    af.set_rate(AUDIO_RATE);
                    af.set_pts(Some(audio_pts));
                    {
                        let left = af.plane_mut::<f32>(0);
                        for (i, sample) in left.iter_mut().enumerate().take(AAC_FRAME_SAMPLES) {
                            *sample = chunk[i * 2];
                        }
                    }
                    {
                        let right = af.plane_mut::<f32>(1);
                        for (i, sample) in right.iter_mut().enumerate().take(AAC_FRAME_SAMPLES) {
                            *sample = chunk[i * 2 + 1];
                        }
                    }
                    audio_pts += AAC_FRAME_SAMPLES as i64;
                    send_audio(encoder, &af, &mut octx, 1)?;
                }
            }
        }

        if video_done && audio_done {
            break;
        }

        if media.is_eof() {
            if !progressed {
                idle_rounds += 1;
                if idle_rounds >= 3 {
                    break;
                }
            } else {
                idle_rounds = 0;
            }
        }
    }

    // Flush the tail of the audio buffer, then both encoders.
    if let Some(encoder) = audio_encoder.as_mut() {
        if !audio_pending.is_empty() {
            let mut af = frame::Audio::new(
                Sample::F32(ffmpeg_next::format::sample::Type::Planar),
                AAC_FRAME_SAMPLES,
                ChannelLayout::STEREO,
            );
            af.set_rate(AUDIO_RATE);
            af.set_pts(Some(audio_pts));
            {
                let left = af.plane_mut::<f32>(0);
                for (i, sample) in left.iter_mut().enumerate().take(AAC_FRAME_SAMPLES) {
                    *sample = audio_pending.get(i * 2).copied().unwrap_or(0.0);
                }
            }
            {
                let right = af.plane_mut::<f32>(1);
                for (i, sample) in right.iter_mut().enumerate().take(AAC_FRAME_SAMPLES) {
                    *sample = audio_pending.get(i * 2 + 1).copied().unwrap_or(0.0);
                }
            }
            send_audio(encoder, &af, &mut octx, 1)?;
        }
        encoder.send_eof().ok();
        drain_audio(encoder, &mut octx, 1)?;
    }
    video_encoder.send_eof().ok();
    drain_video(&mut video_encoder, &mut octx, 0)?;

    octx.write_trailer()
        .map_err(|e| anyhow!("cannot finish the MP4: {e}"))?;

    Ok(GifInfo {
        path: output.to_path_buf(),
        frames,
        width,
        height,
    })
}

/// Pick the best encoder this FFmpeg build offers: libx264 when present, else
/// Windows Media Foundation's H.264 encoder, else the built-in MPEG-4 one.
/// Encoders are opened before they are added to the file so a failed candidate
/// never leaves an empty track behind.
fn open_video_encoder(
    width: u32,
    height: u32,
    fps: f64,
    global_header: bool,
) -> Result<(encoder::Video, Pixel)> {
    let bit_rate = (width as f64 * height as f64 * fps * 0.12).clamp(2_000_000.0, 40_000_000.0);
    let candidates = [
        ("libx264", Pixel::YUV420P),
        ("h264_mf", Pixel::NV12),
        ("mpeg4", Pixel::YUV420P),
    ];
    let mut problems: Vec<String> = Vec::new();
    for (name, pixel) in candidates {
        let Some(codec) = encoder::find_by_name(name) else {
            continue;
        };
        let mut enc = codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()?;
        enc.set_width(width);
        enc.set_height(height);
        enc.set_format(pixel);
        enc.set_time_base(Rational(1, 1000));
        enc.set_frame_rate(Some(Rational((fps * 1000.0).round() as i32, 1000)));
        enc.set_gop((fps * 2.0).round().max(1.0) as u32);
        enc.set_bit_rate(bit_rate as usize);
        if global_header {
            enc.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let mut opts = ffmpeg_next::Dictionary::new();
        if name == "libx264" {
            opts.set("preset", "veryfast");
            opts.set("crf", "20");
        }
        match enc.open_with(opts) {
            Ok(enc) => return Ok((enc, pixel)),
            Err(error) => problems.push(format!("{name}: {error}")),
        }
    }
    Err(anyhow!("no usable video encoder ({})", problems.join(", ")))
}

fn copy_rgba(data: &[u8], width: u32, height: u32, dst: &mut frame::Video) {
    let row = width as usize * 4;
    if data.len() < row * height as usize {
        return;
    }
    let stride = dst.stride(0);
    let plane = dst.data_mut(0);
    for y in 0..height as usize {
        let to = y * stride;
        plane[to..to + row].copy_from_slice(&data[y * row..(y + 1) * row]);
    }
}

fn send_video(
    encoder: &mut encoder::Video,
    frame: &frame::Video,
    octx: &mut format::context::Output,
    index: usize,
) -> Result<()> {
    encoder
        .send_frame(frame)
        .map_err(|e| anyhow!("encoding a frame: {e}"))?;
    drain_video(encoder, octx, index)
}

fn drain_video(
    encoder: &mut encoder::Video,
    octx: &mut format::context::Output,
    index: usize,
) -> Result<()> {
    let mut packet = ffmpeg_next::Packet::empty();
    while encoder.receive_packet(&mut packet).is_ok() {
        packet.set_stream(index);
        packet.write_interleaved(octx)?;
    }
    Ok(())
}

fn send_audio(
    encoder: &mut encoder::Audio,
    frame: &frame::Audio,
    octx: &mut format::context::Output,
    index: usize,
) -> Result<()> {
    encoder
        .send_frame(frame)
        .map_err(|e| anyhow!("encoding audio: {e}"))?;
    drain_audio(encoder, octx, index)
}

fn drain_audio(
    encoder: &mut encoder::Audio,
    octx: &mut format::context::Output,
    index: usize,
) -> Result<()> {
    let mut packet = ffmpeg_next::Packet::empty();
    while encoder.receive_packet(&mut packet).is_ok() {
        packet.set_stream(index);
        packet.write_interleaved(octx)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffmpeg_next::media::Type as MediaType;

    /// Real end-to-end check: cut two seconds out of the 4K sample and read
    /// the result back with the demuxer.
    #[test]
    #[ignore]
    fn exports_a_real_mp4() {
        let input = "test_media/bbb_h264_2160p_8s.mp4";
        if !Path::new(input).exists() {
            return;
        }
        ffmpeg::init().unwrap();
        let source_has_audio = format::input(input)
            .unwrap()
            .streams()
            .best(MediaType::Audio)
            .is_some();

        let out = std::env::temp_dir().join("mh3-mp4-export-test.mp4");
        let _ = std::fs::remove_file(&out);
        let info = export_mp4(input, &out, Duration::from_secs(1), Duration::from_secs(3))
            .expect("export failed");
        assert!(info.frames >= 30, "only {} frames", info.frames);
        assert!(std::fs::metadata(&out).unwrap().len() > 10_000);

        let ctx = format::input(&out).expect("the MP4 must be readable");
        let video = ctx
            .streams()
            .best(MediaType::Video)
            .expect("no video stream");
        let params = video.parameters();
        assert_eq!(params.medium(), ffmpeg::media::Type::Video);
        assert!(
            matches!(params.id(), codec::Id::H264 | codec::Id::MPEG4),
            "unexpected video codec {:?}",
            params.id()
        );
        assert_eq!(
            source_has_audio,
            ctx.streams().best(MediaType::Audio).is_some(),
            "audio track does not follow the source"
        );
    }

    /// The audio side of the export needs a source that actually has sound.
    #[test]
    #[ignore]
    fn exports_the_audio_track() {
        let input = "test_media/sample.mkv";
        if !Path::new(input).exists() {
            return;
        }
        let out = std::env::temp_dir().join("mh3-mp4-audio-test.mp4");
        let _ = std::fs::remove_file(&out);
        export_mp4(input, &out, Duration::from_secs(0), Duration::from_secs(2))
            .expect("export failed");

        ffmpeg::init().unwrap();
        let ctx = format::input(&out).expect("the MP4 must be readable");
        let audio = ctx
            .streams()
            .best(MediaType::Audio)
            .expect("the exported file lost its audio");
        assert_eq!(audio.parameters().id(), codec::Id::AAC);
        assert!(std::fs::metadata(&out).unwrap().len() > 10_000);
    }
}
