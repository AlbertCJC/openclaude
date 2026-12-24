//! Line diffs of file writes, for the approval card and the changes panel.

use crate::jail;
use crate::tools;
use serde_json::Value;
use similar::{ChangeTag, TextDiff};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Same,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
    /// Without its newline. A CR stays only when the two sides differ in line
    /// endings, so the view can mark what would otherwise look identical.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffBody {
    Hunks(Vec<Vec<DiffLine>>),
    Binary,
    TooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    pub added: u32,
    pub removed: u32,
    pub body: DiffBody,
}

/// Above this a file is neither diffed nor kept in memory for the panel.
pub const MAX_DIFF_BYTES: usize = 1 << 20;

pub fn diff_text(path: &str, old: &[u8], new: &[u8]) -> FileChange {
    let mut change = FileChange {
        path: path.to_string(),
        added: 0,
        removed: 0,
        body: DiffBody::TooLarge,
    };
    if old.len() > MAX_DIFF_BYTES || new.len() > MAX_DIFF_BYTES {
        return change;
    }
    // A lossy decode would show two different invalid bytes as the same line.
    let text = |b| std::str::from_utf8(b).ok().filter(|t| !t.contains('\0'));
    let (Some(old), Some(new)) = (text(old), text(new)) else {
        change.body = DiffBody::Binary;
        return change;
    };
    let mark_cr = old.contains("\r\n") != new.contains("\r\n");
    // Two large, unrelated files would otherwise hold the UI for seconds; past
    // the deadline the diff is coarser, not wrong.
    let diff = TextDiff::configure()
        .timeout(Duration::from_millis(500))
        .diff_lines(old, new);
    let number = |i: Option<usize>| i.map(|i| i as u32 + 1);
    let mut hunks = Vec::new();
    for group in diff.grouped_ops(3) {
        let mut lines = Vec::new();
        for c in group.iter().flat_map(|op| diff.iter_changes(op)) {
            let kind = match c.tag() {
                ChangeTag::Equal => LineKind::Same,
                ChangeTag::Insert => LineKind::Added,
                ChangeTag::Delete => LineKind::Removed,
            };
            change.added += u32::from(kind == LineKind::Added);
            change.removed += u32::from(kind == LineKind::Removed);
            let line = c.value();
            let line = line.strip_suffix('\n').unwrap_or(line);
            let line = match line.strip_suffix('\r') {
                Some(bare) if !mark_cr => bare,
                _ => line,
            };
            lines.push(DiffLine {
                kind,
                old_no: number(c.old_index()),
                new_no: number(c.new_index()),
                text: line.to_string(),
            });
        }
        hunks.push(lines);
    }
    change.body = DiffBody::Hunks(hunks);
    change
}

/// A file as the workspace names it, so `./a`, `a` and the full path are one.
pub(crate) fn shown_path(full: &Path) -> String {
    let ws = jail::workspace();
    let rel = full.strip_prefix(&ws).unwrap_or(full);
    rel.to_string_lossy().replace('\\', "/")
}

