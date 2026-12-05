//! Audio output through `cpal`, fed by a lock-free ring of interleaved stereo
//! `f32`.
//!
//! The callback runs on the sound card's realtime thread, so it never waits on
//! a lock: `Ring` is a single-producer/single-consumer buffer built on atomics.
//! Volume, mute and the read cursor are atomic. A short `try_lock` guards clock
//! accounting and rate/seek queue updates; if it is busy, the callback emits
//! silence rather than waiting on a control operation.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::player::decoder::AUDIO_RATE;
use crate::player::ring::Ring;
use crate::player::sync::Sync;

/// Number of recent output peaks kept for the control-bar waveform.
pub const WAVE_BINS: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputDevice {
    pub id: String,
    pub name: String,
}

/// Shared buffer between the decoder thread and the audio callback.
pub struct AudioBuffer {
    ring: Ring,
    /// Set once the decoder has fed everything it has.
    eof: AtomicBool,
    /// Set while playback is paused. The callback emits silence and leaves the
    /// ring alone, so resuming is instant instead of waiting for a refill.
    paused: AtomicBool,
    /// Volume in thousandths (0..=1000) so it can live in an atomic.
    volume: AtomicU32,
    muted: AtomicBool,
    /// Recent output peaks, one per callback, exposed to the UI as a waveform.
    wave: [AtomicU32; WAVE_BINS],
    /// Next slot in `wave`, wrapping at [`WAVE_BINS`].
    wave_write: AtomicUsize,
    /// Output format, needed to turn a byte budget into a sample count.
    sample_rate: u32,
    channels: u16,
    /// Sync clock to update with played samples (for A/V sync).
    sync: Mutex<Option<Arc<Sync>>>,
}

impl AudioBuffer {
    /// Build a buffer sized for the device's rate/channels. Two seconds of
    /// headroom keeps a short decode stall from turning into a dropout.
    pub fn with_rate(rate: u32, channels: u16) -> Arc<Self> {
        let capacity = rate as usize * channels.max(1) as usize * 2;
        Arc::new(Self {
            ring: Ring::new_aligned(capacity, channels.max(1) as usize),
            eof: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            volume: AtomicU32::new(800),
            muted: AtomicBool::new(false),
            wave: std::array::from_fn(|_| AtomicU32::new(0)),
            wave_write: AtomicUsize::new(0),
            sample_rate: rate,
            channels: channels.max(1),
            sync: Mutex::new(None),
        })
    }

    pub fn set_sync(&self, sync: Arc<Sync>) {
        *self.sync.lock().unwrap() = Some(sync);
    }

    /// Exclude a device read while replacing queued audio and its clock epoch.
    pub fn with_clock_update<T>(&self, update: impl FnOnce() -> T) -> T {
        let _guard = self.sync.lock().unwrap();
        update()
    }

    pub fn push(&self, samples: &[f32]) {
        self.ring.push(samples);
    }

    pub fn clear(&self) {
        self.ring.clear();
        self.eof.store(false, Ordering::Relaxed);
        for level in &self.wave {
            level.store(0, Ordering::Relaxed);
        }
        self.wave_write.store(0, Ordering::Relaxed);
    }

    pub fn set_eof(&self, value: bool) {
        self.eof.store(value, Ordering::Relaxed);
    }

    /// True once the decoder has run out of audio for this file. The UI uses
    /// it to show "buffering" instead of "silent file" when the ring runs dry
    /// before EOF.
    #[allow(dead_code)]
    pub fn at_eof(&self) -> bool {
        self.eof.load(Ordering::Relaxed)
    }

    /// Stop (or resume) feeding the sound card without throwing the queued
    /// samples away.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Samples waiting in the ring (interleaved, so divide by channels for
    /// frames).
    pub fn buffered(&self) -> usize {
        self.ring.len()
    }

