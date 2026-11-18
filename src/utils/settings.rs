//! Preferences kept between runs: volume, speed, loop, window size and the
//! recent-file list.
//!
//! Stored as plain `key=value` lines so a hand-edited or truncated file can
//! never make the player fail to start: anything unreadable falls back to the
//! default.

use std::path::{Path, PathBuf};

/// How many recent files are remembered.
const MAX_RECENT: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoFit {
    Fit,
    Stretch,
    Fill,
}

impl VideoFit {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "fit" => Some(Self::Fit),
            "stretch" => Some(Self::Stretch),
            "fill" => Some(Self::Fill),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fit => "fit",
            Self::Stretch => "stretch",
            Self::Fill => "fill",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub volume: f32,
    pub muted: bool,
    pub speed: f32,
    pub looping: bool,
    /// Extra lift for subtitles, as a fraction of the video height above the
    /// default position (0.0 = bottom, higher moves the line up).
    pub subtitle_offset: f32,
    /// Subtitle timing offset in milliseconds (positive = show later).
    pub subtitle_delay_ms: i32,
    /// Subtitle text scale relative to the default size.
    pub subtitle_scale: f32,
    /// How the picture fits the window.
    pub video_fit: VideoFit,
    /// Keep the window above others.
    pub always_on_top: bool,
    /// Audio timing offset in milliseconds (positive = audio later).
    pub audio_delay_ms: i32,
    /// Picture adjustments.
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    /// Rotation in degrees (0, 90, 180, 270) and flips.
    pub rotation: u16,
    pub flip_h: bool,
    pub flip_v: bool,
    /// Zoom factor (1.0 = normal).
    pub zoom: f32,
    /// Last playback position to resume for `resume_path`.
    pub resume_path: Option<PathBuf>,
    pub resume_secs: f64,
    /// Last window size in physical pixels.
    pub window: Option<(u32, u32)>,
    /// Folder the open dialog starts in.
    pub last_dir: Option<PathBuf>,
    /// Most recent first.
    pub recent: Vec<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            volume: 0.8,
            muted: false,
            speed: 1.0,
            looping: false,
            subtitle_offset: 0.0,
            subtitle_delay_ms: 0,
            subtitle_scale: 1.0,
            video_fit: VideoFit::Fit,
            always_on_top: false,
            audio_delay_ms: 0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            rotation: 0,
            flip_h: false,
            flip_v: false,
            zoom: 1.0,
            resume_path: None,
            resume_secs: 0.0,
            window: None,
            last_dir: None,
            recent: Vec::new(),
        }
    }
}

