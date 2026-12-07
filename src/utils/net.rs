//! Small HTTPS downloads without a TLS dependency.
//!
//! Windows ships `curl.exe`, so subtitle files and the release check go through
//! it with a short timeout and a size cap instead of pulling a TLS stack into
//! the player. Everything here is blocking; callers run it off the UI thread.

use std::path::Path;
use std::process::{Command, Stdio};

/// Refuse bigger payloads so a wrong URL cannot fill the disk or the RAM.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// Download `url` into memory, failing on HTTP errors, timeouts and oversized
/// bodies. Only `http` and `https` URLs are accepted.
pub fn download(url: &str) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        url.starts_with("http://") || url.starts_with("https://"),
        "only http and https links can be downloaded"
    );
    let temp = std::env::temp_dir().join(format!(
        "mh3-download-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let result = download_to(url, &temp).and_then(|()| {
        let size = std::fs::metadata(&temp)?.len();
        anyhow::ensure!(
            size > 0 && size <= MAX_BYTES as u64,
            "download is {size} bytes, the limit is {MAX_BYTES}"
        );
        Ok(std::fs::read(&temp)?)
    });
    let _ = std::fs::remove_file(&temp);
    result
}

fn download_to(url: &str, path: &Path) -> anyhow::Result<()> {
    let mut command = Command::new("curl.exe");
    command
        .args([
            "-fsSL",
            "--max-time",
            "30",
            "--connect-timeout",
            "10",
            "--user-agent",
            concat!("MH3-Video-Player/", env!("CARGO_PKG_VERSION")),
        ])
        .arg("-o")
        .arg(path)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let status = command
        .status()
        .map_err(|error| anyhow::anyhow!("curl.exe could not start: {error}"))?;
    anyhow::ensure!(status.success(), "download failed (curl exit {status})");
    Ok(())
}

/// The `tag_name` of a GitHub release, e.g. `v0.1.5`.
pub fn release_tag(json: &str) -> Option<String> {
    let key = "\"tag_name\"";
    let rest = &json[json.find(key)? + key.len()..];
    let start = rest.find('"')? + 1;
    let end = start + rest[start..].find('"')?;
    let tag = rest[start..end].trim();
    (!tag.is_empty()).then(|| tag.to_string())
}

/// Compare dotted versions, ignoring a leading `v` and any pre-release suffix:
/// `0.1.10` is newer than `0.1.4`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    fn parts(version: &str) -> Vec<u64> {
        version
            .trim_start_matches(['v', 'V'])
            .split('.')
            .map(|part| {
                part.split(['-', '+'])
                    .next()
                    .unwrap_or("")
                    .parse()
                    .unwrap_or(0)
            })
            .collect()
    }
    parts(latest) > parts(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_tag_from_a_release_response() {
        let json =
            r#"{"url":"https://api.github.com/releases/1","tag_name":"v0.2.0","draft":false}"#;
        assert_eq!(release_tag(json).as_deref(), Some("v0.2.0"));
        assert_eq!(release_tag("{}"), None);
        assert_eq!(release_tag(""), None);
    }

    #[test]
    fn compares_dotted_versions_numerically() {
        assert!(is_newer("0.1.10", "0.1.4"));
        assert!(is_newer("v0.2.0", "0.1.4"));
        assert!(!is_newer("v0.1.4", "0.1.4"));
        assert!(!is_newer("0.1.3", "0.1.4"));
        assert!(is_newer("1.0.0", "0.9.9"));
    }

    #[test]
    fn rejects_links_curl_must_not_fetch() {
        for url in [
            "file:///C:/Windows/win.ini",
            "ftp://example.com/a",
            "",
            "not a url",
        ] {
            assert!(download(url).is_err(), "{url} should be refused");
        }
    }

    #[test]
    fn downloads_over_plain_http() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = b"1\n00:00:01,000 --> 00:00:02,000\nhi\n".to_vec();
        let served = body.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                served.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&served).unwrap();
        });
        let bytes = download(&format!("http://127.0.0.1:{port}/a.srt")).expect("download");
        assert_eq!(bytes, body);
        server.join().unwrap();
    }

    #[test]
    #[ignore = "needs network access to api.github.com"]
    fn downloads_a_real_release_response() {
        let bytes =
            download("https://api.github.com/repos/mh3-ghost/mh3-Video-Player/releases/latest")
                .expect("download");
        let json = String::from_utf8_lossy(&bytes);
        let tag = release_tag(&json).expect("tag_name");
        assert!(tag.starts_with('v'), "unexpected tag {tag}");
    }
}