    /// How many interleaved samples are worth keeping queued: 300 ms, which is
    /// long enough to ride out a decode hiccup and short enough that a seek
    /// does not replay stale audio.
    pub fn target_samples(&self) -> usize {
        self.sample_rate as usize * self.channels as usize * 300 / 1000
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume
            .store((volume.clamp(0.0, 3.0) * 1000.0) as u32, Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        self.volume.load(Ordering::Relaxed) as f32 / 1000.0
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// The last [`WAVE_BINS`] output peaks (0..=1), oldest first, suitable for
    /// drawing a scrolling waveform.
    pub fn waveform(&self) -> [f32; WAVE_BINS] {
        let write = self.wave_write.load(Ordering::Acquire);
        std::array::from_fn(|offset| {
            let bits = self.wave[(write + offset) % WAVE_BINS].load(Ordering::Relaxed);
            f32::from_bits(bits).clamp(0.0, 1.0)
        })
    }

    /// Remember one callback's peak. Single producer, so the cursor can be
    /// advanced without a read-modify-write loop.
    fn record_level(&self, level: f32) {
        let write = self.wave_write.load(Ordering::Relaxed);
        self.wave[write % WAVE_BINS].store(level.to_bits(), Ordering::Relaxed);
        self.wave_write
            .store(write.wrapping_add(1), Ordering::Release);
    }

    /// Fill `out` from the ring. Silence when empty or paused.
    ///
    /// Runs on the realtime audio thread: no locks, no allocation.
    fn fill(&self, out: &mut [f32]) {
        // A rate change replaces the queue and clock together. Never consume
        // old samples and then account for them using the new playback rate.
        let Ok(guard) = self.sync.try_lock() else {
            out.fill(0.0);
            self.record_level(0.0);
            return;
        };
        // Paused: emit silence *without* consuming the ring, so the picture and
        // the sound stop together and resuming picks the queue up where it was.
        if self.is_paused() {
            out.fill(0.0);
            self.record_level(0.0);
            return;
        }
        let gain = if self.is_muted() { 0.0 } else { self.volume() };
        let written = self.ring.pop_into(out);
        apply_gain(out, gain);
        let peak = out
            .iter()
            .map(|sample| sample.abs())
            .fold(0.0_f32, f32::max)
            .clamp(0.0, 1.0);
        self.record_level(peak);
        if let Some(sync) = guard.as_ref() {
            sync.add_played_samples(written as u64);
        }
    }
}

/// Apply the output gain. Above unity a soft clip rounds the boosted peaks off
/// instead of letting them hard-clip at the device.
fn apply_gain(samples: &mut [f32], gain: f32) {
    if gain == 1.0 {
        return;
    }
    for sample in samples.iter_mut() {
        let value = *sample * gain;
        *sample = if gain > 1.0 { value.tanh() } else { value };
    }
}

/// Keeps the cpal stream alive. Dropping it stops audio.
pub struct AudioOutput {
    _stream: cpal::Stream,
    pub buffer: Arc<AudioBuffer>,
    pub sample_rate: u32,
    pub channels: u16,
    pub device_id: String,
    pub device_name: String,
}

impl AudioOutput {
    pub fn start() -> Result<Self> {
        Self::start_with_device(None)
    }

    pub fn output_devices() -> Vec<OutputDevice> {
        let host = cpal::default_host();
        let mut devices: Vec<OutputDevice> = host
            .output_devices()
            .map(|devices| {
                devices
                    .filter_map(|device| {
                        let id = device.id().ok()?.to_string();
                        let name = device
                            .description()
                            .map(|description| description.to_string())
                            .unwrap_or_else(|_| device.to_string());
                        Some(OutputDevice { id, name })
                    })
                    .collect()
            })
            .unwrap_or_default();
        devices.sort_by(|first, second| {
            first
                .name
                .cmp(&second.name)
                .then_with(|| first.id.cmp(&second.id))
        });
        devices.dedup_by(|first, second| first.id == second.id);
        devices
    }

    pub fn start_with_device(requested: Option<&str>) -> Result<Self> {
        let host = cpal::default_host();
        let device = match requested.filter(|name| !name.is_empty()) {
            Some(id) => {
                let id = id
                    .parse::<cpal::DeviceId>()
                    .map_err(|error| anyhow!("invalid audio output device ID: {error}"))?;
                host.device_by_id(&id)
                    .filter(cpal::traits::DeviceTrait::supports_output)
                    .ok_or_else(|| anyhow!("audio output device is unavailable: {id}"))?
            }
            None => host
                .default_output_device()
                .ok_or_else(|| anyhow!("no audio output device"))?,
        };
        let device_id = device.id()?.to_string();
        let device_name = device.to_string();

        let supported = device
            .default_output_config()
            .map_err(|e| anyhow!("default output config: {e}"))?;
        let sample_format = supported.sample_format();

        // The resampler must produce exactly what the device consumes. Prefer
        // 48 kHz stereo (what the decoder targets); fall back to the device
        // default only when that combination is not offered, and resample to
        // whatever rate that turns out to be.
        let mut config: cpal::StreamConfig = supported.config();
        let supported_48k = device
            .supported_output_configs()
            .map(|mut configs| {
                configs.any(|c| {
                    c.channels() == config.channels
                        && c.sample_format() == sample_format
                        && c.min_sample_rate() <= AUDIO_RATE
                        && c.max_sample_rate() >= AUDIO_RATE
                })
            })
            .unwrap_or(false);
        if supported_48k {
            config.sample_rate = AUDIO_RATE;
        }
        let channels = config.channels;
        let sample_rate = config.sample_rate;
        let buffer = AudioBuffer::with_rate(sample_rate, channels);
        buffer.set_paused(true);

        let buf = buffer.clone();
        let err_fn = |e| eprintln!("[audio] stream error: {e}");

        let stream = match sample_format {
            cpal::SampleFormat::F32 => device.build_output_stream(
                config,
                move |data: &mut [f32], _| buf.fill(data),
                err_fn,
                None,
            )?,
            cpal::SampleFormat::I16 => {
                let buf = buffer.clone();
                let mut scratch: Vec<f32> = Vec::new();
                device.build_output_stream(
                    config,
                    move |data: &mut [i16], _| {
                        scratch.resize(data.len(), 0.0);
                        buf.fill(&mut scratch);
                        for (dst, src) in data.iter_mut().zip(scratch.iter()) {
                            *dst = (src.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                        }
                    },
                    err_fn,
                    None,
                )?
            }
            cpal::SampleFormat::U16 => {
                let buf = buffer.clone();
                let mut scratch: Vec<f32> = Vec::new();
                device.build_output_stream(
                    config,
                    move |data: &mut [u16], _| {
                        scratch.resize(data.len(), 0.0);
                        buf.fill(&mut scratch);
                        for (dst, src) in data.iter_mut().zip(scratch.iter()) {
                            let v = src.clamp(-1.0, 1.0) * 0.5 + 0.5;
                            *dst = (v * u16::MAX as f32) as u16;
                        }
                    },
                    err_fn,
                    None,
                )?
            }
            other => return Err(anyhow!("unsupported audio sample format {other:?}")),
        };

        stream.play()?;

        Ok(Self {
            _stream: stream,
            buffer,
            sample_rate,
            channels,
            device_id,
            device_name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn gain_above_unity_soft_clips_instead_of_hard_clipping() {
        let mut out = [0.5, -0.5, 1.0, 0.0];
        apply_gain(&mut out, 2.0);
        assert!((out[0] - 1.0_f32.tanh()).abs() < 1e-6);
        assert!((out[1] + 1.0_f32.tanh()).abs() < 1e-6);
        // A full-scale sample boosted to 2.0 lands near 0.96, not clipped at 1.0.
        assert!(out[2] > 0.95 && out[2] < 0.97);
        assert_eq!(out[3], 0.0);
        // At unity the samples pass through untouched.
        let mut unity = [0.3, -0.7];
        apply_gain(&mut unity, 1.0);
        assert_eq!(unity, [0.3, -0.7]);
    }

    #[test]
    fn waveform_reports_the_output_gain_and_clears_for_silence() {
        let buffer = AudioBuffer::with_rate(48_000, 2);
        let mut out = [0.0; 4];
        let newest = |buffer: &AudioBuffer| buffer.waveform()[WAVE_BINS - 1];
        buffer.set_volume(0.5);
        buffer.push(&[0.25, -0.8, 0.5, 0.0]);
        buffer.fill(&mut out);
        assert_eq!(newest(&buffer), 0.4);

        buffer.with_clock_update(|| buffer.fill(&mut out));
        assert_eq!(newest(&buffer), 0.0);
        buffer.set_muted(true);
        buffer.push(&[1.0; 4]);
        buffer.fill(&mut out);
        assert_eq!(newest(&buffer), 0.0);

        buffer.set_muted(false);
        buffer.set_volume(3.0);
        buffer.push(&[0.75; 4]);
        buffer.fill(&mut out);
        // Boosting above unity soft-clips: 0.75 x 3 = 2.25 lands at tanh(2.25).
        assert!((newest(&buffer) - 2.25f32.tanh()).abs() < 1e-6);
        buffer.set_paused(true);
        buffer.fill(&mut out);
        assert_eq!(newest(&buffer), 0.0);
        buffer.set_paused(false);
        buffer.fill(&mut out);
        assert_eq!(newest(&buffer), 0.0);
    }

    #[test]
    fn waveform_keeps_recent_levels_oldest_first() {
        let buffer = AudioBuffer::with_rate(48_000, 2);
        buffer.set_volume(1.0);
        for level in [0.1f32, 0.2, 0.3] {
            buffer.push(&[level; 4]);
            let mut out = [0.0; 4];
            buffer.fill(&mut out);
        }
        let wave = buffer.waveform();
        assert_eq!(&wave[WAVE_BINS - 3..], &[0.1, 0.2, 0.3]);

        buffer.clear();
        assert!(buffer.waveform().iter().all(|level| *level == 0.0));
    }

    #[test]
    fn clock_update_does_not_consume_samples_or_block_the_callback() {
        let buffer = AudioBuffer::with_rate(48_000, 2);
        let sync = Arc::new(Sync::new(48_000));
        buffer.set_sync(sync.clone());
        buffer.set_volume(1.0);
        buffer.push(&[0.25; 960]);
        let mut out = [1.0; 960];
        buffer.with_clock_update(|| buffer.fill(&mut out));
        assert_eq!(out, [0.0; 960]);
        assert_eq!(buffer.buffered(), 960);
        assert_eq!(sync.position(), Duration::ZERO);
        buffer.fill(&mut out);
        assert_eq!(out, [0.25; 960]);
        assert_eq!(sync.position(), Duration::from_millis(10));
    }

    #[test]
    fn paused_callback_preserves_samples_and_position() {
        let buffer = AudioBuffer::with_rate(48_000, 2);
        let sync = Arc::new(Sync::new(48_000));
        buffer.set_sync(sync.clone());
        buffer.push(&[0.25; 960]);
        buffer.set_paused(true);
        let mut out = [1.0; 960];
        buffer.fill(&mut out);
        assert_eq!(out, [0.0; 960]);
        assert_eq!(buffer.buffered(), 960);
        assert_eq!(sync.position(), Duration::ZERO);
    }
}
