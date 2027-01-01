//! Persistent library roots, cancellable directory scans and bounded thumbnails.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::player::decoder::Media;
use crate::utils::settings::{PlaybackHistory, Settings};

const MAX_ENTRIES: usize = 20_000;
const MAX_DIRECTORIES: usize = 100_000;
const MAX_ROOTS: usize = 128;
const MAX_MARKS: usize = 100_000;
const MAX_PATH_BYTES: usize = 32_768;
const THUMB_WIDTH: u32 = 192;
const THUMB_HEIGHT: u32 = 108;
const MAX_THUMB_BYTES: usize = (THUMB_WIDTH * THUMB_HEIGHT * 4) as usize;
const DISK_BUDGET: u64 = 32 * 1024 * 1024;
const DISK_COUNT: usize = 512;
const STORE_MAGIC: &[u8] = b"MH3-LIBRARY\0\x01";
const THUMB_MAGIC: &[u8] = b"MH3-THUMB\0\x01";

#[derive(Default)]
pub struct LibraryStore {
    pub roots: Vec<PathBuf>,
    /// Explicit choices override the playback-derived watched state.
    pub watched: HashMap<PathBuf, bool>,
}

impl LibraryStore {
    pub fn load() -> Self {
        let path = Settings::data_dir().join("library.bin");
        fs::read(&path)
            .ok()
            .and_then(|bytes| Self::decode(&bytes))
            .or_else(|| {
                fs::read(path.with_extension("bak"))
                    .ok()
                    .and_then(|bytes| Self::decode(&bytes))
            })
            .unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        let path = Settings::data_dir().join("library.bin");
        fs::create_dir_all(path.parent().unwrap())?;
        let pending = path.with_extension("pending");
        let backup = path.with_extension("bak");
        let mut file = fs::File::create(&pending)?;
        file.write_all(&self.encode())?;
        file.sync_all()?;
        drop(file);
        if fs::read(&path)
            .ok()
            .is_some_and(|bytes| Self::decode(&bytes).is_some())
        {
            // Keep a complete previous version for interrupted replacements.
            fs::copy(&path, &backup)?;
        }
        // rename replaces an existing file on Windows as well, avoiding a gap
        // where the primary store has already been deleted but no new one exists.
        fs::rename(pending, path)
    }

    pub fn add_root(&mut self, path: PathBuf) -> bool {
        if self.roots.len() >= MAX_ROOTS || !path.is_dir() {
            return false;
        }
        let path = normal_path(fs::canonicalize(&path).unwrap_or(path));
        let key = path_key(&path);
        if self.roots.iter().any(|root| path_key(root) == key) {
            return false;
        }
        self.roots.push(path);
        true
    }

    pub fn watched(&self, path: &Path) -> Option<bool> {
        self.watched.get(&PathBuf::from(path_key(path))).copied()
    }

    /// Use the same path identity as scanning/history, including Windows case
    /// and extended-path normalization, so completion survives another spelling.
    pub fn set_watched(&mut self, path: &Path, watched: bool) -> bool {
        let path = PathBuf::from(path_key(path));
        if self.watched.get(&path) == Some(&watched) {
            return false;
        }
        self.watched.insert(path, watched);
        true
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = STORE_MAGIC.to_vec();
        write_count(&mut out, self.roots.len().min(MAX_ROOTS));
        for root in self.roots.iter().take(MAX_ROOTS) {
            write_path(&mut out, root);
        }
        write_count(&mut out, self.watched.len().min(MAX_MARKS));
        let mut marks: Vec<_> = self.watched.iter().collect();
        marks.sort_by_key(|(path, _)| *path);
        for (path, watched) in marks.into_iter().take(MAX_MARKS) {
            write_path(&mut out, path);
            out.push(u8::from(*watched));
        }
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut rest = bytes.strip_prefix(STORE_MAGIC)?;
        let count = read_u32(&mut rest)? as usize;
        if count > MAX_ROOTS {
            return None;
        }
        let mut roots = Vec::new();
        let mut keys = HashSet::new();
        for _ in 0..count {
            let path = read_path(&mut rest)?;
            if keys.insert(path_key(&path)) {
                roots.push(path);
            }
        }
        let count = read_u32(&mut rest)? as usize;
        if count > MAX_MARKS {
            return None;
        }
        let mut watched = HashMap::new();
        for _ in 0..count {
            let path = read_path(&mut rest)?;
            let (&value, remaining) = rest.split_first()?;
            if value > 1 {
                return None;
            }
            watched.insert(PathBuf::from(path_key(&path)), value != 0);
            rest = remaining;
        }
        rest.is_empty().then_some(Self { roots, watched })
    }
}

