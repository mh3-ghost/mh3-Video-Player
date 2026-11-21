//! Asynchronous, bounded video-frame previews for the seek bar.

use std::collections::VecDeque;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::player::decoder::Media;

const PREVIEW_WIDTH: u32 = 192;
const PREVIEW_HEIGHT: u32 = 108;
const PREVIEW_INTERVAL: Duration = Duration::from_secs(2);
const CACHE_SIZE: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreviewKey {
    path: PathBuf,
    second: u64,
}

/// A small RGB image captured independently of the playback decoder.
pub struct FramePreview {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    key: PreviewKey,
}

impl FramePreview {
    pub fn identity(&self) -> (&Path, Duration) {
        (&self.key.path, Duration::from_secs(self.key.second))
    }
}

#[derive(Clone)]
struct Request {
    key: PreviewKey,
    target: Duration,
    generation: u64,
}

struct Pending {
    request: Mutex<Option<Request>>,
    ready: Condvar,
    generation: AtomicU64,
    stopped: std::sync::atomic::AtomicBool,
}

/// Runs at most one preview decode at a time and caches a few nearby samples.
pub struct PreviewManager {
    pending: Arc<Pending>,
    results: Receiver<FramePreview>,
    cache: VecDeque<FramePreview>,
    requested: Option<PreviewKey>,
}

impl PreviewManager {
    pub fn new() -> Self {
        let pending = Arc::new(Pending {
            request: Mutex::new(None),
            ready: Condvar::new(),
            generation: AtomicU64::new(0),
            stopped: std::sync::atomic::AtomicBool::new(false),
        });
        let worker_pending = pending.clone();
        let (result_tx, result_rx) = mpsc::sync_channel::<FramePreview>(1);
        std::thread::Builder::new()
            .name("video-preview".to_owned())
            .spawn(move || loop {
                let request = {
                    let mut request = worker_pending.request.lock().unwrap();
                    while request.is_none() && !worker_pending.stopped.load(Ordering::Acquire) {
                        request = worker_pending.ready.wait(request).unwrap();
                    }
                    if worker_pending.stopped.load(Ordering::Acquire) {
                        return;
                    }
                    request.take().unwrap()
                };
                if request.generation != worker_pending.generation.load(Ordering::Acquire) {
                    continue;
                }
                // Previews stay in software: one extra GPU decode context per
                // hover would compete with playback for device memory.
                let Ok((mut media, info)) =
                    Media::open(&request.key.path.to_string_lossy(), None, false)
                else {
                    continue;
                };
                if info.width == 0 || info.height == 0 {
                    continue;
                }

                let target = request.target.min(info.duration);
                let start = target.saturating_sub(Duration::from_secs(1));
                let _ = media.seek(start);

                let mut candidate = None;
                for _ in 0..720 {
                    if request.generation != worker_pending.generation.load(Ordering::Acquire) {
                        break;
                    }
                    let Some(frame) = media.next_video_frame() else {
                        break;
                    };
                    candidate = Some(frame);
                    if candidate
                        .as_ref()
                        .and_then(|frame| frame.pts)
                        .is_some_and(|pts| pts >= target)
                    {
                        break;
                    }
                }
                if request.generation != worker_pending.generation.load(Ordering::Acquire) {
                    continue;
                }
                let Some(frame) = candidate else {
                    continue;
                };
                let Some((width, height, data)) = downsample_rgba(
                    frame.width,
                    frame.height,
                    &frame.data,
                    PREVIEW_WIDTH,
                    PREVIEW_HEIGHT,
                ) else {
                    continue;
                };
                let _ = result_tx.try_send(FramePreview {
                    width,
                    height,
                    data,
                    key: request.key,
                });
            })
            .expect("spawn seek preview decoder");

        Self {
            pending,
            results: result_rx,
            cache: VecDeque::with_capacity(CACHE_SIZE),
            requested: None,
        }
    }

