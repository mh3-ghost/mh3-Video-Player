//! Preferences kept between runs, including per-file resume points and bookmarks.
//!
//! Stored as plain `key=value` lines so a hand-edited or truncated file can
//! never make the player fail to start: anything unreadable falls back to the
//! default.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// How many recent files are remembered.
const MAX_RECENT: usize = 12;
const MAX_FILE_HISTORY: usize = 100;
const MAX_BOOKMARKS_PER_FILE: usize = 256;
/// How many playlist entries are restored between runs.
const MAX_PLAYLIST: usize = 500;

#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackHistory {
    pub path: PathBuf,
    pub position: Duration,
    pub bookmarks: Vec<Duration>,
    /// Playback rate and volume last used with this file.
    pub speed: f32,
    pub volume: f32,
}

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

/// Tone presets for the audio graph. `Flat` leaves the signal untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Equalizer {
    #[default]
    Flat,
    Bass,
    Vocal,
    Treble,
}

impl Equalizer {
    pub const ALL: [Self; 4] = [Self::Flat, Self::Bass, Self::Vocal, Self::Treble];

    pub fn label(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::Bass => "Bass boost",
            Self::Vocal => "Vocal",
            Self::Treble => "Treble",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "flat" | "off" => Some(Self::Flat),
            "bass" => Some(Self::Bass),
            "vocal" | "voice" => Some(Self::Vocal),
            "treble" => Some(Self::Treble),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::Bass => "bass",
            Self::Vocal => "vocal",
            Self::Treble => "treble",
        }
    }
}

/// Which channels reach the speakers. `Stereo` passes the decoded signal
/// through untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChannelMode {
    #[default]
    Stereo,
    /// Both channels mixed to the centre of a stereo pair.
    Mono,
    /// Left and right exchanged.
    Swap,
    /// Left channel on both sides.
    Left,
    /// Right channel on both sides.
    Right,
}

