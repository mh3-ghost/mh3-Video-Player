//! Playback state shared with the audio callback and the UI.
//!
//! The wall clock is derived from what the *audio device* has actually played,
//! which is the only clock a video player should trust: video frames are then
//! scheduled against it, so picture and sound cannot drift apart.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use std::time::Duration;

/// Output channels the audio clock counts in. Kept in sync with the device by
/// `set_channels`; every other place that converts samples to frames uses this.
pub static CLOCK_CHANNELS: AtomicU64 = AtomicU64::new(2);

/// Snapshot of the player state, cheap to copy into the UI each frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct SyncState {
    pub position: Duration,
    pub duration: Duration,
    pub playing: bool,
    pub ended: bool,
}

/// Atomic playback/sync state.
pub struct Sync {
    playing: AtomicBool,
    /// Position the current playback run started from (µs).
    anchor_us: AtomicU64,
    /// Samples the device consumed since the last reset.
    played_samples: AtomicU64,
    sample_rate: AtomicU64,
    duration_us: AtomicU64,
    /// Playback rate in thousandths (1000 = normal speed).
    speed: AtomicU64,
    /// Restart the file when the end is reached.
    looping: AtomicBool,
    /// Timestamp of the picture on screen (µs); `u64::MAX` means "unknown".
    frame_pts_us: AtomicU64,
    /// Audio delay in microseconds (positive = audio later relative to video).
    audio_delay_us: AtomicU64,
    ended: AtomicBool,
}

impl Sync {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            playing: AtomicBool::new(false),
            anchor_us: AtomicU64::new(0),
            played_samples: AtomicU64::new(0),
            sample_rate: AtomicU64::new(sample_rate as u64),
            duration_us: AtomicU64::new(0),
            speed: AtomicU64::new(1000),
            looping: AtomicBool::new(false),
            frame_pts_us: AtomicU64::new(u64::MAX),
            audio_delay_us: AtomicU64::new(0),
            ended: AtomicBool::new(false),
        }
    }

    pub fn set_audio_delay(&self, delay_ms: i32) {
        // Store as i64 in u64 bits (two's complement) for simplicity.
        self.audio_delay_us
            .store((delay_ms as i64 * 1000) as u64, Ordering::Relaxed);
    }

    pub fn audio_delay_us(&self) -> i64 {
        self.audio_delay_us.load(Ordering::Relaxed) as i64
    }

    pub fn set_sample_rate(&self, rate: u32) {
        self.sample_rate.store(rate as u64, Ordering::Relaxed);
    }

    /// Channel count of the output stream. `position()` divides the played
    /// sample count by this to get whole frames; assuming stereo on a mono or
    /// 5.1 device made the clock run at the wrong rate.
    pub fn set_channels(&self, channels: u16) {
        CLOCK_CHANNELS.store(channels.max(1) as u64, Ordering::Relaxed);
    }

    pub fn channels(&self) -> u64 {
        CLOCK_CHANNELS.load(Ordering::Relaxed).max(1)
    }

    pub fn set_duration(&self, d: Duration) {
        self.duration_us
            .store(d.as_micros() as u64, Ordering::Relaxed);
    }

    pub fn duration(&self) -> Duration {
        Duration::from_micros(self.duration_us.load(Ordering::Relaxed))
    }

    /// Restart the clock at `position` (used after opening a file or seeking).
    pub fn reset_clock(&self, position: Duration) {
        self.anchor_us
            .store(position.as_micros() as u64, Ordering::Relaxed);
        self.played_samples.store(0, Ordering::Relaxed);
    }

    pub fn add_played_samples(&self, n: u64) {
        self.played_samples.fetch_add(n, Ordering::Relaxed);
    }

    /// Current playback position.
    pub fn position(&self) -> Duration {
        let anchor = self.anchor_us.load(Ordering::Relaxed);
        let samples = self.played_samples.load(Ordering::Relaxed);
        let rate = self.sample_rate.load(Ordering::Relaxed).max(1);
        let channels = self.channels();
        let frames = samples / channels;
        let elapsed_us = frames.saturating_mul(1_000_000) / rate;
        // The device consumes one second of samples per wall-clock second, but
        // at 2x that second of audio covers two seconds of media. Audio is
        // retimed by resampling (see `Media::set_speed`), so the media clock
        // must be scaled here as well.
        let speed = self.speed();
        let elapsed_us = if (speed - 1.0).abs() > f32::EPSILON {
            (elapsed_us as f64 * speed as f64) as u64
        } else {
            elapsed_us
        };
        let delay = self.audio_delay_us();
        let pos = if delay >= 0 {
            anchor.saturating_add(elapsed_us).saturating_sub(delay as u64)
        } else {
            anchor.saturating_add(elapsed_us).saturating_add((-delay) as u64)
        };
        let duration = self.duration_us.load(Ordering::Relaxed);
        if duration > 0 && pos > duration {
            Duration::from_micros(duration)
        } else {
            Duration::from_micros(pos)
        }
    }

    /// Advance the clock by wall time (used when the file has no audio track).
    pub fn advance(&self, delta: Duration) {
        let anchor = self.anchor_us.load(Ordering::Relaxed);
        let next = anchor.saturating_add(delta.as_micros() as u64);
        let duration = self.duration_us.load(Ordering::Relaxed);
        let next = if duration > 0 {
            next.min(duration)
        } else {
            next
        };
        self.anchor_us.store(next, Ordering::Relaxed);
    }

    pub fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Relaxed);
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    pub fn set_ended(&self, ended: bool) {
        self.ended.store(ended, Ordering::Relaxed);
    }

    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    pub fn set_looping(&self, looping: bool) {
        self.looping.store(looping, Ordering::Relaxed);
    }

    pub fn is_looping(&self) -> bool {
        self.looping.load(Ordering::Relaxed)
    }

    /// Record the timestamp of the picture handed to the renderer.
    pub fn set_frame_pts(&self, pts: Option<Duration>) {
        let value = pts.map(|p| p.as_micros() as u64).unwrap_or(u64::MAX);
        self.frame_pts_us.store(value, Ordering::Relaxed);
    }

    pub fn frame_pts(&self) -> Option<Duration> {
        match self.frame_pts_us.load(Ordering::Relaxed) {
            u64::MAX => None,
            us => Some(Duration::from_micros(us)),
        }
    }

    pub fn set_speed(&self, speed: f32) {
        self.speed
            .store((speed.clamp(0.1, 4.0) * 1000.0) as u64, Ordering::Relaxed);
    }

    pub fn speed(&self) -> f32 {
        self.speed.load(Ordering::Relaxed) as f32 / 1000.0
    }

    pub fn snapshot(&self) -> SyncState {
        SyncState {
            position: self.position(),
            duration: self.duration(),
            playing: self.is_playing(),
            ended: self.ended(),
        }
    }
}

pub type SharedSync = std::sync::Arc<Sync>;
