//! Bitmap subtitles (PGS, VobSub/DVD, DVB): the picture is decoded by FFmpeg's
//! subtitle decoder and handed to the UI, which draws it over the video.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use ffmpeg::media::Type;
use ffmpeg::Packet;
use ffmpeg_next as ffmpeg;

use super::decoder::{SubtitleEvent, SubtitleImage};

/// How far ahead of playback the worker may decode before it waits.
const AHEAD: Duration = Duration::from_secs(40);
/// A clock discontinuity also recovers readers whose caller has no seek epoch.
const CLOCK_REWIND: Duration = Duration::from_millis(250);
const CLOCK_FORWARD: Duration = Duration::from_secs(15);
/// Provisional length when neither decoder nor packet supplies a cue duration.
const LAST_CUE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(120);
/// Decoded cues speed up repeat seeks without retaining an entire film in RAM.
const CACHE_BYTES: usize = 64 * 1024 * 1024;
const CACHE_CUES: usize = 1024;

/// Start decoding a bitmap subtitle stream in the background.
pub fn spawn(
    path: String,
    ordinal: usize,
    position: Arc<dyn Fn() -> Duration + Send + Sync>,
    seek_generation: Arc<AtomicU64>,
    source_generation: u64,
    tx: Sender<SubtitleEvent>,
    stop: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        if let Err(e) = run(
            &path,
            ordinal,
            position.as_ref(),
            &seek_generation,
            source_generation,
            &tx,
            &stop,
        ) {
            crate::utils::logger::warn(&format!("bitmap subtitles: {e}"));
        }
    });
}

