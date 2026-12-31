//! OpenSubtitles search: query the REST API, take the first hit, download it.
//!
//! OpenSubtitles needs a free API key; without one the caller shows a hint
//! instead of a failure. The JSON here is read with small scanners because the
//! player carries no JSON dependency.

const API: &str = "https://api.opensubtitles.com/api/v1";

/// Percent-encode a query value; spaces become `+` as the API expects.
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub fn search_url(query: &str, language: &str) -> String {
    format!(
        "{API}/subtitles?query={}&languages={}",
        encode(query),
        encode(language)
    )
}

fn number_after(json: &str, marker: &str) -> Option<u64> {
    let start = json.find(marker)? + marker.len();
    let rest = &json[start..];
    let colon = rest.find(':')?;
    let digits: String = rest[colon + 1..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok().filter(|id| *id > 0)
}

/// First `file_id` in a search response, which is the newest best match.
pub fn first_file_id(json: &str) -> Option<u64> {
    number_after(json, "\"file_id\"")
}

fn string_after(json: &str, marker: &str) -> Option<String> {
    let start = json.find(marker)? + marker.len();
    let rest = &json[start..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start().strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Download URL in a download response.
pub fn download_link(json: &str) -> Option<String> {
    let link = string_after(json, "\"link\"")?;
    (link.starts_with("https://") || link.starts_with("http://")).then_some(link)
}

fn curl(url: &str, api_key: &str, body: Option<&str>) -> anyhow::Result<String> {
    anyhow::ensure!(
        url.starts_with("https://api.opensubtitles.com/"),
        "refusing to talk to {url}"
    );
    let mut command = std::process::Command::new("curl.exe");
    command.args(["-fsS", "--max-time", "25"]);
    if body.is_some() {
        command.args(["-X", "POST", "-H", "Content-Type: application/json"]);
    }
    command.args([
        "-H",
        "User-Agent: mh3-video-player v0.1.6",
        "-H",
        &format!("Api-Key: {api_key}"),
        "-H",
        "Accept: application/json",
        url,
    ]);
    if let Some(body) = body {
        command.args(["-d", body]);
    }
    let output = command.output()?;
    anyhow::ensure!(
        output.status.success(),
        "OpenSubtitles request failed ({}), check the API key",
        output.status
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Search for `query` in `language` and return the first file id.
pub fn find(api_key: &str, query: &str, language: &str) -> anyhow::Result<u64> {
    anyhow::ensure!(!api_key.trim().is_empty(), "OpenSubtitles needs an API key");
    let body = curl(&search_url(query, language), api_key, None)?;
    first_file_id(&body).ok_or_else(|| anyhow::anyhow!("no subtitles found for {query}"))
}

/// Download the subtitle file behind `file_id`.
pub fn fetch(api_key: &str, file_id: u64) -> anyhow::Result<Vec<u8>> {
    let body = curl(
        &format!("{API}/download"),
        api_key,
        Some(&format!("{{\"file_id\":{file_id}}}")),
    )?;
    let link = download_link(&body).ok_or_else(|| anyhow::anyhow!("no download link returned"))?;
    crate::utils::net::download(&link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_queries_for_the_api() {
        assert_eq!(encode("The Matrix 1999"), "The+Matrix+1999");
        assert_eq!(encode("café.mkv"), "caf%C3%A9.mkv");
    }

    #[test]
    fn builds_a_language_filtered_search_url() {
        let url = search_url("Big Buck Bunny", "fa");
        assert!(url.starts_with("https://api.opensubtitles.com/api/v1/subtitles?"));
        assert!(url.contains("query=Big+Buck+Bunny"));
        assert!(url.contains("languages=fa"));
    }

    #[test]
    fn reads_the_first_file_id_from_a_search_response() {
        let json = r#"{"total_count":2,"data":[{"id":"1","attributes":{"files":[{"file_id":521,"file_name":"a.srt"}]}},{"attributes":{"files":[{"file_id":9}]}}]}"#;
        assert_eq!(first_file_id(json), Some(521));
        assert_eq!(first_file_id(r#"{"data":[]}"#), None);
    }

    #[test]
    fn reads_the_download_link() {
        let json = r#"{"link": "https://dl.opensubtitles.org/x.srt", "remaining": 5}"#;
        assert_eq!(
            download_link(json).as_deref(),
            Some("https://dl.opensubtitles.org/x.srt")
        );
        assert_eq!(download_link(r#"{"link":"ftp://x"}"#), None);
    }
}
