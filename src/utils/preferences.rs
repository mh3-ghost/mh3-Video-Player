//! Additional global choices and per-video track preferences.
use std::collections::BTreeMap;
use std::path::PathBuf;

use super::settings::Settings;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubtitleChoice {
    Off,
    Internal(usize),
    External(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePreferences {
    pub audio_track: usize,
    pub subtitle: SubtitleChoice,
    pub subtitle_delay_ms: i32,
    pub audio_delay_ms: i32,
}

#[derive(Clone, Debug)]
pub struct Preferences {
    pub preferred_audio: String,
    pub preferred_subtitle: String,
    pub auto_reconnect: bool,
    pub buffer_seconds: u32,
    pub timeout_seconds: u32,
    pub files: BTreeMap<PathBuf, FilePreferences>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            preferred_audio: String::new(),
            preferred_subtitle: String::new(),
            auto_reconnect: true,
            buffer_seconds: 3,
            timeout_seconds: 10,
            files: BTreeMap::new(),
        }
    }
}

impl Preferences {
    pub fn load() -> Self {
        std::fs::read_to_string(Settings::data_dir().join("preferences.txt"))
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Err(error) = save_text("preferences.txt", &self.serialize()) {
            super::logger::warn(&format!("preferences: {error}"));
        }
    }

    pub fn remember(&mut self, path: PathBuf, value: FilePreferences) {
        if self.files.get(&path) == Some(&value) {
            return;
        }
        if self.files.len() >= 1000 && !self.files.contains_key(&path) {
            if let Some(first) = self.files.keys().next().cloned() {
                self.files.remove(&first);
            }
        }
        self.files.insert(path, value);
        self.save();
    }

    fn parse(text: &str) -> Self {
        let mut value = Self::default();
        for line in text.lines() {
            let Some((key, data)) = line.split_once('=') else {
                continue;
            };
            match key {
                "audio_language" => value.preferred_audio = clean_languages(data),
                "subtitle_language" => value.preferred_subtitle = clean_languages(data),
                "reconnect" => value.auto_reconnect = data != "false",
                "buffer" => value.buffer_seconds = data.parse::<u32>().unwrap_or(3).clamp(1, 30),
                "timeout" => value.timeout_seconds = data.parse::<u32>().unwrap_or(10).clamp(2, 60),
                "file" => {
                    let fields: Vec<_> = data.split('|').collect();
                    if fields.len() != 6 || value.files.len() >= 1000 {
                        continue;
                    }
                    let Some(path) = decode_text(fields[0]).map(PathBuf::from) else {
                        continue;
                    };
                    let Ok(audio_track) = fields[1].parse::<usize>() else {
                        continue;
                    };
                    let subtitle = match fields[2] {
                        "off" => SubtitleChoice::Off,
                        "internal" => match fields[3].parse() {
                            Ok(n) => SubtitleChoice::Internal(n),
                            Err(_) => continue,
                        },
                        "external" => match decode_text(fields[3]) {
                            Some(p) => SubtitleChoice::External(p.into()),
                            None => continue,
                        },
                        _ => continue,
                    };
                    let (Ok(subtitle_delay_ms), Ok(audio_delay_ms)) =
                        (fields[4].parse::<i32>(), fields[5].parse::<i32>())
                    else {
                        continue;
                    };
                    value.files.insert(
                        path,
                        FilePreferences {
                            audio_track,
                            subtitle,
                            subtitle_delay_ms: subtitle_delay_ms.clamp(-20_000, 20_000),
                            audio_delay_ms: audio_delay_ms.clamp(-20_000, 20_000),
                        },
                    );
                }
                _ => {}
            }
        }
        value
    }

    fn serialize(&self) -> String {
        let mut text = format!(
            "audio_language={}\nsubtitle_language={}\nreconnect={}\nbuffer={}\ntimeout={}\n",
            clean_languages(&self.preferred_audio),
            clean_languages(&self.preferred_subtitle),
            self.auto_reconnect,
            self.buffer_seconds,
            self.timeout_seconds
        );
        for (path, file) in &self.files {
            let (kind, data) = match &file.subtitle {
                SubtitleChoice::Off => ("off", String::new()),
                SubtitleChoice::Internal(n) => ("internal", n.to_string()),
                SubtitleChoice::External(path) => {
                    ("external", encode_text(&path.to_string_lossy()))
                }
            };
            text.push_str(&format!(
                "file={}|{}|{}|{}|{}|{}\n",
                encode_text(&path.to_string_lossy()),
                file.audio_track,
                kind,
                data,
                file.subtitle_delay_ms,
                file.audio_delay_ms
            ));
        }
        text
    }
}

pub fn save_text(name: &str, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let directory = Settings::data_dir();
    std::fs::create_dir_all(&directory)?;
    let target = directory.join(name);
    let temporary = directory.join(format!("{name}.tmp"));
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temporary, target)
}

fn clean_languages(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_alphabetic() || matches!(c, ',' | '-' | ' '))
        .take(128)
        .collect::<String>()
        .to_ascii_lowercase()
}

pub fn language_matches(preferred: &str, actual: &str) -> bool {
    fn language(text: &str) -> &str {
        match text.trim().split(['-', '_']).next().unwrap_or("") {
            "eng" => "en",
            "fas" | "per" => "fa",
            "deu" | "ger" => "de",
            "spa" => "es",
            "fra" | "fre" => "fr",
            "ara" => "ar",
            "jpn" => "ja",
            "zho" | "chi" => "zh",
            "rus" => "ru",
            "ita" => "it",
            "kor" => "ko",
            "por" => "pt",
            "tur" => "tr",
            other => other,
        }
    }
    let actual = actual.to_ascii_lowercase();
    !actual.is_empty()
        && preferred
            .to_ascii_lowercase()
            .split(',')
            .any(|p| !p.trim().is_empty() && language(p) == language(&actual))
}

fn encode_text(text: &str) -> String {
    text.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}
fn decode_text(text: &str) -> Option<String> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    let bytes: Option<Vec<_>> = text
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_paths_delimiters_and_track_off_round_trip() {
        let mut prefs = Preferences::default();
        let path = PathBuf::from("C:/فیلم/a|b=1.mkv");
        let file = FilePreferences {
            audio_track: 2,
            subtitle: SubtitleChoice::External("C:/زیرنویس/a|b.srt".into()),
            subtitle_delay_ms: -300,
            audio_delay_ms: 100,
        };
        prefs.files.insert(path.clone(), file.clone());
        assert_eq!(
            Preferences::parse(&prefs.serialize()).files.get(&path),
            Some(&file)
        );
        assert!(Preferences::parse("file=broken\nbuffer=999\ntimeout=0\n")
            .files
            .is_empty());
        assert_eq!(
            Preferences::parse("buffer=999\ntimeout=0\n").buffer_seconds,
            30
        );
    }
    #[test]
    fn common_language_aliases_match_but_empty_does_not() {
        assert!(language_matches("fa,en", "per"));
        assert!(language_matches("en", "eng-US"));
        assert!(!language_matches("", "eng"));
        assert!(!language_matches("fa", ""));
    }
}
