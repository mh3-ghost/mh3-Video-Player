//! Audio output through `cpal`, fed by a ring buffer of interleaved stereo `f32`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::player::decoder::{AUDIO_CHANNELS, AUDIO_RATE};

/// Shared buffer between the decoder thread and the audio callback.
pub struct AudioBuffer {
    queue: Mutex<VecDeque<f32>>,
    /// Set while the decoder is feeding the queue; a short queue means starve.
    eof: AtomicBool,
    /// Volume in thousandths (0..=1000) so it can live in an atomic.
    volume: AtomicU32,
    muted: AtomicBool,
    /// Playback clock: samples actually consumed by the device.
    played_samples: AtomicU64,
    /// Total samples ever pushed, used to know how much is buffered.
    pushed_samples: AtomicU64,
}

use std::sync::atomic::AtomicU64;

impl AudioBuffer {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(VecDeque::with_capacity(AUDIO_RATE as usize * 4)),
            eof: AtomicBool::new(false),
            volume: AtomicU32::new(800),
            muted: AtomicBool::new(false),
            played_samples: AtomicU64::new(0),
            pushed_samples: AtomicU64::new(0),
        })
    }

    pub fn push(&self, samples: &[f32]) {
        let mut q = self.queue.lock().unwrap();
        // Keep at most ~2 seconds buffered; drop the oldest samples if a
        // pathological file floods us faster than the device consumes.
        let cap = (AUDIO_RATE as usize * 2) * AUDIO_CHANNELS as usize;
        if q.len() + samples.len() > cap {
            let excess = (q.len() + samples.len()) - cap;
            for _ in 0..excess.min(q.len()) {
                q.pop_front();
            }
        }
        q.extend(samples.iter().copied());
        self.pushed_samples
            .fetch_add(samples.len() as u64, Ordering::Relaxed);
    }

    pub fn clear(&self) {
        self.queue.lock().unwrap().clear();
        self.played_samples.store(0, Ordering::Relaxed);
        self.pushed_samples.store(0, Ordering::Relaxed);
        self.eof.store(false, Ordering::Relaxed);
    }

    pub fn set_eof(&self, value: bool) {
        self.eof.store(value, Ordering::Relaxed);
    }

    pub fn is_eof(&self) -> bool {
        self.eof.load(Ordering::Relaxed)
    }

    /// Samples waiting in the queue (interleaved, so divide by channels for
    /// frames).
    pub fn buffered(&self) -> usize {
        self.queue.lock().unwrap().len()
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

    /// Fill `out` from the queue. Silence when empty.
    fn fill(&self, out: &mut [f32]) {
        let gain = if self.is_muted() { 0.0 } else { self.volume() };
        let mut q = self.queue.lock().unwrap();
        let mut written = 0;
        for slot in out.iter_mut() {
            match q.pop_front() {
                Some(s) => {
                    *slot = s * gain;
                    written += 1;
                }
                None => {
                    *slot = 0.0;
                }
            }
        }
        drop(q);
        self.played_samples
            .fetch_add(written as u64, Ordering::Relaxed);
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
    pub fn start(buffer: Arc<AudioBuffer>) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no audio output device"))?;

        let supported = device
            .default_output_config()
            .map_err(|e| anyhow!("default output config: {e}"))?;
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.config();
        let channels = config.channels;
        let sample_rate = config.sample_rate;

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
