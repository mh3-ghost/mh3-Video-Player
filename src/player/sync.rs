//! Playback state shared with the audio callback and the UI.
//!
//! The wall clock is derived from what the *audio device* has actually played,
//! which is the only clock a video player should trust: video frames are then
//! scheduled against it, so picture and sound cannot drift apart.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};

use std::time::Duration;

use crate::player::decoder::AUDIO_CHANNELS;

/// Snapshot of the player state, cheap to copy into the UI each frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct SyncState {
    pub position: Duration,
    pub duration: Duration,
    pub playing: bool,
    pub buffering: bool,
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
    ended: AtomicBool,
    /// Set while the UI asked to seek; the player thread applies it.
    seek_us: AtomicI64,
    buffering: AtomicBool,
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
            ended: AtomicBool::new(false),
            seek_us: AtomicI64::new(-1),
            buffering: AtomicBool::new(false),
        }
    }

    pub fn set_sample_rate(&self, rate: u32) {
        self.sample_rate.store(rate as u64, Ordering::Relaxed);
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
        let frames = samples / AUDIO_CHANNELS as u64;
        let elapsed_us = frames.saturating_mul(1_000_000) / rate;
        let pos = anchor.saturating_add(elapsed_us);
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
        let next = if duration > 0 { next.min(duration) } else { next };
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

    pub fn set_buffering(&self, buffering: bool) {
        self.buffering.store(buffering, Ordering::Relaxed);
    }

    pub fn is_buffering(&self) -> bool {
        self.buffering.load(Ordering::Relaxed)
    }

    pub fn set_speed(&self, speed: f32) {
        self.speed
            .store((speed.clamp(0.1, 4.0) * 1000.0) as u64, Ordering::Relaxed);
    }

    pub fn speed(&self) -> f32 {
        self.speed.load(Ordering::Relaxed) as f32 / 1000.0
    }

    /// Ask the player thread to jump to `target`.
    pub fn request_seek(&self, target: Duration) {
        self.seek_us
            .store(target.as_micros() as i64, Ordering::Relaxed);
    }

    pub fn take_seek(&self) -> Option<Duration> {
        let v = self.seek_us.swap(-1, Ordering::Relaxed);
        if v < 0 {
            None
        } else {
            Some(Duration::from_micros(v as u64))
        }
    }

    pub fn snapshot(&self) -> SyncState {
        SyncState {
            position: self.position(),
            duration: self.duration(),
            playing: self.is_playing(),
            buffering: self.is_buffering(),
            ended: self.ended(),
        }
    }
}

pub type SharedSync = std::sync::Arc<Sync>;