fn run(
    path: &str,
    ordinal: usize,
    position: &(dyn Fn() -> Duration + Send + Sync),
    seek_generation: &AtomicU64,
    source_generation: u64,
    tx: &Sender<SubtitleEvent>,
    stop: &AtomicBool,
) -> Result<()> {
    super::init_ffmpeg()?;
    let mut input = ffmpeg::format::input(Path::new(path))
        .map_err(|e| anyhow!("failed to open {path} for bitmap subtitles: {e}"))?;
    let canvas = input
        .streams()
        .find(|stream| stream.parameters().medium() == Type::Video)
        .and_then(|stream| {
            ffmpeg::codec::context::Context::from_parameters(stream.parameters())
                .ok()?
                .decoder()
                .video()
                .ok()
                .map(|video| (video.width(), video.height()))
        })
        .unwrap_or((1920, 1080));
    let (index, time_base, mut decoder) = {
        let stream = input
            .streams()
            .filter(|stream| stream.parameters().medium() == Type::Subtitle)
            .nth(ordinal)
            .ok_or_else(|| anyhow!("no subtitle stream {ordinal} in {path}"))?;
        let index = stream.index();
        let time_base = stream.time_base();
        let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
            .map_err(|e| anyhow!("subtitle decoder: {e}"))?
            .decoder();
        // AVSubtitle.pts is expressed in AV_TIME_BASE units, but the decoder
        // can only convert the packet PTS when pkt_timebase is configured.
        decoder.set_packet_time_base(time_base);
        let decoder = decoder
            .subtitle()
            .map_err(|e| anyhow!("subtitle decoder: {e}"))?;
        (index, time_base, decoder)
    };

    let mut cursor = PlaybackCursor::new(seek_generation.load(Ordering::Acquire), position());
    let mut discard_before = cursor.position;
    let mut reposition = Some(discard_before);
    let mut pending: Option<(CueTiming, Arc<SubtitleImage>)> = None;
    let mut cache = CueCache::new(CACHE_BYTES);
    let mut packet = Packet::empty();
    let mut eof = false;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Some(target) = cursor.observe(seek_generation.load(Ordering::Acquire), position()) {
            reposition = Some(target);
        }
        if let Some(target) = reposition.take() {
            // Show already finalised cues immediately while the demuxer
            // reconstructs decoder state. Unseen regions still need the full
            // scan below: a bitmap can remain displayed for arbitrarily long.
            cache.replay(tx, target, source_generation, cursor.generation);
            // Bitmap displays can last arbitrarily long. Reconstruct from the
            // beginning so a seek inside a long-lived cue retains its image.
            // Old cues are discarded below rather than sent to the UI.
            let ts = 0;
            if input.seek(ts, ..ts).is_err() {
                // A failed seek must not leave the old EOF/packet cursor in
                // use. Reading a fresh demuxer from the start is slower, but
                // still recovers seekable files without stale pictures.
                input = ffmpeg::format::input(Path::new(path))
                    .map_err(|e| anyhow!("failed to reopen bitmap subtitles: {e}"))?;
            }
            decoder.flush();
            pending = None;
            discard_before = target;
            eof = false;
        }
        if eof {
            // Remain available after the last subtitle so a later short
            // rewind or A/B loop can reconstruct cues the UI has evicted.
            std::thread::sleep(POLL);
            continue;
        }
        if packet.read(&mut input).is_err() {
            // Unknown-duration cues already have a provisional LAST_CUE end.
            if let Some((timing, image)) = pending.take() {
                cache.remember(
                    timing.start,
                    timing.end.unwrap_or(timing.start + LAST_CUE),
                    image,
                );
            }
            eof = true;
            continue;
        }
        if packet.stream() != index {
            continue;
        }
        let pts = packet
            .pts()
            .or_else(|| packet.dts())
            .map(|pts| ts_to_duration(pts, time_base))
            .unwrap_or_default();
        let (timing, image) = {
            let mut sub = OwnedSubtitle::new();
            // PGS display sets may span multiple packets. Ok(false) is not
            // a clear command and must leave the preceding cue intact.
            if !matches!(decoder.decode(&packet, &mut sub.0), Ok(true)) {
                continue;
            }
            let image = compose(&sub.0, canvas).map(Arc::new);
            if image.is_none() && sub.0.rects().len() != 0 {
                // An unusable rectangle is not an explicit empty display.
                continue;
            }
            let timing = cue_timing(
                pts,
                sub.0.pts(),
                sub.0.start(),
                sub.0.end(),
                ts_to_duration(packet.duration(), time_base),
            );
            (timing, image)
        }; // avsubtitle_free runs before waiting for the playback clock.

        // Read the next complete display set before throttling it: its start
        // ends a previous PGS cue even when the gap is several minutes long.
        // Sending this correction now avoids withholding the earlier image
        // or letting its provisional end expire during a sparse passage.
        if let Some((previous_timing, previous)) = pending.take() {
            let end = end_at_next_display(previous_timing, timing.start);
            cache.remember(previous_timing.start, end, previous.clone());
            send(
                tx,
                previous_timing.start,
                end,
                previous,
                source_generation,
                cursor.generation,
                discard_before,
            );
        }
        let Some(image) = image else {
            continue;
        };
        match wait_for(stop, position, seek_generation, &mut cursor, timing.start) {
            Wait::Seek(target) => {
                reposition = Some(target);
                continue;
            }
            Wait::Stopped => return Ok(()),
            Wait::Ready => {}
        }
        let end = timing.end.unwrap_or(timing.start + LAST_CUE);
        send(
            tx,
            timing.start,
            end,
            image.clone(),
            source_generation,
            cursor.generation,
            discard_before,
        );
        pending = Some((timing, image));
    }
}

struct CachedCue {
    start: Duration,
    end: Duration,
    image: Arc<SubtitleImage>,
}

/// Only completed displays are remembered, so an early clear never replays an
/// obsolete provisional end. A cache miss falls back to ordinary decoding.
struct CueCache {
    cues: VecDeque<CachedCue>,
    bytes: usize,
    budget: usize,
}

impl CueCache {
    fn new(budget: usize) -> Self {
        Self {
            cues: VecDeque::new(),
            bytes: 0,
            budget,
        }
    }

