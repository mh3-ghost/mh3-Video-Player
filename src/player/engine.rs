//! The player: a decode thread that owns the media, plus the shared state the
//! UI reads.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use winit::event_loop::EventLoopProxy;

use crate::player::audio::{AudioBuffer, AudioOutput};
use crate::player::decoder::{read_subtitle_window, Media, MediaInfo, SubtitleEvent};
use crate::player::network::{
    is_network_source, reconnect_delay, IoControl, NetworkOptions, NetworkStatus,
    MAX_RECONNECT_ATTEMPTS,
};
use crate::player::sync::{SharedSync, Sync};
use crate::utils::settings::{ChannelMode, Equalizer};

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
    SetSubtitleTrack(Option<usize>, u64),
    /// Repeat the segment between two positions. `None` clears the loop.
    /// Handled by the decode thread so it also works while the UI is busy.
    SetAbLoop(Option<(Duration, Duration)>),
    /// Cap the presented frame rate; 0 removes the cap.
    SetFpsLimit(u32),
    /// Blend interlaced lines before the picture is shown.
    SetDeinterlace(bool),
    /// Even out quiet and loud passages with FFmpeg's normalizer.
    SetNormalize(bool),
    /// Tone preset for the audio filter graph.
    SetEqualizer(Equalizer),
    /// Compress the dynamic range so quiet dialogue stays audible.
    SetNightMode(bool),
    /// Route the decoded channels to the speakers.
    SetChannelMode(ChannelMode),
    SetNetworkOptions(NetworkOptions),
    /// Wake the event loop whenever a new picture is queued, so the window can
    /// repaint once per frame instead of polling at twice the frame rate.
    SetWaker(EventLoopProxy<()>),
    Shutdown,
}

/// Loaded media metadata for the UI.
pub type SharedInfo = Arc<Mutex<Option<MediaInfo>>>;

#[derive(Clone)]
struct PlaybackStart {
    position: Duration,
    playing: bool,
    audio_track: usize,
    subtitle_track: Option<usize>,
    ab_loop: Option<(Duration, Duration)>,
}

struct PendingOpen {
    result: Receiver<Result<(Media, MediaInfo)>>,
    path: PathBuf,
    start: Mutex<PlaybackStart>,
    initial: bool,
}

struct RetryOpen {
    at: Instant,
    path: PathBuf,
    start: Mutex<PlaybackStart>,
    initial: bool,
}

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
    audio_device: Option<String>,
    subtitle_track: Option<usize>,
    ab_loop: Option<(Duration, Duration)>,
    /// Set when the current file is exhausted.
    ended: Arc<AtomicBool>,
    /// Latest decoded frame kept for repaint (so the picture survives a pause).
    last_frame: Option<Frame>,
    volume: f32,
    muted: bool,
    /// The rate the user last asked for, re-applied to the next file.
    speed_setting: f32,
    /// Presentation cap in frames per second; 0 is unlimited.
    fps_limit: u32,
    /// Blend interlaced lines in the decoder.
    deinterlace: bool,
    /// Apply the loudness filter in the audio graph.
    normalize: bool,
    equalizer: Equalizer,
    night_mode: bool,
    /// Channel routing applied to every decoded audio block.
    channel_mode: ChannelMode,
    /// Prefer D3D11VA for the next file; the decoder falls back to software.
    hardware_decoding: bool,
    /// File currently open, needed by the bitmap subtitle worker.
    path: Option<PathBuf>,
    /// Sender shared with the bitmap subtitle worker.
    sub_tx: Option<Sender<SubtitleEvent>>,
    /// Stops the bitmap subtitle worker when the track or file changes.
    bitmap_stop: Option<Arc<AtomicBool>>,
    /// Changes whenever the selected subtitle source changes.
    subtitle_source_generation: u64,
    /// Shared with bitmap workers so seeks also work while paused or at EOF.
    subtitle_timeline: Arc<AtomicU64>,
    /// Event-loop wake-up handed to each decode thread.
    waker: Option<EventLoopProxy<()>>,
    playlist: Vec<PathBuf>,
    /// Wall-clock anchor used when the file has no audio track.
    last_tick: Instant,
    /// Whether audio can drive this file; temporary fallback lives in `Sync`.
    audio_clock_driven: bool,
    /// Actual device activity, unaffected by seeks, speed, or audio delay.
    last_watchdog_samples: u64,
    last_watchdog_tick: Instant,
    network_options: NetworkOptions,
    network_status: Arc<Mutex<NetworkStatus>>,
    network_control: Option<Arc<IoControl>>,
    opening: Option<PendingOpen>,
    retry: Option<RetryOpen>,
    reconnect_attempts: u32,
    network_stable_since: Option<Instant>,
    opened_path: Option<PathBuf>,
}

impl Player {
    pub fn new() -> Self {
        Self::new_with_device(None)
    }