fn write_count(out: &mut Vec<u8>, value: usize) {
    out.extend_from_slice(&(value as u32).to_le_bytes());
}

fn write_path(out: &mut Vec<u8>, path: &Path) {
    let text = path.to_string_lossy();
    write_count(out, text.len());
    out.extend_from_slice(text.as_bytes());
}

fn read_u32(rest: &mut &[u8]) -> Option<u32> {
    let bytes: [u8; 4] = rest.get(..4)?.try_into().ok()?;
    *rest = &rest[4..];
    Some(u32::from_le_bytes(bytes))
}

fn read_path(rest: &mut &[u8]) -> Option<PathBuf> {
    let size = read_u32(rest)? as usize;
    if size == 0 || size > MAX_PATH_BYTES {
        return None;
    }
    let text = std::str::from_utf8(rest.get(..size)?).ok()?;
    if text.contains('\0') {
        return None;
    }
    *rest = &rest[size..];
    Some(PathBuf::from(text))
}

pub fn path_key(path: &Path) -> String {
    let text = normal_path(path.to_owned()).to_string_lossy().into_owned();
    if cfg!(windows) {
        text.replace('/', "\\").to_lowercase()
    } else {
        text
    }
}

fn normal_path(path: PathBuf) -> PathBuf {
    if cfg!(windows) {
        let text = path.to_string_lossy();
        if let Some(path) = text.strip_prefix("\\\\?\\UNC\\") {
            return PathBuf::from(format!("\\\\{path}"));
        }
        if let Some(path) = text.strip_prefix("\\\\?\\") {
            return PathBuf::from(path);
        }
    }
    path
}

#[derive(Clone, Debug)]
pub struct LibraryEntry {
    pub path: PathBuf,
    pub size: u64,
    pub modified: u64,
}

impl LibraryEntry {
    pub fn cache_key(&self) -> String {
        // Include file identity so replacements invalidate old thumbnails.
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in path_key(&self.path)
            .bytes()
            .chain(self.size.to_le_bytes())
            .chain(self.modified.to_le_bytes())
        {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        format!("{hash:016x}")
    }
}

pub struct ScanResult {
    pub entries: Vec<LibraryEntry>,
    pub inaccessible: usize,
    pub truncated: bool,
}

pub struct LibraryScan {
    result: Receiver<ScanResult>,
    cancel: Arc<AtomicBool>,
    pub visited: Arc<AtomicUsize>,
    launch_error: Option<String>,
}

impl LibraryScan {
    pub fn start(roots: Vec<PathBuf>) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let visited = Arc::new(AtomicUsize::new(0));
        let worker_visited = visited.clone();
        let (sender, result) = mpsc::sync_channel(1);
        let launch_error = std::thread::Builder::new()
            .name("media-library-scan".into())
            .spawn(move || {
                let scan = scan_roots(&roots, &worker_cancel, &worker_visited);
                if !worker_cancel.load(Ordering::Relaxed) {
                    let _ = sender.try_send(scan);
                }
            })
            .err()
            .map(|error| format!("Could not start the library scan: {error}"));
        Self {
            result,
            cancel,
            visited,
            launch_error,
        }
    }

