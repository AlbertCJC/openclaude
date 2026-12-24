//! The files a chat has changed: first content seen against the latest.

use crate::diff::{diff_text, DiffBody, FileChange};
use indexmap::IndexMap;

#[derive(Debug, Default)]
pub struct ChangeSet {
    files: IndexMap<String, Entry>,
}

#[derive(Debug)]
struct Entry {
    /// `None`: the file did not exist.
    before: Option<Vec<u8>>,
    /// What the panel shows; `None` while the file is back to `before`.
    change: Option<FileChange>,
    omitted: bool,
}

impl ChangeSet {
    /// Takes the fields of one `agent::Event::FileChanged`.
    pub fn record(
        &mut self,
        path: String,
        before: Option<Vec<u8>>,
        after: Vec<u8>,
        omitted: bool,
    ) {
        let change_path = path.clone();
        let entry = self.files.entry(path).or_insert(Entry {
            before,
            change: None,
            omitted: false,
        });
        entry.omitted |= omitted;
        entry.change = if entry.omitted {
            // No contents to compare, so it stays listed.
            Some(FileChange {
                path: change_path,
                added: 0,
                removed: 0,
                body: DiffBody::TooLarge,
            })
        } else if entry.before.as_ref() == Some(&after) {
            None
        } else {
            let before = entry.before.as_deref().unwrap_or_default();
            Some(diff_text(&change_path, before, &after))
        };
    }

    /// Changed files, in the order first touched.
    pub fn files(&self) -> Vec<FileChange> {
        self.changed().cloned().collect()
    }

    /// Lines (added, removed) over all files.
    pub fn totals(&self) -> (u32, u32) {
        self.changed()
            .fold((0, 0), |(a, r), c| (a + c.added, r + c.removed))
    }

    fn changed(&self) -> impl Iterator<Item = &FileChange> {
        self.files.values().filter_map(|e| e.change.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_edits_collapse_to_one_file() {
        let mut set = ChangeSet::default();
        set.record("a".into(), Some(b"1\n".to_vec()), b"2\n".to_vec(), false);
        set.record("a".into(), Some(b"2\n".to_vec()), b"2\n3\n".to_vec(), false);
        let files = set.files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0], diff_text("a", b"1\n", b"2\n3\n"));
        assert_eq!(set.totals(), (2, 1));
    }

    #[test]
    fn edit_then_undo_disappears() {
        let mut set = ChangeSet::default();
        set.record("a".into(), Some(b"1".to_vec()), b"2".to_vec(), false);
        set.record("a".into(), Some(b"2".to_vec()), b"1".to_vec(), false);
        assert!(set.files().is_empty());
        assert_eq!(set.totals(), (0, 0));
        // The first content is still the baseline afterwards.
        set.record("a".into(), Some(b"1".to_vec()), b"3".to_vec(), false);
        assert_eq!(set.files(), vec![diff_text("a", b"1", b"3")]);
    }

    #[test]
    fn omitted_contents_stay_listed() {
        let mut set = ChangeSet::default();
        set.record("big".into(), None, Vec::new(), true);
        // A later small write can't bring the baseline back.
        set.record("big".into(), Some(b"x".to_vec()), b"y".to_vec(), false);
        let files = set.files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].body, DiffBody::TooLarge);
        assert_eq!(set.totals(), (0, 0));
    }
}
