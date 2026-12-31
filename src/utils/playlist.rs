//! Playlist files: M3U/M3U8, PLS, XSPF and CUE sheets, read into a list of
//! media paths. Relative entries resolve against the playlist's folder.

use std::path::{Path, PathBuf};

/// The media files a playlist names, remote entries kept as-is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playlist {
    pub entries: Vec<PathBuf>,
}

/// Parse a playlist by extension. Unknown extensions fail rather than guess.
pub fn parse(path: &Path, body: &str) -> Option<Playlist> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let body = body.trim_start_matches('\u{feff}');
    match extension.as_str() {
        "m3u" | "m3u8" => Some(parse_m3u(path, body)),
        "pls" => Some(parse_pls(path, body)),
        "xspf" => parse_xspf(path, body),
        "cue" => Some(parse_cue(path, body)),
        _ => None,
    }
}

fn parse_m3u(base: &Path, body: &str) -> Playlist {
    let entries = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|entry| resolve(base, entry))
        .collect();
    Playlist { entries }
}

/// PLS lists `FileN=` entries, in any order.
fn parse_pls(base: &Path, body: &str) -> Playlist {
    let mut numbered: Vec<(usize, PathBuf)> = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let Some(index) = key
            .strip_prefix("File")
            .and_then(|rest| rest.parse::<usize>().ok())
        else {
            continue;
        };
        let value = value.trim();
        if !value.is_empty() {
            numbered.push((index, resolve(base, value)));
        }
    }
    numbered.sort_by_key(|(index, _)| *index);
    numbered.dedup_by(|a, b| a.0 == b.0);
    Playlist {
        entries: numbered.into_iter().map(|(_, entry)| entry).collect(),
    }
}

/// XSPF is XML; a light scan for `<location>` keeps the dependency list at
/// zero. Locations are `file:///` URLs or plain paths.
fn parse_xspf(base: &Path, body: &str) -> Option<Playlist> {
    let mut entries = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("<location") {
        let after_open = &rest[start..];
        let Some(close_open) = after_open.find('>') else {
            break;
        };
        let after_tag = &after_open[close_open + 1..];
        let Some(close) = after_tag.find("</location>") else {
            break;
        };
        let raw = after_tag[..close].trim();
        let location = xml_unescape(raw);
        if let Some(entry) = url_to_path(&location) {
            entries.push(resolve(base, &entry));
        }
        rest = &after_tag[close + "</location>".len()..];
    }
    if entries.is_empty() && !body.contains("<track") {
        return None;
    }
    Some(Playlist { entries })
}

/// A CUE sheet names one media file per `FILE` line; duplicates out.
fn parse_cue(base: &Path, body: &str) -> Playlist {
    let mut entries = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("FILE") else {
            continue;
        };
        let Some(first_quote) = rest.find('"') else {
            continue;
        };
        let Some(second_quote) = rest[first_quote + 1..].find('"') else {
            continue;
        };
        let name = &rest[first_quote + 1..first_quote + 1 + second_quote];
        let entry = resolve(base, name);
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    Playlist { entries }
}

/// Relative entries sit next to the playlist; remote and absolute are kept.
fn resolve(base: &Path, entry: &str) -> PathBuf {
    let source = PathBuf::from(entry);
    if crate::utils::format::is_remote_source(&source) || source.is_absolute() {
        source
    } else {
        base.parent().unwrap_or_else(|| Path::new(".")).join(source)
    }
}

