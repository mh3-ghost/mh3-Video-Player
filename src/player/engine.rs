//! The player: a decode thread that owns the media, plus the shared state the
//! UI reads.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::player::audio::{AudioBuffer, AudioOutput};
use crate::player::decoder::{
    read_subtitle_window, Media, MediaInfo, SubtitleEvent, AUDIO_CHANNELS,
};
use crate::player::sync::{SharedSync, Sync};

/// A decoded picture handed from the decode thread to the renderer.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// What the UI asks the player to do.
#[derive(Debug, Clone)]
pub enum Command {
    Play,
    Pause,
    Stop,
    Seek(Duration),
    SeekRelative(f64),
    SetSpeed(f32),
    /// Move by this many frames; negative steps back. Stepping pauses first.
    Step(i32),
    /// Open the audio stream at this position among the file's audio streams.
    SetAudioTrack(usize),
    /// Read cues from this subtitle stream, `None` to stop.
    SetSubtitleTrack(Option<usize>),
    Shutdown,
}

/// Loaded media metadata for the UI.
pub type SharedInfo = Arc<Mutex<Option<MediaInfo>>>;

pub struct Player {
    sync: SharedSync,
    info: SharedInfo,
    frames: Option<Receiver<Frame>>,
    subs: Option<Receiver<SubtitleEvent>>,
    /// Cues collected from the decode thread, taken by the UI each frame.
    pending_subs: Vec<SubtitleEvent>,
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
    audio: Option<AudioOutput>,
    /// Set when the current file is exhausted.
    ended: Arc<AtomicBool>,
    /// Latest decoded frame kept for repaint (so the picture survives a pause).
    last_frame: Option<Frame>,
    volume: f32,
    muted: bool,
    /// The rate the user last asked for, re-applied to the next file.
    speed_setting: f32,
    playlist: Vec<PathBuf>,
    /// Wall-clock anchor used when the file has no audio track.
    last_tick: Instant,
    /// True when the current file has an audio track *and* a working device.
    /// The wall-clock fallback must never run alongside the audio clock or the
    /// position advances twice (queue drains -> `advance()` + `add_played_samples()`).
    audio_clock_driven: bool,
}

impl Player {
    pub fn new() -> Self {
        let (tx, _rx) = mpsc::channel();
        let audio = AudioOutput::start().ok();
        let sample_rate = audio.as_ref().map(|a| a.sample_rate).unwrap_or(48_000);
        let sync = Arc::new(Sync::new(sample_rate));
        if let Some(a) = audio.as_ref() {
            sync.set_channels(a.channels);
            a.buffer.set_sync(sync.clone());
        }
        Self {
            sync,
            info: Arc::new(Mutex::new(None)),
            frames: None,
            subs: None,
            pending_subs: Vec::new(),
            commands: tx,
            thread: None,
            audio,
            ended: Arc::new(AtomicBool::new(false)),
            last_frame: None,
            volume: 0.8,
            muted: false,
            speed_setting: 1.0,
            playlist: Vec::new(),
            last_tick: Instant::now(),
            audio_clock_driven: false,
        }
    }

    pub fn sync(&self) -> SharedSync {
        self.sync.clone()
    }

    pub fn info(&self) -> Option<MediaInfo> {
        self.info.lock().unwrap().clone()
    }

