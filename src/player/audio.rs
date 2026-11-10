//! Audio output through `cpal`, fed by a lock-free ring of interleaved stereo
//! `f32`.
//!
//! The callback runs on the sound card's realtime thread, so it must never take
//! a lock: `Ring` is a single-producer/single-consumer buffer built on atomics.
//! Everything shared with the decoder (volume, mute, played count) is atomic
//! too. The only `Mutex` left is the `Arc<Sync>` holder, which is written once
//! per file and read lock-free on the hot path via a clone-free fast path.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::player::decoder::{AUDIO_CHANNELS, AUDIO_RATE};
use crate::player::ring::Ring;
use crate::player::sync::Sync;

/// Shared buffer between the decoder thread and the audio callback.
pub struct AudioBuffer {
    ring: Ring,
    /// Set while the decoder is feeding the ring; a short queue means starve.
    eof: AtomicBool,
    /// Volume in thousandths (0..=1000) so it can live in an atomic.
    volume: AtomicU32,
    muted: AtomicBool,
    /// Playback clock: samples actually consumed by the device.
    played_samples: AtomicU64,
    /// Sync clock to update with played samples (for A/V sync).
    sync: Mutex<Option<Arc<Sync>>>,
}

impl AudioBuffer {
    pub fn new() -> Arc<Self> {
        Self::with_rate(AUDIO_RATE, AUDIO_CHANNELS)
    }

    /// Build a buffer sized for the device's rate/channels. Two seconds of
    /// headroom keeps a short decode stall from turning into a dropout.
    pub fn with_rate(rate: u32, channels: u16) -> Arc<Self> {
        let capacity = rate as usize * channels.max(1) as usize * 2;
        Arc::new(Self {
            ring: Ring::new(capacity),
            eof: AtomicBool::new(false),
            volume: AtomicU32::new(800),
            muted: AtomicBool::new(false),
            played_samples: AtomicU64::new(0),
            sync: Mutex::new(None),
        })
    }

    pub fn set_sync(&self, sync: Arc<Sync>) {
        *self.sync.lock().unwrap() = Some(sync);
    }

    pub fn push(&self, samples: &[f32]) {
        self.ring.push(samples);
    }

    pub fn clear(&self) {
        self.ring.clear();
        self.played_samples.store(0, Ordering::Relaxed);
        self.eof.store(false, Ordering::Relaxed);
    }

    pub fn set_eof(&self, value: bool) {
        self.eof.store(value, Ordering::Relaxed);
    }

    pub fn is_eof(&self) -> bool {
        self.eof.load(Ordering::Relaxed)
    }

    /// Samples waiting in the ring (interleaved, so divide by channels for
    /// frames).
    pub fn buffered(&self) -> usize {
        self.ring.len()
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume
            .store((volume.clamp(0.0, 1.0) * 1000.0) as u32, Ordering::Relaxed);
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

    /// Fill `out` from the ring. Silence when empty.
    ///
    /// Runs on the realtime audio thread: no locks, no allocation.
    fn fill(&self, out: &mut [f32]) {
        let gain = if self.is_muted() { 0.0 } else { self.volume() };
        let written = self.ring.pop_into(out);
        if gain != 1.0 {
            for slot in out.iter_mut() {
                *slot *= gain;
            }
        }
        self.played_samples
            .fetch_add(written as u64, Ordering::Relaxed);
        // Update the sync clock with played samples for A/V sync. `try_lock`
        // keeps a seek (which holds the lock briefly) from ever blocking the
        // audio thread; a missed update is picked up on the next callback.
        if let Ok(guard) = self.sync.try_lock() {
            if let Some(sync) = guard.as_ref() {
                sync.add_played_samples(written as u64);
            }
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
                config.clone(),
                move |data: &mut [f32], _| buf.fill(data),
                err_fn,
                None,
            )?,
            cpal::SampleFormat::I16 => {
                let buf = buffer.clone();
                let mut scratch: Vec<f32> = Vec::new();
                device.build_output_stream(
                    config.clone(),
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
                    config.clone(),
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

    pub fn play(&self) -> Result<()> {
        Ok(self._stream.play()?)
    }

    pub fn pause(&self) -> Result<()> {
        Ok(self._stream.pause()?)
    }
}