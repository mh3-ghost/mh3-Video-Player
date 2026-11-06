use ffmpeg_next as ffmpeg;
use ffmpeg::media::Type;
use ffmpeg::util::frame::Video as RawVideoFrame;
use std::path::Path;

fn yuv_to_rgb(y: u8, u: u8, v: u8) -> (u8, u8, u8) {
    let c = y as i32 - 16;
    let d = u as i32 - 128;
    let e = v as i32 - 128;
    let r = ((298 * c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
    let g = ((298 * c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
    let b = ((298 * c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
    (r, g, b)
}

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
            println!(
                "frame: fmt={:?} {}x{} planes={} ls={}/{}/{}",
                raw.format(),
                raw.width(),
                raw.height(),
                raw.planes(),
                raw.stride(0),
                raw.stride(1),
                raw.stride(2)
            );
            let yp = unsafe { (*raw.as_ptr()).data[0] };
            let up = unsafe { (*raw.as_ptr()).data[1] };
            let vp = unsafe { (*raw.as_ptr()).data[2] };
            let yls = raw.stride(0);
            let uls = raw.stride(1);
            let vls = raw.stride(2);
            let ybuf = unsafe { std::slice::from_raw_parts(yp, yls * h as usize) };
            let ubuf = unsafe { std::slice::from_raw_parts(up, uls * (h as usize / 2)) };
            let vbuf = unsafe { std::slice::from_raw_parts(vp, vls * (h as usize / 2)) };
            let ysum: u64 = ybuf.iter().take(30000).map(|&b| b as u64).sum();
            let usum: u64 = ubuf.iter().take(10000).map(|&b| b as u64).sum();
            let vsum: u64 = vbuf.iter().take(10000).map(|&b| b as u64).sum();
            println!("sums Y={} U={} V={} (first N)", ysum, usum, vsum);
            // sample center pixel
            let cx = w as usize / 2;
            let cy = h as usize / 2;
            let y = ybuf[cy * yls + cx];
            let u = ubuf[(cy / 2) * uls + cx / 2];
            let v = vbuf[(cy / 2) * vls + cx / 2];
            println!("center YUV=({},{},{}) rgb={:?}", y, u, v, yuv_to_rgb(y, u, v));

            // full manual convert + dump ppm
            let mut f = std::fs::File::create("frame_manual.ppm").unwrap();
            use std::io::Write;
            write!(f, "P6\n{}\n{}\n255\n", w, h).unwrap();
            let mut row = vec![0u8; w as usize * 3];
            for yy in 0..h as usize {
                for x in 0..w as usize {
                    let yy2 = ybuf[yy * yls + x];
                    let uu = ubuf[(yy / 2) * uls + x / 2];
                    let vv = vbuf[(yy / 2) * vls + x / 2];
                    let (r, g, b) = yuv_to_rgb(yy2, uu, vv);
                    row[x * 3] = r;
                    row[x * 3 + 1] = g;
                    row[x * 3 + 2] = b;
                }
                f.write_all(&row).unwrap();
            }
            println!("wrote frame_manual.ppm");
            return Ok(());
        }
    }
    println!("no frames");
    Ok(())
}
