//! Playback state shared with the audio callback and the UI.
//!
//! The audio device normally drives the media clock. A temporary wall-clock
//! fallback uses the same atomic position, so only one source can advance it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use std::time::Duration;

const AUDIO_CLOCK: u64 = 1 << 63;
const CLOCK_TIME_MASK: u64 = AUDIO_CLOCK - 1;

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
    /// Media time in nanoseconds, with the high bit selecting the audio clock.
    clock_ns: AtomicU64,
    /// Monotonic callback activity, including samples during wall-clock fallback.
    played_samples: AtomicU64,
    sample_rate: AtomicU64,
    channels: AtomicU64,
    duration_us: AtomicU64,
    /// Playback rate in thousandths (1000 = normal speed).
    speed: AtomicU64,
    /// Restart the file when the end is reached.
    looping: AtomicBool,
    /// Timestamp of the picture on screen (µs); `u64::MAX` means "unknown".
    frame_pts_us: AtomicU64,
    /// Audio delay in microseconds (positive = audio later relative to video).
    audio_delay_us: AtomicU64,
    /// Media time is frozen while a seek decodes its way to the target, so the
    /// clock cannot run ahead of the pictures and make them look late.
    holding: AtomicBool,
    ended: AtomicBool,
}

impl Sync {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            playing: AtomicBool::new(false),
            clock_ns: AtomicU64::new(AUDIO_CLOCK),
            played_samples: AtomicU64::new(0),
            sample_rate: AtomicU64::new(sample_rate as u64),
            channels: AtomicU64::new(2),
            duration_us: AtomicU64::new(0),
            speed: AtomicU64::new(1000),
            looping: AtomicBool::new(false),
            frame_pts_us: AtomicU64::new(u64::MAX),
            audio_delay_us: AtomicU64::new(0),
            holding: AtomicBool::new(false),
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

    /// Channel count used to convert interleaved samples into media time.
    pub fn set_channels(&self, channels: u16) {
        self.channels
            .store(channels.max(1) as u64, Ordering::Relaxed);
    }

    pub fn channels(&self) -> u64 {
        self.channels.load(Ordering::Relaxed).max(1)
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
        let time = position.as_nanos().min(CLOCK_TIME_MASK as u128) as u64;
        let _ = self
            .clock_ns
            .try_update(Ordering::AcqRel, Ordering::Acquire, |clock| {
                Some((clock & AUDIO_CLOCK) | time)
            });
    }

    /// Freeze the media clock at `position` until a picture at that time is on
    /// screen. Used for the moment after a seek, when the decoder is still
    /// working through the keyframe's pre-roll.
    pub fn hold_at(&self, position: Duration) {
        self.reset_clock(position);
        self.holding.store(true, Ordering::Release);
    }

    /// Let the media clock run again.
    pub fn release_hold(&self) {
        self.holding.store(false, Ordering::Release);
    }

    pub fn is_holding(&self) -> bool {
        self.holding.load(Ordering::Acquire)
    }

    pub fn set_audio_clock_driven(&self, enabled: bool) {
        if enabled {
            self.clock_ns.fetch_or(AUDIO_CLOCK, Ordering::AcqRel);
        } else {
            self.clock_ns.fetch_and(CLOCK_TIME_MASK, Ordering::AcqRel);
        }
    }

    pub fn is_audio_clock_driven(&self) -> bool {
        self.clock_ns.load(Ordering::Acquire) & AUDIO_CLOCK != 0
    }

    pub fn played_samples(&self) -> u64 {
        self.played_samples.load(Ordering::Acquire)
    }

    pub fn add_played_samples(&self, n: u64) {
        if n == 0 {
            return;
        }
        // Samples consumed while the clock is held only count as activity.
        if self.is_holding() {
            self.played_samples.fetch_add(n, Ordering::Release);
            return;
        }
        let rate = self.sample_rate.load(Ordering::Relaxed).max(1) as u128;
        let speed = self.speed.load(Ordering::Relaxed) as u128;
        // The atempo filter emits fewer samples per media second as the rate
        // rises, so played output samples are converted back to media time by
        // multiplying by the rate. Applying it to the whole clock would scale
        // history too, so only the newly consumed samples are converted.
        let delta = (n as u128 * 1_000_000_000 * speed / (rate * self.channels() as u128 * 1000))
            .min(CLOCK_TIME_MASK as u128) as u64;
        let _ = self
            .clock_ns
            .try_update(Ordering::AcqRel, Ordering::Acquire, |clock| {
                if clock & AUDIO_CLOCK == 0 {
                    return None;
                }
                Some(
                    AUDIO_CLOCK
                        | (clock & CLOCK_TIME_MASK)
                            .saturating_add(delta)
                            .min(CLOCK_TIME_MASK),
                )
            });
        self.played_samples.fetch_add(n, Ordering::Release);
    }