    pub fn new_with_device(requested_device: Option<String>) -> Self {
        let (tx, _rx) = mpsc::channel();
        let audio = AudioOutput::start_with_device(requested_device.as_deref())
            .or_else(|error| {
                crate::utils::logger::warn(&format!("audio output: {error}"));
                AudioOutput::start()
            })
            .ok();
        let audio_device = audio.as_ref().map(|output| output.device_id.clone());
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
            audio_device,
            subtitle_track: None,
            ab_loop: None,
            ended: Arc::new(AtomicBool::new(false)),
            last_frame: None,
            volume: 0.8,
            muted: false,
            speed_setting: 1.0,
            fps_limit: 0,
            deinterlace: false,
            normalize: false,
            equalizer: Equalizer::Flat,
            night_mode: false,
            channel_mode: ChannelMode::Stereo,
            hardware_decoding: true,
            path: None,
            sub_tx: None,
            bitmap_stop: None,
            subtitle_source_generation: 0,
            subtitle_timeline: Arc::new(AtomicU64::new(0)),
            waker: None,
            playlist: Vec::new(),
            last_tick: Instant::now(),
            audio_clock_driven: false,
            last_watchdog_samples: 0,
            last_watchdog_tick: Instant::now(),
            network_options: NetworkOptions::default(),
            network_status: Arc::new(Mutex::new(NetworkStatus::Idle)),
            network_control: None,
            opening: None,
            retry: None,
            reconnect_attempts: 0,
            network_stable_since: None,
            opened_path: None,
        }
    }

    pub fn sync(&self) -> SharedSync {
        self.sync.clone()
    }

    pub fn info(&self) -> Option<MediaInfo> {
        self.info.lock().unwrap().clone()
    }

    pub fn set_network_options(&mut self, options: NetworkOptions) {
        self.network_options = options.normalized();
        if let Some(control) = self.network_control.as_ref() {
            control.configure(self.network_options);
        }
        self.send(Command::SetNetworkOptions(self.network_options));
        if !self.network_options.auto_reconnect && self.retry.is_some() {
            let message = match self.network_status() {
                NetworkStatus::Reconnecting { error, .. } => error,
                _ => "Reconnection disabled".into(),
            };
            self.retry = None;
            self.sync.set_playing(false);
            *self.network_status.lock().unwrap() = NetworkStatus::Failed(message);
        }
    }

    pub fn network_options(&self) -> NetworkOptions {
        self.network_options
    }
    pub fn network_status(&self) -> NetworkStatus {
        self.network_status.lock().unwrap().clone()
    }
    pub fn is_opening(&self) -> bool {
        self.opening.is_some() || self.retry.is_some()
    }
    pub fn take_opened_path(&mut self) -> Option<PathBuf> {
        self.opened_path.take()
    }

    pub fn has_audio_device(&self) -> bool {
        self.audio.is_some()
    }

    pub fn audio_waveform(&self) -> [f32; crate::player::audio::WAVE_BINS] {
        self.audio
            .as_ref()
            .map(|audio| audio.buffer.waveform())
            .unwrap_or([0.0; crate::player::audio::WAVE_BINS])
    }

    pub fn audio_device_name(&self) -> Option<&str> {
        self.audio.as_ref().map(|audio| audio.device_name.as_str())
    }

    pub fn audio_device_id(&self) -> Option<&str> {
        self.audio_device.as_deref()
    }

    pub fn output_devices() -> Vec<crate::player::audio::OutputDevice> {
        crate::player::audio::AudioOutput::output_devices()
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    /// Last rate handed to `set_speed`, so per-file state can be restored.
    pub fn playback_speed(&self) -> f32 {
        self.speed_setting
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
        self.reconnect_attempts = 0;
        self.opened_path = None;
        self.open_from(
            path,
            PlaybackStart {
                position: Duration::ZERO,
                playing: true,
                audio_track: 0,
                subtitle_track: None,
                ab_loop: None,
            },
        )
    }

    fn open_from(&mut self, path: PathBuf, start: PlaybackStart) -> Result<()> {
        if is_network_source(&path.to_string_lossy()) {
            self.start_remote_open(path, start, true);
            return Ok(());
        }
        // Prepare every fallible part while the previous stream is still alive.
        let audio_output = self.audio.as_ref().map(|a| (a.sample_rate, a.channels));
        let (mut media, mut media_info) = Media::open(
            path.to_string_lossy().as_ref(),
            audio_output,
            self.hardware_decoding,
        )?;
        Self::prepare_media(&mut media, &mut media_info, &start, self.speed_setting)?;
        self.stop_thread();
        *self.network_status.lock().unwrap() = NetworkStatus::Idle;
        self.install_media(path, start, media, media_info)
    }

    fn prepare_media(
        media: &mut Media,
        media_info: &mut MediaInfo,
        start: &PlaybackStart,
        speed: f32,
    ) -> Result<()> {
        media.set_speed(speed)?;
        if start.audio_track != 0 {
            media_info.audio_codec = media
                .set_audio_track(start.audio_track)?
                .unwrap_or_default();
            media_info.audio_track = start.audio_track;
        }
        media.set_subtitle_track(start.subtitle_track)?;
        media.set_audio_suppressed(!start.playing);
        Ok(())
    }

    fn start_remote_open(&mut self, path: PathBuf, start: PlaybackStart, initial: bool) {
        self.stop_thread();
        self.opened_path = None;
        self.last_frame = None;
        self.pending_subs.clear();
        self.subs = None;
        self.path = Some(path.clone());
        *self.info.lock().unwrap() = None;
        self.ended.store(false, Ordering::Release);
        self.sync.set_ended(false);
        self.sync.set_playing(start.playing);
        self.sync.set_duration(Duration::ZERO);
        self.sync.hold_at(start.position);
        self.sync.set_frame_pts(None);
        if let Some(audio) = self.audio.as_ref() {
            audio.buffer.set_paused(true);
            audio.buffer.clear();
        }
        let control = IoControl::new(self.network_options.timeout_seconds);
        self.network_control = Some(control.clone());
        let options = self.network_options;
        let audio_output = self
            .audio
            .as_ref()
            .map(|audio| (audio.sample_rate, audio.channels));
        let hardware = self.hardware_decoding;
        let speed = self.speed_setting;
        let worker_path = path.to_string_lossy().into_owned();
        let worker_start = start.clone();
        let waker = self.waker.clone();
        let (tx, result) = mpsc::channel();
        if self.reconnect_attempts == 0 {
            *self.network_status.lock().unwrap() = NetworkStatus::Connecting;
        }
        std::thread::spawn(move || {
            let opened = Media::open_network(
                &worker_path,
                audio_output,
                hardware,
                control.clone(),
                options,
            )
            .and_then(|(mut media, mut info)| {
                Self::prepare_media(&mut media, &mut info, &worker_start, speed)?;
                if control.cancelled() {
                    anyhow::bail!("Open cancelled");
                }
                media.start_network_reader();
                Ok((media, info))
            });
            if !control.cancelled() {
                let _ = tx.send(opened);
                if let Some(waker) = waker {
                    let _ = waker.send_event(());
                }
            }
        });
        self.opening = Some(PendingOpen {
            result,
            path,
            start: Mutex::new(start),
            initial,
        });
        self.network_stable_since = None;
    }

    fn schedule_reconnect(
        &mut self,
        error: String,
        path: PathBuf,
        start: PlaybackStart,
        initial: bool,
    ) {
        self.stop_thread();
        self.sync.set_ended(false);
        self.ended.store(false, Ordering::Release);
        self.sync.hold_at(start.position);
        if let Some(audio) = self.audio.as_ref() {
            audio.buffer.set_paused(true);
            audio.buffer.clear();
        }
        if !self.network_options.auto_reconnect || self.reconnect_attempts >= MAX_RECONNECT_ATTEMPTS
        {
            self.sync.set_playing(false);
            *self.network_status.lock().unwrap() = NetworkStatus::Failed(error);
            return;
        }
        self.reconnect_attempts += 1;
        let delay = reconnect_delay(self.reconnect_attempts);
        *self.network_status.lock().unwrap() = NetworkStatus::Reconnecting {
            attempt: self.reconnect_attempts,
            max_attempts: MAX_RECONNECT_ATTEMPTS,
            delay_seconds: delay.as_secs() as u32,
            error,
        };
        self.retry = Some(RetryOpen {
            at: Instant::now() + delay,
            path,
            start: Mutex::new(start),
            initial,
        });
    }

    fn poll_network(&mut self, now: Instant) {
        if let Some(opening) = self.opening.take() {
            let start = opening.start.lock().unwrap().clone();
            match opening.result.try_recv() {
                Ok(Ok((media, info))) => {
                    media.configure_network(self.network_options);
                    *self.network_status.lock().unwrap() = NetworkStatus::Buffering {
                        buffered_seconds: 0.0,
                        target_seconds: self.network_options.buffer_seconds,
                    };
                    let path = opening.path.clone();
                    match self.install_media(opening.path, start.clone(), media, info) {
                        Ok(()) => {
                            self.send(Command::SetSpeed(self.speed_setting));
                            self.network_stable_since = Some(now);
                            if opening.initial {
                                self.opened_path = Some(path);
                            }
                        }
                        Err(error) => {
                            self.schedule_reconnect(error.to_string(), path, start, opening.initial)
                        }
                    }
                }
                Ok(Err(error)) => {
                    self.schedule_reconnect(error.to_string(), opening.path, start, opening.initial)
                }
                Err(TryRecvError::Empty) => self.opening = Some(opening),
                Err(TryRecvError::Disconnected) => self.schedule_reconnect(
                    "Network open worker stopped".into(),
                    opening.path,
                    start,
                    opening.initial,
                ),
            }
        }
        if self.retry.as_ref().is_some_and(|retry| now >= retry.at) {
            let retry = self.retry.take().unwrap();
            self.start_remote_open(retry.path, retry.start.into_inner().unwrap(), retry.initial);
        }
        if !self.is_opening() && self.network_control.is_some() {
            match self.network_status() {
                NetworkStatus::Failed(error) => {
                    if let Some(info) = self.info() {
                        let start = PlaybackStart {
                            position: if info.duration.is_zero() {
                                Duration::ZERO
                            } else {
                                self.sync.position()
                            },
                            playing: self.sync.is_playing(),
                            audio_track: info.audio_track,
                            subtitle_track: self.subtitle_track,
                            ab_loop: self.ab_loop,
                        };
                        self.schedule_reconnect(error, PathBuf::from(info.path), start, false);
                    }
                }
                NetworkStatus::Playing { .. }
                    if self.network_stable_since.is_some_and(|since| {
                        now.duration_since(since) >= Duration::from_secs(10)
                    }) =>
                {
                    self.reconnect_attempts = 0;
                }
                _ => {}
            }
        }
    }

    fn install_media(
        &mut self,
        path: PathBuf,
        start: PlaybackStart,
        mut media: Media,
        media_info: MediaInfo,
    ) -> Result<()> {
        if let Some(audio) = self.audio.as_ref() {
            audio.buffer.set_paused(true);
            audio.buffer.with_clock_update(|| audio.buffer.clear());
        }
        media.set_audio_suppressed(!start.playing);
        self.sync.set_audio_clock_driven(false);
        self.last_frame = None;
        self.ended.store(false, Ordering::Relaxed);
        self.sync.set_ended(false);
        self.sync.reset_clock(start.position);
        self.sync.release_hold();
        self.subtitle_source_generation = self.subtitle_source_generation.wrapping_add(1);
        self.subtitle_timeline.fetch_add(1, Ordering::AcqRel);
        self.sync.set_frame_pts(None);
        self.subtitle_track = start.subtitle_track;
        self.ab_loop = start.ab_loop;
        self.sync.set_duration(media_info.duration);
        // The decode thread reads the same info the UI does: the frame rate for
        // stepping and the audio-track list for the track menu.
        let initial_audio_track = media_info.audio_track;
        let info_copy = media_info.clone();
        *self.info.lock().unwrap() = Some(info_copy);

        // (Re)build the audio buffer for this file.
        if let Some(a) = self.audio.as_ref() {
            a.buffer.clear();
            a.buffer.set_paused(!start.playing);
            a.buffer.set_volume(self.volume);
            a.buffer.set_muted(self.muted);
            self.sync.set_sample_rate(a.sample_rate);
            self.sync.set_channels(a.channels);
            a.buffer.set_sync(self.sync.clone());
        }
        // Only the audio device may drive the clock, and only when this file
        // actually has a track to play. Otherwise the wall clock does it.
        self.audio_clock_driven = media.has_audio();
        self.sync.set_audio_clock_driven(self.audio_clock_driven);
        self.last_watchdog_samples = self.sync.played_samples();
        self.last_watchdog_tick = Instant::now();

        if !self.playlist.iter().any(|p| p == &path) {
            self.playlist.push(path.clone());
        }

        let (tx, rx) = mpsc::channel::<Frame>();
        self.frames = Some(rx);
        let (sub_tx, sub_rx) = mpsc::channel::<SubtitleEvent>();
        self.subs = Some(sub_rx);
        self.pending_subs.clear();
        self.path = Some(path.clone());
        self.sub_tx = Some(sub_tx.clone());
        self.stop_bitmap_reader();

        let sync = self.sync.clone();
        let info = self.info.clone();
        let commands_rx = self.spawn_commands();
        let audio_buffer = self.audio.as_ref().map(|a| a.buffer.clone());
        let ended = self.ended.clone();
        let subtitle_source_generation = self.subtitle_source_generation;
        let subtitle_timeline = self.subtitle_timeline.clone();
        let network_status = self.network_status.clone();
        let network_options = self.network_options;

        // Queue restoration before the worker starts, so a device change never
        // plays the beginning of the file or briefly resumes a paused session.
        self.sync.set_speed(self.speed_setting);
        self.sync.set_playing(start.playing);
        if !start.position.is_zero() || !start.playing {
            self.send(Command::Seek(start.position));
        }
        if initial_audio_track != start.audio_track {
            self.send(Command::SetAudioTrack(start.audio_track));
        }
        self.send(Command::SetSubtitleTrack(
            start.subtitle_track,
            subtitle_source_generation,
        ));
        self.start_bitmap_reader();
        if start.ab_loop.is_some() {
            self.send(Command::SetAbLoop(start.ab_loop));
        }
        self.send(Command::SetFpsLimit(self.fps_limit));
        self.send(Command::SetDeinterlace(self.deinterlace));
        self.send(Command::SetNormalize(self.normalize));
        self.send(Command::SetEqualizer(self.equalizer));
        self.send(Command::SetNightMode(self.night_mode));
        self.send(Command::SetChannelMode(self.channel_mode));
        if let Some(waker) = self.waker.clone() {
            self.send(Command::SetWaker(waker));
        }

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
                subtitle_source_generation,
                subtitle_timeline,
                network_status,
                network_options,
            );
        }));

        self.last_tick = Instant::now();
        Ok(())
    }

    fn spawn_commands(&mut self) -> Receiver<Command> {
        let (tx, rx) = mpsc::channel();
        self.commands = tx;
        rx
    }

    pub fn send(&self, cmd: Command) {
        // With no decoder receiver yet, retain edits in the restore state.
        // Seeking here must not interrupt the open that will apply the seek.
        let pending = self
            .opening
            .as_ref()
            .map(|opening| &opening.start)
            .or_else(|| self.retry.as_ref().map(|retry| &retry.start));
        if let Some(pending) = pending {
            let mut start = pending.lock().unwrap();
            match &cmd {
                Command::Seek(target) => {
                    start.position = clamp(*target, self.sync.duration());
                    self.sync.hold_at(start.position);
                    self.subtitle_timeline.fetch_add(1, Ordering::AcqRel);
                    return;
                }
                Command::SeekRelative(delta) if delta.is_finite() => {
                    let offset = Duration::try_from_secs_f64(delta.abs()).unwrap_or(Duration::MAX);
                    start.position = if *delta >= 0.0 {
                        start.position.saturating_add(offset)
                    } else {
                        start.position.saturating_sub(offset)
                    };
                    start.position = clamp(start.position, self.sync.duration());
                    self.sync.hold_at(start.position);
                    self.subtitle_timeline.fetch_add(1, Ordering::AcqRel);
                    return;
                }
                Command::SetAudioTrack(ordinal) => {
                    start.audio_track = *ordinal;
                    return;
                }
                Command::SetSubtitleTrack(ordinal, _) => {
                    start.subtitle_track = *ordinal;
                    return;
                }
                Command::SetAbLoop(range) => {
                    start.ab_loop = *range;
                    return;
                }
                _ => {}
            }
        }
        if matches!(
            cmd,
            Command::Shutdown
                | Command::Stop
                | Command::Seek(_)
                | Command::SeekRelative(_)
                | Command::SetAudioTrack(_)
                | Command::SetSubtitleTrack(_, _)
        ) {
            if let Some(control) = self.network_control.as_ref() {
                control.interrupt();
            }
        }
        let _ = self.commands.send(cmd);
    }

    pub fn toggle_play(&mut self) {
        if self.is_opening() {
            let playing = !self.sync.is_playing();
            self.sync.set_playing(playing);
            if let Some(opening) = self.opening.as_mut() {
                opening.start.get_mut().unwrap().playing = playing;
            }
            if let Some(retry) = self.retry.as_mut() {
                retry.start.get_mut().unwrap().playing = playing;
            }
            return;
        }
        if self.thread.is_none()
            && self
                .path
                .as_ref()
                .is_some_and(|path| is_network_source(&path.to_string_lossy()))
        {
            let path = self.path.clone().unwrap();
            let _ = self.open(path);
            return;
        }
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
        if self.network_control.is_some() || self.is_opening() {
            self.stop_thread();
            self.sync.set_playing(false);
            self.sync.set_ended(false);
            self.ended.store(false, Ordering::Release);
            self.sync.reset_clock(Duration::ZERO);
            self.sync.release_hold();
            self.opened_path = None;
            if let Some(audio) = self.audio.as_ref() {
                audio.buffer.set_paused(true);
                audio.buffer.clear();
            }
            *self.network_status.lock().unwrap() = NetworkStatus::Idle;
            return;
        }
        self.send(Command::Stop);
    }

    /// Pause when playing; does nothing when already stopped.
    pub fn pause(&mut self) {
        if self.is_opening() {
            self.sync.set_playing(false);
            if let Some(opening) = self.opening.as_mut() {
                opening.start.get_mut().unwrap().playing = false;
            }
            if let Some(retry) = self.retry.as_mut() {
                retry.start.get_mut().unwrap().playing = false;
            }
            return;
        }
        if self.sync.is_playing() {
            self.send(Command::Pause);
        }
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

    /// Prefer hardware decoding for files opened from now on.
    pub fn set_hardware_decoding(&mut self, enabled: bool) {
        self.hardware_decoding = enabled;
    }

    /// Replace the output stream and reopen the current file at its position.
    /// This keeps device selection a live setting without sharing cpal objects
    /// with the decode thread.
    pub fn set_audio_device(&mut self, requested_device: Option<String>) -> Result<()> {
        let requested_device = requested_device.filter(|name| !name.trim().is_empty());
        let replacement = AudioOutput::start_with_device(requested_device.as_deref())?;
        let device_id = replacement.device_id.clone();
        let previous = self.audio.replace(replacement);
        if let Some(info) = self.info() {
            let start = PlaybackStart {
                position: self.sync.position(),
                playing: self.sync.is_playing(),
                audio_track: info.audio_track,
                subtitle_track: self.subtitle_track,
                ab_loop: self.ab_loop,
            };
            let playing = start.playing;
            if let Some(audio) = previous.as_ref() {
                audio.buffer.set_paused(true);
            }
            if let Err(error) = self.open_from(PathBuf::from(info.path), start) {
                if let Some(audio) = previous.as_ref() {
                    audio.buffer.set_paused(!playing);
                }
                self.audio = previous;
                return Err(error);
            }
        } else if let Some(audio) = self.audio.as_ref() {
            self.sync.set_sample_rate(audio.sample_rate);
            self.sync.set_channels(audio.channels);
            audio.buffer.set_volume(self.volume);
            audio.buffer.set_muted(self.muted);
            audio.buffer.set_sync(self.sync.clone());
        }
        self.audio_device = Some(device_id);
        Ok(())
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
    pub fn set_subtitle_track(&mut self, ordinal: Option<usize>) {
        self.stop_bitmap_reader();
        self.subtitle_source_generation = self.subtitle_source_generation.wrapping_add(1);
        self.subtitle_timeline.fetch_add(1, Ordering::AcqRel);
        self.pending_subs.clear();
        self.subtitle_track = ordinal;
        self.send(Command::SetSubtitleTrack(
            ordinal,
            self.subtitle_source_generation,
        ));
        self.start_bitmap_reader();
    }

    /// Bitmap caches must be rebuilt after a seek or subtitle source change.
    pub fn subtitle_generation(&self) -> u64 {
        self.subtitle_timeline.load(Ordering::Acquire)
    }

    fn stop_bitmap_reader(&mut self) {
        if let Some(stop) = self.bitmap_stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    /// Bitmap tracks (PGS, VobSub, DVB) are decoded by their own thread, since
    /// the picture arrives as image rectangles the text path cannot shape.
    fn start_bitmap_reader(&mut self) {
        self.stop_bitmap_reader();
        let (Some(ordinal), Some(path), Some(tx)) =
            (self.subtitle_track, self.path.clone(), self.sub_tx.clone())
        else {
            return;
        };
        let bitmap = self
            .info
            .lock()
            .ok()
            .and_then(|info| {
                info.as_ref()
                    .and_then(|info| info.subtitle_tracks.get(ordinal).cloned())
            })
            .map(|track| crate::player::decoder::is_bitmap_subtitle(&track.codec))
            .unwrap_or(false);
        if !bitmap {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.bitmap_stop = Some(stop.clone());
        let sync = self.sync.clone();
        crate::player::bitmap_subs::spawn(
            path.to_string_lossy().into_owned(),
            ordinal,
            Arc::new(move || sync.position()),
            self.subtitle_timeline.clone(),
            self.subtitle_source_generation,
            tx,
            stop,
        );
    }

    /// Repeat the segment between two positions, or clear it with `None`.
    pub fn set_ab_loop(&mut self, range: Option<(Duration, Duration)>) {
        self.ab_loop = range;
        self.send(Command::SetAbLoop(range));
    }

    /// Cap presentation at `limit` frames per second; 0 removes the cap.
    pub fn set_fps_limit(&mut self, limit: u32) {
        self.fps_limit = limit.min(360);
        self.send(Command::SetFpsLimit(self.fps_limit));
    }

    /// Blend interlaced lines before the picture is shown.
    pub fn set_deinterlace(&mut self, on: bool) {
        self.deinterlace = on;
        self.send(Command::SetDeinterlace(on));
    }

    /// Even out quiet and loud passages; rebuilds the audio graph in place.
    pub fn set_normalize(&mut self, on: bool) {
        self.normalize = on;
        self.send(Command::SetNormalize(on));
    }

    /// Pick a tone preset; the decode thread rebuilds its audio graph.
    pub fn set_equalizer(&mut self, equalizer: Equalizer) {
        self.equalizer = equalizer;
        self.send(Command::SetEqualizer(equalizer));
    }

    /// Compress the dynamic range so quiet dialogue stays audible.
    pub fn set_night_mode(&mut self, on: bool) {
        self.night_mode = on;
        self.send(Command::SetNightMode(on));
    }

    /// Route the decoded channels: stereo, mono mix, swapped, or one side only.
    pub fn set_channel_mode(&mut self, mode: ChannelMode) {
        self.channel_mode = mode;
        self.send(Command::SetChannelMode(mode));
    }

    /// Let the decode thread wake the event loop when a picture is ready, so
    /// the window repaints once per frame instead of polling ahead of it.
    pub fn set_waker(&mut self, proxy: EventLoopProxy<()>) {
        self.waker = Some(proxy.clone());
        self.send(Command::SetWaker(proxy));
    }

    /// Called by the UI once per frame: collects the newest decoded picture and
    /// advances the clock when there is no audio track.
    pub fn poll(&mut self) {
        let now = Instant::now();
        self.poll_network(now);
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

        self.update_clock(now, dt);
    }

    fn update_clock(&mut self, now: Instant, dt: Duration) {
        let samples = self.sync.played_samples();
        if !self.sync.is_playing() {
            self.last_watchdog_samples = samples;
            self.last_watchdog_tick = now;
            return;
        }

        if !self.audio_clock_driven {
            self.sync.set_audio_clock_driven(false);
        } else if samples != self.last_watchdog_samples {
            self.last_watchdog_samples = samples;
            self.last_watchdog_tick = now;
            // Samples consumed during fallback only signal recovery. Resume
            // audio timing without counting that wall-time interval twice.
            self.sync.set_audio_clock_driven(true);
            return;
        } else if self.sync.is_audio_clock_driven() {
            const STALL_LIMIT: Duration = Duration::from_millis(500);
            if now.duration_since(self.last_watchdog_tick) >= STALL_LIMIT {
                crate::utils::logger::warn("audio clock stalled; falling back to wall clock");
                self.sync.set_audio_clock_driven(false);
            }
            return;
        }

        let scaled = Duration::from_secs_f64(dt.as_secs_f64() * self.sync.speed() as f64);
        self.sync.advance(scaled);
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
        let source = self.subtitle_source_generation;
        let timeline = self.subtitle_generation();
        self.pending_subs.retain(|event| {
            event.generation == source && (event.image.is_none() || event.timeline == timeline)
        });
        std::mem::take(&mut self.pending_subs)
    }

    fn stop_thread(&mut self) {
        if let Some(control) = self.network_control.take() {
            control.cancel();
        }
        self.opening = None;
        self.retry = None;
        self.network_stable_since = None;
        self.stop_bitmap_reader();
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

fn video_frame_is_late(pts: Duration, position: Duration, frame_duration: Duration) -> bool {
    // Wait for early frames at every speed. Only skip a picture once its whole
    // display interval is behind the clock; do not discard on a fixed ratio.
    position.saturating_sub(pts) > frame_duration + Duration::from_millis(8)
}

/// Whether a picture is too soon after the last one for the configured cap.
/// The small tolerance keeps a 60 fps cap from rejecting every frame of a
/// 59.94 fps source just because of timer granularity.
fn fps_lock_holds(cap: Option<Duration>, last_shown: Option<Instant>, now: Instant) -> bool {
    const TOLERANCE: Duration = Duration::from_millis(3);
    match (cap, last_shown) {
        (Some(cap), Some(last)) => now.saturating_duration_since(last) + TOLERANCE < cap,
        _ => false,
    }
}

/// Hand a picture to the renderer and publish its timestamp so the status bar
/// can show which frame is on screen. Returns false when the UI is gone.
fn emit(
    out: &Sender<Frame>,
    sync: &SharedSync,
    waker: Option<&EventLoopProxy<()>>,
    frame: crate::player::decoder::DecodedVideo,
) -> bool {
    sync.set_frame_pts(frame.pts);
    let sent = out
        .send(Frame {
            width: frame.width,
            height: frame.height,
            data: frame.data,
        })
        .is_ok();
    if sent {
        if let Some(waker) = waker {
            let _ = waker.send_event(());
        }
    }
    sent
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

/// `m:ss.mmm`, used in the A-B loop log lines.
fn format_clock(d: Duration) -> String {
    let total_ms = d.as_millis();
    let minutes = total_ms / 60_000;
    let seconds = (total_ms % 60_000) / 1000;
    let millis = total_ms % 1000;
    format!("{minutes}:{seconds:02}.{millis:03}")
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
    mut subtitle_source_generation: u64,
    subtitle_timeline: Arc<AtomicU64>,
    network_status: Arc<Mutex<NetworkStatus>>,
    mut network_options: NetworkOptions,
) {
    let mut pending_video: Option<crate::player::decoder::DecodedVideo> = None;
    // Set by the UI so every queued picture wakes the event loop for a repaint.
    let mut waker: Option<EventLoopProxy<()>> = None;
    // After a seek, frames/samples older than this are decoded and thrown
    // away. A keyframe seek lands *before* the target, so without this the
    // picture would race forward through the pre-roll GOP until it catches up.
    let mut hide_before: Option<Duration> = None;
    // After a seek the sound card used to start at the target while the video
    // was still decoding the keyframe pre-roll, so the media clock ran ahead
    // and every arriving picture looked late: the video stuttered and crawled
    // for a moment. While this holds the target the device stays paused, so
    // picture and sound start together once the first new frame is ready.
    let mut resync: Option<(Duration, Instant)> = None;
    let mut audio_eof = !media.has_audio();
    let has_video = media.has_video();
    let mut video_eof = !has_video;
    let mut playing = sync.is_playing();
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
    // A-B repeat handled here so it works while the UI thread is busy: when
    // playback passes `ab_b`, the loop seeks back to `ab_a`.
    let mut ab_loop: Option<(Duration, Duration)> = None;
    // Presentation cap and the wall-clock time of the last emitted picture.
    let mut fps_cap: Option<Duration> = None;
    let mut last_shown_at: Option<Instant> = None;
    let mut buffering = media.network_buffer().is_some();

    let spawn_backfill = |subs: &Sender<SubtitleEvent>,
                          info: &SharedInfo,
                          ordinal: usize,
                          target: Duration,
                          generation: u64| {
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
                        for mut cue in cues {
                            cue.generation = generation;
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
                    media.set_audio_suppressed(false);
                    sync.set_playing(true);
                    if let Some(a) = audio.as_ref() {
                        // A seek that has not landed yet keeps the sound card
                        // paused until its first picture is ready.
                        a.set_paused(resync.is_some());
                    }
                    wall_anchor = Instant::now();
                }
                Ok(Command::Pause) => {
                    playing = false;
                    sync.set_playing(false);
                    // The device callback keeps draining the ring unless it is
                    // told not to; with a 300 ms queue that is a third of a
                    // second of sound running after the picture froze.
                    if let Some(a) = audio.as_ref() {
                        a.set_paused(true);
                    }
                }
                Ok(Command::Stop) => {
                    crate::utils::logger::info(&format!(
                        "{} (stop)",
                        frame_line(Some(sync.position()), fps)
                    ));
                    playing = false;
                    sync.set_playing(false);
                    if let Some(a) = audio.as_ref() {
                        a.set_paused(true);
                    }
                    sync.reset_clock(Duration::ZERO);
                    subtitle_timeline.fetch_add(1, Ordering::AcqRel);
                    if let Some(a) = audio.as_ref() {
                        a.clear();
                    }
                    let _ = media.seek(Duration::ZERO);
                    pending_video = None;
                    hide_before = None;
                    resync = None;
                    sync.release_hold();
                    ended.store(false, Ordering::Relaxed);
                    sync.set_ended(false);
                    audio_eof = !media.has_audio();
                    video_eof = !has_video;
                    if let Some(ord) = active_sub {
                        spawn_backfill(
                            &subs,
                            &info,
                            ord,
                            Duration::ZERO,
                            subtitle_source_generation,
                        );
                    }
                }
                Ok(Command::Seek(target)) => {
                    let target = clamp(target, sync.duration());
                    let _ = media.seek(target);
                    media.set_audio_suppressed(!playing);
                    pending_video = None;
                    hide_before = Some(target);
                    resync = (has_video && playing).then_some((target, Instant::now()));
                    if let Some(a) = audio.as_ref() {
                        a.clear();
                        a.set_eof(false);
                        // Hold the clock at the target until the picture arrives.
                        a.set_paused(resync.is_some() || !playing);
                    }
                    sync.reset_clock(target);
                    subtitle_timeline.fetch_add(1, Ordering::AcqRel);
                    // A video seek freezes the clock so the pre-roll cannot make
                    // the first new picture look late.
                    if resync.is_some() {
                        sync.hold_at(target);
                    }
                    sync.set_ended(false);
                    ended.store(false, Ordering::Relaxed);
                    audio_eof = !media.has_audio();
                    video_eof = !has_video;
                    wall_anchor = Instant::now();
                    if let Some(ord) = active_sub {
                        spawn_backfill(&subs, &info, ord, target, subtitle_source_generation);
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
                    media.set_audio_suppressed(!playing);
                    pending_video = None;
                    hide_before = Some(target);
                    resync = (has_video && playing).then_some((target, Instant::now()));
                    if let Some(a) = audio.as_ref() {
                        a.clear();
                        a.set_eof(false);
                        a.set_paused(resync.is_some() || !playing);
                    }
                    sync.reset_clock(target);
                    subtitle_timeline.fetch_add(1, Ordering::AcqRel);
                    // A video seek freezes the clock so the pre-roll cannot make
                    // the first new picture look late.
                    if resync.is_some() {
                        sync.hold_at(target);
                    }
                    sync.set_ended(false);
                    ended.store(false, Ordering::Relaxed);
                    audio_eof = !media.has_audio();
                    video_eof = !has_video;
                    wall_anchor = Instant::now();
                    if let Some(ord) = active_sub {
                        spawn_backfill(&subs, &info, ord, target, subtitle_source_generation);
                    }
                }
                Ok(Command::SetSpeed(speed)) => {
                    let speed = speed.clamp(0.1, 4.0);
                    let result = if let Some(buffer) = audio.as_ref() {
                        buffer.with_clock_update(|| {
                            let position = sync.position();
                            media.set_speed(speed)?;
                            buffer.clear();
                            sync.set_speed(speed);
                            sync.reset_clock(position);
                            Ok(())
                        })
                    } else {
                        media.set_speed(speed).map(|()| sync.set_speed(speed))
                    };
                    if let Err(e) = result {
                        crate::utils::logger::warn(&format!("set_speed: {e}"));
                        continue;
                    }
                    if let Some(a) = audio.as_ref() {
                        a.set_eof(false);
                        a.set_paused(!playing);
                    }
                    // Retimed lookahead was reset with the old audio queue.
                    audio_eof = !media.has_audio();
                    wall_anchor = Instant::now();
                }
                Ok(Command::Step(frames)) => {
                    playing = false;
                    sync.set_playing(false);
                    if let Some(a) = audio.as_ref() {
                        a.set_paused(true);
                    }
                    if frames > 0 {
                        step_pending += frames;
                    } else {
                        // A decoder cannot walk backwards, so a backwards step
                        // re-seeks to half a frame before the previous one and
                        // lets the paused refresh draw that frame.
                        let back = frame_dur.mul_f64((-frames) as f64 + 0.5);
                        let target = clamp(sync.position().saturating_sub(back), sync.duration());
                        let _ = media.seek(target);
                        media.set_audio_suppressed(true);
                        pending_video = None;
                        hide_before = Some(target);
                        if let Some(a) = audio.as_ref() {
                            a.clear();
                            a.set_eof(false);
                        }
                        sync.reset_clock(target);
                        subtitle_timeline.fetch_add(1, Ordering::AcqRel);
                        sync.set_ended(false);
                        ended.store(false, Ordering::Relaxed);
                        audio_eof = !media.has_audio();
                        video_eof = !has_video;
                        if let Some(ord) = active_sub {
                            spawn_backfill(&subs, &info, ord, target, subtitle_source_generation);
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
                                buffer.set_paused(!playing);
                            }
                            // The demuxer has to be moved to the new stream's
                            // packets, so seek back to where we were.
                            let _ = media.seek(pos);
                            media.set_audio_suppressed(!playing);
                            pending_video = None;
                            hide_before = Some(pos);
                            sync.reset_clock(pos);
                            subtitle_timeline.fetch_add(1, Ordering::AcqRel);
                            sync.set_ended(false);
                            ended.store(false, Ordering::Relaxed);
                            audio_eof = !media.has_audio();
                            video_eof = !has_video;
                            if let Some(ord) = active_sub {
                                spawn_backfill(&subs, &info, ord, pos, subtitle_source_generation);
                            }
                        }
                        Err(e) => {
                            crate::utils::logger::warn(&format!("audio track {ordinal}: {e}"))
                        }
                    }
                }
                Ok(Command::SetSubtitleTrack(ordinal, generation)) => {
                    if let Err(e) = media.set_subtitle_track(ordinal) {
                        crate::utils::logger::warn(&format!("subtitle track: {e}"));
                    }
                    active_sub = ordinal;
                    subtitle_source_generation = generation;
                    // The demuxer only carries what is still ahead, so the lines
                    // around the playhead are read from a second demuxer on its
                    // own thread; playback keeps running meanwhile.
                    if let Some(ordinal) = ordinal {
                        spawn_backfill(
                            &subs,
                            &info,
                            ordinal,
                            sync.position(),
                            subtitle_source_generation,
                        );
                    }
                }
                Ok(Command::SetAbLoop(range)) => {
                    // A backwards range is meaningless; normalise by swapping.
                    ab_loop = range.map(|(a, b)| if a <= b { (a, b) } else { (b, a) });
                    if let Some((a, b)) = ab_loop {
                        crate::utils::logger::info(&format!(
                            "A-B loop set: {} - {}",
                            format_clock(a),
                            format_clock(b)
                        ));
                        // If the playhead is already outside the window, jump to
                        // its start so the loop is heard from the beginning.
                        let pos = sync.position();
                        if pos < a || pos >= b {
                            let _ = media.seek(a);
                            media.set_audio_suppressed(!playing);
                            pending_video = None;
                            hide_before = Some(a);
                            if let Some(buf) = audio.as_ref() {
                                buf.clear();
                                buf.set_eof(false);
                                buf.set_paused(!playing);
                            }
                            sync.reset_clock(a);
                            subtitle_timeline.fetch_add(1, Ordering::AcqRel);
                            sync.set_ended(false);
                            ended.store(false, Ordering::Relaxed);
                            audio_eof = !media.has_audio();
                            video_eof = !has_video;
                            if let Some(ord) = active_sub {
                                spawn_backfill(&subs, &info, ord, a, subtitle_source_generation);
                            }
                        }
                    } else {
                        crate::utils::logger::info("A-B loop cleared");
                    }
                }
                Ok(Command::SetFpsLimit(limit)) => {
                    fps_cap = (limit > 0)
                        .then(|| Duration::from_secs_f64(1.0 / f64::from(limit.min(360))));
                    // A new cap starts from a clean slate: the next picture is
                    // due immediately instead of inheriting the old interval.
                    last_shown_at = None;
                }
                Ok(Command::SetDeinterlace(on)) => media.set_deinterlace(on),
                Ok(Command::SetNormalize(on)) => {
                    if let Err(error) = media.set_normalize(on) {
                        crate::utils::logger::warn(&format!("audio normalizer: {error}"));
                    }
                }
                Ok(Command::SetEqualizer(preset)) => {
                    if let Err(error) = media.set_equalizer(preset) {
                        crate::utils::logger::warn(&format!("audio equalizer: {error}"));
                    }
                }
                Ok(Command::SetNightMode(on)) => {
                    if let Err(error) = media.set_night_mode(on) {
                        crate::utils::logger::warn(&format!("audio night mode: {error}"));
                    }
                }
                Ok(Command::SetChannelMode(mode)) => media.set_channel_mode(mode),
                Ok(Command::SetNetworkOptions(options)) => {
                    network_options = options;
                    media.configure_network(options);
                }
                Ok(Command::SetWaker(proxy)) => waker = Some(proxy),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }

        // A protocol error is a recoverable network failure, never a playlist
        // end. The UI owns the bounded retry timer and restores this clock.
        if let Some(error) = media.network_error() {
            sync.hold_at(sync.position());
            sync.set_ended(false);
            ended.store(false, Ordering::Release);
            if let Some(audio) = audio.as_ref() {
                audio.set_paused(true);
            }
            *network_status.lock().unwrap() = NetworkStatus::Failed(error);
            return;
        }
        if let Some((buffered_seconds, primed)) = media.network_buffer() {
            if buffering && !primed {
                sync.hold_at(sync.position());
                if let Some(audio) = audio.as_ref() {
                    audio.set_paused(true);
                }
                *network_status.lock().unwrap() = NetworkStatus::Buffering {
                    buffered_seconds,
                    target_seconds: network_options.buffer_seconds,
                };
                std::thread::sleep(Duration::from_millis(4));
                continue;
            }
            if buffering {
                buffering = false;
                if resync.is_none() {
                    sync.release_hold();
                }
                if let Some(audio) = audio.as_ref() {
                    audio.set_paused(!playing || resync.is_some());
                }
            }
            *network_status.lock().unwrap() = NetworkStatus::Playing { buffered_seconds };
        }

        // Subtitle packets become cues as they arrive; the UI keeps them and
        // only needs them just before they are shown.
        while let Some(mut event) = media.next_subtitle_event() {
            event.generation = subtitle_source_generation;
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
                    if !emit(&out, &sync, waker.as_ref(), frame) {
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
                media.discard_audio_before_video_refresh(hide);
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
                        // Nothing is playing, so a pending resync has nothing to
                        // wait for; drop it instead of leaving audio paused.
                        resync = None;
                        // Picture and clock must agree: the frame shown can be
                        // up to one GOP past the requested target.
                        let pts = frame.pts;
                        if let Some(pts) = pts {
                            sync.reset_clock(pts);
                        }
                        if !emit(&out, &sync, waker.as_ref(), frame) {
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
        let pos = sync.video_position();
        let duration = sync.duration();
        // A-B repeat: once the clock passes the end of the window, jump back to
        // its start. Done here (not only in the UI) so it also holds while the
        // UI thread is busy and for keyboard-driven playback.
        if let Some((a, b)) = ab_loop {
            if playing && pos >= b {
                crate::utils::logger::info(&format!("{} (A-B loop)", frame_line(Some(b), fps)));
                let _ = media.seek(a);
                pending_video = None;
                hide_before = Some(a);
                if let Some(buf) = audio.as_ref() {
                    buf.clear();
                    buf.set_eof(false);
                }
                sync.reset_clock(a);
                subtitle_timeline.fetch_add(1, Ordering::AcqRel);
                sync.set_ended(false);
                ended.store(false, Ordering::Relaxed);
                audio_eof = !media.has_audio();
                video_eof = !has_video;
                if let Some(ord) = active_sub {
                    spawn_backfill(&subs, &info, ord, a, subtitle_source_generation);
                }
                continue;
            }
        }
        // The container duration is an estimate. Keep playing until both
        // decoders and the device queue are drained, then hold the final
        // picture through its display interval.
        if video_eof
            && audio_eof
            && audio.as_ref().is_none_or(|buf| buf.buffered() == 0)
            && (pos >= duration || (!has_video && media.has_audio()))
        {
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
                    a.set_paused(false);
                }
                sync.reset_clock(Duration::ZERO);
                subtitle_timeline.fetch_add(1, Ordering::AcqRel);
                sync.set_ended(false);
                ended.store(false, Ordering::Relaxed);
                audio_eof = !media.has_audio();
                video_eof = !has_video;
                pending_video = None;
                hide_before = None;
                if let Some(ord) = active_sub {
                    spawn_backfill(
                        &subs,
                        &info,
                        ord,
                        Duration::ZERO,
                        subtitle_source_generation,
                    );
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
                a.set_paused(true);
            }
            continue;
        }

        // ---- audio: keep ~300ms queued ----
        if let Some(buf) = audio.as_ref() {
            // Sized from the device's own rate and channels, not from constants:
            // a 44.1 kHz mono device queues less, a 96 kHz 5.1 device more.
            let target = buf.target_samples();
            let mut guard = 0;
            while !audio_eof && buf.buffered() < target && guard < 64 {
                guard += 1;
                match media.next_audio_block() {
                    Some(block) => {
                        // Same pre-roll problem as video: samples that start
                        // before the seek target must not reach the device.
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
                // The first post-seek picture is ready: let the sound card run
                // and the media clock with it, so both start at the target.
                if resync.take().is_some() && playing {
                    if let Some(a) = audio.as_ref() {
                        a.set_paused(false);
                    }
                }
                // The clock may run again now that the target is on screen.
                sync.release_hold();
            }
            // The decoder hands back an empty picture for the pre-roll it did
            // not convert; it carries only a timestamp.
            if frame.data.is_empty() {
                pending_video = None;
                continue;
            }
            let due = pts <= pos + Duration::from_millis(8);
            if due {
                if video_frame_is_late(pts, pos, frame_dur) {
                    pending_video = None;
                    continue;
                }
                // The cap is wall-clock based: at 2x speed a 30 fps lock still
                // shows at most 30 pictures per real second.
                if playing {
                    let now = Instant::now();
                    if fps_lock_holds(fps_cap, last_shown_at, now) {
                        pending_video = None;
                        continue;
                    }
                    if fps_cap.is_some() {
                        last_shown_at = Some(now);
                    }
                }
                let frame = pending_video.take().unwrap();
                if !emit(&out, &sync, waker.as_ref(), frame) {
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
        if media.network_starved()
            && pending_video.is_none()
            && audio.as_ref().is_none_or(|audio| audio.buffered() == 0)
        {
            buffering = true;
            sync.hold_at(sync.position());
        }
        // A seek whose target never arrives (into the last GOP, a broken
        // timestamp) must not leave the sound card paused forever.
        if let Some((_, started_at)) = resync {
            if started_at.elapsed() > Duration::from_secs(2) {
                resync = None;
                sync.release_hold();
                if playing {
                    if let Some(a) = audio.as_ref() {
                        a.set_paused(false);
                    }
                }
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    struct TestVideo(PathBuf);

    impl TestVideo {
        fn new() -> Self {
            let time = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "mh3-video-player-session-{}-{time}.y4m",
                std::process::id()
            ));
            let mut data = b"YUV4MPEG2 W2 H2 F1:1 Ip A1:1 C420\n".to_vec();
            for _ in 0..4 {
                data.extend_from_slice(b"FRAME\n");
                data.extend_from_slice(&[16, 16, 16, 16, 128, 128]);
            }
            std::fs::write(&path, data).expect("write Y4M fixture");
            Self(path)
        }
    }

    impl Drop for TestVideo {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn subtitle_source_changes_reject_inflight_old_events() {
        let mut player = test_player(false, Instant::now());
        let (tx, rx) = mpsc::channel();
        player.subs = Some(rx);
        let cue = |generation, timeline, text: &str| SubtitleEvent {
            generation,
            timeline,
            start: Duration::ZERO,
            end: Duration::from_secs(2),
            text: text.to_string(),
            image: None,
        };
        tx.send(cue(0, 0, "old queued")).unwrap();
        player.set_subtitle_track(Some(1));
        let source = player.subtitle_source_generation;
        let timeline = player.subtitle_generation();
        tx.send(cue(0, 0, "old backfill")).unwrap();
        tx.send(cue(source, timeline, "new track")).unwrap();
        let events = player.drain_subtitles();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].text, "new track");

        let image = Arc::new(crate::player::decoder::SubtitleImage {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            video_width: 1,
            video_height: 1,
            rgba: vec![255; 4],
        });
        let mut old_bitmap = cue(source, timeline, "");
        old_bitmap.image = Some(image.clone());
        tx.send(old_bitmap).unwrap();
        player.subtitle_timeline.fetch_add(1, Ordering::AcqRel);
        let mut new_bitmap = cue(source, player.subtitle_generation(), "");
        new_bitmap.image = Some(image);
        tx.send(new_bitmap).unwrap();
        let events = player.drain_subtitles();
        assert_eq!(
            events.len(),
            1,
            "bitmap results from before a seek are stale"
        );
        assert_eq!(events[0].timeline, player.subtitle_generation());

        player.set_subtitle_track(None);
        tx.send(cue(source, timeline, "late disabled track"))
            .unwrap();
        assert!(player.drain_subtitles().is_empty());
    }

    #[test]
    fn paused_seeks_publish_a_new_subtitle_timeline() -> Result<()> {
        let video = TestVideo::new();
        let mut player = test_player(false, Instant::now());
        player.open_from(
            video.0.clone(),
            PlaybackStart {
                position: Duration::from_secs(2),
                playing: false,
                audio_track: 0,
                subtitle_track: None,
                ab_loop: None,
            },
        )?;
        let until = Instant::now() + Duration::from_secs(2);
        // The initial restore seek is itself a revision. Wait for it before
        // testing a separate paused backward seek.
        while player.subtitle_generation() < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        let before = player.subtitle_generation();
        player.seek(Duration::from_secs(1));
        while player.subtitle_generation() == before && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(player.subtitle_generation() > before);
        assert!(!player.sync.is_playing());
        assert_eq!(player.sync.position(), Duration::from_secs(1));
        Ok(())
    }

    #[test]
    fn reopening_a_session_preserves_pause_position_and_preferences() -> Result<()> {
        let video = TestVideo::new();
        let mut player = test_player(false, Instant::now());
        player.set_hardware_decoding(false);
        player.set_speed(1.5);
        player.set_muted(true);
        player.set_volume(0.35);
        player.sync.set_looping(true);
        let range = (Duration::from_secs(1), Duration::from_secs(3));
        player.open_from(
            video.0.clone(),
            PlaybackStart {
                position: Duration::from_secs(2),
                playing: false,
                audio_track: 0,
                subtitle_track: None,
                ab_loop: Some(range),
            },
        )?;
        assert!(!player.sync.is_playing());
        assert_eq!(player.sync.position(), Duration::from_secs(2));
        assert_eq!(player.sync.speed(), 1.5);
        assert!(player.sync.is_looping());
        assert!(player.muted());
        assert_eq!(player.volume(), 0.35);
        assert_eq!(player.ab_loop, Some(range));

        // A failed reopen must leave the previous worker and session intact.
        assert!(player.open(video.0.with_extension("missing")).is_err());
        assert!(player.thread.is_some());
        assert!(!player.sync.is_playing());
        assert_eq!(player.info().unwrap().path, video.0.to_string_lossy());
        Ok(())
    }

    /// A seek must not leave the clock or the sound card behind: open a real
    /// file, play, jump to a target, then check the clock reaches it quickly
    /// and keeps moving afterwards.
    /// `cargo test --release -- --ignored --nocapture seek_resumes`
    #[test]
    #[ignore = "manual: opens a real file and the sound card"]
    fn seek_resumes_the_clock_and_audio() -> Result<()> {
        let file =
            std::env::var("MH3_SEEK_FILE").unwrap_or_else(|_| "test_media/sample.mkv".to_string());
        let mut player = Player::new();
        player.open(PathBuf::from(&file))?;
        std::thread::sleep(Duration::from_millis(600));

        let target = Duration::from_millis(1_000);
        // Let playback settle, then jump and watch the published picture, not
        // just the clock: the clock is reset the instant the seek arrives.
        while player.sync().position() < Duration::from_millis(300) {
            player.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
        player.sync().set_frame_pts(None);
        let started = Instant::now();
        player.seek(target);
        let mut landed = None;
        while started.elapsed() < Duration::from_secs(2) {
            player.poll();
            if player.sync().frame_pts().is_some_and(|pts| pts >= target) {
                landed = Some(started.elapsed());
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let landed = landed.expect("no picture at the seek target was published");
        let after_landing = player.sync().position();
        let resume_started = Instant::now();
        while resume_started.elapsed() < Duration::from_millis(500) {
            player.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
        let advanced = player.sync().position() - after_landing;
        player.stop();
        println!(
            "seek {:?} landed in {:?}, then advanced {:?} in 500 ms",
            target, landed, advanced
        );
        assert!(
            landed < Duration::from_millis(800),
            "seek took {landed:?} to land"
        );
        assert!(
            advanced > Duration::from_millis(250),
            "playback stalled after the seek: only {advanced:?} in 500 ms"
        );
        Ok(())
    }

    fn test_player(audio_clock_driven: bool, now: Instant) -> Player {
        let (commands, _) = mpsc::channel();
        let sync = Arc::new(Sync::new(48_000));
        sync.set_playing(true);
        sync.set_audio_clock_driven(audio_clock_driven);
        Player {
            sync,
            info: Arc::new(Mutex::new(None)),
            frames: None,
            subs: None,
            pending_subs: Vec::new(),
            commands,
            thread: None,
            audio: None,
            audio_device: None,
            subtitle_track: None,
            ab_loop: None,
            ended: Arc::new(AtomicBool::new(false)),
            last_frame: None,
            volume: 0.8,
            muted: false,
            speed_setting: 1.0,
            fps_limit: 0,
            deinterlace: false,
            normalize: false,
            equalizer: Equalizer::Flat,
            night_mode: false,
            channel_mode: ChannelMode::Stereo,
            hardware_decoding: true,
            path: None,
            sub_tx: None,
            bitmap_stop: None,
            subtitle_source_generation: 0,
            subtitle_timeline: Arc::new(AtomicU64::new(0)),
            waker: None,
            playlist: Vec::new(),
            last_tick: now,
            audio_clock_driven,
            last_watchdog_samples: 0,
            last_watchdog_tick: now,
            network_options: NetworkOptions::default(),
            network_status: Arc::new(Mutex::new(NetworkStatus::Idle)),
            network_control: None,
            opening: None,
            retry: None,
            reconnect_attempts: 0,
            network_stable_since: None,
            opened_path: None,
        }
    }

    #[test]
    fn remote_open_is_async_and_stop_rejects_late_results() -> Result<()> {
        use crate::player::network::tests::{wait_until, TestServer};
        let server = TestServer::new(None);
        let mut player = test_player(false, Instant::now());
        let started = Instant::now();
        player.open(PathBuf::from(&server.url))?;
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(player.is_opening());
        wait_until(|| server.connected.load(Ordering::Acquire));
        let control = player.network_control.as_ref().unwrap().clone();
        player.seek(Duration::from_secs(3));
        player.seek_relative(-1.0);
        player.pause();
        assert_eq!(player.sync.position(), Duration::from_secs(2));
        assert!(
            !control.interrupted(),
            "a seek must not cancel a pending open"
        );
        assert!(
            !player
                .opening
                .as_ref()
                .unwrap()
                .start
                .lock()
                .unwrap()
                .playing
        );
        player.stop();
        assert!(control.cancelled());
        for _ in 0..20 {
            player.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!player.is_opening());
        assert!(player.info().is_none());
        assert!(player.take_opened_path().is_none());
        assert!(!player.sync.ended());
        assert_eq!(player.network_status(), NetworkStatus::Idle);
        Ok(())
    }

    #[test]
    fn remote_retry_is_bounded_and_preserves_session_edits() {
        let mut player = test_player(false, Instant::now());
        let path = PathBuf::from("http://127.0.0.1:1/video.y4m");
        let mut start = PlaybackStart {
            position: Duration::from_secs(2),
            playing: false,
            audio_track: 1,
            subtitle_track: Some(2),
            ab_loop: None,
        };
        player.path = Some(path.clone());
        for attempt in 1..=MAX_RECONNECT_ATTEMPTS {
            player.schedule_reconnect("disconnected".into(), path.clone(), start, false);
            assert_eq!(player.reconnect_attempts, attempt);
            assert!(!player.sync.ended());
            assert!(!player.ended.load(Ordering::Acquire));
            player.seek_relative(1.0);
            player.set_audio_track(3);
            player.set_subtitle_track(None);
            player.set_ab_loop(Some((Duration::from_secs(1), Duration::from_secs(4))));
            start = player.retry.as_ref().unwrap().start.lock().unwrap().clone();
            assert!(!start.playing);
            assert_eq!(start.audio_track, 3);
            assert_eq!(start.subtitle_track, None);
            assert!(start.ab_loop.is_some());
        }
        assert_eq!(start.position, Duration::from_secs(8));
        player.schedule_reconnect("still disconnected".into(), path, start, false);
        assert!(player.retry.is_none());
        assert!(!player.is_opening());
        assert!(matches!(player.network_status(), NetworkStatus::Failed(_)));
        assert!(!player.sync.ended());
        assert!(!player.sync.is_playing());
    }

    #[test]
    fn localhost_remote_restore_preserves_pause_seek_and_initial_open_event() -> Result<()> {
        use crate::player::network::tests::{test_video, wait_until, TestServer};
        let server = TestServer::new(Some(test_video(200, 25)));
        let mut player = test_player(false, Instant::now());
        player.set_hardware_decoding(false);
        let path = PathBuf::from(&server.url);
        player.open(path.clone())?;
        player.seek(Duration::from_secs(2));
        player.pause();
        wait_until(|| {
            player.poll();
            !player.is_opening()
        });
        assert!(player.info().is_some(), "{:?}", player.network_status());
        assert!(!player.sync.is_playing());
        assert_eq!(player.sync.position(), Duration::from_secs(2));
        assert_eq!(player.take_opened_path(), Some(path.clone()));
        assert!(player.take_opened_path().is_none());
        let start = PlaybackStart {
            position: Duration::from_secs(3),
            playing: false,
            audio_track: 0,
            subtitle_track: None,
            ab_loop: None,
        };
        player.start_remote_open(path, start, false);
        wait_until(|| {
            player.poll();
            !player.is_opening()
        });
        assert!(player.info().is_some(), "{:?}", player.network_status());
        assert_eq!(player.sync.position(), Duration::from_secs(3));
        assert!(!player.sync.is_playing());
        assert!(
            player.take_opened_path().is_none(),
            "reconnection is not a new user open"
        );
        assert!(!player.sync.ended());
        Ok(())
    }

    #[test]
    fn watchdog_recovers_audio_without_counting_wall_time_twice() {
        let start = Instant::now();
        let mut player = test_player(true, start);
        player.sync.reset_clock(Duration::from_secs(30));
        player.sync.set_audio_delay(250);
        player.update_clock(
            start + Duration::from_millis(500),
            Duration::from_millis(500),
        );
        assert!(!player.sync.is_audio_clock_driven());
        assert_eq!(player.sync.position(), Duration::from_millis(29_750));
        player.update_clock(
            start + Duration::from_millis(600),
            Duration::from_millis(100),
        );
        player.sync.add_played_samples(4_800 * 2);
        player.update_clock(
            start + Duration::from_millis(700),
            Duration::from_millis(100),
        );
        assert!(player.sync.is_audio_clock_driven());
        assert_eq!(player.sync.position(), Duration::from_millis(29_850));
        player.sync.add_played_samples(4_800 * 2);
        player.update_clock(
            start + Duration::from_millis(800),
            Duration::from_millis(100),
        );
        assert_eq!(player.sync.position(), Duration::from_millis(29_950));
    }

    #[test]
    fn audio_delay_does_not_look_like_a_stalled_device() {
        let start = Instant::now();
        let mut player = test_player(true, start);
        player.sync.set_audio_delay(2_000);
        for step in 1..=20 {
            player.sync.add_played_samples(4_800 * 2);
            player.update_clock(
                start + Duration::from_millis(step * 100),
                Duration::from_millis(100),
            );
            assert!(player.sync.is_audio_clock_driven());
        }
    }

    #[test]
    fn pause_resets_the_watchdog_and_silent_files_use_the_selected_speed() {
        let start = Instant::now();
        let mut player = test_player(true, start);
        player.sync.set_playing(false);
        player.update_clock(start + Duration::from_secs(10), Duration::from_secs(10));
        player.sync.set_playing(true);
        player.update_clock(
            start + Duration::from_millis(10_100),
            Duration::from_millis(100),
        );
        assert!(player.sync.is_audio_clock_driven());
        player.audio_clock_driven = false;
        player.sync.set_speed(0.5);
        player.update_clock(
            start + Duration::from_millis(10_200),
            Duration::from_millis(100),
        );
        assert_eq!(player.sync.position(), Duration::from_millis(50));
    }

    #[test]
    fn reaching_timeline_end_does_not_end_playback_before_the_decoder() {
        let mut player = test_player(false, Instant::now());
        let duration = Duration::from_secs(1);
        player.sync.set_duration(duration);
        player.sync.reset_clock(duration);

        player.poll();

        assert_eq!(player.sync.position(), duration);
        assert!(!player.sync.ended());
    }

    #[test]
    fn fps_lock_drops_frames_that_arrive_inside_the_cap() {
        let start = Instant::now();
        let cap = Some(Duration::from_millis(16));
        assert!(!fps_lock_holds(cap, None, start));
        assert!(fps_lock_holds(
            cap,
            Some(start),
            start + Duration::from_millis(10)
        ));
        assert!(!fps_lock_holds(
            cap,
            Some(start),
            start + Duration::from_millis(20)
        ));
        assert!(!fps_lock_holds(None, Some(start), start));
    }

    #[test]
    fn late_frames_are_dropped_but_current_and_early_frames_are_kept() {
        let frame_duration = Duration::from_millis(40);
        let position = Duration::from_secs(10);
        assert!(video_frame_is_late(
            position - Duration::from_millis(80),
            position,
            frame_duration
        ));
        assert!(!video_frame_is_late(
            position - frame_duration,
            position,
            frame_duration
        ));
        assert!(!video_frame_is_late(position, position, frame_duration));
        assert!(!video_frame_is_late(
            position + frame_duration,
            position,
            frame_duration
        ));
    }

    #[test]
    fn high_speed_backlog_skips_stale_frames_without_fixed_ratio_drops() {
        let frame_duration = Duration::from_millis(40);
        for speed in [1.25, 2.0, 3.0] {
            let position = Duration::from_secs_f64(speed);
            let stale = (0..100)
                .map(|i| Duration::from_millis(i * 40))
                .filter(|pts| video_frame_is_late(*pts, position, frame_duration))
                .count();
            assert!(stale > 0);
            assert!(!video_frame_is_late(position, position, frame_duration));
        }
    }
}
