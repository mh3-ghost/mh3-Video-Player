use ffmpeg_next as ffmpeg;
use ffmpeg::media::Type;
use ffmpeg::software::scaling::{Context as ScalingContext, Flags as ScalingFlags};
use ffmpeg::util::format::Pixel;
use ffmpeg::util::frame::Video as RawVideoFrame;
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).unwrap();
    ffmpeg::init().unwrap();
    let mut input = ffmpeg::format::input(&Path::new(&path))?;
    let stream = input.streams().best(Type::Video).unwrap();
    let index = stream.index();
    let ctx = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?;
    let mut dec = ctx.decoder().video()?;
    let (w, h) = (dec.width(), dec.height());
    println!("src {}x{} fmt {:?}", w, h, dec.format());
    let mut scaler = ScalingContext::get(
        dec.format(),
        w,
        h,
        Pixel::RGB24,
        w,
        h,
        ScalingFlags::BILINEAR,
    )?;
    println!("RGB24 scaler ok");
    loop {
        let mut pkt = ffmpeg::Packet::empty();
        if pkt.read(&mut input).is_err() {
            break;
        }
        if pkt.stream() != index {
            continue;
        }
        let _ = dec.send_packet(&pkt);
        loop {
            let mut raw = RawVideoFrame::empty();
            if dec.receive_frame(&mut raw).is_err() {
                break;
            }
            let mut out = RawVideoFrame::new(Pixel::RGB24, w, h);
            match scaler.run(&raw, &mut out) {
                Ok(()) => {
                    let stride = out.stride(0);
                    let ptr = unsafe { (*out.as_ptr()).data[0] };
                    let len = stride * h as usize;
                    let data =
                        unsafe { std::slice::from_raw_parts(ptr, len.min(10_000_000)) };
                    let sum: u64 = data.iter().take(30000).map(|&b| b as u64).sum();
                    let nz = data.iter().take(30000).filter(|&&b| b > 16).count();
                    println!(
                        "RGB24 scaled ok stride={} first30k sum={} nz={}",
                        stride, sum, nz
                    );
                    let mut f = std::fs::File::create("frame_rgb24.ppm").unwrap();
                    use std::io::Write;
                    write!(f, "P6\n{}\n{}\n255\n", w, h).unwrap();
                    for y in 0..h as usize {
                        let s = y * stride;
                        f.write_all(&data[s..s + (w as usize) * 3]).unwrap();
                    }
                    println!("wrote frame_rgb24.ppm");
                    return Ok(());
                }
                Err(e) => {
                    println!("RGB24 scaler err {:?}", e);
                    return Ok(());
                }
            }
        }
    }
    println!("no frames");
    Ok(())
}