    fn remember(&mut self, start: Duration, end: Duration, image: Arc<SubtitleImage>) {
        if let Some(index) = self.cues.iter().position(|cue| cue.start == start) {
            if let Some(previous) = self.cues.remove(index) {
                self.bytes -= previous.image.rgba.len();
            }
        }
        let bytes = image.rgba.len();
        if end <= start || bytes > self.budget {
            return;
        }
        while self.bytes > self.budget - bytes || self.cues.len() >= CACHE_CUES {
            let Some(oldest) = self.cues.pop_front() else {
                break;
            };
            self.bytes -= oldest.image.rgba.len();
        }
        self.bytes += bytes;
        self.cues.push_back(CachedCue { start, end, image });
    }

    fn replay(&self, tx: &Sender<SubtitleEvent>, target: Duration, source: u64, timeline: u64) {
        let mut cues: Vec<_> = self
            .cues
            .iter()
            .filter(|cue| cue.end > target && cue.start <= target.saturating_add(AHEAD))
            .collect();
        cues.sort_by_key(|cue| cue.start);
        for cue in cues {
            send(
                tx,
                cue.start,
                cue.end,
                cue.image.clone(),
                source,
                timeline,
                target,
            );
        }
    }
}

/// ffmpeg-next 9's Subtitle owns FFmpeg allocations but has no Drop impl.
/// Release them on every path, including incomplete decodes and errors.
struct OwnedSubtitle(ffmpeg::codec::subtitle::Subtitle);

impl OwnedSubtitle {
    fn new() -> Self {
        let mut subtitle = ffmpeg::codec::subtitle::Subtitle::new();
        subtitle.set_pts(None);
        Self(subtitle)
    }
}

