//! External subtitles: SRT parsing and cue lookup.
//!
//! Only the text-track side of a subtitle is handled here (an external `.srt`
//! next to the video, or one picked by hand). Rendering lives in the UI.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// One subtitle line with the times it is on screen.
pub struct Cue {
    pub start: Duration,
    pub end: Duration,
    pub text: String,
}

/// A loaded subtitle track. An empty one is a valid "nothing to show" state.
pub struct Subtitles {
    pub path: Option<PathBuf>,
    pub enabled: bool,
    cues: Vec<Cue>,
}

impl Subtitles {
    pub fn empty() -> Self {
        Self {
            path: None,
            enabled: true,
            cues: Vec::new(),
        }
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(path)?;
        let cues = parse(&decode_text(&bytes));
        anyhow::ensure!(!cues.is_empty(), "no cues in {}", path.display());
        Ok(Self {
            path: Some(path.to_path_buf()),
            enabled: true,
            cues,
        })
    }

    /// `<video stem>.srt` next to the file, matched case-insensitively so a
    /// `Movie.SRT` still pairs with `Movie.mkv`.
    pub fn sibling_for(video: &Path) -> Option<PathBuf> {
        let stem = video.file_stem()?.to_string_lossy().to_string();
        let dir = video.parent()?;
        let direct = dir.join(format!("{stem}.srt"));
        if direct.is_file() {
            return Some(direct);
        }
        std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .find(|candidate| {
                candidate
                    .extension()
                    .map(|e| e.eq_ignore_ascii_case("srt"))
                    .unwrap_or(false)
                    && candidate
                        .file_stem()
                        .map(|s| s.to_string_lossy().eq_ignore_ascii_case(&stem))
                        .unwrap_or(false)
            })
    }

    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    /// Add a cue decoded from an internal subtitle stream. Events arrive in
    /// playback order, but a seek can splice an older cue in, so the list is
    /// kept sorted by start time.
    pub fn push_cue(&mut self, start: Duration, end: Duration, text: String) {
        if end <= start || text.is_empty() {
            return;
        }
        let at = self.cues.partition_point(|cue| cue.start <= start);
        // A seek or a backfill can deliver a cue we already have.
        let dup = self.cues[at.saturating_sub(4)..at.min(self.cues.len())]
            .iter()
            .chain(self.cues[at..].iter().take(4))
            .any(|cue| cue.start == start && cue.end == end && cue.text == text);
        if dup {
            return;
        }
        self.cues.insert(at, Cue { start, end, text });
    }

    pub fn len(&self) -> usize {
        self.cues.len()
    }

    /// The text that belongs at `pos`, if a cue covers it. `delay_ms` shifts
    /// timing: positive shows subtitles later, negative earlier.
    pub fn text_at(&self, pos: Duration, delay_ms: i32) -> Option<&str> {
        if !self.enabled || self.cues.is_empty() {
            return None;
        }
        let adjusted = if delay_ms >= 0 {
            pos.saturating_sub(Duration::from_millis(delay_ms as u64))
        } else {
            pos.saturating_add(Duration::from_millis((-delay_ms) as u64))
        };
        // Cues are sorted by start time, so the candidate is the last one that
        // started at or before `adjusted`; a short backward walk covers overlaps.
        let index = match self.cues.binary_search_by(|cue| cue.start.cmp(&adjusted)) {
            Ok(i) => i,
            Err(0) => return None,
            Err(i) => i - 1,
        };
        self.cues[..=index]
            .iter()
            .rev()
            .take(8)
            .find(|cue| adjusted < cue.end)
            .map(|cue| cue.text.as_str())
    }
}

impl Default for Subtitles {
    fn default() -> Self {
        Self::empty()
    }
}

fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

fn parse(text: &str) -> Vec<Cue> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues: Vec<Cue> = Vec::new();
    for block in normalized.split("\n\n") {
        let mut lines = block.lines().skip_while(|line| line.trim().is_empty());

        // The index line is optional, so a block is identified by its time line.
        let mut time_line = "";
        for line in lines.by_ref() {
            if line.contains("-->") {
                time_line = line;
                break;
            }
        }
        let Some((start, end)) = parse_times(time_line) else {
            continue;
        };

        let body: Vec<&str> = lines.collect();
        let text = clean_markup(&body.join("\n"));
        if text.is_empty() || end <= start {
            continue;
        }
        cues.push(Cue { start, end, text });
    }
    cues.sort_by_key(|cue| cue.start);
    cues
}

/// `00:00:01,000 --> 00:00:03,500`; the millisecond separator may be a dot.
fn parse_times(line: &str) -> Option<(Duration, Duration)> {
    let (from, to) = line.split_once("-->")?;
    Some((parse_time(from)?, parse_time(to)?))
}

fn parse_time(text: &str) -> Option<Duration> {
    let text = text.trim();
    let (clock, millis) = match text.rsplit_once([',', '.']) {
        Some((clock, millis)) => (clock, millis),
        None => (text, "0"),
    };
    let mut parts = clock.split(':');
    let hours: u64 = parts.next()?.trim().parse().ok()?;
    let minutes: u64 = parts.next()?.trim().parse().ok()?;
    let seconds: u64 = parts.next()?.trim().parse().ok()?;
    let millis: u64 = millis.trim().parse().ok()?;
    Some(Duration::from_millis(
        hours * 3_600_000 + minutes * 60_000 + seconds * 1_000 + millis,
    ))
}

/// Drop markup (`<i>`, `{\an8}`, …) so the raw text can be drawn as-is.
pub(crate) fn clean_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            '{' => in_tag = true,
            '}' => in_tag = false,
            other if !in_tag => out.push(other),
            _ => {}
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "1\n00:00:00,000 --> 00:00:30,000\nfirst line\nsecond line\n\n2\n00:00:30,500 --> 00:00:31,000\n<i>cue two</i>\n";

    fn track() -> Subtitles {
        Subtitles {
            path: None,
            enabled: true,
            cues: parse(SAMPLE),
        }
    }

    #[test]
    fn parses_cues_and_strips_markup() {
        let subtitles = track();
        let cues = &subtitles.cues;
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "first line\nsecond line");
        assert_eq!(cues[1].text, "cue two");
        assert_eq!(cues[0].end, Duration::from_secs(30));
    }

    #[test]
    fn lookup_respects_the_cue_window() {
        let subtitles = track();
        assert_eq!(
            subtitles.text_at(Duration::from_secs(5), 0),
            Some("first line\nsecond line")
        );
        assert_eq!(subtitles.text_at(Duration::from_millis(30_200), 0), None);
        assert_eq!(
            subtitles.text_at(Duration::from_millis(30_700), 0),
            Some("cue two")
        );
        assert_eq!(subtitles.text_at(Duration::from_secs(40), 0), None);
    }

    #[test]
    fn nothing_is_shown_while_disabled() {
        let mut subtitles = track();
        subtitles.enabled = false;
        assert_eq!(subtitles.text_at(Duration::from_secs(5), 0), None);
    }

    #[test]
    fn subtitle_delay_shifts_lookup() {
        let subtitles = track();
        // Positive delay: at 30.7s show what was at 30.2s (the gap) instead of cue two.
        assert_eq!(subtitles.text_at(Duration::from_millis(30_700), 500), None);
        // Negative delay: at 29.7s show cue two, which starts at 30.5s.
        assert_eq!(
            subtitles.text_at(Duration::from_millis(29_700), -800),
            Some("cue two")
        );
    }
}