impl ChannelMode {
    pub const ALL: [Self; 5] = [
        Self::Stereo,
        Self::Mono,
        Self::Swap,
        Self::Left,
        Self::Right,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Stereo => "Stereo",
            Self::Mono => "Mono",
            Self::Swap => "Swap left / right",
            Self::Left => "Left only",
            Self::Right => "Right only",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "stereo" | "off" => Some(Self::Stereo),
            "mono" => Some(Self::Mono),
            "swap" => Some(Self::Swap),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stereo => "stereo",
            Self::Mono => "mono",
            Self::Swap => "swap",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub volume: f32,
    pub muted: bool,
    pub speed: f32,
    /// Cap the presented frame rate; 0 means unlimited.
    pub fps_limit: u32,
    pub looping: bool,
    /// Seconds the arrow keys jump when seeking.
    pub seek_step: f32,
    /// Register the keyboard's media keys while the player runs.
    pub media_keys: bool,
    /// Extra lift for subtitles, as a fraction of the video height above the
    /// default position (0.0 = bottom, higher moves the line up).
    pub subtitle_offset: f32,
    /// Subtitle timing offset in milliseconds (positive = show later).
    pub subtitle_delay_ms: i32,
    /// Subtitle text scale relative to the default size.
    pub subtitle_scale: f32,
    /// Subtitle foreground color in RGBA order.
    pub subtitle_color: [u8; 4],
    /// Subtitle background opacity, from transparent to opaque.
    pub subtitle_background: f32,
    /// Draw a dark outline around subtitle glyphs for contrast.
    pub subtitle_outline: bool,
    /// Tint of the control-bar audio waveform, in RGBA order. The bars ramp
    /// their own opacity towards the newest sample; this only sets the hue.
    pub waveform_color: [u8; 4],
    /// Animate the accent hue instead of keeping `waveform_color` (RGB mode).
    pub rgb_cycle: bool,
    /// Hue turns per second while `rgb_cycle` is on.
    pub rgb_speed: f32,
    /// Shape language of the buttons, menus and windows.
    pub theme: crate::utils::theme::Theme,
    /// How the picture fits the window.
    pub video_fit: VideoFit,
    /// Keep the window above others.
    pub always_on_top: bool,
    /// Audio timing offset in milliseconds (positive = audio later).
    pub audio_delay_ms: i32,
    /// Try D3D11VA hardware decoding; software is used when it is unavailable.
    pub hardware_decoding: bool,
    /// Picture adjustments.
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    /// Gamma correction (1.0 = unchanged).
    pub gamma: f32,
    /// Rotation in degrees (0, 90, 180, 270) and flips.
    pub rotation: u16,
    pub flip_h: bool,
    pub flip_v: bool,
    /// Zoom factor (1.0 = normal).
    pub zoom: f32,
    /// Last playback position to resume for `resume_path`.
    pub resume_path: Option<PathBuf>,
    pub resume_secs: f64,
    /// Most-recently-updated playback positions and bookmarks, by video path.
    pub playback_history: Vec<PlaybackHistory>,
    /// Last window size in physical pixels.
    pub window: Option<(u32, u32)>,
    /// Folder the open dialog starts in.
    pub last_dir: Option<PathBuf>,
    /// Most recent first.
    pub recent: Vec<PathBuf>,
    /// Selected output device; `None` means the system default.
    pub audio_device: Option<String>,
    /// Playlist restored on the next start, in order.
    pub playlist: Vec<PathBuf>,
    /// Row the playlist last played, restored with it.
    pub playlist_index: usize,
    /// Whether the playlist panel was visible.
    pub playlist_panel: bool,
    /// Folder for saved frames; `None` means next to the video.
    pub screenshot_dir: Option<PathBuf>,
    /// Deinterlace the picture while playing.
    pub deinterlace: bool,
    /// Even out quiet and loud passages with FFmpeg's loudness filter.
    pub normalize_audio: bool,
    /// Tone preset applied before the speed change.
    pub equalizer: Equalizer,
    /// Compress the dynamic range so quiet dialogue stays audible.
    pub night_mode: bool,
    /// Which channels reach the speakers.
    pub channel_mode: ChannelMode,
    /// Play the playlist in random order.
    pub shuffle: bool,
    /// Wrap around when the playlist ends.
    pub repeat_all: bool,
    /// Interface language.
    pub language: crate::utils::i18n::Language,
    /// Free OpenSubtitles API key used by the online subtitle search.
    pub opensubtitles_api_key: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            volume: 0.8,
            muted: false,
            speed: 1.0,
            fps_limit: 0,
            looping: false,
            seek_step: 5.0,
            media_keys: false,
            subtitle_offset: 0.0,
            subtitle_delay_ms: 0,
            subtitle_scale: 1.0,
            subtitle_color: [255, 255, 255, 255],
            subtitle_background: 0.65,
            subtitle_outline: true,
            waveform_color: [88, 152, 255, 255],
            rgb_cycle: false,
            rgb_speed: 0.12,
            theme: crate::utils::theme::Theme::default(),
            video_fit: VideoFit::Fit,
            always_on_top: false,
            audio_delay_ms: 0,
            hardware_decoding: true,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
            rotation: 0,
            flip_h: false,
            flip_v: false,
            zoom: 1.0,
            resume_path: None,
            resume_secs: 0.0,
            playback_history: Vec::new(),
            window: None,
            last_dir: None,
            recent: Vec::new(),
            audio_device: None,
            playlist: Vec::new(),
            playlist_index: 0,
            playlist_panel: false,
            screenshot_dir: None,
            deinterlace: false,
            normalize_audio: false,
            equalizer: Equalizer::Flat,
            night_mode: false,
            channel_mode: ChannelMode::Stereo,
            shuffle: false,
            repeat_all: false,
            language: crate::utils::i18n::Language::English,
            opensubtitles_api_key: String::new(),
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
        let primary = Self::path();
        let text = std::fs::read_to_string(&primary)
            .ok()
            .filter(|text| !text.trim().is_empty())
            .or_else(|| {
                std::fs::read_to_string(primary.with_extension("txt.bak"))
                    .ok()
                    .filter(|text| !text.trim().is_empty())
            })
            .or_else(|| std::fs::read_to_string(Self::legacy_path()).ok());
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
                "fps_limit" => {
                    settings.fps_limit = value
                        .parse::<u32>()
                        .ok()
                        .unwrap_or(settings.fps_limit)
                        .min(360)
                }
                "looping" => settings.looping = value.eq_ignore_ascii_case("true"),
                "seek_step" => settings.seek_step = parse_f32(value, settings.seek_step, 1.0, 60.0),
                "media_keys" => settings.media_keys = value.eq_ignore_ascii_case("true"),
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
                "subtitle_color" => {
                    if let Some(color) = parse_color(value) {
                        settings.subtitle_color = color;
                    }
                }
                "subtitle_background" => {
                    settings.subtitle_background =
                        parse_f32(value, settings.subtitle_background, 0.0, 1.0)
                }
                "subtitle_outline" => settings.subtitle_outline = value != "false",
                "waveform_color" => {
                    if let Some(color) = parse_color(value) {
                        settings.waveform_color = color;
                    }
                }
                "rgb_cycle" => settings.rgb_cycle = value != "false",
                "rgb_speed" => settings.rgb_speed = parse_f32(value, settings.rgb_speed, 0.02, 1.0),
                "theme" => {
                    if let Some(theme) = crate::utils::theme::Theme::parse(value) {
                        settings.theme = theme;
                    }
                }
                "video_fit" => {
                    if let Some(fit) = VideoFit::parse(value) {
                        settings.video_fit = fit;
                    }
                }
                "always_on_top" => settings.always_on_top = value == "true",
                "hardware_decoding" => settings.hardware_decoding = value != "false",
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
                "gamma" => settings.gamma = parse_f32(value, settings.gamma, 0.4, 3.0),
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
                    settings.resume_secs = value
                        .parse::<f64>()
                        .ok()
                        .filter(|secs| secs.is_finite() && (0.0..=315_576_000.0).contains(secs))
                        .unwrap_or(0.0)
                }
                "window" => settings.window = parse_size(value),
                "last_dir" => settings.last_dir = Some(PathBuf::from(value)),
                "recent" => {
                    let path = PathBuf::from(value);
                    if !value.is_empty() && !settings.recent.iter().any(|p| p == &path) {
                        settings.recent.push(path);
                    }
                }
                "audio_device" => {
                    if !value.is_empty() {
                        settings.audio_device = Some(value.to_string());
                    }
                }
                "playlist" => {
                    let path = PathBuf::from(value);
                    if !value.is_empty() && !settings.playlist.iter().any(|p| p == &path) {
                        settings.playlist.push(path);
                    }
                }
                "playlist_index" => settings.playlist_index = value.parse().unwrap_or(0),
                "playlist_panel" => settings.playlist_panel = value.eq_ignore_ascii_case("true"),
                "screenshot_dir" => {
                    if !value.is_empty() {
                        settings.screenshot_dir = Some(PathBuf::from(value));
                    }
                }
                "deinterlace" => settings.deinterlace = value.eq_ignore_ascii_case("true"),
                "normalize_audio" => settings.normalize_audio = value.eq_ignore_ascii_case("true"),
                "equalizer" => {
                    if let Some(preset) = Equalizer::parse(value) {
                        settings.equalizer = preset;
                    }
                }
                "night_mode" => settings.night_mode = value.eq_ignore_ascii_case("true"),
                "channel_mode" => {
                    if let Some(mode) = ChannelMode::parse(value) {
                        settings.channel_mode = mode;
                    }
                }
                "shuffle" => settings.shuffle = value.eq_ignore_ascii_case("true"),
                "repeat_all" => settings.repeat_all = value.eq_ignore_ascii_case("true"),
                "language" => {
                    if let Some(language) = crate::utils::i18n::Language::parse(value) {
                        settings.language = language;
                    }
                }
                "opensubtitles_api_key" => settings.opensubtitles_api_key = value.to_string(),
                "history" => {
                    if let Some(history) = parse_history(value) {
                        settings
                            .playback_history
                            .retain(|entry| entry.path != history.path);
                        settings.playback_history.push(history);
                    }
                }
                _ => {}
            }
        }
        if settings.resume_secs.is_finite() && settings.resume_secs > 0.0 {
            if let Some(path) = settings.resume_path.clone() {
                if !settings
                    .playback_history
                    .iter()
                    .any(|entry| entry.path == path)
                {
                    settings.playback_history.push(PlaybackHistory {
                        path,
                        position: Duration::from_secs_f64(settings.resume_secs),
                        bookmarks: Vec::new(),
                        speed: 1.0,
                        volume: 1.0,
                    });
                }
            }
        }
        settings.recent.truncate(MAX_RECENT);
        settings.playback_history.truncate(MAX_FILE_HISTORY);
        settings.playlist.truncate(MAX_PLAYLIST);
        settings
    }

    pub fn playback_history_for(&self, path: &Path) -> Option<PlaybackHistory> {
        self.playback_history
            .iter()
            .find(|entry| entry.path == path)
            .cloned()
    }

    pub fn set_playback_history(
        &mut self,
        path: &Path,
        position: Duration,
        bookmarks: &[Duration],
        speed: f32,
        volume: f32,
    ) {
        self.playback_history.retain(|entry| entry.path != path);
        self.playback_history.insert(
            0,
            PlaybackHistory {
                path: path.to_path_buf(),
                position,
                bookmarks: {
                    let mut marks = bookmarks.to_vec();
                    marks.sort_unstable();
                    marks.dedup();
                    marks.truncate(MAX_BOOKMARKS_PER_FILE);
                    marks
                },
                speed: speed.clamp(0.1, 4.0),
                volume: volume.clamp(0.0, 3.0),
            },
        );
        self.playback_history.truncate(MAX_FILE_HISTORY);
    }

    /// Record a file as most recent and remember its folder.
    pub fn push_recent(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(MAX_RECENT);
        if !crate::utils::format::is_remote_source(path) {
            if let Some(dir) = path.parent() {
                self.last_dir = Some(dir.to_path_buf());
            }
        }
    }

    /// Write through a temporary file and a synced handle so a crash mid-save
    /// leaves either the old file or the new one, never a half file. The
    /// previous contents are kept as `.bak` for the same reason.
    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let pending = path.with_extension(format!("{}.tmp", std::process::id()));
        let result = Self::write_synced(&pending, &self.serialize()).and_then(|()| {
            if path.is_file() {
                let _ = std::fs::copy(&path, path.with_extension("txt.bak"));
            }
            std::fs::rename(&pending, &path)
        });
        if let Err(e) = result {
            let _ = std::fs::remove_file(&pending);
            crate::utils::logger::warn(&format!("settings save: {e}"));
        }
    }

    fn write_synced(path: &Path, text: &str) -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(path)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()
    }

    fn serialize(&self) -> String {
        let mut out = String::from("# mh3-video-player settings\n");
        out.push_str(&format!("volume={:.3}\n", self.volume));
        out.push_str(&format!("muted={}\n", self.muted));
        out.push_str(&format!("speed={:.2}\n", self.speed));
        out.push_str(&format!("fps_limit={}\n", self.fps_limit));
        out.push_str(&format!("looping={}\n", self.looping));
        out.push_str(&format!("seek_step={}\n", self.seek_step));
        out.push_str(&format!("media_keys={}\n", self.media_keys));
        out.push_str(&format!("subtitle_offset={:.3}\n", self.subtitle_offset));
        out.push_str(&format!("subtitle_delay_ms={}\n", self.subtitle_delay_ms));
        out.push_str(&format!("subtitle_scale={:.3}\n", self.subtitle_scale));
        out.push_str(&format!(
            "subtitle_color=#{:02x}{:02x}{:02x}{:02x}\n",
            self.subtitle_color[0],
            self.subtitle_color[1],
            self.subtitle_color[2],
            self.subtitle_color[3]
        ));
        out.push_str(&format!(
            "subtitle_background={:.3}\n",
            self.subtitle_background
        ));
        out.push_str(&format!("subtitle_outline={}\n", self.subtitle_outline));
        out.push_str(&format!(
            "waveform_color=#{:02x}{:02x}{:02x}{:02x}\n",
            self.waveform_color[0],
            self.waveform_color[1],
            self.waveform_color[2],
            self.waveform_color[3]
        ));
        out.push_str(&format!("rgb_cycle={}\n", self.rgb_cycle));
        out.push_str(&format!("rgb_speed={}\n", self.rgb_speed));
        out.push_str(&format!("theme={}\n", self.theme.as_str()));
        out.push_str(&format!("video_fit={}\n", self.video_fit.as_str()));
        out.push_str(&format!("always_on_top={}\n", self.always_on_top));
        out.push_str(&format!("hardware_decoding={}\n", self.hardware_decoding));
        out.push_str(&format!("audio_delay_ms={}\n", self.audio_delay_ms));
        out.push_str(&format!("brightness={:.3}\n", self.brightness));
        out.push_str(&format!("contrast={:.3}\n", self.contrast));
        out.push_str(&format!("saturation={:.3}\n", self.saturation));
        out.push_str(&format!("gamma={:.3}\n", self.gamma));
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
        if let Some(device) = &self.audio_device {
            out.push_str(&format!("audio_device={device}\n"));
        }
        for path in self.playlist.iter().take(MAX_PLAYLIST) {
            out.push_str(&format!("playlist={}\n", path.display()));
        }
        out.push_str(&format!("playlist_index={}\n", self.playlist_index));
        out.push_str(&format!("playlist_panel={}\n", self.playlist_panel));
        if let Some(dir) = &self.screenshot_dir {
            out.push_str(&format!("screenshot_dir={}\n", dir.display()));
        }
        out.push_str(&format!("deinterlace={}\n", self.deinterlace));
        out.push_str(&format!("normalize_audio={}\n", self.normalize_audio));
        out.push_str(&format!("equalizer={}\n", self.equalizer.as_str()));
        out.push_str(&format!("night_mode={}\n", self.night_mode));
        out.push_str(&format!("channel_mode={}\n", self.channel_mode.as_str()));
        out.push_str(&format!("shuffle={}\n", self.shuffle));
        out.push_str(&format!("repeat_all={}\n", self.repeat_all));
        out.push_str(&format!("language={}\n", self.language.tag()));
        out.push_str(&format!(
            "opensubtitles_api_key={}\n",
            self.opensubtitles_api_key
        ));
        for history in &self.playback_history {
            out.push_str("history=");
            out.push_str(&encode_path(&history.path));
            out.push('|');
            out.push_str(&history.position.as_millis().to_string());
            out.push('|');
            for (index, bookmark) in history.bookmarks.iter().enumerate() {
                if index != 0 {
                    out.push(',');
                }
                out.push_str(&bookmark.as_millis().to_string());
            }
            out.push_str(&format!("|{:.3}|{:.3}", history.speed, history.volume));
            out.push('\n');
        }
        out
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

fn parse_color(value: &str) -> Option<[u8; 4]> {
    let value = value.trim().strip_prefix('#').unwrap_or(value.trim());
    if !value.is_ascii() || (value.len() != 6 && value.len() != 8) {
        return None;
    }
    let mut channels = [255u8; 4];
    for (index, channel) in channels.iter_mut().enumerate().take(value.len() / 2) {
        *channel = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(channels)
}

fn parse_size(value: &str) -> Option<(u32, u32)> {
    let (w, h) = value.split_once('x')?;
    let (w, h) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
    // Anything smaller than a usable window is a corrupt or stale value.
    (w >= 200 && h >= 150 && w <= 16_000 && h <= 16_000).then_some((w, h))
}

fn parse_history(value: &str) -> Option<PlaybackHistory> {
    let mut parts = value.split('|');
    let path = decode_path(parts.next()?)?;
    let position = Duration::from_millis(parts.next()?.parse::<u64>().ok()?);
    let mut bookmarks: Vec<_> = parts
        .next()?
        .split(',')
        .filter(|bookmark| !bookmark.is_empty())
        .filter_map(|bookmark| bookmark.parse::<u64>().ok())
        .take(MAX_BOOKMARKS_PER_FILE)
        .map(Duration::from_millis)
        .collect();
    bookmarks.sort_unstable();
    bookmarks.dedup();
    // Speed and volume were added later; older lines simply lack them.
    let speed = parts
        .next()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(1.0)
        .clamp(0.1, 4.0);
    let volume = parts
        .next()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(1.0)
        .clamp(0.0, 3.0);
    if parts.next().is_some() {
        return None;
    }
    Some(PlaybackHistory {
        path,
        position,
        bookmarks,
        speed,
        volume,
    })
}

fn encode_path(path: &Path) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = path.to_string_lossy();
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes.bytes() {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 15) as usize] as char);
    }
    encoded
}