impl Drop for OwnedSubtitle {
    fn drop(&mut self) {
        // Safety: this wrapper exclusively owns the AVSubtitle, and all
        // rectangle borrows end before the wrapper is dropped.
        unsafe { ffmpeg::ffi::avsubtitle_free(self.0.as_mut_ptr()) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CueTiming {
    start: Duration,
    end: Option<Duration>,
}

fn end_at_next_display(previous: CueTiming, next_start: Duration) -> Duration {
    previous
        .end
        .map_or(next_start, |end| end.min(next_start))
        .max(previous.start + Duration::from_millis(1))
}

fn cue_timing(
    packet_pts: Duration,
    subtitle_pts: Option<i64>,
    start_ms: u32,
    end_ms: u32,
    packet_duration: Duration,
) -> CueTiming {
    let base = subtitle_pts
        .map(|pts| Duration::from_micros(pts.max(0) as u64))
        .unwrap_or(packet_pts);
    let start_offset = Duration::from_millis(start_ms as u64);
    let start = base + start_offset;
    let end = if end_ms != u32::MAX && end_ms > start_ms {
        Some(base + Duration::from_millis(end_ms as u64))
    } else if packet_duration > start_offset {
        Some(base + packet_duration)
    } else {
        None
    };
    CueTiming { start, end }
}

struct PlaybackCursor {
    generation: u64,
    position: Duration,
}

impl PlaybackCursor {
    fn new(generation: u64, position: Duration) -> Self {
        Self {
            generation,
            position,
        }
    }

    /// Epochs catch even one-frame seeks, including while paused or at EOF.
    /// Comparing consecutive clock samples is a fallback, never a comparison
    /// between the playback clock and a subtitle packet far in the future.
    fn observe(&mut self, generation: u64, position: Duration) -> Option<Duration> {
        let jumped = generation != self.generation
            || position.saturating_add(CLOCK_REWIND) < self.position
            || position > self.position.saturating_add(CLOCK_FORWARD);
        self.generation = generation;
        self.position = position;
        jumped.then_some(position)
    }
}

enum Wait {
    Ready,
    Seek(Duration),
    Stopped,
}

/// Block while a new image is far ahead of playback, observing seek epochs
/// on every poll so a backward jump can never strand the reader here.
fn wait_for(
    stop: &AtomicBool,
    position: &(dyn Fn() -> Duration + Send + Sync),
    seek_generation: &AtomicU64,
    cursor: &mut PlaybackCursor,
    pts: Duration,
) -> Wait {
    while !stop.load(Ordering::Relaxed) {
        let now = position();
        if let Some(target) = cursor.observe(seek_generation.load(Ordering::Acquire), now) {
            return Wait::Seek(target);
        }
        if pts <= now.saturating_add(AHEAD) {
            return Wait::Ready;
        }
        std::thread::sleep(POLL);
    }
    Wait::Stopped
}

fn send(
    tx: &Sender<SubtitleEvent>,
    start: Duration,
    end: Duration,
    image: Arc<SubtitleImage>,
    generation: u64,
    timeline: u64,
    discard_before: Duration,
) {
    if end <= discard_before {
        return;
    }
    let _ = tx.send(SubtitleEvent {
        start,
        end,
        text: String::new(),
        image: Some(image),
        generation,
        timeline,
    });
}

/// Packet timestamps are in the stream's own time base.
fn ts_to_duration(ts: i64, time_base: ffmpeg::Rational) -> Duration {
    let seconds = ts as f64 * f64::from(time_base.numerator()) / f64::from(time_base.denominator());
    Duration::from_secs_f64(seconds.max(0.0))
}

/// Turn every rectangle FFmpeg produced into one image, cropped to the
/// smallest box that holds them all.
fn compose(sub: &ffmpeg::codec::subtitle::Subtitle, canvas: (u32, u32)) -> Option<SubtitleImage> {
    struct Piece {
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    }
    let mut pieces: Vec<Piece> = Vec::new();
    for rect in sub.rects() {
        let ffmpeg::codec::subtitle::Rect::Bitmap(bitmap) = rect else {
            continue;
        };
        let width = bitmap.width() as usize;
        let height = bitmap.height() as usize;
        if width == 0 || height == 0 {
            continue;
        }
        let Some(rgba) = bitmap_rgba(&bitmap, width, height) else {
            continue;
        };
        pieces.push(Piece {
            x: bitmap.x(),
            y: bitmap.y(),
            width,
            height,
            rgba,
        });
    }
    if pieces.is_empty() {
        return None;
    }
    let left = pieces.iter().map(|piece| piece.x).min().unwrap_or(0);
    let top = pieces.iter().map(|piece| piece.y).min().unwrap_or(0);
    let right = pieces
        .iter()
        .map(|piece| piece.x + piece.width)
        .max()
        .unwrap_or(0);
    let bottom = pieces
        .iter()
        .map(|piece| piece.y + piece.height)
        .max()
        .unwrap_or(0);
    let width = right.saturating_sub(left);
    let height = bottom.saturating_sub(top);
    if width == 0 || height == 0 {
        return None;
    }
    let mut canvas_pixels = vec![0u8; width * height * 4];
    for piece in pieces {
        for row in 0..piece.height {
            let dy = piece.y.saturating_sub(top) + row;
            if dy >= height {
                break;
            }
            for column in 0..piece.width {
                let dx = piece.x.saturating_sub(left) + column;
                if dx >= width {
                    break;
                }
                let source = (row * piece.width + column) * 4;
                let target = (dy * width + dx) * 4;
                blit(
                    &mut canvas_pixels[target..target + 4],
                    &piece.rgba[source..source + 4],
                );
            }
        }
    }
    Some(SubtitleImage {
        x: left as u32,
        y: top as u32,
        width: width as u32,
        height: height as u32,
        video_width: canvas.0.max(1),
        video_height: canvas.1.max(1),
        rgba: canvas_pixels,
    })
}

/// Source-over one RGBA pixel onto the canvas.
fn blit(target: &mut [u8], source: &[u8]) {
    let alpha = source[3] as u32;
    if alpha == 0 {
        return;
    }
    if alpha == 255 {
        target.copy_from_slice(source);
        return;
    }
    let inverse = 255 - alpha;
    let output_alpha = alpha * 255 + target[3] as u32 * inverse;
    for channel in 0..3 {
        // Keep straight RGBA: the UI premultiplies when creating its texture.
        target[channel] = ((source[channel] as u32 * alpha * 255
            + target[channel] as u32 * target[3] as u32 * inverse)
            / output_alpha) as u8;
    }
    target[3] = (output_alpha / 255) as u8;
}

/// Pixels of one subtitle rectangle, as straight RGBA.
///
/// FFmpeg hands paletted bitmaps out two ways: the palette in `data[1]` with
/// the bitmap in `data[0]` (PGS, DVB), or both packed into `data[0]` with the
/// palette first (VobSub). Rectangles that are already RGBA have no palette.
fn bitmap_rgba(
    rect: &ffmpeg::codec::subtitle::Bitmap,
    width: usize,
    height: usize,
) -> Option<Vec<u8>> {
    // Safety: the rectangle pointer is valid for the lifetime of `rect`, which
    // the caller holds while this runs.
    let raw = unsafe { &*rect.as_ptr() };
    let data = raw.data[0];
    if data.is_null() {
        return None;
    }
    let linesize = raw.linesize[0].max(0) as usize;
    let colors = raw.nb_colors.max(0) as usize;
    if colors == 0 {
        // Already unpacked RGBA (some decoders do this).
        if linesize < width * 4 {
            return None;
        }
        let mut out = Vec::with_capacity(width * height * 4);
        for row in 0..height {
            let start = row * linesize;
            let slice = unsafe { std::slice::from_raw_parts(data.add(start), width * 4) };
            out.extend_from_slice(slice);
        }
        return Some(out);
    }
    let palette_ptr = if raw.data[1].is_null() {
        data
    } else {
        raw.data[1]
    };
    let bitmap = if raw.data[1].is_null() {
        unsafe { data.add(colors * 4) }
    } else {
        data
    };
    let palette = unsafe { std::slice::from_raw_parts(palette_ptr, colors * 4) };
    Some(paletted_to_rgba(palette, bitmap, linesize, width, height))
}

/// Expand a paletted bitmap to RGBA. Palette entries are ARGB little-endian:
/// byte 0 blue, 1 green, 2 red, 3 alpha.
fn paletted_to_rgba(
    palette: &[u8],
    bitmap: *const u8,
    linesize: usize,
    width: usize,
    height: usize,
) -> Vec<u8> {
    let colors = (palette.len() / 4).max(1);
    let row_bytes = linesize.max(width);
    let mut out = vec![0u8; width * height * 4];
    for row in 0..height {
        let pixels = unsafe { std::slice::from_raw_parts(bitmap.add(row * row_bytes), width) };
        for (column, index) in pixels.iter().enumerate() {
            let index = (*index as usize).min(colors - 1);
            let entry = &palette[index * 4..index * 4 + 4];
            let target = (row * width + column) * 4;
            out[target] = entry[2];
            out[target + 1] = entry[1];
            out[target + 2] = entry[0];
            out[target + 3] = entry[3];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cached_image(bytes: usize) -> Arc<SubtitleImage> {
        Arc::new(SubtitleImage {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            video_width: 1,
            video_height: 1,
            rgba: vec![255; bytes],
        })
    }

    #[test]
    fn cached_seek_replays_long_display_on_the_new_timeline() {
        let s = Duration::from_secs;
        let mut cache = CueCache::new(1024);
        let image = cached_image(4);
        cache.remember(s(10), s(100), image.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        cache.replay(&tx, s(60), 2, 8);
        let cue = rx.try_recv().expect("active cached display");
        assert_eq!((cue.start, cue.end), (s(10), s(100)));
        assert_eq!((cue.generation, cue.timeline), (2, 8));
        assert!(Arc::ptr_eq(cue.image.as_ref().unwrap(), &image));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn cached_seek_skips_expired_and_distant_future_displays() {
        let s = Duration::from_secs;
        let mut cache = CueCache::new(1024);
        for (start, end) in [(0, 10), (10, 20), (30, 35), (100, 110)] {
            cache.remember(s(start), s(end), cached_image(4));
        }
        let (tx, rx) = std::sync::mpsc::channel();
        cache.replay(&tx, s(20), 1, 4);
        let cues: Vec<_> = rx.try_iter().collect();
        assert_eq!(cues.len(), 1);
        assert_eq!((cues[0].start, cues[0].end), (s(30), s(35)));
    }

    #[test]
    fn cached_correction_does_not_restore_an_obsolete_end() {
        let s = Duration::from_secs;
        let mut cache = CueCache::new(1024);
        cache.remember(s(1), s(10), cached_image(4));
        cache.remember(s(1), s(8), cached_image(4));
        let (tx, rx) = std::sync::mpsc::channel();
        cache.replay(&tx, s(9), 1, 4);
        assert!(rx.try_recv().is_err());
        assert_eq!(cache.bytes, 4);
    }

    #[test]
    fn cached_images_stay_within_the_memory_budget() {
        let s = Duration::from_secs;
        let mut cache = CueCache::new(24);
        cache.remember(s(1), s(2), cached_image(16));
        cache.remember(s(3), s(4), cached_image(16));
        cache.remember(s(5), s(6), cached_image(32));
        let (tx, rx) = std::sync::mpsc::channel();
        cache.replay(&tx, Duration::ZERO, 1, 4);
        let cues: Vec<_> = rx.try_iter().collect();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].start, s(3));
        assert_eq!(cache.bytes, 16);
    }

    #[test]
    fn decoder_display_offsets_override_packet_duration() {
        assert_eq!(
            cue_timing(
                Duration::from_secs(10),
                None,
                500,
                2500,
                Duration::from_secs(90)
            ),
            CueTiming {
                start: Duration::from_millis(10_500),
                end: Some(Duration::from_millis(12_500)),
            }
        );
        assert_eq!(
            cue_timing(Duration::ZERO, Some(10_000_000), 500, 2500, Duration::ZERO),
            CueTiming {
                start: Duration::from_millis(10_500),
                end: Some(Duration::from_millis(12_500)),
            }
        );
        assert_eq!(
            cue_timing(Duration::from_secs(1), None, 0, u32::MAX, Duration::ZERO).end,
            None
        );
    }

    #[test]
    fn seek_epoch_recovers_short_paused_rewinds_and_eof() {
        let mut cursor = PlaybackCursor::new(7, Duration::from_secs(100));
        assert_eq!(cursor.observe(7, Duration::from_millis(100_030)), None);
        assert_eq!(
            cursor.observe(8, Duration::from_secs(100)),
            Some(Duration::from_secs(100)),
            "an explicit single-frame rewind must restart the reader"
        );
        assert_eq!(cursor.observe(9, Duration::ZERO), Some(Duration::ZERO));
        let epoch = AtomicU64::new(10);
        let stop = AtomicBool::new(false);
        assert!(matches!(
            wait_for(
                &stop,
                &|| Duration::ZERO,
                &epoch,
                &mut cursor,
                Duration::from_secs(500)
            ),
            Wait::Seek(Duration::ZERO)
        ));
    }

    #[test]
    fn subtitle_owner_releases_allocated_rectangles() {
        assert!(std::mem::needs_drop::<OwnedSubtitle>());
        let mut sub = OwnedSubtitle::new();
        sub.0.add_rect(ffmpeg::codec::subtitle::Type::Bitmap);
        assert_eq!(sub.0.rects().len(), 1);
        drop(sub);
    }

    #[test]
    fn explicit_clear_caps_known_and_unknown_display_ends() {
        let s = Duration::from_secs;
        assert_eq!(
            end_at_next_display(
                CueTiming {
                    start: s(10),
                    end: Some(s(90))
                },
                s(12)
            ),
            s(12)
        );
        assert_eq!(
            end_at_next_display(
                CueTiming {
                    start: s(10),
                    end: Some(s(12))
                },
                s(90)
            ),
            s(12)
        );
        assert_eq!(
            end_at_next_display(
                CueTiming {
                    start: s(10),
                    end: None
                },
                s(100)
            ),
            s(100)
        );
    }

    #[test]
    fn long_lived_cue_is_reconstructed_inside_a_seek_window() {
        let s = Duration::from_secs;
        let (tx, rx) = std::sync::mpsc::channel();
        let image = Arc::new(SubtitleImage {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            video_width: 1,
            video_height: 1,
            rgba: vec![255; 4],
        });
        let timing = CueTiming {
            start: s(10),
            end: None,
        };
        // The provisional five-second cue has expired before the seek target.
        send(
            &tx,
            timing.start,
            timing.start + LAST_CUE,
            image.clone(),
            2,
            3,
            s(60),
        );
        assert!(rx.try_recv().is_err());
        // Its eventual clear reconstructs the display active at the target,
        // even though the image began more than AHEAD seconds earlier.
        send(
            &tx,
            timing.start,
            end_at_next_display(timing, s(100)),
            image,
            2,
            3,
            s(60),
        );
        let event = rx.try_recv().unwrap();
        assert_eq!((event.start, event.end), (s(10), s(100)));
        assert_eq!((event.generation, event.timeline), (2, 3));
    }

    #[test]
    fn transparent_canvas_keeps_straight_alpha_colors() {
        let mut target = [0u8; 4];
        blit(&mut target, &[255, 0, 0, 128]);
        assert_eq!(target, [255, 0, 0, 128]);
    }

    #[test]
    fn paletted_bitmap_expands_with_palette_colors() {
        // Two colours: transparent black, then opaque orange in ARGB order.
        let mut palette = vec![0u8; 8];
        palette[4..8].copy_from_slice(&[0x00, 0x80, 0xff, 0xff]);
        // 2x2 bitmap: left column index 0, right column index 1.
        let bitmap = [0u8, 1, 0, 1];
        let rgba = paletted_to_rgba(&palette, bitmap.as_ptr(), 2, 2, 2);
        assert_eq!(rgba.len(), 16);
        // Transparent pixels keep zero alpha.
        assert_eq!(&rgba[0..4], &[0, 0, 0, 0]);
        // Index 1 maps to RGB(255, 128, 0) with full alpha.
        assert_eq!(&rgba[4..8], &[255, 128, 0, 255]);
        assert_eq!(&rgba[12..16], &[255, 128, 0, 255]);
    }

    #[test]
    fn paletted_bitmap_honours_row_padding() {
        let palette = [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0x40, 0xff];
        // Rows are padded to four bytes, as FFmpeg aligns them.
        let bitmap = [1u8, 1, 0, 0, 1, 1, 0, 0];
        let rgba = paletted_to_rgba(&palette, bitmap.as_ptr(), 4, 2, 2);
        assert_eq!(&rgba[0..4], &[0x40, 0, 0, 255]);
        assert_eq!(&rgba[4..8], &[0x40, 0, 0, 255]);
        assert_eq!(&rgba[8..12], &[0x40, 0, 0, 255]);
    }

    #[test]
    fn blit_keeps_transparent_pixels_untouched() {
        let mut target = [10u8, 20, 30, 255];
        blit(&mut target, &[0, 0, 0, 0]);
        assert_eq!(target, [10, 20, 30, 255]);
        blit(&mut target, &[200, 100, 50, 255]);
        assert_eq!(target, [200, 100, 50, 255]);
    }

    #[test]
    fn blit_mixes_half_transparent_source() {
        let mut target = [0u8, 0, 0, 255];
        blit(&mut target, &[255, 0, 0, 128]);
        assert!(target[0] > 120 && target[0] < 135, "red {}", target[0]);
    }
}
