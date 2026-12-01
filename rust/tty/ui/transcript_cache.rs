use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{HashMap, VecDeque},
    mem::size_of,
    sync::Arc,
};

use ratatui::{style::Style, text::Span};

use crate::tty::{TranscriptKind, copy_layout::MessageRow, display_multiline_text, markdown};

const MAX_ENTRIES: usize = 256;
const MAX_BYTES: usize = 2 * 1024 * 1024;

fn uses_markdown(source: &str, role: TranscriptKind) -> bool {
    let text = display_multiline_text(source);
    match role {
        TranscriptKind::Assistant => markdown::message_has_syntax(&text),
        TranscriptKind::Thinking => markdown::has_markdown_syntax(&text),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    role: TranscriptKind,
    width: u16,
    marker: Style,
    body: Style,
    palette: &'static str,
}

struct CachedBody {
    layout: Layout,
    rows: Vec<MessageRow>,
    bytes: usize,
}

#[derive(Default)]
struct Entries {
    session: Option<Box<str>>,
    by_text: HashMap<Arc<str>, Vec<CachedBody>>,
    order: VecDeque<(Arc<str>, Layout)>,
    bytes: usize,
}

#[derive(Default)]
pub(in crate::tty) struct TranscriptCache(RefCell<Entries>);

impl TranscriptCache {
    pub(super) fn set_session(&self, session: Option<&str>) {
        let mut entries = self.0.borrow_mut();
        if entries.session.as_deref() != session {
            *entries = Entries {
                session: session.map(Box::from),
                ..Default::default()
            };
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.0.borrow().order.len()
    }

    pub(super) fn rows(
        &self,
        text: &str,
        role: TranscriptKind,
        width: u16,
        marker: Style,
        body: Style,
        palette: &'static str,
        render: impl FnOnce() -> Vec<MessageRow>,
    ) -> Vec<MessageRow> {
        if text.len() > MAX_BYTES {
            return render();
        }
        let layout = Layout {
            role,
            width,
            marker,
            body,
            palette,
        };
        let hit = {
            self.0
                .borrow()
                .by_text
                .get(text)
                .and_then(|variants| variants.iter().find(|cached| cached.layout == layout))
                .map(|cached| cached.rows.clone())
        };
        if let Some(rows) = hit {
            return rows;
        }
        if !uses_markdown(text, role) {
            return render();
        }
        let rows = render();
        let bytes = text.len()
            + size_of::<CachedBody>()
            + size_of::<(Arc<str>, Layout)>()
            + rows.len() * size_of::<MessageRow>()
            + rows
                .iter()
                .map(|row| {
                    row.line.spans.len() * size_of::<Span<'static>>()
                        + row
                            .line
                            .spans
                            .iter()
                            .map(|span| match &span.content {
                                Cow::Owned(text) => text.len(),
                                Cow::Borrowed(_) => 0,
                            })
                            .sum::<usize>()
                })
                .sum::<usize>();
        if bytes > MAX_BYTES {
            return rows;
        }
        let mut entries = self.0.borrow_mut();
        while entries.order.len() >= MAX_ENTRIES || entries.bytes + bytes > MAX_BYTES {
            let (old_text, old_layout) = entries.order.pop_front().expect("entry to evict");
            let variants = entries.by_text.get_mut(&old_text).expect("cached source");
            let at = variants
                .iter()
                .position(|cached| cached.layout == old_layout)
                .expect("cached layout");
            let old_bytes = variants.swap_remove(at).bytes;
            if variants.is_empty() {
                entries.by_text.remove(&old_text);
            }
            entries.bytes -= old_bytes;
        }
        let key = entries
            .by_text
            .get_key_value(text)
            .map_or_else(|| Arc::<str>::from(text), |(key, _)| Arc::clone(key));
        entries.order.push_back((Arc::clone(&key), layout));
        entries.by_text.entry(key).or_default().push(CachedBody {
            layout,
            rows: rows.clone(),
            bytes,
        });
        entries.bytes += bytes;
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tty::copy_layout::{CopyLayout, RowBreak};
    use ratatui::text::Line;

    fn cached_row(line: impl Into<Line<'static>>) -> MessageRow {
        MessageRow {
            line: line.into(),
            copy: CopyLayout {
                prefix: 2,
                before: RowBreak::Soft(3),
            },
        }
    }

    #[test]
    fn transcript_cache_bounds_entries_and_retained_bytes() {
        let cache = TranscriptCache::default();
        let insert = |text: &str, row: String| {
            cache.rows(
                text,
                TranscriptKind::Assistant,
                80,
                Style::default(),
                Style::default(),
                "dark",
                || vec![cached_row(row)],
            )
        };
        for i in 0..=MAX_ENTRIES {
            insert(&format!("**{i}**"), String::new());
        }
        assert_eq!(cache.len(), MAX_ENTRIES);
        assert!(!cache.0.borrow().by_text.contains_key("**0**"));
        assert!(cache.0.borrow().by_text.contains_key("**1**"));

        let large = "x".repeat(MAX_BYTES / 2);
        insert("**first**", large.clone());
        insert("**second**", large);
        assert_eq!(cache.len(), 1);
        let bytes = cache.0.borrow().bytes;
        assert!((MAX_BYTES / 2..=MAX_BYTES).contains(&bytes));
        assert!(cache.0.borrow().by_text.contains_key("**second**"));

        let oversized = insert("**oversized**", "x".repeat(MAX_BYTES));
        assert_eq!(oversized[0].line.spans[0].content.len(), MAX_BYTES);
        assert_eq!(cache.0.borrow().bytes, bytes);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn transcript_cache_distinguishes_roles_and_both_effective_styles() {
        let cache = TranscriptCache::default();
        let plain = Style::default();
        let styled = plain.fg(ratatui::style::Color::Blue);
        let keys = [
            (TranscriptKind::Assistant, plain, plain, "assistant"),
            (TranscriptKind::Thinking, plain, plain, "thinking"),
            (TranscriptKind::Thinking, styled, plain, "marker"),
            (TranscriptKind::Thinking, plain, styled, "body"),
        ];
        for (kind, marker, body, label) in keys {
            let rows = cache.rows("**same**", kind, 50, marker, body, "dark", || {
                vec![cached_row(label)]
            });
            assert_eq!(rows, [cached_row(label)]);
        }
        for (kind, marker, body, label) in keys {
            let rows = cache.rows("**same**", kind, 50, marker, body, "dark", || {
                panic!("{label} was evicted")
            });
            assert_eq!(rows, [cached_row(label)]);
        }
    }
}
