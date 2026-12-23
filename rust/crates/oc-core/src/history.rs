//! `lib/history.ts` port — `data/chats/*.json` persistence with the same field
//! names (id/title/updated/messages/usage/workspace/pinned/summary/summaryUpTo/
//! summaryAt/overhead) and the partial-merge semantics of `saveChat`: a patch
//! (e.g. a pin toggle) never wipes fields it omits.

use crate::config::data_dir;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Rolling-compaction + usage fields ride along on every chat file.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Chat {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_up_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overhead: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
}

fn chats_dir() -> PathBuf {
    data_dir().join("chats")
}

fn file(id: &str) -> Result<PathBuf, String> {
    static ID: OnceLock<Regex> = OnceLock::new();
    let ok = ID
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]+$").expect("valid regex"))
        .is_match(id);
    if !ok {
        return Err("Bad chat id".to_string());
    }
    Ok(chats_dir().join(format!("{id}.json")))
}

/// Every chat file, newest first (corrupt files drop out, like the TS catch).
pub fn list_chats() -> Vec<Chat> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(chats_dir()) else {
        return out;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(e.path()) else {
            continue;
        };
        if let Ok(c) = serde_json::from_str::<Chat>(&text) {
            out.push(c);
        }
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.updated.unwrap_or(0)));
    out
}

/// Whether the chat has a file, readable or not.
pub fn chat_exists(id: &str) -> bool {
    file(id).is_ok_and(|f| f.exists())
}

pub fn load_chat(id: &str) -> Result<Chat, String> {
    let f = file(id)?;
    let text = std::fs::read_to_string(&f).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// `saveChat`: merge the patch over the stored chat, then write. Omitted
/// (`None`) fields keep their old value — a pin toggle must not wipe messages.
pub fn save_chat(patch: &Chat) -> Result<(), String> {
    let f = file(&patch.id)?;
    if let Some(dir) = f.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut c = load_chat(&patch.id).unwrap_or_else(|_| Chat {
        id: patch.id.clone(),
        ..Chat::default()
    });
    macro_rules! merge {
        ($($field:ident),* $(,)?) => {$(
            if patch.$field.is_some() { c.$field = patch.$field.clone(); }
        )*};
    }
    merge!(
        title,
        updated,
        messages,
        usage,
        workspace,
        pinned,
        summary,
        summary_up_to,
        summary_at,
        overhead,
    );
    let text = serde_json::to_string(&c).map_err(|e| e.to_string())?;
    crate::config::write_atomic(&f, text.as_bytes()).map_err(|e| e.to_string())
}

/// Accumulate token usage onto an existing chat (no-op when it is gone).
pub fn add_usage(id: &str, input: u64, output: u64) -> Result<(), String> {
    let mut c = load_chat(id)?;
    let u = c.usage.get_or_insert_with(Usage::default);
    u.input += input;
    u.output += output;
    let text = serde_json::to_string(&c).map_err(|e| e.to_string())?;
    crate::config::write_atomic(&file(id)?, text.as_bytes()).map_err(|e| e.to_string())
}

pub fn delete_chat(id: &str) -> Result<(), String> {
    let f = file(id)?;
    match std::fs::remove_file(&f) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env_lock;
    use serde_json::json;

    /// #14 roundtrip: what is saved is what loads, with the TS field names.
    #[test]
    fn roundtrip_keeps_field_names() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        let chat = Chat {
            id: "persist1".into(),
            title: Some("Persisted".into()),
            updated: Some(123),
            messages: Some(vec![
                json!({"id":"m1","role":"user","parts":[{"type":"text","text":"hi"}]}),
            ]),
            usage: Some(Usage {
                input: 10,
                output: 5,
            }),
            workspace: Some("C:/ws".into()),
            pinned: Some(true),
            summary: Some("SUMMARY".into()),
            summary_up_to: Some("a26".into()),
            summary_at: Some(999),
            overhead: Some(42),
        };
        save_chat(&chat).expect("save");
        let f = dir.path().join("chats").join("persist1.json");
        assert!(f.exists(), "chat file must exist on disk");
        let raw: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        for key in [
            "id",
            "title",
            "updated",
            "messages",
            "usage",
            "workspace",
            "pinned",
            "summary",
            "summaryUpTo",
            "summaryAt",
            "overhead",
        ] {
            assert!(raw.get(key).is_some(), "missing field {key}");
        }
        assert_eq!(load_chat("persist1").unwrap(), chat);
        // Bad ids never touch the filesystem.
        assert!(save_chat(&Chat {
            id: "../evil".into(),
            ..Chat::default()
        })
        .is_err());
        assert!(load_chat("no-such").is_err());
    }

    /// Partial merge: a pin toggle keeps title/messages (saveChat spread).
    #[test]
    fn partial_merge_keeps_omitted_fields() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        save_chat(&Chat {
            id: "m1".into(),
            title: Some("Title".into()),
            updated: Some(7),
            messages: Some(vec![json!({"id":"x","role":"user"})]),
            summary: Some("S".into()),
            ..Chat::default()
        })
        .unwrap();
        // Pin toggle: only id + pinned.
        save_chat(&Chat {
            id: "m1".into(),
            pinned: Some(false),
            ..Chat::default()
        })
        .unwrap();
        let back = load_chat("m1").unwrap();
        assert_eq!(back.pinned, Some(false));
        assert_eq!(back.title.as_deref(), Some("Title"), "title survives");
        assert_eq!(back.updated, Some(7), "updated survives");
        assert_eq!(
            back.messages.as_ref().map(Vec::len),
            Some(1),
            "messages survive"
        );
        assert_eq!(back.summary.as_deref(), Some("S"), "summary survives");
        // An explicit false must not be dropped by skip_serializing_if.
        let raw = std::fs::read_to_string(dir.path().join("chats/m1.json")).unwrap();
        assert!(raw.contains("\"pinned\":false"), "{raw}");
    }

    /// Usage accumulates; list sorts newest first; delete is idempotent.
    #[test]
    fn usage_list_and_delete() {
        let _g = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("OPENCLAUDE_DATA", dir.path());
        save_chat(&Chat {
            id: "old".into(),
            title: Some("o".into()),
            updated: Some(1),
            ..Chat::default()
        })
        .unwrap();
        save_chat(&Chat {
            id: "new".into(),
            title: Some("n".into()),
            updated: Some(2),
            ..Chat::default()
        })
        .unwrap();
        add_usage("old", 10, 5).unwrap();
        add_usage("old", 3, 2).unwrap();
        let old = load_chat("old").unwrap();
        assert_eq!(
            old.usage,
            Some(Usage {
                input: 13,
                output: 7
            })
        );
        let chats = list_chats();
        let ids: Vec<&str> = chats.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["new", "old"], "newest first");
        delete_chat("old").unwrap();
        delete_chat("old").unwrap(); // idempotent
        assert!(load_chat("old").is_err());
        assert_eq!(list_chats().len(), 1);
    }
}
