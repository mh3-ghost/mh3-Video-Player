//! Small helpers shared across the UI.

use std::time::Duration;

/// `1:23:45` or `3:07`, depending on length.
pub fn format_time(d: Duration) -> String {
    let total = d.as_secs();
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// `1920 × 1080` style label.
pub fn format_size(w: u32, h: u32) -> String {
    format!("{w} × {h}")
}

/// Parse a typed position: `83`, `1:23`, `0:01:23` or `0:01:23.5`.
pub fn parse_time(text: &str) -> Option<Duration> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let parts: Vec<&str> = text.split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut seconds = 0.0_f64;
    for (index, part) in parts.iter().enumerate() {
        let value: f64 = part.trim().parse().ok()?;
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        seconds += value * 60_f64.powi((parts.len() - 1 - index) as i32);
    }
    Some(Duration::from_secs_f64(seconds))
}

/// Human readable file size.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Short file name for the title bar.
pub fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

/// Whether a source is a URL that FFmpeg can open through a network protocol.
pub fn is_remote_source(path: &std::path::Path) -> bool {
    let text = path.to_string_lossy();
    let Some((scheme, _)) = text.split_once("://") else {
        return false;
    };
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "rtsp" | "rtmp" | "tcp" | "udp"
    )
}

/// A compact label for a local filename or a remote URL.
pub fn source_name(path: &std::path::Path) -> String {
    if !is_remote_source(path) {
        return file_name(path);
    }
    let text = path.to_string_lossy();
    let source = text.split(['?', '#']).next().unwrap_or(&text);
    let address = source
        .split_once("://")
        .map(|(_, value)| value)
        .unwrap_or(source);
    address
        .rsplit('/')
        .next()
        .filter(|value| !value.is_empty())
        .unwrap_or(address.trim_end_matches('/'))
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn typed_times_parse_in_seconds_minutes_and_hours() {
        assert_eq!(parse_time("90"), Some(Duration::from_secs(90)));
        assert_eq!(parse_time(" 1:23 "), Some(Duration::from_secs(83)));
        assert_eq!(
            parse_time("1:02:03"),
            Some(Duration::from_secs(3600 + 120 + 3))
        );
        assert_eq!(parse_time("0:00:05.5"), Some(Duration::from_secs_f64(5.5)));
        assert_eq!(parse_time("0"), Some(Duration::ZERO));
        for bad in ["", "abc", "1:2:3:4", "-5", "1::2", "1:x"] {
            assert_eq!(parse_time(bad), None, "{bad:?} must not parse");
        }
    }

    #[test]
    fn source_labels_handle_local_files_streams_and_url_suffixes() {
        assert_eq!(source_name(Path::new("clip.mkv")), "clip.mkv");
        assert!(!is_remote_source(Path::new(r"C:\Videos\clip.mkv")));
        assert!(!is_remote_source(Path::new("file:///C:/Videos/clip.mkv")));
        for url in [
            "https://example.com/clip.mp4?token=secret#time",
            "RTSP://camera/clip.mp4",
        ] {
            assert!(is_remote_source(Path::new(url)));
            assert_eq!(source_name(Path::new(url)), "clip.mp4");
        }
        assert_eq!(
            source_name(Path::new("udp://127.0.0.1:1234")),
            "127.0.0.1:1234"
        );
        assert_eq!(
            source_name(Path::new("https://example.com/")),
            "example.com"
        );
    }
}