/// `file:///C:/…` and `file://…` URLs become paths; percent escapes decode.
fn url_to_path(location: &str) -> Option<String> {
    let Some((scheme, rest)) = location.split_once("://") else {
        return Some(location.to_string());
    };
    if !scheme.eq_ignore_ascii_case("file") {
        // http(s) and other schemes are media sources, keep them.
        return Some(location.to_string());
    }
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let decoded = percent_decode(path);
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        // A leading slash belongs to the URL, not to a drive path on Windows.
        return Some(decoded.trim_start_matches('/').to_string());
    }
    // A non-local authority names a network share, not a relative folder.
    #[cfg(windows)]
    return Some(format!(r"\\{}\{}", host, decoded.replace('/', r"\")));
    #[cfg(not(windows))]
    Some(format!("//{host}/{decoded}"))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
            {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn xml_unescape(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> PathBuf {
        PathBuf::from("/media/list.m3u")
    }

    #[test]
    fn m3u_skips_comments_and_resolves_relatives() {
        let playlist = parse_m3u(
            &base(),
            "#EXTM3U\n#EXTINF:120,Title\nclip.mp4\n\nhttps://example.org/live.m3u8\n",
        );
        assert_eq!(
            playlist.entries,
            [
                PathBuf::from("/media/clip.mp4"),
                PathBuf::from("https://example.org/live.m3u8")
            ]
        );
    }

    #[test]
    fn pls_orders_by_index() {
        let body = "[playlist]\nNumberOfEntries=2\nFile2=b.mp4\nFile1=a.mp4\n";
        let playlist = parse_pls(&base(), body);
        assert_eq!(
            playlist.entries,
            [PathBuf::from("/media/a.mp4"), PathBuf::from("/media/b.mp4")]
        );
    }

    #[test]
    fn pls_ignores_titles_and_lengths() {
        let body = "[playlist]\nFile1=x.mkv\nTitle1=X\nLength1=90\n";
        let playlist = parse_pls(&base(), body);
        assert_eq!(playlist.entries, [PathBuf::from("/media/x.mkv")]);
    }

    #[test]
    fn xspf_decodes_file_urls() {
        let body = r#"<?xml version="1.0"?>
<playlist><trackList>
<track><location>file:///D:/Videos/a%20b.mp4</location></track>
<track><location>https://example.org/stream</location></track>
</trackList></playlist>"#;
        let playlist = parse_xspf(&base(), body).expect("xspf parses");
        assert_eq!(
            playlist.entries,
            [
                PathBuf::from("D:/Videos/a b.mp4"),
                PathBuf::from("https://example.org/stream")
            ]
        );
    }

    #[test]
    fn percent_decode_keeps_malformed_escapes_and_unicode() {
        for text in ["%aé.mp4", "é%aé.mp4", "%", "%a", "%GG", "%é"] {
            assert_eq!(percent_decode(text), text);
        }
        assert_eq!(percent_decode("caf%C3%A9%20é.mp4"), "café é.mp4");
        assert_eq!(
            url_to_path("file:///C:/%aé.mp4"),
            Some("C:/%aé.mp4".to_string())
        );
    }

    #[test]
    fn file_urls_keep_local_drive_paths() {
        for location in [
            "file:///D:/Videos/a%20b.mp4",
            "file://localhost/D:/Videos/a%20b.mp4",
            "FILE://LOCALHOST/D:/Videos/a%20b.mp4",
        ] {
            assert_eq!(url_to_path(location), Some("D:/Videos/a b.mp4".to_string()));
        }
    }

    #[cfg(windows)]
    #[test]
    fn xspf_network_file_urls_resolve_to_unc_paths() {
        let body = "<track><location>file://server/share/movie%20é.mp4</location></track>";
        let playlist = parse_xspf(&base(), body).expect("xspf parses");
        assert_eq!(
            playlist.entries,
            [PathBuf::from(r"\\server\share\movie é.mp4")]
        );
    }

    #[test]
    fn xspf_without_tracks_is_not_a_playlist() {
        assert!(parse_xspf(&base(), "<html></html>").is_none());
    }

    #[test]
    fn cue_takes_each_file_once() {
        let body = "FILE \"movie.mkv\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    INDEX 01 12:34:00\n";
        let playlist = parse_cue(&base(), body);
        assert_eq!(playlist.entries, [PathBuf::from("/media/movie.mkv")]);
    }

    #[test]
    fn unknown_extension_is_rejected() {
        assert!(parse(Path::new("/x.json"), "{}").is_none());
    }

    #[test]
    fn byte_order_mark_is_stripped() {
        let playlist = parse(&base(), "\u{feff}a.mp4\n").expect("m3u parses");
        assert_eq!(playlist.entries, [PathBuf::from("/media/a.mp4")]);
    }
}