    pub fn poll(&self) -> Option<Result<ScanResult, String>> {
        if let Some(error) = &self.launch_error {
            return Some(Err(error.clone()));
        }
        match self.result.try_recv() {
            Ok(result) => Some(Ok(result)),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("The library scan stopped unexpectedly".into()))
            }
        }
    }
}

impl Drop for LibraryScan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

fn scan_roots(roots: &[PathBuf], cancel: &AtomicBool, visited: &AtomicUsize) -> ScanResult {
    let mut result = ScanResult {
        entries: Vec::new(),
        inaccessible: 0,
        truncated: false,
    };
    let mut pending = roots.to_vec();
    let mut directories = HashSet::new();
    let mut files = HashSet::new();
    'scan: while let Some(directory) = pending.pop() {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        if !directories.insert(path_key(&directory)) {
            continue;
        }
        if directories.len() > MAX_DIRECTORIES {
            result.truncated = true;
            break;
        }
        visited.fetch_add(1, Ordering::Relaxed);
        let Ok(children) = fs::read_dir(&directory) else {
            result.inaccessible += 1;
            continue;
        };
        for child in children {
            if cancel.load(Ordering::Acquire) {
                return result;
            }
            let Ok(child) = child else {
                result.inaccessible += 1;
                continue;
            };
            let Ok(kind) = child.file_type() else {
                result.inaccessible += 1;
                continue;
            };
            // Do not follow junction/symlink cycles or traverse directory links.
            if kind.is_symlink() {
                continue;
            }
            let path = child.path();
            if kind.is_dir() {
                if pending.len() < MAX_DIRECTORIES {
                    pending.push(path);
                } else {
                    result.truncated = true;
                }
            } else if kind.is_file() && is_video(&path) && files.insert(path_key(&path)) {
                if result.entries.len() == MAX_ENTRIES {
                    result.truncated = true;
                    break 'scan;
                }
                let Ok(metadata) = child.metadata() else {
                    result.inaccessible += 1;
                    continue;
                };
                result.entries.push(LibraryEntry {
                    path,
                    size: metadata.len(),
                    modified: metadata
                        .modified()
                        .ok()
                        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |value| value.as_nanos().min(u64::MAX as u128) as u64),
                });
            }
        }
    }
    result
        .entries
        .sort_by_cached_key(|entry| path_key(&entry.path));
    result
}

fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "mp4"
                    | "mkv"
                    | "avi"
                    | "mov"
                    | "webm"
                    | "m4v"
                    | "wmv"
                    | "flv"
                    | "ts"
                    | "mts"
                    | "m2ts"
                    | "mpeg"
                    | "mpg"
                    | "3gp"
                    | "ogv"
                    | "vob"
            )
        })
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum LibraryFilter {
    #[default]
    All,
    Unfinished,
    Watched,
    Unwatched,
}

impl LibraryFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Unfinished, Self::Watched, Self::Unwatched];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All videos",
            Self::Unfinished => "Unfinished",
            Self::Watched => "Watched",
            Self::Unwatched => "Unwatched",
        }
    }
}

pub fn watched_state(
    position: Duration,
    duration: Option<Duration>,
    explicit: Option<bool>,
) -> bool {
    explicit.unwrap_or_else(|| {
        duration.is_some_and(|duration| {
            !duration.is_zero() && position.as_secs_f64() / duration.as_secs_f64() >= 0.95
        })
    })
}

pub fn matches_filter(
    entry: &LibraryEntry,
    query: &str,
    filter: LibraryFilter,
    history: Option<&PlaybackHistory>,
    duration: Option<Duration>,
    explicit: Option<bool>,
) -> bool {
    if !query.is_empty() && !entry.path.to_string_lossy().to_lowercase().contains(query) {
        return false;
    }
    let position = history.map_or(Duration::ZERO, |history| history.position);
    let watched = watched_state(position, duration, explicit);
    match filter {
        LibraryFilter::All => true,
        LibraryFilter::Watched => watched,
        LibraryFilter::Unfinished => !watched && position > Duration::from_secs(5),
        LibraryFilter::Unwatched => !watched,
    }
}