    pub fn has_audio_device(&self) -> bool {
        self.audio.is_some()
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn set_volume(&mut self, v: f32) {
        self.volume = v.clamp(0.0, 3.0);
        if let Some(a) = self.audio.as_ref() {
            a.buffer.set_volume(self.volume);
        }
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn set_muted(&mut self, m: bool) {
        self.muted = m;
        if let Some(a) = self.audio.as_ref() {
            a.buffer.set_muted(m);
        }
    }

    pub fn toggle_mute(&mut self) {
        self.set_muted(!self.muted);
    }

    pub fn playlist(&self) -> &[PathBuf] {
        &self.playlist
    }

    /// Open a file and start playing it.
    pub fn open(&mut self, path: PathBuf) -> Result<()> {
        self.stop_thread();
        self.last_frame = None;
        self.ended.store(false, Ordering::Relaxed);
        self.sync.set_ended(false);
        self.sync.reset_clock(Duration::ZERO);
        self.sync.set_frame_pts(None);

        // Resample to whatever the output device actually runs at.
        let target_rate = self
            .audio
            .as_ref()
            .map(|a| a.sample_rate)
            .unwrap_or(crate::player::decoder::AUDIO_RATE);
        let (media, media_info) =
            Media::open_with_audio(path.to_string_lossy().as_ref(), target_rate)?;
        self.sync.set_duration(media_info.duration);
        // The decode thread reads the same info the UI does: the frame rate for
        // stepping and the audio-track list for the track menu.
        let info_copy = media_info.clone();
        *self.info.lock().unwrap() = Some(info_copy);

        // (Re)build the audio buffer for this file.
        if let Some(a) = self.audio.as_ref() {
            a.buffer.clear();
            a.buffer.set_volume(self.volume);
            a.buffer.set_muted(self.muted);
            self.sync.set_sample_rate(a.sample_rate);
            self.sync.set_channels(a.channels);
            a.buffer.set_sync(self.sync.clone());
        }
        // Only the audio device may drive the clock, and only when this file
        // actually has a track to play. Otherwise the wall clock does it.
        self.audio_clock_driven = media_info.has_audio && self.audio.is_some();

        if !self.playlist.iter().any(|p| p == &path) {
            self.playlist.push(path.clone());
        }

        let (tx, rx) = mpsc::channel::<Frame>();
        self.frames = Some(rx);
        let (sub_tx, sub_rx) = mpsc::channel::<SubtitleEvent>();
        self.subs = Some(sub_rx);
        self.pending_subs.clear();

        let sync = self.sync.clone();
        let info = self.info.clone();
        let commands_rx = self.spawn_commands();
        let audio_buffer = self.audio.as_ref().map(|a| a.buffer.clone());
        let ended = self.ended.clone();
        let has_audio = media_info.has_audio;

        self.thread = Some(std::thread::spawn(move || {
            decode_loop(
                media,
                sync,
                info,
                commands_rx,
                tx,
                sub_tx,
                audio_buffer,
                ended,
                has_audio,
            );
        }));

        // The playback rate is a session-wide preference, so the fresh decode
        // thread has to be told about it (the old channel died with the file).
        self.sync.set_speed(self.speed_setting);
        if (self.speed_setting - 1.0).abs() > 0.001 {
            self.send(Command::SetSpeed(self.speed_setting));
        }
        self.sync.set_playing(true);
        self.last_tick = Instant::now();
        Ok(())
    }

    fn spawn_commands(&mut self) -> Receiver<Command> {
        let (tx, rx) = mpsc::channel();
        self.commands = tx;
        rx
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.commands.send(cmd);
    }

    pub fn toggle_play(&mut self) {
        if self.sync.is_playing() {
            self.send(Command::Pause);
        } else {
            if self.sync.ended() || self.ended.load(Ordering::Relaxed) {
                self.send(Command::Seek(Duration::ZERO));
                self.sync.set_ended(false);
            }
            self.send(Command::Play);
        }
    }

    pub fn stop(&mut self) {
        self.send(Command::Stop);
    }

    pub fn seek(&self, target: Duration) {
        self.send(Command::Seek(target));
    }

    pub fn seek_relative(&self, seconds: f64) {
        self.send(Command::SeekRelative(seconds));
    }

    pub fn set_speed(&mut self, speed: f32) {
        self.speed_setting = speed;
        self.send(Command::SetSpeed(speed));
    }

    /// Step `frames` frames; negative steps backwards. Always ends up paused.
    pub fn step(&self, frames: i32) {
        if frames != 0 {
            self.send(Command::Step(frames));
        }
    }

    /// Replace the recent-file list, e.g. with the one from saved settings.
    pub fn set_recent(&mut self, paths: Vec<PathBuf>) {
        self.playlist = paths;
    }

    /// Switch the audio stream by its position among the file's audio streams.
    pub fn set_audio_track(&self, ordinal: usize) {
        self.send(Command::SetAudioTrack(ordinal));
    }

    /// Read cues from a subtitle stream of the file, `None` to stop reading.
    pub fn set_subtitle_track(&self, ordinal: Option<usize>) {
        self.send(Command::SetSubtitleTrack(ordinal));
    }

    /// Called by the UI once per frame: collects the newest decoded picture and
    /// advances the clock when there is no audio track.
    pub fn poll(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick);
        self.last_tick = now;

        // Keep only the freshest frame: dropping stale ones keeps A/V in sync.
        if let Some(rx) = self.frames.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(frame) => self.last_frame = Some(frame),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
        }

        // Exactly one clock drives the position. When the file has a real audio
        // track the device callback advances it through `add_played_samples`;
        // the wall clock is only a fallback for silent files (or no device).
        // Using buffered-queue emptiness here would double-advance the clock on
        // every underrun.
        if self.sync.is_playing() && !self.audio_clock_driven {
            // No audio to drive the clock (silent file or missing device):
            // advance by wall time, scaled by the playback speed.
            let scaled = Duration::from_secs_f64(dt.as_secs_f64() * self.sync.speed() as f64);
            self.sync.advance(scaled);
        }

        let duration = self.sync.duration();
        if duration > Duration::ZERO && self.sync.position() >= duration && !self.sync.ended() {
            self.sync.set_ended(true);
        }
    }

