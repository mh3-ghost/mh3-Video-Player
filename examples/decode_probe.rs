//! Headless verification: decode the first frame of a file and report what the
//! colour planes actually contain. Used while wiring up swscale.

use std::path::Path;

use ffmpeg_next::ffi::av_frame_get_buffer;
use ffmpeg_next::media::Type;
use ffmpeg_next::software::scaling::{Context as ScalingContext, Flags as ScalingFlags};
use ffmpeg_next::util::format::Pixel;
use ffmpeg_next::util::frame::Video as RawVideoFrame;
use ffmpeg_next::Packet;

fn main() -> anyhow::Result<()> {
    let path = std::env::args()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("usage: decode_probe <file>"))?;
    ffmpeg_next::init().map_err(|e| anyhow::anyhow!("ffmpeg init: {e}"))?;
    let mut input = ffmpeg_next::format::input(&Path::new(&path))?;

    let stream = input
        .streams()
        .best(Type::Video)
        .ok_or_else(|| anyhow::anyhow!("no video stream"))?;
    let index = stream.index();
    let ctx = ffmpeg_next::codec::context::Context::from_parameters(stream.parameters())?;
    let mut decoder = ctx.decoder().video()?;
    let (w, h) = (decoder.width(), decoder.height());
    let src_format = decoder.format();
    println!("stream: {w}x{h} src_format={src_format:?}");

    let mut scaler =
        ScalingContext::get(src_format, w, h, Pixel::RGBA, w, h, ScalingFlags::BILINEAR)?;
    println!(
        "scaler: in={:?} out={:?}",
        scaler.input().format,
        scaler.output().format
    );
    println!(
        "scaler: in_w={} in_h={} out_w={} out_h={}",
        scaler.input().width,
        scaler.input().height,
        scaler.output().width,
        scaler.output().height
    );

    let mut decoded_frames = 0usize;
    let mut errors = Vec::new();

    while let Some((stream, packet)) = next_video_packet(&mut input, index) {
        let _ = stream;
        if decoder.send_packet(&packet).is_err() {
            continue;
        }
        loop {
            let mut raw = RawVideoFrame::empty();
            if decoder.receive_frame(&mut raw).is_err() {
                break;
            }
            decoded_frames += 1;

            // Debug: inspect source frame
            println!(
                "  raw: format={:?} {}x{} planes={} pts={:?}",
                raw.format(),
                raw.width(),
                raw.height(),
                raw.planes(),
                raw.timestamp()
            );
            for i in 0..raw.planes().min(3) {
                let p = unsafe { (*raw.as_ptr()).data[i] };
                let ls = unsafe { (*raw.as_ptr()).linesize[i] };
                let slice = unsafe {
                    if p.is_null() || ls <= 0 {
                        &[][..]
                    } else {
                        std::slice::from_raw_parts(p, (ls as usize) * (raw.height() as usize))
                    }
                };
                let mut nz = 0usize;
                for &b in slice.iter().take(100_000) {
                    if b != 0 {
                        nz += 1;
                    }
                }
                println!(
                    "    plane {}: ptr_null={} linesize={} nz={} len={}",
                    i,
                    p.is_null(),
                    ls,
                    nz,
                    slice.len()
                );
            }

            let mut rgba = RawVideoFrame::empty();
            rgba.set_format(Pixel::RGBA);
            rgba.set_width(w);
            rgba.set_height(h);
            unsafe {
                let frame = rgba.as_mut_ptr();
                if av_frame_get_buffer(frame, 32) < 0 {
                    errors.push("av_frame_get_buffer failed".to_string());
                    continue;
                }
            }

            // Debug: check output frame before scaler
            println!(
                "  out before: format={:?} {}x{} data0_null={} linesize0={}",
                rgba.format(),
                rgba.width(),
                rgba.height(),
                unsafe { (*rgba.as_ptr()).data[0].is_null() },
                unsafe { (*rgba.as_ptr()).linesize[0] }
            );

            match scaler.run(&raw, &mut rgba) {
                Ok(()) => {
                    println!("  scaler.run OK");
                    // Debug: check output frame after scaler
                    println!(
                        "  out after: format={:?} {}x{} data0_null={} linesize0={}",
                        rgba.format(),
                        rgba.width(),
                        rgba.height(),
                        unsafe { (*rgba.as_ptr()).data[0].is_null() },
                        unsafe { (*rgba.as_ptr()).linesize[0] }
                    );

                    let stride = rgba.stride(0);
                    let ptr = unsafe { (*rgba.as_ptr()).data[0] };
                    let len = stride * h as usize;
                    let data = unsafe { std::slice::from_raw_parts(ptr, len) };
                    let mut nz = 0usize;
                    let mut sum = 0u64;
                    for y in 0..h as usize {
                        for x in 0..w as usize {
                            let i = y * stride + x * 4;
                            if i + 3 >= len {
                                continue;
                            }
                            let v = (data[i] as u32 + data[i + 1] as u32 + data[i + 2] as u32) / 3;
                            if v > 16 {
                                nz += 1;
                            }
                            sum += v as u64;
                        }
                    }
                    let total = (w as usize) * (h as usize);
                    println!(
                        "frame {}: stride={} bright_px={} ({:.1}%) avg={}",
                        decoded_frames,
                        stride,
                        nz,
                        100.0 * nz as f64 / total as f64,
                        sum / total as u64
                    );
                    return Ok(());
                }
                Err(e) => {
                    println!("  scaler error: {:?} ({})", e, e);
                    errors.push(format!("sws_scale: {e:?}"));
                    if errors.len() > 3 {
                        println!("errors: {:?}", errors);
                        return Err(anyhow::anyhow!("scaling keeps failing"));
                    }
                }
            }
        }
    }

    println!("decoded={decoded_frames} errors={:?}", errors);
    Ok(())
}

fn next_video_packet(
    input: &mut ffmpeg_next::format::context::Input,
    index: usize,
) -> Option<(usize, Packet)> {
    loop {
        let mut packet = Packet::empty();
        match packet.read(input) {
            Ok(()) => {}
            Err(_) => return None,
        }
        if packet.stream() == index {
            return Some((packet.stream(), packet));
        }
    }
}
