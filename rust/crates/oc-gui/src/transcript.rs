//! Long chats: only the messages near the screen are laid out, and the space
//! the others took is reserved.

use crate::logic::{Block, UiMsg};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

/// Measured message heights, good for one column width.
#[derive(Default)]
pub struct Heights {
    width: f32,
    /// Message id to (version, height).
    by_id: HashMap<String, (u64, f32)>,
}

impl Heights {
    pub fn get(&mut self, id: &str, version: u64, width: f32) -> Option<f32> {
        if self.width != width {
            self.width = width;
            self.by_id.clear();
        }
        let (at, height) = self.by_id.get(id)?;
        (*at == version).then_some(*height)
    }

    pub fn set(&mut self, id: &str, version: u64, height: f32) {
        self.by_id.insert(id.to_string(), (version, height));
    }

    pub fn clear(&mut self) {
        self.by_id.clear();
    }
}

/// What a stored height is checked against, every frame for every message, so
/// it reads lengths and not text. That is enough: a message only changes by
/// growing or by a tool finishing, and a wrong guess about one off screen
/// lasts until it is scrolled to.
pub fn version(m: &UiMsg) -> u64 {
    let mut h = DefaultHasher::new();
    for b in &m.blocks {
        match b {
            Block::Text(t) => t.len().hash(&mut h),
            Block::Tool {
                input,
                state,
                output,
                ..
            } => (input.len(), std::mem::discriminant(state), output.len()).hash(&mut h),
        }
    }
    h.finish()
}

/// The messages to draw for the band from `top` to `bottom`, measured from the
/// top of the first one. One of unknown height has to be drawn to be measured.
pub fn visible(heights: &[Option<f32>], top: f32, bottom: f32) -> Range<usize> {
    let mut y = 0.0;
    let mut range = 0..0;
    for (i, h) in heights.iter().enumerate() {
        let end = y + h.unwrap_or(0.0);
        if h.is_none() || (end > top && y < bottom) {
            if range.is_empty() {
                range.start = i;
            }
            range.end = i + 1;
        }
        y = end;
    }
    range
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logic::{Block, Role, ToolUi, UiMsg};

    fn msg(blocks: Vec<Block>) -> UiMsg {
        UiMsg {
            id: "m".into(),
            role: Role::Assistant,
            blocks,
        }
    }

    #[test]
    fn heights_forget_on_resize() {
        let mut h = Heights::default();
        assert_eq!(h.get("a", 1, 700.0), None);
        h.set("a", 1, 40.0);
        assert_eq!(h.get("a", 1, 700.0), Some(40.0));
        assert_eq!(h.get("a", 1, 500.0), None);
        assert_eq!(h.get("a", 1, 700.0), None, "forgotten, not just hidden");
    }

    #[test]
    fn changed_text_is_measured_again() {
        let mut h = Heights::default();
        let mut m = msg(vec![Block::Text("one".into())]);
        h.get(&m.id, version(&m), 700.0);
        h.set(&m.id, version(&m), 40.0);
        m.blocks[0] = Block::Text("one two".into());
        assert_eq!(h.get(&m.id, version(&m), 700.0), None);

        let tool = |state, output: &str| {
            msg(vec![Block::Tool {
                call_id: "c".into(),
                name: "bash".into(),
                input: "{}".into(),
                state,
                output: output.into(),
            }])
        };
        let running = version(&tool(ToolUi::Running, ""));
        assert_ne!(running, version(&tool(ToolUi::Done, "")));
        assert_ne!(running, version(&tool(ToolUi::Running, "out")));
    }

    #[test]
    fn visible_range_matrix() {
        let h = [Some(100.0); 5];
        assert_eq!(visible(&h, 0.0, 150.0), 0..2, "top");
        assert_eq!(visible(&h, 210.0, 290.0), 2..3, "middle");
        assert_eq!(visible(&h, 350.0, 900.0), 3..5, "bottom");
        assert_eq!(visible(&h, 900.0, 990.0), 0..0, "past the end");
        assert_eq!(visible(&[], 0.0, 100.0), 0..0, "empty chat");
        let mut h = h;
        h[4] = None;
        assert_eq!(visible(&h, 0.0, 50.0), 0..5, "unknown is drawn");
        assert_eq!(visible(&[None, None], 500.0, 600.0), 0..2);
    }
}