    pub fn frame_at(&mut self, path: &str, position: Duration) -> Option<&FramePreview> {
        while let Ok(frame) = self.results.try_recv() {
            if self.cache.iter().any(|cached| cached.key == frame.key) {
                continue;
            }
            if self.cache.len() == CACHE_SIZE {
                self.cache.pop_back();
            }
            self.cache.push_front(frame);
        }

        let path = PathBuf::from(path);
        if !path.is_file() {
            self.clear();
            return None;
        }
        let second = position.as_secs() / PREVIEW_INTERVAL.as_secs() * PREVIEW_INTERVAL.as_secs();
        let key = PreviewKey { path, second };
        let requested_position = position.max(Duration::from_secs(second));
        if let Some(index) = self.cache.iter().position(|frame| frame.key == key) {
            self.cache.rotate_right(index);
            self.requested = None;
            return self.cache.front();
        }

        if self.requested.as_ref() != Some(&key) {
            let generation = self.pending.generation.fetch_add(1, Ordering::AcqRel) + 1;
            *self.pending.request.lock().unwrap() = Some(Request {
                key: key.clone(),
                target: requested_position,
                generation,
            });
            self.pending.ready.notify_one();
            self.requested = Some(key);
        }

        None
    }

    pub fn clear(&mut self) {
        self.requested = None;
        self.pending.generation.fetch_add(1, Ordering::AcqRel);
        *self.pending.request.lock().unwrap() = None;
    }
}

impl Drop for PreviewManager {
    fn drop(&mut self) {
        self.clear();
        self.pending.stopped.store(true, Ordering::Release);
        self.pending.ready.notify_one();
    }
}

impl Default for PreviewManager {
    fn default() -> Self {
        Self::new()
    }
}

fn downsample_rgba(
    width: u32,
    height: u32,
    input: &[u8],
    max_width: u32,
    max_height: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    if width == 0 || height == 0 {
        return None;
    }
    let row = (width as usize).checked_mul(4)?;
    let required = row.checked_mul(height as usize)?;
    if input.len() < required {
        return None;
    }

    let scale = (max_width as f64 / width as f64)
        .min(max_height as f64 / height as f64)
        .min(1.0);
    let output_width = ((width as f64 * scale).round() as u32).max(1);
    let output_height = ((height as f64 * scale).round() as u32).max(1);
    let mut output = vec![0; output_width as usize * output_height as usize * 4];
    for y in 0..output_height as usize {
        let source_y = (y * height as usize / output_height as usize).min(height as usize - 1);
        for x in 0..output_width as usize {
            let source_x = (x * width as usize / output_width as usize).min(width as usize - 1);
            let source = source_y * row + source_x * 4;
            let destination = (y * output_width as usize + x) * 4;
            output[destination..destination + 4].copy_from_slice(&input[source..source + 4]);
        }
    }
    Some((output_width, output_height, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_preserves_aspect_ratio_and_source_pixels() {
        let source: Vec<u8> = (0..64).collect();
        let (width, height, data) = downsample_rgba(4, 4, &source, 2, 2).unwrap();
        assert_eq!((width, height), (2, 2));
        assert_eq!(&data[..4], &[0, 1, 2, 3]);
        assert_eq!(&data[4..8], &[8, 9, 10, 11]);
        assert_eq!(&data[8..12], &[32, 33, 34, 35]);
    }

    #[test]
    fn thumbnail_rejects_empty_and_truncated_images() {
        assert!(downsample_rgba(0, 10, &[], 100, 100).is_none());
        assert!(downsample_rgba(2, 2, &[0; 15], 100, 100).is_none());
    }

    #[test]
    fn very_wide_video_stays_inside_the_preview_dimensions() {
        let input = vec![128; 3840 * 2160 * 4];
        let (width, height, output) = downsample_rgba(3840, 2160, &input, 192, 108).unwrap();
        assert_eq!((width, height), (192, 108));
        assert_eq!(output.len(), 192 * 108 * 4);
    }
}
