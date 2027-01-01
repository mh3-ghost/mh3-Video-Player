//! External SRT, ASS/SSA and WebVTT text subtitles, with legacy Persian decoding.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// One subtitle line with the times it is on screen.
#[derive(Clone, Debug)]
pub struct Cue {
    pub start: Duration,
    pub end: Duration,
    pub text: String,
}

/// A loaded subtitle track. An empty one is a valid "nothing to show" state.
#[derive(Clone)]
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

    /// `<video stem>` next to the file, preferring SRT then ASS, SSA and WebVTT.
    pub fn sibling_for(video: &Path) -> Option<PathBuf> {
        let stem = video.file_stem()?.to_string_lossy().to_string();
        let dir = video.parent()?;
        const FORMATS: [&str; 4] = ["srt", "ass", "ssa", "vtt"];
        for extension in FORMATS {
            let direct = dir.join(format!("{stem}.{extension}"));
            if direct.is_file() {
                return Some(direct);
            }
        }
        for extension in FORMATS {
            if let Some(path) = std::fs::read_dir(dir)
                .ok()?
                .flatten()
                .map(|entry| entry.path())
                .find(|candidate| {
                    candidate
                        .extension()
                        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
                        && candidate.file_stem().is_some_and(|value| {
                            value.to_string_lossy().eq_ignore_ascii_case(&stem)
                        })
                })
            {
                return Some(path);
            }
        }
        None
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

    /// Cues in source time, for the transcript and synchronization tools.
    pub fn cues(&self) -> &[Cue] {
        &self.cues
    }

    /// A separate track with a linear timing correction. The original is untouched.
    pub fn retimed(&self, timing: TimingTransform) -> anyhow::Result<Self> {
        anyhow::ensure!(
            timing.scale.is_finite() && timing.scale > 0.0 && timing.offset.is_finite(),
            "invalid subtitle timing correction"
        );
        let mut cues = Vec::with_capacity(self.cues.len());
        for cue in &self.cues {
            let end = timing.seconds(cue.end.as_secs_f64());
            if end <= 0.0 {
                continue;
            }
            let start = timing.seconds(cue.start.as_secs_f64()).max(0.0);
            anyhow::ensure!(
                end.is_finite() && end < u64::MAX as f64,
                "corrected subtitle time is too large"
            );
            if end > start {
                cues.push(Cue {
                    start: Duration::from_secs_f64(start),
                    end: Duration::from_secs_f64(end),
                    text: cue.text.clone(),
                });
            }
        }
        anyhow::ensure!(
            !cues.is_empty(),
            "the timing correction puts every cue before the video starts"
        );
        Ok(Self {
            path: self.path.clone(),
            enabled: self.enabled,
            cues,
        })
    }

    /// Portable UTF-8 SRT output. Millisecond rounding cannot create zero-length cues.
    pub fn to_srt(&self) -> String {
        let mut out = String::new();
        for (index, cue) in self.cues.iter().enumerate() {
            let start = cue.start.as_millis();
            let end = cue.end.as_millis().max(start + 1);
            out.push_str(&format!(
                "{}\n{} --> {}\n{}\n\n",
                index + 1,
                srt_clock(start),
                srt_clock(end),
                cue.text
            ));
        }
        out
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

/// Map source subtitle time to video time using two matching spoken sentences.
#[derive(Clone, Copy, Debug)]
pub struct TimingTransform {
    pub scale: f64,
    pub offset: f64,
}

impl TimingTransform {
    pub fn from_anchors(
        subtitle_a: f64,
        video_a: f64,
        subtitle_b: f64,
        video_b: f64,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            [subtitle_a, video_a, subtitle_b, video_b]
                .iter()
                .all(|v| v.is_finite() && *v >= 0.0),
            "reference times must be finite and non-negative"
        );
        anyhow::ensure!(
            subtitle_b > subtitle_a && video_b > video_a,
            "the second reference must be later than the first in both subtitle and video"
        );
        let scale = (video_b - video_a) / (subtitle_b - subtitle_a);
        let offset = video_a - subtitle_a * scale;
        anyhow::ensure!(
            scale.is_finite() && scale > 0.0 && offset.is_finite(),
            "invalid reference interval"
        );
        Ok(Self { scale, offset })
    }

    pub fn seconds(self, source_seconds: f64) -> f64 {
        source_seconds * self.scale + self.offset
    }
}

fn srt_clock(milliseconds: u128) -> String {
    format!(
        "{:02}:{:02}:{:02},{:03}",
        milliseconds / 3_600_000,
        milliseconds / 60_000 % 60,
        milliseconds / 1000 % 60,
        milliseconds % 1000
    )
}

impl Default for Subtitles {
    fn default() -> Self {
        Self::empty()
    }
}

fn decode_text(bytes: &[u8]) -> String {
    if let Some(bytes) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(bytes, u16::from_le_bytes);
    }
    if let Some(bytes) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(bytes, u16::from_be_bytes);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => encoding_rs::WINDOWS_1256.decode(bytes).0.into_owned(),
    }
}

