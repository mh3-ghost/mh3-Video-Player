use ffmpeg_next as ffmpeg;
use ffmpeg::media::Type;
use ffmpeg::util::frame::Video as RawVideoFrame;
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).unwrap();
    let max: usize = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(150);
    ffmpeg::init().unwrap();
    let mut input = ffmpeg::format::input(&Path::new(&path))?;
    let stream = input.streams().best(Type::Video).unwrap();
    let index = stream.index();
    let ctx = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?;
    let mut dec = ctx.decoder().video()?;
    let (w, h) = (dec.width(), dec.height());
    println!("src {}x{} fmt {:?}", w, h, dec.format());
    let mut n = 0usize;
    loop {
        if n >= max {
            break;
        }
        let mut pkt = ffmpeg::Packet::empty();
        if pkt.read(&mut input).is_err() {
            // drain
            let _ = dec.send_eof();
            loop {
                let mut raw = RawVideoFrame::empty();
                if dec.receive_frame(&mut raw).is_err() || n >= max {
                    break;
                }
                dump(&raw, n);
                n += 1;
            }
            break;
        }
        if pkt.stream() != index {
            continue;
        }
        let _ = dec.send_packet(&pkt);
        loop {
            let mut raw = RawVideoFrame::empty();
            if dec.receive_frame(&mut raw).is_err() || n >= max {
                break;
            }
            dump(&raw, n);
            n += 1;
        }
    }
    println!("done, total decoded={}", n);
    Ok(())
}

fn dump(raw: &RawVideoFrame, n: usize) {
    let h = raw.height() as usize;
    let w = raw.width() as usize;
    let yp = unsafe { (*raw.as_ptr()).data[0] };
    let yls = raw.stride(0);
    if yp.is_null() || yls <= 0 {
        println!("frame {}: NULL y plane", n);
        return;
    }
    let ybuf = unsafe { std::slice::from_raw_parts(yp, yls * h) };
    let total = (w * h) as u64;
    let (mut sum, mut nz, mut max) = (0u64, 0u64, 0u8);
    for yy in (0..h).step_by(4) {
        for x in (0..w).step_by(4) {
            let v = ybuf[yy * yls + x];
            sum += v as u64;
            if v > 24 {
                nz += 1;
            }
            if v > max {
                max = v;
            }
        }
    }
    let samples = ((h / 4) * (w / 4)) as u64;
    println!(
        "frame {:3}: Yavg={:3} bright%={:5.1} max={} pts={:?}",
        n,
        sum / samples.max(1),
        100.0 * nz as f64 / samples.max(1) as f64,
        max,
        raw.timestamp()
    );
}