fn decode_path(value: &str) -> Option<PathBuf> {
    if value.is_empty() || !value.len().is_multiple_of(2) || value.len() > 65_536 {
        return None;
    }
    let (pairs, _) = value.as_bytes().as_chunks::<2>();
    let bytes = pairs
        .iter()
        .map(|pair| Some((hex_digit(pair[0])? << 4) | hex_digit(pair[1])?))
        .collect::<Option<Vec<_>>>()?;
    let decoded = String::from_utf8(bytes).ok()?;
    (!decoded.contains('\0')).then(|| PathBuf::from(decoded))
}

fn hex_digit(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{PlaybackHistory, Settings};
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn audio_and_subtitle_preferences_round_trip_and_corrupt_colors_are_ignored() {
        let settings = Settings {
            audio_device: Some("Speakers = خروجی صدا".to_string()),
            subtitle_color: [240, 220, 20, 190],
            subtitle_background: 0.25,
            subtitle_outline: false,
            waveform_color: [10, 20, 30, 128],
            rgb_cycle: true,
            rgb_speed: 0.5,
            theme: crate::utils::theme::Theme::Neon,
            gamma: 1.7,
            fps_limit: 60,
            language: crate::utils::i18n::Language::Persian,
            ..Settings::default()
        };
        let loaded = Settings::parse(&settings.serialize());
        assert_eq!(loaded.audio_device, settings.audio_device);
        assert_eq!(loaded.subtitle_color, settings.subtitle_color);
        assert_eq!(loaded.subtitle_background, settings.subtitle_background);
        assert_eq!(loaded.subtitle_outline, settings.subtitle_outline);
        assert_eq!(loaded.waveform_color, settings.waveform_color);
        assert_eq!(loaded.rgb_cycle, settings.rgb_cycle);
        assert_eq!(loaded.rgb_speed, settings.rgb_speed);
        assert_eq!(loaded.theme, settings.theme);
        assert_eq!(
            Settings::parse("theme=terminal\n").theme,
            crate::utils::theme::Theme::Terminal
        );
        assert_eq!(
            Settings::parse("theme=bogus\n").theme,
            crate::utils::theme::Theme::default()
        );
        assert_eq!(loaded.gamma, settings.gamma);
        assert_eq!(loaded.fps_limit, 60);
        assert_eq!(loaded.language, crate::utils::i18n::Language::Persian);
        assert_eq!(
            Settings::parse("language=de\n").language,
            crate::utils::i18n::Language::German
        );
        assert_eq!(
            Settings::parse("language=bogus\n").language,
            crate::utils::i18n::Language::English
        );
        assert!(!Settings::parse("rgb_cycle=false\n").rgb_cycle);
        assert_eq!(Settings::parse("rgb_speed=9\n").rgb_speed, 1.0);
        assert_eq!(Settings::parse("rgb_speed=0\n").rgb_speed, 0.02);

        assert_eq!(Settings::parse("fps_limit=1000\n").fps_limit, 360);
        assert_eq!(Settings::parse("fps_limit=nope\n").fps_limit, 0);
        assert_eq!(
            Settings::parse("waveform_color=#ff8800\n").waveform_color,
            [255, 136, 0, 255]
        );
        assert_eq!(
            Settings::parse("waveform_color=nope\n").waveform_color,
            Settings::default().waveform_color
        );

        for color in ["#aبcdefg", "#12345", "#nothex", "#fffffffff"] {
            let corrupt = Settings::parse(&format!("subtitle_color={color}\ngamma=NaN\n"));
            assert_eq!(corrupt.subtitle_color, [255; 4]);
            assert_eq!(corrupt.gamma, 1.0);
        }
        assert_eq!(
            Settings::parse("subtitle_color=#12ab34").subtitle_color,
            [18, 171, 52, 255]
        );
    }

    #[test]
    fn playlist_order_and_panel_visibility_round_trip() {
        let settings = Settings {
            playlist: vec![
                PathBuf::from(r"C:\Videos\one.mkv"),
                PathBuf::from("https://example.test/two.m3u8"),
                PathBuf::from(r"D:\سریال\قسمت ۳.mp4"),
            ],
            playlist_index: 2,
            playlist_panel: true,
            screenshot_dir: Some(PathBuf::from(r"D:\Snaps")),
            deinterlace: true,
            normalize_audio: true,
            shuffle: true,
            repeat_all: true,
            ..Settings::default()
        };
        let loaded = Settings::parse(&settings.serialize());
        assert_eq!(loaded.playlist, settings.playlist);
        assert_eq!(loaded.playlist_index, 2);
        assert!(loaded.playlist_panel);
        assert_eq!(loaded.screenshot_dir, settings.screenshot_dir);
        assert!(loaded.deinterlace);
        assert!(loaded.normalize_audio);
        assert!(loaded.shuffle);
        assert!(loaded.repeat_all);

        // Duplicates collapse, a corrupt index falls back, and the list stops
        // growing past its limit.
        let duplicated = Settings::parse("playlist=a.mkv\nplaylist=a.mkv\nplaylist=b.mkv\n");
        assert_eq!(
            duplicated.playlist,
            vec![PathBuf::from("a.mkv"), PathBuf::from("b.mkv")]
        );
        assert_eq!(Settings::parse("playlist_index=nope\n").playlist_index, 0);
        let long = (0..600).fold(String::new(), |mut out, index| {
            out.push_str(&format!("playlist={index}.mkv\n"));
            out
        });
        assert_eq!(Settings::parse(&long).playlist.len(), 500);
    }

    #[test]
    fn save_falls_back_to_the_previous_file_when_the_new_one_is_broken() {
        let dir = std::env::temp_dir().join(format!("mh3-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let previous = std::env::var_os("APPDATA");
        std::env::set_var("APPDATA", &dir);

        let settings = Settings {
            fps_limit: 24,
            ..Settings::default()
        };
        settings.save();
        let settings = Settings {
            fps_limit: 30,
            ..settings
        };
        settings.save();
        assert_eq!(Settings::load().fps_limit, 30);
        let path = Settings::path();
        std::fs::write(&path, "# truncated\nfps_limit=nope\n").unwrap();

        // The main file still parses, so it wins; the backup has to carry the
        // last good value when the main file cannot be read at all.
        assert_eq!(Settings::load().fps_limit, 0);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(Settings::load().fps_limit, 24);

        if let Some(previous) = previous {
            std::env::set_var("APPDATA", previous);
        } else {
            std::env::remove_var("APPDATA");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_a_url_keeps_the_local_file_dialog_directory() {
        let mut settings = Settings::default();
        let local = PathBuf::from(r"C:\Videos\sample.mkv");
        settings.push_recent(&local);
        let last_dir = settings.last_dir.clone();
        let remote = PathBuf::from("https://example.com/video.mp4?token=123");
        settings.push_recent(&remote);
        assert_eq!(settings.last_dir, last_dir);
        assert_eq!(settings.recent.first(), Some(&remote));
    }

    #[test]
    fn old_settings_format_is_still_read_during_directory_migration() {
        let settings = Settings::parse("volume=1.25\nspeed=1.50\nrecent=C:\\Videos\\sample.mkv\n");
        assert_eq!(settings.volume, 1.25);
        assert_eq!(settings.speed, 1.5);
        assert_eq!(settings.recent.len(), 1);
        assert!(Settings::path().ends_with("mh3-video-player/settings.txt"));
        assert!(Settings::legacy_path().ends_with("video-player/settings.txt"));
    }

    #[test]
    fn per_file_history_round_trips_unicode_paths_positions_and_bookmarks() {
        let first = PathBuf::from(r"D:\فیلم‌ها\Cut|Final=01.mkv");
        let second = PathBuf::from(r"D:\Videos\second.mkv");
        let mut settings = Settings::default();
        settings.set_playback_history(
            &first,
            Duration::from_millis(42_125),
            &[Duration::from_millis(8_250), Duration::from_secs(35)],
            1.25,
            0.8,
        );
        settings.set_playback_history(&second, Duration::from_secs(9), &[], 1.0, 1.0);

        let loaded = Settings::parse(&settings.serialize());
        assert_eq!(
            loaded.playback_history_for(&first),
            settings.playback_history_for(&first)
        );
        assert_eq!(
            loaded.playback_history_for(&second),
            settings.playback_history_for(&second)
        );
    }

    #[test]
    fn each_file_keeps_its_bookmarks_and_legacy_resume_is_migrated() {
        let first = PathBuf::from(r"C:\Videos\first.mkv");
        let second = PathBuf::from(r"C:\Videos\second.mkv");
        let first_history = PlaybackHistory {
            path: first.clone(),
            position: Duration::from_secs(12),
            bookmarks: vec![Duration::from_secs(3)],
            speed: 1.5,
            volume: 1.2,
        };
        let mut settings = Settings::default();
        settings.playback_history.push(first_history.clone());
        settings.set_playback_history(&second, Duration::from_secs(35), &[], 1.0, 1.0);

        let legacy = Settings::parse("resume_path=C:\\Videos\\old.mkv\nresume_secs=44.25\n");
        let old = PathBuf::from(r"C:\Videos\old.mkv");

        assert_eq!(settings.playback_history_for(&first), Some(first_history));
        assert_eq!(
            settings.playback_history_for(&second).unwrap().position,
            Duration::from_secs(35)
        );
        assert_eq!(
            legacy.playback_history_for(&old).unwrap().position,
            Duration::from_millis(44_250)
        );
    }

    #[test]
    fn corrupt_history_lines_are_ignored() {
        let settings = Settings::parse(concat!(
            "history=not-hex|12|1,2\n",
            "history=4100|invalid|1\n",
            "history=ff|12|2\n",
        ));
        assert!(settings.playback_history.is_empty());
    }

    #[test]
    fn channel_mode_round_trips_and_rejects_unknown_values() {
        for mode in super::ChannelMode::ALL {
            let settings = Settings {
                channel_mode: mode,
                ..Settings::default()
            };
            let loaded = Settings::parse(&settings.serialize());
            assert_eq!(loaded.channel_mode, mode, "mode {}", mode.as_str());
        }
        assert_eq!(
            Settings::parse("channel_mode=bogus\n").channel_mode,
            super::ChannelMode::Stereo
        );
    }
}
