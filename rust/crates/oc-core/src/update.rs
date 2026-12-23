//! Is a newer desktop version out? Only says so; nothing is downloaded.

use crate::config::{data_dir, write_atomic};
use serde::{Deserialize, Serialize};

const API: &str = "https://api.github.com/repos/AlbertCJC/openclaude/releases/latest";
/// Where the notice sends people.
pub const PAGE: &str = "https://github.com/AlbertCJC/openclaude/releases/latest";
const DAY_MS: i64 = 86_400_000;

/// `update-check.json`: when GitHub last answered, and with which version.
#[derive(Serialize, Deserialize)]
struct Checked {
    at: i64,
    tag: String,
}

/// The newer version, if there is one. Asks GitHub at most once a day; when
/// that fails, says nothing and tries again next time.
pub async fn check(current: &str) -> Option<String> {
    check_at(API, current, crate::context::now_ms()).await
}

async fn check_at(url: &str, current: &str, now: i64) -> Option<String> {
    let file = data_dir().join("update-check.json");
    let mut last: Option<Checked> = std::fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    if due(last.as_ref().map(|l| l.at), now) {
        if let Some(tag) = latest(url).await {
            let new = Checked { at: now, tag };
            if let Ok(json) = serde_json::to_vec(&new) {
                let _ = write_atomic(&file, &json);
            }
            last = Some(new);
        }
    }
    let tag = last?.tag;
    is_newer(current, &tag).then(|| tag.trim_start_matches('v').to_string())
}

async fn latest(url: &str) -> Option<String> {
    let release: serde_json::Value = reqwest::Client::new()
        .get(url)
        .header(reqwest::header::USER_AGENT, "OpenClaude")
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    Some(release.get("tag_name")?.as_str()?.to_string())
}

fn due(last: Option<i64>, now: i64) -> bool {
    last.is_none_or(|at| at > now || now - at >= DAY_MS)
}

/// Whether release `tag` is newer than `current`; anything that isn't a plain
/// `1.2.3` (a preview, a typo) is not.
pub fn is_newer(current: &str, tag: &str) -> bool {
    fn parts(v: &str) -> Option<[u64; 3]> {
        let v: Vec<u64> = v
            .trim_start_matches('v')
            .split('.')
            .map(|n| n.parse().ok())
            .collect::<Option<_>>()?;
        v.try_into().ok()
    }
    matches!((parts(current), parts(tag)), (Some(c), Some(t)) if t > c)
}

#[cfg(test)]
mod tests {
    // The lock keeps other tests from moving OPENCLAUDE_DATA meanwhile.
    #![allow(clippy::await_holding_lock)]
    use super::*;

    #[test]
    fn is_newer_matrix() {
        for (tag, newer) in [
            ("v0.5.0", true),
            ("v0.4.10", true),
            ("v1.0.0", true),
            ("0.5.0", true),
            ("v0.4.1", false),
            ("v0.4.0", false),
            ("v0.5.0-beta.1", false),
            ("v0.5", false),
            ("junk", false),
            ("", false),
        ] {
            assert_eq!(is_newer("0.4.1", tag), newer, "{tag}");
        }
    }

    /// Asked at most once a day, and again if the clock was set back.
    #[test]
    fn due_once_a_day() {
        let day = 86_400_000;
        assert!(due(None, 5));
        assert!(!due(Some(1_000), 1_000 + day - 1));
        assert!(due(Some(1_000), 1_000 + day));
        assert!(due(Some(9_000), 1_000));
    }

    /// A saved answer is used for the day, and survives being offline.
    #[tokio::test]
    async fn asks_once_and_stays_quiet_offline() {
        use std::io::{Read, Write};
        let _g = crate::test_support::env_lock();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/latest", server.local_addr().unwrap());
        // Unreachable, so nothing is said and nothing is remembered.
        let dead = "http://127.0.0.1:1/latest";
        assert_eq!(check_at(dead, "0.4.1", 1_000).await, None);

        std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap(); // answers one request only
            let _ = s.read(&mut [0; 4096]);
            let body = r#"{"tag_name":"v0.5.0"}"#;
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        let newer = Some("0.5.0".to_string());
        assert_eq!(check_at(&url, "0.4.1", 1_000).await, newer);
        assert_eq!(check_at(&url, "0.4.1", 2_000).await, newer);
        assert_eq!(check_at(dead, "0.4.1", 1_000 + 2 * DAY_MS).await, newer);
        assert_eq!(check_at(dead, "0.5.0", 2_000).await, None, "installed");
    }
}