    /// Unclamped time for scheduling pictures, including frames past the
    /// container's reported duration.
    pub fn video_position(&self) -> Duration {
        let time = Duration::from_nanos(self.clock_ns.load(Ordering::Acquire) & CLOCK_TIME_MASK);
        let delay = self.audio_delay_us();
        if delay >= 0 {
            time.saturating_sub(Duration::from_micros(delay as u64))
        } else {
            time.saturating_add(Duration::from_micros(delay.unsigned_abs()))
        }
    }

    /// Current playback position for the timeline and controls.
    pub fn position(&self) -> Duration {
        let pos = self.video_position();
        let duration = self.duration();
        if duration > Duration::ZERO {
            pos.min(duration)
        } else {
            pos
        }
    }

    /// Advance by speed-scaled wall time, only while the audio clock is inactive.
    pub fn advance(&self, delta: Duration) {
        let delta = delta.as_nanos().min(CLOCK_TIME_MASK as u128) as u64;
        let _ = self
            .clock_ns
            .try_update(Ordering::AcqRel, Ordering::Acquire, |clock| {
                if clock & AUDIO_CLOCK != 0 || self.is_holding() {
                    return None;
                }
                Some(clock.saturating_add(delta).min(CLOCK_TIME_MASK))
            });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_speed_preserves_position_and_scales_only_future_samples() {
        let sync = Sync::new(48_000);
        sync.add_played_samples(30 * 48_000 * 2);
        assert_eq!(sync.position(), Duration::from_secs(30));
        sync.set_speed(2.0);
        assert_eq!(sync.position(), Duration::from_secs(30));
        // At 2x the device plays half as many samples per media second, so one
        // second of output advances the clock by two media seconds.
        sync.add_played_samples(48_000 * 2);
        assert_eq!(sync.position(), Duration::from_secs(32));
        sync.set_speed(0.5);
        assert_eq!(sync.position(), Duration::from_secs(32));
        sync.add_played_samples(48_000 * 2);
        assert_eq!(sync.position(), Duration::from_millis(32_500));
    }

    #[test]
    fn audio_recovery_and_wall_time_never_advance_the_clock_together() {
        let sync = Sync::new(48_000);
        sync.add_played_samples(48_000 * 2);
        sync.set_audio_clock_driven(false);
        sync.advance(Duration::from_millis(100));
        sync.add_played_samples(4_800 * 2);
        assert_eq!(sync.played_samples(), 105_600);
        assert_eq!(sync.position(), Duration::from_millis(1_100));
        sync.set_audio_clock_driven(true);
        sync.advance(Duration::from_millis(100));
        sync.add_played_samples(4_800 * 2);
        assert_eq!(sync.position(), Duration::from_millis(1_200));
    }

    #[test]
    fn source_switches_and_speed_changes_preserve_audio_delay() {
        let sync = Sync::new(48_000);
        sync.reset_clock(Duration::from_secs(30));
        sync.set_audio_delay(250);
        sync.set_speed(2.0);
        sync.set_audio_clock_driven(false);
        assert_eq!(sync.position(), Duration::from_millis(29_750));
        sync.set_audio_clock_driven(true);
        sync.add_played_samples(4_800 * 2);
        assert_eq!(sync.position(), Duration::from_millis(29_950));
        sync.set_audio_delay(-250);
        assert_eq!(sync.position(), Duration::from_millis(30_450));
    }

    #[test]
    fn output_channel_counts_are_independent_between_clocks() {
        for channels in [1, 2, 6] {
            let sync = Sync::new(48_000);
            sync.set_channels(channels);
            let other = Sync::new(44_100);
            other.set_channels(8);
            sync.add_played_samples(48_000 * channels as u64);
            assert_eq!(sync.position(), Duration::from_secs(1));
        }
    }

    #[test]
    fn seek_keeps_the_selected_source_and_caps_the_visible_position() {
        let sync = Sync::new(48_000);
        sync.set_duration(Duration::from_secs(10));
        sync.set_audio_clock_driven(false);
        sync.reset_clock(Duration::from_secs(9));
        sync.advance(Duration::from_secs(2));
        assert!(!sync.is_audio_clock_driven());
        assert_eq!(sync.video_position(), Duration::from_secs(11));
        assert_eq!(sync.position(), Duration::from_secs(10));
        sync.reset_clock(Duration::from_secs(2));
        assert_eq!(sync.position(), Duration::from_secs(2));
    }
}