pub struct Thumbnail {
    pub path: PathBuf,
    pub key: String,
    pub duration: Duration,
    pub image: Option<ThumbnailImage>,
}

pub struct ThumbnailImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct ThumbnailService {
    requests: SyncSender<LibraryEntry>,
    results: Receiver<Thumbnail>,
    stopped: Arc<AtomicBool>,
}

impl ThumbnailService {
    pub fn new() -> Self {
        let (requests, incoming) = mpsc::sync_channel::<LibraryEntry>(32);
        let (outgoing, results) = mpsc::sync_channel(8);
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = stopped.clone();
        let _ = std::thread::Builder::new()
            .name("library-thumbnails".into())
            .spawn(move || {
                let cache = Settings::data_dir().join("thumbnails");
                let _ = fs::create_dir_all(&cache);
                trim_cache(&cache);
                while !worker_stopped.load(Ordering::Acquire) {
                    let entry = match incoming.recv_timeout(Duration::from_millis(100)) {
                        Ok(entry) => entry,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let key = entry.cache_key();
                    let cache_path = cache.join(format!("{key}.thumb"));
                    let mut thumbnail = read_thumbnail(&cache_path, &entry, &key)
                        .unwrap_or_else(|| make_thumbnail(&entry, key, &worker_stopped));
                    if worker_stopped.load(Ordering::Acquire) {
                        break;
                    }
                    if thumbnail.image.is_some() && !cache_path.exists() {
                        let _ = write_thumbnail(&cache_path, &thumbnail);
                        trim_cache(&cache);
                    }
                    loop {
                        match outgoing.try_send(thumbnail) {
                            Ok(()) => break,
                            Err(TrySendError::Disconnected(_)) => return,
                            Err(TrySendError::Full(value)) => {
                                if worker_stopped.load(Ordering::Acquire) {
                                    return;
                                }
                                thumbnail = value;
                                std::thread::sleep(Duration::from_millis(10));
                            }
                        }
                    }
                }
            });
        Self {
            requests,
            results,
            stopped,
        }
    }

    pub fn request(&self, entry: LibraryEntry) -> bool {
        self.requests.try_send(entry).is_ok()
    }

    pub fn poll(&self) -> Result<Option<Thumbnail>, String> {
        match self.results.try_recv() {
            Ok(thumbnail) => Ok(Some(thumbnail)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("The thumbnail worker stopped unexpectedly".into())
            }
        }
    }
}

impl Drop for ThumbnailService {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

fn make_thumbnail(entry: &LibraryEntry, key: String, stopped: &AtomicBool) -> Thumbnail {
    let mut thumbnail = Thumbnail {
        path: entry.path.clone(),
        key,
        duration: Duration::ZERO,
        image: None,
    };
    // A missing file completes once rather than retrying each rendered frame.
    if !entry.path.is_file() {
        return thumbnail;
    }
    let Ok((mut media, info)) = Media::open(&entry.path.to_string_lossy(), None, false) else {
        return thumbnail;
    };
    thumbnail.duration = info.duration;
    if info.width == 0 || info.height == 0 {
        return thumbnail;
    }
    let target = (info.duration / 10).min(Duration::from_secs(30));
    let _ = media.seek(target.saturating_sub(Duration::from_secs(1)));
    let mut candidate = None;
    for _ in 0..720 {
        if stopped.load(Ordering::Acquire) {
            return thumbnail;
        }
        let Some(frame) = media.next_video_frame() else {
            break;
        };
        let reached = frame.pts.is_some_and(|pts| pts >= target);
        candidate = Some(frame);
        if reached {
            break;
        }
    }
    if let Some(frame) = candidate {
        thumbnail.image = downsample(frame.width, frame.height, &frame.data);
    }
    thumbnail
}

fn downsample(width: u32, height: u32, input: &[u8]) -> Option<ThumbnailImage> {
    if width == 0 || height == 0 {
        return None;
    }
    let row = (width as usize).checked_mul(4)?;
    if input.len() < row.checked_mul(height as usize)? {
        return None;
    }
    let scale = (THUMB_WIDTH as f64 / width as f64)
        .min(THUMB_HEIGHT as f64 / height as f64)
        .min(1.0);
    let output_width = ((width as f64 * scale).round() as u32).max(1);
    let output_height = ((height as f64 * scale).round() as u32).max(1);
    let mut rgba = vec![0; output_width as usize * output_height as usize * 4];
    for y in 0..output_height as usize {
        for x in 0..output_width as usize {
            let source = (y * height as usize / output_height as usize) * row
                + (x * width as usize / output_width as usize) * 4;
            let destination = (y * output_width as usize + x) * 4;
            rgba[destination..destination + 4].copy_from_slice(&input[source..source + 4]);
        }
    }
    Some(ThumbnailImage {
        width: output_width,
        height: output_height,
        rgba,
    })
}

fn write_thumbnail(path: &Path, thumbnail: &Thumbnail) -> io::Result<()> {
    let Some(image) = &thumbnail.image else {
        return Ok(());
    };
    let mut bytes = THUMB_MAGIC.to_vec();
    bytes.extend_from_slice(&image.width.to_le_bytes());
    bytes.extend_from_slice(&image.height.to_le_bytes());
    bytes.extend_from_slice(
        &(thumbnail.duration.as_millis().min(u64::MAX as u128) as u64).to_le_bytes(),
    );
    bytes.extend_from_slice(&image.rgba);
    fs::write(path, bytes)
}

fn read_thumbnail(path: &Path, entry: &LibraryEntry, key: &str) -> Option<Thumbnail> {
    if fs::metadata(path).ok()?.len() > (MAX_THUMB_BYTES + 64) as u64 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let mut rest = bytes.strip_prefix(THUMB_MAGIC)?;
    let width = read_u32(&mut rest)?;
    let height = read_u32(&mut rest)?;
    if width == 0 || height == 0 || width > THUMB_WIDTH || height > THUMB_HEIGHT {
        return None;
    }
    let duration = u64::from_le_bytes(rest.get(..8)?.try_into().ok()?);
    rest = &rest[8..];
    if rest.len() != width as usize * height as usize * 4 {
        return None;
    }
    Some(Thumbnail {
        path: entry.path.clone(),
        key: key.into(),
        duration: Duration::from_millis(duration),
        image: Some(ThumbnailImage {
            width,
            height,
            rgba: rest.to_vec(),
        }),
    })
}

fn trim_cache(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut cached: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path
                .extension()
                .is_none_or(|extension| extension != "thumb")
            {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            metadata.is_file().then(|| {
                (
                    path,
                    metadata.len(),
                    metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                )
            })
        })
        .collect();
    cached.sort_by_key(|(_, _, modified)| *modified);
    let mut bytes: u64 = cached.iter().map(|(_, bytes, _)| bytes).sum();
    let mut count = cached.len();
    for (path, size, _) in cached {
        if bytes <= DISK_BUDGET && count <= DISK_COUNT {
            break;
        }
        if fs::remove_file(path).is_ok() {
            bytes = bytes.saturating_sub(size);
            count -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mh3-library-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn store_round_trips_multiple_unicode_roots_and_explicit_marks() {
        let mut store = LibraryStore {
            roots: vec![PathBuf::from("C:/فیلم‌ها"), PathBuf::from("D:/Series")],
            watched: HashMap::new(),
        };
        store.set_watched(Path::new("D:/Series/a.mkv"), true);
        store.set_watched(Path::new("D:/Series/b.mkv"), false);
        let decoded = LibraryStore::decode(&store.encode()).unwrap();
        assert_eq!(decoded.roots, store.roots);
        assert_eq!(decoded.watched, store.watched);
        let bytes = store.encode();
        assert!(LibraryStore::decode(&bytes[..bytes.len() - 1]).is_none());
        let mut trailing = bytes;
        trailing.push(0);
        assert!(LibraryStore::decode(&trailing).is_none());
    }

    #[test]
    fn recursive_scan_deduplicates_overlapping_roots_and_skips_other_files() {
        let dir = test_dir("scan");
        let nested = dir.join("Season 1");
        fs::create_dir(&nested).unwrap();
        fs::write(dir.join("film.MP4"), []).unwrap();
        fs::write(nested.join("episode.mkv"), []).unwrap();
        fs::write(nested.join("cover.png"), []).unwrap();
        let result = scan_roots(
            &[dir.clone(), nested],
            &AtomicBool::new(false),
            &AtomicUsize::new(0),
        );
        assert_eq!(result.entries.len(), 2);
        assert!(!result.truncated);
        assert_eq!(result.inaccessible, 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn canceled_scan_does_not_visit_directories() {
        let visited = AtomicUsize::new(0);
        let result = scan_roots(&[std::env::temp_dir()], &AtomicBool::new(true), &visited);
        assert!(result.entries.is_empty());
        assert_eq!(visited.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn progress_filters_and_manual_overrides_are_consistent() {
        let entry = LibraryEntry {
            path: "C:/Films/Example.mkv".into(),
            size: 1,
            modified: 1,
        };
        let mut history = PlaybackHistory {
            path: entry.path.clone(),
            position: Duration::from_secs(50),
            bookmarks: vec![],
            speed: 1.0,
            volume: 1.0,
        };
        let duration = Some(Duration::from_secs(100));
        assert!(matches_filter(
            &entry,
            "example",
            LibraryFilter::Unfinished,
            Some(&history),
            duration,
            None
        ));
        assert!(!matches_filter(
            &entry,
            "different",
            LibraryFilter::All,
            Some(&history),
            duration,
            None
        ));
        history.position = Duration::from_secs(96);
        assert!(matches_filter(
            &entry,
            "",
            LibraryFilter::Watched,
            Some(&history),
            duration,
            None
        ));
        assert!(!matches_filter(
            &entry,
            "",
            LibraryFilter::Unfinished,
            Some(&history),
            duration,
            None
        ));
        assert!(matches_filter(
            &entry,
            "",
            LibraryFilter::Unfinished,
            Some(&history),
            duration,
            Some(false)
        ));
        assert!(watched_state(Duration::ZERO, None, Some(true)));
        assert!(!watched_state(
            Duration::from_secs(100),
            Some(Duration::ZERO),
            None
        ));
    }

    #[test]
    fn cache_identity_changes_when_source_is_replaced() {
        let entry = LibraryEntry {
            path: "movie.mkv".into(),
            size: 123,
            modified: 500,
        };
        let mut replacement = entry.clone();
        replacement.modified += 1;
        assert_ne!(entry.cache_key(), replacement.cache_key());
        replacement = entry.clone();
        replacement.size += 1;
        assert_ne!(entry.cache_key(), replacement.cache_key());
    }

    #[test]
    fn thumbnail_round_trip_rejects_truncation_and_preserves_duration() {
        let dir = test_dir("thumb");
        let path = dir.join("sample.thumb");
        let entry = LibraryEntry {
            path: "movie.mkv".into(),
            size: 1,
            modified: 1,
        };
        let thumbnail = Thumbnail {
            path: entry.path.clone(),
            key: entry.cache_key(),
            duration: Duration::from_secs(123),
            image: Some(downsample(4, 2, &[255; 32]).unwrap()),
        };
        write_thumbnail(&path, &thumbnail).unwrap();
        let decoded = read_thumbnail(&path, &entry, &entry.cache_key()).unwrap();
        assert_eq!(decoded.duration, thumbnail.duration);
        assert_eq!(decoded.image.unwrap().rgba.len(), 32);
        let bytes = fs::read(&path).unwrap();
        fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        assert!(read_thumbnail(&path, &entry, &entry.cache_key()).is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