    pub fn take_frame_owned(&mut self) -> Option<Frame> {
        self.last_frame.take()
    }

    /// Cues decoded since the last call.
    pub fn drain_subtitles(&mut self) -> Vec<SubtitleEvent> {
        if let Some(rx) = self.subs.as_ref() {
            while let Ok(event) = rx.try_recv() {
                self.pending_subs.push(event);
            }
        }
        std::mem::take(&mut self.pending_subs)
    }

    fn stop_thread(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.frames = None;
    }
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop_thread();
    }
}

/// How far ahead of the audio clock we let the decoder run.
const VIDEO_AHEAD: Duration = Duration::from_millis(120);

/// Hand a picture to the renderer and publish its timestamp so the status bar
/// can show which frame is on screen. Returns false when the UI is gone.
fn emit(
    out: &Sender<Frame>,
    sync: &SharedSync,
    frame: crate::player::decoder::DecodedVideo,
) -> bool {
    sync.set_frame_pts(frame.pts);
    out.send(Frame {
        width: frame.width,
        height: frame.height,
        data: frame.data,
    })
    .is_ok()
}

/// "frame 123 pts 5.125s", the shape of every frame log line.
fn frame_line(pts: Option<Duration>, fps: f64) -> String {
    match pts {
        Some(pts) => format!(
            "frame {} pts {:.3}s",
            (pts.as_secs_f64() * fps).round() as u64,
            pts.as_secs_f64()
        ),
        None => "frame ? pts ?".to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_loop(
    mut media: Media,
    sync: SharedSync,
    info: SharedInfo,
    commands: Receiver<Command>,
    out: Sender<Frame>,
    subs: Sender<SubtitleEvent>,
    audio: Option<Arc<AudioBuffer>>,
    ended: Arc<AtomicBool>,
    has_audio: bool,
) {
    let mut pending_video: Option<crate::player::decoder::DecodedVideo> = None;
    // After a seek, frames/samples older than this are decoded and thrown
    // away. A keyframe seek lands *before* the target, so without this the
    // picture would race forward through the pre-roll GOP until it catches up.
    let mut hide_before: Option<Duration> = None;
    let mut audio_eof = !has_audio;
    let mut video_eof = false;
    let mut playing = true;
    let mut wall_anchor = Instant::now();
    // Frame length for stepping: the file's own rate, with a sane fallback.
    let frame_dur = info
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|i| i.frame_rate))
        .filter(|fps| *fps > 0.5)
        .map(|fps| Duration::from_secs_f64(1.0 / fps))
        .unwrap_or(Duration::from_millis(42));
    let mut step_pending: i32 = 0;
    let fps = 1.0 / frame_dur.as_secs_f64();
    let mut active_sub: Option<usize> = None;

    let spawn_backfill =
        |subs: &Sender<SubtitleEvent>, info: &SharedInfo, ordinal: usize, target: Duration| {
            let path = info
                .lock()
                .ok()
                .and_then(|guard| guard.as_ref().map(|entry| entry.path.clone()));
            if let Some(path) = path {
                let from = target.saturating_sub(Duration::from_secs(20));
                let to = target + Duration::from_secs(10);
                let tx = subs.clone();
                std::thread::spawn(
                    move || match read_subtitle_window(&path, ordinal, from, to) {
                        Ok(cues) => {
                            for cue in cues {
                                if tx.send(cue).is_err() {
                                    break;
                                }
                            }
                        }
                        Err(e) => crate::utils::logger::warn(&format!("subtitle backfill: {e}")),
                    },
                );
            }
        };

    loop {
        // ---- commands ----
        loop {
            match commands.try_recv() {
                Ok(Command::Shutdown) => return,
                Ok(Command::Play) => {
                    playing = true;
                    sync.set_playing(true);
                    wall_anchor = Instant::now();
                }
                Ok(Command::Pause) => {
                    playing = false;
                    sync.set_playing(false);
                }
                Ok(Command::Stop) => {
                    crate::utils::logger::info(&format!(
                        "{} (stop)",
                        frame_line(Some(sync.position()), fps)
                    ));
                    playing = false;
                    sync.set_playing(false);
                    sync.reset_clock(Duration::ZERO);
                    if let Some(a) = audio.as_ref() {
                        a.clear();
                    }
                    let _ = media.seek(Duration::ZERO);
                    pending_video = None;
                    hide_before = None;
                    ended.store(false, Ordering::Relaxed);
                    sync.set_ended(false);
                    audio_eof = !has_audio;
                    video_eof = false;
                    if let Some(ord) = active_sub {
                        spawn_backfill(&subs, &info, ord, Duration::ZERO);
                    }
                }
                Ok(Command::Seek(target)) => {
                    let target = clamp(target, sync.duration());
                    let _ = media.seek(target);
                    pending_video = None;
                    hide_before = Some(target);
                    if let Some(a) = audio.as_ref() {
                        a.clear();
                        a.set_eof(false);
                    }
                    sync.reset_clock(target);
                    sync.set_ended(false);
                    ended.store(false, Ordering::Relaxed);
                    audio_eof = !has_audio;
                    video_eof = false;
                    wall_anchor = Instant::now();
                    if let Some(ord) = active_sub {
                        spawn_backfill(&subs, &info, ord, target);
                    }
                }
                Ok(Command::SeekRelative(delta)) => {
                    let pos = sync.position();
                    let target = if delta >= 0.0 {
                        pos + Duration::from_secs_f64(delta)
                    } else {
                        pos.saturating_sub(Duration::from_secs_f64(-delta))
                    };
                    let target = clamp(target, sync.duration());
                    let _ = media.seek(target);
                    pending_video = None;
                    hide_before = Some(target);
                    if let Some(a) = audio.as_ref() {
                        a.clear();
                        a.set_eof(false);
                    }
                    sync.reset_clock(target);
                    sync.set_ended(false);
                    ended.store(false, Ordering::Relaxed);
                    audio_eof = !has_audio;
                    video_eof = false;
                    wall_anchor = Instant::now();
                    if let Some(ord) = active_sub {
                        spawn_backfill(&subs, &info, ord, target);
                    }
                }
                Ok(Command::SetSpeed(speed)) => {
                    // Rebuild the resampler so the audio itself is retimed, not
                    // just the clock; otherwise a 2x setting would show "2x"
                    // while the sound played at 1x.
                    if let Err(e) = media.set_speed(speed) {
                        crate::utils::logger::warn(&format!("set_speed: {e}"));
                    }
                    sync.set_speed(speed);
                    wall_anchor = Instant::now();
                }
                Ok(Command::Step(frames)) => {
                    playing = false;
                    sync.set_playing(false);
                    if frames > 0 {
                        step_pending += frames;
                    } else {
                        // A decoder cannot walk backwards, so a backwards step
                        // re-seeks to half a frame before the previous one and
                        // lets the paused refresh draw that frame.
                        let back = frame_dur.mul_f64((-frames) as f64 + 0.5);
                        let target = clamp(sync.position().saturating_sub(back), sync.duration());
                        let _ = media.seek(target);
                        pending_video = None;
                        hide_before = Some(target);
                        if let Some(a) = audio.as_ref() {
                            a.clear();
                            a.set_eof(false);
                        }
                        sync.reset_clock(target);
                        sync.set_ended(false);
                        ended.store(false, Ordering::Relaxed);
                        audio_eof = !has_audio;
                        video_eof = false;
                        if let Some(ord) = active_sub {
                            spawn_backfill(&subs, &info, ord, target);
                        }
                    }
                }
                Ok(Command::SetAudioTrack(ordinal)) => {
                    let pos = sync.position();
                    match media.set_audio_track(ordinal) {
                        Ok(codec) => {
                            crate::utils::logger::info(&format!(
                                "audio track {ordinal}{}",
                                codec
                                    .as_deref()
                                    .map(|name| format!(" ({name})"))
                                    .unwrap_or_else(|| " (none)".to_string())
                            ));
                            if let Ok(mut guard) = info.lock() {
                                if let Some(entry) = guard.as_mut() {
                                    entry.audio_track = ordinal;
                                    entry.has_audio = codec.is_some();
                                    entry.audio_codec = codec.unwrap_or_default();
                                }
                            }
                            if let Some(buffer) = audio.as_ref() {
                                buffer.clear();
                                buffer.set_eof(false);
                            }
                            // The demuxer has to be moved to the new stream's
                            // packets, so seek back to where we were.
                            let _ = media.seek(pos);
                            pending_video = None;
                            hide_before = Some(pos);
                            sync.reset_clock(pos);
                            sync.set_ended(false);
                            ended.store(false, Ordering::Relaxed);
                            audio_eof = !media.has_audio();
                            video_eof = false;
                            if let Some(ord) = active_sub {
                                spawn_backfill(&subs, &info, ord, pos);
                            }
                        }
                        Err(e) => {
                            crate::utils::logger::warn(&format!("audio track {ordinal}: {e}"))
                        }
                    }
                }
                Ok(Command::SetSubtitleTrack(ordinal)) => {
                    if let Err(e) = media.set_subtitle_track(ordinal) {
                        crate::utils::logger::warn(&format!("subtitle track: {e}"));
                    }
                    active_sub = ordinal;
                    // The demuxer only carries what is still ahead, so the lines
                    // around the playhead are read from a second demuxer on its
                    // own thread; playback keeps running meanwhile.
                    if let Some(ordinal) = ordinal {
                        spawn_backfill(&subs, &info, ordinal, sync.position());
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }

        // Subtitle packets become cues as they arrive; the UI keeps them and
        // only needs them just before they are shown.
        while let Some(event) = media.next_subtitle_event() {
            if subs.send(event).is_err() {
                return;
            }
        }

        if !playing {
            // Frame stepping: hand out exactly one picture per queued step and
            // move the clock with it, so the timeline follows the picture.
            if step_pending > 0 {
                step_pending -= 1;
                if pending_video.is_none() && !video_eof {
                    pending_video = media.next_video_frame();
                    if pending_video.is_none() && media.is_eof() {
                        video_eof = true;
                    }
                }
                if let Some(frame) = pending_video.take() {
                    let pts = frame.pts;
                    if let Some(pts) = pts {
                        sync.reset_clock(pts);
                    }
                    if !emit(&out, &sync, frame) {
                        return;
                    }
                    crate::utils::logger::info(&format!("{} (step)", frame_line(pts, fps)));
                }
                std::thread::sleep(Duration::from_millis(8));
                continue;
            }
            // A paused player still has to follow a seek: decode up to the
            // target, throw the keyframe pre-roll away, and hand that single
            // picture to the renderer instead of leaving the old one on screen.
            if let Some(hide) = hide_before {
                loop {
                    if pending_video.is_none() {
                        if video_eof {
                            break;
                        }
                        pending_video = media.next_video_frame();
                        if pending_video.is_none() {
                            if media.is_eof() {
                                video_eof = true;
                            }
                            break;
                        }
                    }
                    // A frame without a timestamp cannot be compared, so it is
                    // taken as "at the target" and shown.
                    let pts = pending_video.as_ref().and_then(|f| f.pts).unwrap_or(hide);
                    if pts < hide {
                        pending_video = None;
                        continue;
                    }
                    if let Some(frame) = pending_video.take() {
                        hide_before = None;
                        // Picture and clock must agree: the frame shown can be
                        // up to one GOP past the requested target.
                        let pts = frame.pts;
                        if let Some(pts) = pts {
                            sync.reset_clock(pts);
                        }
                        if !emit(&out, &sync, frame) {
                            return;
                        }
                        crate::utils::logger::info(&format!("{} (seek)", frame_line(pts, fps)));
                    }
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(8));
            continue;
        }

        // ---- position clock ----
        let pos = sync.position();
        let duration = sync.duration();
        if duration > Duration::ZERO && pos >= duration && video_eof && audio_eof {
            if sync.is_looping() {
                // Loop: start over instead of ending.
                crate::utils::logger::info(&format!(
                    "{} (loop)",
                    frame_line(Some(Duration::ZERO), fps)
                ));
                let _ = media.seek(Duration::ZERO);
                if let Some(a) = audio.as_ref() {
                    a.clear();
                    a.set_eof(false);
                }
                sync.reset_clock(Duration::ZERO);
                sync.set_ended(false);
                ended.store(false, Ordering::Relaxed);
                audio_eof = !has_audio;
                video_eof = false;
                pending_video = None;
                hide_before = None;
                if let Some(ord) = active_sub {
                    spawn_backfill(&subs, &info, ord, Duration::ZERO);
                }
                continue;
            }
            crate::utils::logger::info(&format!(
                "{} (end of file)",
                frame_line(Some(duration), fps)
            ));
            sync.set_ended(true);
            ended.store(true, Ordering::Relaxed);
            sync.set_playing(false);
            playing = false;
            if let Some(a) = audio.as_ref() {
                a.set_eof(true);
            }
            continue;
        }

        // ---- audio: keep ~300ms queued ----
        if let Some(buf) = audio.as_ref() {
            let target = (AUDIO_CHANNELS as usize) * 48_000 / 1000 * 300;
            let mut guard = 0;
            while !audio_eof && buf.buffered() < target && guard < 64 {
                guard += 1;
                match media.next_audio_block() {
                    Some(block) => {
                        // Same pre-roll problem as video: samples that start
                        // before the seek target must not reach the device.
                        if let (Some(hide), Some(pts)) = (hide_before, block.pts) {
                            if pts < hide {
                                continue;
                            }
                        }
                        buf.push(&block.samples)
                    }
                    None => {
                        if media.is_eof() {
                            audio_eof = true;
                            buf.set_eof(true);
                        }
                        break;
                    }
                }
            }
        }

        // ---- video: decode until we are `VIDEO_AHEAD` past the clock ----
        if pending_video.is_none() && !video_eof {
            pending_video = media.next_video_frame();
            // `None` also means "nothing ready right now", so only a real
            // end-of-container ends the stream.
            if pending_video.is_none() && media.is_eof() {
                video_eof = true;
            }
        }

        if let Some(frame) = pending_video.as_ref() {
            // Frames are scheduled against their *own* timestamp. A container
            // that gives a frame none at all (rare) leaves it due right away,
            // which is the only sensible fallback.
            let pts = frame.pts.unwrap_or(pos);
            // Throw away the pre-roll between the seek's keyframe and the
            // target, so playback resumes exactly where the seek asked for.
            if let Some(hide) = hide_before {
                if pts < hide {
                    pending_video = None;
                    continue;
                }
                hide_before = None;
            }
            let due = pts <= pos + Duration::from_millis(8);
            if due {
                let frame = pending_video.take().unwrap();
                if !emit(&out, &sync, frame) {
                    return;
                }
            } else if pts > pos + VIDEO_AHEAD {
                // We are ahead of the clock: wait a little.
                std::thread::sleep(Duration::from_millis(2));
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }

        // End of file is detected at the top of the loop, on the next pass.
        let _ = wall_anchor;
    }
}

fn clamp(d: Duration, max: Duration) -> Duration {
    if max > Duration::ZERO && d > max {
        max
    } else {
        d
    }
}