/// Decode UTF-16 code units, dropping an odd trailing byte.
fn decode_utf16(bytes: &[u8], to_unit: fn([u8; 2]) -> u16) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    char::decode_utf16(pairs.iter().map(|pair| to_unit(*pair)))
        .map(|ch| ch.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn parse(text: &str) -> Vec<Cue> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if normalized
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case("[Events]"))
    {
        return parse_ass(&normalized);
    }
    let mut cues: Vec<Cue> = Vec::new();
    for block in normalized.split("\n\n") {
        let heading = block.trim_start();
        if heading.starts_with("NOTE")
            || heading.starts_with("STYLE")
            || heading.starts_with("REGION")
        {
            continue;
        }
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
    Some((
        parse_time(from.trim())?,
        parse_time(to.split_whitespace().next()?)?,
    ))
}

fn parse_time(text: &str) -> Option<Duration> {
    let text = text.trim();
    let (clock, fraction) = match text.split_once(['.', ',']) {
        Some((clock, millis)) => (clock, millis),
        None => (text, "0"),
    };
    let mut parts = clock.trim().split(':').rev();
    let seconds: u64 = parts.next()?.parse().ok()?;
    let minutes: u64 = parts.next()?.parse().ok()?;
    let hours: u64 = parts.next().map(str::parse).transpose().ok()?.unwrap_or(0);
    if parts.next().is_some() || minutes > 59 || seconds > 59 {
        return None;
    }
    let fraction = fraction.trim();
    if !fraction.bytes().all(|byte| byte.is_ascii_digit()) || fraction.len() > 9 {
        return None;
    }
    let nanos: u32 = if fraction.is_empty() {
        0
    } else {
        format!("{fraction:0<9}").parse().ok()?
    };
    Some(
        Duration::from_secs(
            hours
                .checked_mul(3_600)?
                .checked_add(minutes * 60 + seconds)?,
        ) + Duration::from_nanos(nanos as u64),
    )
}

