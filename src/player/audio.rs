//! Audio output through `cpal`, fed by a lock-free ring of interleaved stereo
//! `f32`.
//!
//! The callback runs on the sound card's realtime thread, so it must never take
//! a lock: `Ring` is a single-producer/single-consumer buffer built on atomics.
//! Everything shared with the decoder (volume, mute, played count) is atomic
//! too. The only `Mutex` left is the `Arc<Sync>` holder, which is written once
//! per file and read lock-free on the hot path via a clone-free fast path.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::player::decoder::AUDIO_RATE;
use crate::player::ring::Ring;
use crate::player::sync::Sync;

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

    /// Called by the decoder under `with_clock_update`, never by the callback.
    pub fn take_pending(&self) -> Vec<f32> {
        let mut samples = vec![0.0; self.buffered()];
        let copied = self.ring.pop_into(&mut samples);
        samples.truncate(copied);
        samples
    }

    pub fn push(&self, samples: &[f32]) {
        self.ring.push(samples);
    }

    pub fn clear(&self) {
        self.ring.clear();
        self.eof.store(false, Ordering::Relaxed);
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

    /// Fill `out` from the ring. Silence when empty or paused.
    ///
    /// Runs on the realtime audio thread: no locks, no allocation.
    fn fill(&self, out: &mut [f32]) {
        // A rate change replaces the queue and clock together. Never consume
        // old samples and then account for them using the new playback rate.
        let Ok(guard) = self.sync.try_lock() else {
            out.fill(0.0);
            return;
        };
        // Paused: emit silence *without* consuming the ring, so the picture and
        // the sound stop together and resuming picks the queue up where it was.
        if self.is_paused() {
            out.fill(0.0);
            return;
        }
        let gain = if self.is_muted() { 0.0 } else { self.volume() };
        let written = self.ring.pop_into(out);
        if gain != 1.0 {
            for slot in out.iter_mut() {
                *slot *= gain;
            }
        }
        if let Some(sync) = guard.as_ref() {
            sync.add_played_samples(written as u64);
        }
    }
}

/// Keeps the cpal stream alive. Dropping it stops audio.
pub struct AudioOutput {
    _stream: cpal::Stream,
    pub buffer: Arc<AudioBuffer>,
    pub sample_rate: u32,
    pub channels: u16,
}

impl AudioOutput {
    pub fn start() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no audio output device"))?;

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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