impl Settings {
    /// `%APPDATA%\mh3-video-player\settings.txt`, or the current directory
    /// when roaming app data is unavailable.
    pub fn data_dir() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default()
            .join("mh3-video-player")
    }

    pub fn path() -> PathBuf {
        Self::data_dir().join("settings.txt")
    }

    /// Previous releases stored settings under `video-player`; keep reading
    /// that file so an upgrade does not discard the user's preferences.
    fn legacy_path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        base.join("video-player").join("settings.txt")
    }

    pub fn log_path() -> PathBuf {
        Self::data_dir().join("player.log")
    }

    pub fn load() -> Self {
        let text = std::fs::read_to_string(Self::path())
            .or_else(|_| std::fs::read_to_string(Self::legacy_path()));
        Self::parse(&text.unwrap_or_default())
    }

    fn parse(text: &str) -> Self {
        let mut settings = Settings::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "volume" => settings.volume = parse_f32(value, settings.volume, 0.0, 3.0),
                "muted" => settings.muted = value.eq_ignore_ascii_case("true"),
                "speed" => settings.speed = parse_f32(value, settings.speed, 0.25, 4.0),
                "looping" => settings.looping = value.eq_ignore_ascii_case("true"),
                "subtitle_offset" => {
                    settings.subtitle_offset = parse_f32(value, settings.subtitle_offset, 0.0, 0.7)
                }
                "subtitle_delay_ms" => {
                    settings.subtitle_delay_ms = value
                        .parse::<i32>()
                        .ok()
                        .unwrap_or(settings.subtitle_delay_ms)
                        .clamp(-20_000, 20_000)
                }
                "subtitle_scale" => {
                    settings.subtitle_scale = parse_f32(value, settings.subtitle_scale, 0.5, 2.5)
                }
                "video_fit" => {
                    if let Some(fit) = VideoFit::parse(value) {
                        settings.video_fit = fit;
                    }
                }
                "always_on_top" => settings.always_on_top = value == "true",
                "audio_delay_ms" => {
                    settings.audio_delay_ms = value
                        .parse::<i32>()
                        .ok()
                        .unwrap_or(settings.audio_delay_ms)
                        .clamp(-20_000, 20_000)
                }
                "brightness" => {
                    settings.brightness = parse_f32(value, settings.brightness, -1.0, 1.0)
                }
                "contrast" => settings.contrast = parse_f32(value, settings.contrast, 0.0, 3.0),
                "saturation" => {
                    settings.saturation = parse_f32(value, settings.saturation, 0.0, 3.0)
                }
                "rotation" => {
                    let r = value.parse::<u16>().unwrap_or(0);
                    settings.rotation = match r {
                        90 | 180 | 270 => r,
                        _ => 0,
                    };
                }
                "flip_h" => settings.flip_h = value == "true",
                "flip_v" => settings.flip_v = value == "true",
                "zoom" => settings.zoom = parse_f32(value, settings.zoom, 0.25, 8.0),
                "resume_path" => {
                    if !value.is_empty() {
                        settings.resume_path = Some(PathBuf::from(value));
                    }
                }
                "resume_secs" => {
                    settings.resume_secs = value.parse::<f64>().unwrap_or(0.0).max(0.0)
                }
                "window" => settings.window = parse_size(value),
                "last_dir" => settings.last_dir = Some(PathBuf::from(value)),
                "recent" => {
                    let path = PathBuf::from(value);
                    if !value.is_empty() && !settings.recent.iter().any(|p| p == &path) {
                        settings.recent.push(path);
                    }
                }
                _ => {}
            }
        }
        settings.recent.truncate(MAX_RECENT);
        settings
    }

    /// Record a file as most recent and remember its folder.
    pub fn push_recent(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(MAX_RECENT);
        if let Some(dir) = path.parent() {
            self.last_dir = Some(dir.to_path_buf());
        }
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut out = String::from("# mh3-video-player settings\n");
        out.push_str(&format!("volume={:.3}\n", self.volume));
        out.push_str(&format!("muted={}\n", self.muted));
        out.push_str(&format!("speed={:.2}\n", self.speed));
        out.push_str(&format!("looping={}\n", self.looping));
        out.push_str(&format!("subtitle_offset={:.3}\n", self.subtitle_offset));
        out.push_str(&format!("subtitle_delay_ms={}\n", self.subtitle_delay_ms));
        out.push_str(&format!("subtitle_scale={:.3}\n", self.subtitle_scale));
        out.push_str(&format!("video_fit={}\n", self.video_fit.as_str()));
        out.push_str(&format!("always_on_top={}\n", self.always_on_top));
        out.push_str(&format!("audio_delay_ms={}\n", self.audio_delay_ms));
        out.push_str(&format!("brightness={:.3}\n", self.brightness));
        out.push_str(&format!("contrast={:.3}\n", self.contrast));
        out.push_str(&format!("saturation={:.3}\n", self.saturation));
        out.push_str(&format!("rotation={}\n", self.rotation));
        out.push_str(&format!("flip_h={}\n", self.flip_h));
        out.push_str(&format!("flip_v={}\n", self.flip_v));
        out.push_str(&format!("zoom={:.3}\n", self.zoom));
        if let Some(path) = &self.resume_path {
            out.push_str(&format!("resume_path={}\n", path.display()));
        }
        out.push_str(&format!("resume_secs={:.3}\n", self.resume_secs));
        if let Some((w, h)) = self.window {
            out.push_str(&format!("window={w}x{h}\n"));
        }
        if let Some(dir) = self.last_dir.as_ref().filter(|d| d.is_dir()) {
            out.push_str(&format!("last_dir={}\n", dir.display()));
        }
        for path in &self.recent {
            out.push_str(&format!("recent={}\n", path.display()));
        }
        if let Err(e) = std::fs::write(&path, out) {
            crate::utils::logger::warn(&format!("settings save: {e}"));
        }
    }
}

fn parse_f32(value: &str, fallback: f32, min: f32, max: f32) -> f32 {
    value
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(fallback)
        .clamp(min, max)
}

fn parse_size(value: &str) -> Option<(u32, u32)> {
    let (w, h) = value.split_once('x')?;
    let (w, h) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
    // Anything smaller than a usable window is a corrupt or stale value.
    (w >= 200 && h >= 150 && w <= 16_000 && h <= 16_000).then_some((w, h))
}

#[cfg(test)]
mod tests {
    use super::Settings;

    #[test]
    fn old_settings_format_is_still_read_during_directory_migration() {
        let settings = Settings::parse("volume=1.25\nspeed=1.50\nrecent=C:\\Videos\\sample.mkv\n");
        assert_eq!(settings.volume, 1.25);
        assert_eq!(settings.speed, 1.5);
        assert_eq!(settings.recent.len(), 1);
        assert!(Settings::path().ends_with("mh3-video-player/settings.txt"));
        assert!(Settings::legacy_path().ends_with("video-player/settings.txt"));
    }
}