fn parse_ass(text: &str) -> Vec<Cue> {
    let mut events = false;
    let mut format: Vec<String> = Vec::new();
    let mut cues = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            events = line.eq_ignore_ascii_case("[Events]");
            continue;
        }
        if !events {
            continue;
        }
        let Some((kind, body)) = line.split_once(':') else {
            continue;
        };
        if kind.eq_ignore_ascii_case("Format") {
            format = body
                .split(',')
                .map(|field| field.trim().to_ascii_lowercase())
                .collect();
            continue;
        }
        if !kind.eq_ignore_ascii_case("Dialogue") {
            continue;
        }
        let default = [
            "layer", "start", "end", "style", "name", "marginl", "marginr", "marginv", "effect",
            "text",
        ];
        let fields: Vec<&str> = if format.is_empty() {
            default.to_vec()
        } else {
            format.iter().map(String::as_str).collect()
        };
        let Some(start_index) = fields.iter().position(|name| *name == "start") else {
            continue;
        };
        let Some(end_index) = fields.iter().position(|name| *name == "end") else {
            continue;
        };
        let Some(text_index) = fields.iter().position(|name| *name == "text") else {
            continue;
        };
        // Text is the final field in ASS/SSA; commas in it are literal text.
        if text_index + 1 != fields.len() {
            continue;
        }
        let values: Vec<&str> = body.trim().splitn(fields.len(), ',').collect();
        let (Some(start), Some(end), Some(body)) = (
            values.get(start_index).and_then(|value| parse_time(value)),
            values.get(end_index).and_then(|value| parse_time(value)),
            values.get(text_index),
        ) else {
            continue;
        };
        let text = clean_markup(
            &body
                .replace("\\N", "\n")
                .replace("\\n", "\n")
                .replace("\\h", " "),
        );
        if end > start && !text.is_empty() {
            cues.push(Cue { start, end, text });
        }
    }
    cues.sort_by_key(|cue| cue.start);
    cues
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
    out.trim()
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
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

    #[test]
    fn decodes_utf8_bom_and_legacy_persian_windows_1256() {
        let utf8 = decode_text(&[0xef, 0xbb, 0xbf, b'h', b'i']);
        assert_eq!(utf8, "hi");

        // The Arabic letter beh is 0xC8 in Windows-1256 and UTF-8 D8 A8.
        let legacy = decode_text(&[0xc8]);
        assert_eq!(legacy, "ب");
    }

    #[test]
    fn decodes_bom_marked_utf16_and_recovers_astral_characters() {
        let utf16 = decode_text(&[0xff, 0xfe, b'h', 0, 0x3d, 0xd8, 0x00, 0xde]);
        assert_eq!(utf16, "h😀");
    }

    #[test]
    fn parses_webvtt_timestamps_and_fractional_precision() {
        assert_eq!(
            super::parse_time("01:02.125"),
            Some(Duration::from_millis(62_125))
        );
        assert_eq!(
            super::parse_time("1:02:03.123456"),
            Some(Duration::from_secs(3_723) + Duration::from_micros(123_456))
        );
        assert_eq!(super::parse_time("00:70.000"), None);
    }

    #[test]
    fn webvtt_ignores_notes_and_cue_settings() {
        let track = parse("WEBVTT\n\nNOTE ignored --> also ignored\n\ncue-id\n00:01.100 --> 00:03.250 align:start position:10%\n<c.green>سلام &amp; hello</c>\n");
        assert_eq!(track.len(), 1);
        assert_eq!(track[0].start, Duration::from_millis(1100));
        assert_eq!(track[0].end, Duration::from_millis(3250));
        assert_eq!(track[0].text, "سلام & hello");
    }

    #[test]
    fn external_ass_and_ssa_follow_the_events_format_and_keep_commas() {
        let cues = parse("[Script Info]\nScriptType: v4.00+\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nComment: 0,0:00:01.00,0:00:04.00,Default,,0,0,0,,ignore\nDialogue: 0,0:00:01.25,0:00:04.50,Default,,0,0,0,,{\\an8}سلام, world\\Nnext\\hline\n");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].start, Duration::from_millis(1250));
        assert_eq!(cues[0].end, Duration::from_millis(4500));
        assert_eq!(cues[0].text, "سلام, world\nnext line");
    }

    #[test]
    fn invalid_or_huge_timestamps_do_not_panic() {
        assert_eq!(parse_time("18446744073709551615:00:00.00"), None);
        assert_eq!(parse_time("00:00:10.invalid"), None);
    }

    #[test]
    fn two_references_correct_both_offset_and_clock_drift() {
        let timing = TimingTransform::from_anchors(10.0, 12.0, 110.0, 114.0).unwrap();
        assert!((timing.scale - 1.02).abs() < 1e-10);
        assert!((timing.seconds(60.0) - 63.0).abs() < 1e-10);
        let mut source = Subtitles::empty();
        source.push_cue(
            Duration::from_secs(60),
            Duration::from_secs(65),
            "سلام".into(),
        );
        let corrected = source.retimed(timing).unwrap();
        assert_eq!(corrected.cues()[0].start, Duration::from_secs(63));
        assert_eq!(corrected.cues()[0].end, Duration::from_millis(68_100));
        assert_eq!(source.cues()[0].start, Duration::from_secs(60));
    }

    #[test]
    fn synchronization_rejects_ambiguous_or_backward_references() {
        for anchors in [
            (1.0, 2.0, 1.0, 3.0),
            (1.0, 2.0, 2.0, 1.0),
            (-1.0, 0.0, 2.0, 3.0),
            (f64::NAN, 0.0, 2.0, 3.0),
        ] {
            assert!(
                TimingTransform::from_anchors(anchors.0, anchors.1, anchors.2, anchors.3).is_err()
            );
        }
    }

    #[test]
    fn corrected_srt_round_trips_and_clips_negative_cues() {
        let mut source = Subtitles::empty();
        source.push_cue(Duration::ZERO, Duration::from_secs(1), "discard".into());
        source.push_cue(
            Duration::from_secs(2),
            Duration::from_secs(4),
            "فارسی\nEnglish".into(),
        );
        let corrected = source
            .retimed(TimingTransform {
                scale: 1.0,
                offset: -3.0,
            })
            .unwrap();
        assert_eq!(corrected.len(), 1);
        assert_eq!(corrected.cues()[0].start, Duration::ZERO);
        let serialized = corrected.to_srt();
        assert!(serialized.contains("00:00:00,000 --> 00:00:01,000"));
        let reparsed = parse(&serialized);
        assert_eq!(reparsed.len(), 1);
        assert_eq!(reparsed[0].text, "فارسی\nEnglish");
    }

    #[test]
    fn srt_output_preserves_submillisecond_cues_as_at_least_one_millisecond() {
        let mut source = Subtitles::empty();
        source.push_cue(
            Duration::from_micros(100),
            Duration::from_micros(200),
            "short".into(),
        );
        assert!(source.to_srt().contains("00:00:00,000 --> 00:00:00,001"));
    }
}