/// What `write_file`/`edit_file` would do, without doing it. `None`: not a file
/// write, or it would fail. Call it inside the turn's folder
/// (`jail::with_workspace`), as the approval callback does.
pub fn preview_change(tool: &str, input: &Value) -> Option<FileChange> {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    if !matches!(tool, "write_file" | "edit_file") {
        return None;
    }
    let full = jail::jail(s("path")).ok()?;
    let old = match std::fs::read(&full) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return None, // a folder, or unreadable
    };
    let new = if tool == "edit_file" {
        tools::edited(old.as_deref()?, s("old_string"), s("new_string")).ok()?
    } else {
        // A file where a folder is needed stops `write_file`.
        if !full.ancestors().skip(1).find(|p| p.exists())?.is_dir() {
            return None;
        }
        s("content").to_string()
    };
    Some(diff_text(
        &shown_path(&full),
        old.as_deref().unwrap_or_default(),
        new.as_bytes(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hunks(c: &FileChange) -> &[Vec<DiffLine>] {
        match &c.body {
            DiffBody::Hunks(h) => h,
            other => panic!("not hunks: {other:?}"),
        }
    }

    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        crate::jail::set_workspace(&dir.path().to_string_lossy());
        dir
    }

    #[test]
    fn new_file_is_all_added() {
        let c = diff_text("a.txt", b"", b"one\ntwo\n");
        assert_eq!((c.added, c.removed), (2, 0));
        let h = hunks(&c);
        assert_eq!(h.len(), 1);
        assert!(h[0].iter().all(|l| l.kind == LineKind::Added));
        assert_eq!(h[0][1].new_no, Some(2));
        assert_eq!(h[0][1].old_no, None);
        assert_eq!(h[0][1].text, "two");
    }

    #[test]
    fn edit_counts() {
        let old: String = (1..=10).map(|i| format!("l{i}\n")).collect();
        let new = old.replace("l5\n", "five\nfive and a half\n");
        let c = diff_text("a.txt", old.as_bytes(), new.as_bytes());
        assert_eq!((c.added, c.removed), (2, 1));
        let h = hunks(&c);
        assert_eq!(h.len(), 1);
        // 3 lines of context each side: l2-l4, -l5 +2, l6-l8.
        assert_eq!(h[0].len(), 9);
        assert_eq!(h[0][0].text, "l2");
        assert_eq!((h[0][0].old_no, h[0][0].new_no), (Some(2), Some(2)));
        assert_eq!(h[0][8].text, "l8");
        assert_eq!((h[0][8].old_no, h[0][8].new_no), (Some(8), Some(9)));
    }

    #[test]
    fn crlf_only_change_is_reported() {
        let c = diff_text("a.txt", b"a\r\nb\r\n", b"a\nb\n");
        assert_eq!((c.added, c.removed), (2, 2));
        let texts: Vec<&str> = hunks(&c)[0].iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["a\r", "b\r", "a", "b"]);
        // Both sides CRLF: nothing to point out, so no CR reaches the view.
        let c = diff_text("a.txt", b"a\r\n", b"b\r\n");
        assert!(hunks(&c)[0].iter().all(|l| !l.text.ends_with('\r')));
    }

    #[test]
    fn binary_is_not_diffed() {
        for new in [&b"a\0b"[..], &b"caf\xe9"[..]] {
            let c = diff_text("a.bin", b"text", new);
            assert_eq!(c.body, DiffBody::Binary);
            assert_eq!((c.added, c.removed), (0, 0));
        }
    }

    #[test]
    fn over_1_mb_is_too_large() {
        let big = vec![b'x'; MAX_DIFF_BYTES + 1];
        assert_eq!(diff_text("a", &big, b"").body, DiffBody::TooLarge);
        assert_eq!(diff_text("a", b"", &big).body, DiffBody::TooLarge);
    }

    #[test]
    fn preview_respects_the_jail() {
        let ws = workspace();
        let outside = tempfile::tempdir().expect("tempdir");
        let file = outside.path().join("o.txt");
        std::fs::write(&file, "x").unwrap();
        let path = file.to_string_lossy();
        assert_eq!(
            preview_change("write_file", &json!({ "path": path, "content": "y" })),
            None
        );
        assert_eq!(
            preview_change(
                "edit_file",
                &json!({ "path": path, "old_string": "x", "new_string": "y" })
            ),
            None
        );
        drop(ws);
    }

    #[test]
    fn preview_never_writes() {
        let ws = workspace();
        std::fs::write(ws.path().join("a.txt"), "one\n").unwrap();
        let c = preview_change(
            "edit_file",
            &json!({ "path": "./a.txt", "old_string": "one", "new_string": "two" }),
        )
        .expect("preview");
        assert_eq!((c.path.as_str(), c.added, c.removed), ("a.txt", 1, 1));
        let c = preview_change(
            "write_file",
            &json!({ "path": "sub/new.txt", "content": "n\n" }),
        )
        .expect("preview");
        assert_eq!((c.path.as_str(), c.added, c.removed), ("sub/new.txt", 1, 0));
        assert_eq!(
            std::fs::read_to_string(ws.path().join("a.txt")).unwrap(),
            "one\n"
        );
        assert!(!ws.path().join("sub").exists());
    }

    #[test]
    fn preview_is_none_when_the_tool_would_fail() {
        let ws = workspace();
        std::fs::write(ws.path().join("a.txt"), "aa").unwrap();
        for (tool, input) in [
            (
                "edit_file",
                json!({ "path": "a.txt", "old_string": "a", "new_string": "b" }),
            ),
            (
                "edit_file",
                json!({ "path": "gone.txt", "old_string": "a", "new_string": "b" }),
            ),
            ("write_file", json!({ "path": ".", "content": "x" })),
            ("write_file", json!({ "path": "a.txt/b", "content": "x" })),
            ("bash", json!({ "command": "ls" })),
        ] {
            assert_eq!(preview_change(tool, &input), None, "{tool} {input}");
        }
    }
}
