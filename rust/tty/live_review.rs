use std::{ops::Range, sync::Arc};

use ratatui::text::Span;

use super::{
    PreviewText,
    copy_layout::{MessageRow, RowBreak},
    theme::Theme,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Older,
    Newer,
}

/// A hard-line ordinal and a display-column offset in that line's copied body.
type Position = (usize, usize);

#[derive(Debug)]
struct Layout {
    rows: Vec<MessageRow>,
    starts: Vec<Position>,
    has_text: bool,
}

impl Layout {
    fn new(text: &PreviewText, width: u16, theme: &Theme) -> Self {
        let rows = if width == 0 {
            Vec::new()
        } else {
            text.rows(width, theme)
        };
        let mut starts = Vec::with_capacity(rows.len());
        let mut has_text = false;
        let (mut segment, mut offset) = (0, 0);
        for (index, row) in rows.iter().enumerate() {
            if index != 0 {
                match row.copy.before {
                    RowBreak::Hard => {
                        segment += 1;
                        offset = 0;
                    }
                    RowBreak::Soft(spaces) => offset += spaces,
                }
            }
            starts.push((segment, offset));
            let mut column = 0;
            for glyph in row.line.styled_graphemes(row.line.style) {
                let cells = Span::raw(glyph.symbol).width();
                if column >= row.copy.prefix {
                    offset += cells;
                    has_text |= cells > 0 && !glyph.symbol.trim().is_empty();
                }
                column += cells;
            }
        }
        Self {
            rows,
            starts,
            has_text,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Review {
    text: Arc<PreviewText>,
    width: u16,
    layout: Arc<Layout>,
    top: Position,
    before: Position,
    original_live_start: Position,
}

impl Review {
    pub(super) fn open(
        text: &PreviewText,
        width: u16,
        theme: &Theme,
        live_room: usize,
        page_room: usize,
    ) -> Option<Self> {
        if width == 0 || live_room == 0 || page_room == 0 {
            return None;
        }
        if text.raw().trim().is_empty() {
            return None;
        }
        let layout = Layout::new(text, width, theme);
        let end = layout.rows.len().saturating_sub(live_room);
        if end == 0 || !layout.has_text {
            return None;
        }
        Some(Self {
            top: layout.starts[end.saturating_sub(page_room)],
            before: layout.starts[end],
            original_live_start: layout.starts[end],
            layout: Arc::new(layout),
            text: Arc::new(text.clone()),
            width,
        })
    }

    pub(super) fn page(
        &mut self,
        direction: Direction,
        live_room: usize,
        page_room: usize,
    ) -> bool {
        let live_start = self.layout.rows.len().saturating_sub(live_room).min(
            self.layout
                .starts
                .partition_point(|&p| p < self.original_live_start),
        );
        if live_room == 0 || page_room == 0 || live_start == 0 {
            return false;
        }
        let current = self.window(page_room);
        match direction {
            Direction::Older if current.start > 0 => {
                self.before = self.layout.starts[current.start];
                self.top = self.layout.starts[current.start.saturating_sub(page_room)];
            }
            Direction::Older => {}
            Direction::Newer if current.end >= live_start => return false,
            Direction::Newer => {
                self.top = self.layout.starts[current.end];
                self.before = self.layout.starts[live_start];
            }
        }
        true
    }

    pub(super) fn reflow(&mut self, width: u16, theme: &Theme) {
        if self.width != width {
            self.layout = Arc::new(Layout::new(&self.text, width, theme));
            self.width = width;
        }
    }

    fn window(&self, room: usize) -> Range<usize> {
        // Round the inclusive top down and the exclusive fence up. A row that
        // straddles either position after a resize still contains reviewed text.
        let starts = &self.layout.starts;
        let top = starts.partition_point(|&p| p <= self.top).saturating_sub(1);
        let limit = starts.partition_point(|&p| p < self.before);
        top.min(limit)..top.saturating_add(room).min(limit)
    }

    pub(super) fn rows(&self, room: usize) -> &[MessageRow] {
        &self.layout.rows[self.window(room)]
    }

    pub(super) fn range(&self, room: usize) -> (usize, usize, usize) {
        let page = self.window(room);
        let total = self.layout.rows.len();
        if page.is_empty() {
            (0, 0, total)
        } else {
            (page.start + 1, page.end, total)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tty::{STREAM_BAND_MAX_BYTES, markdown::PARSER_CALLS, ui::assistant_review_rows};
    use ratatui::style::Modifier;

    fn open(text: &str, width: u16, theme: &Theme, live: usize, page: usize) -> Option<Review> {
        let mut source = PreviewText::default();
        source.push(text);
        Review::open(&source, width, theme, live, page)
    }

    fn theme() -> Theme {
        Theme::from_name("dark-ansi")
    }

    #[test]
    fn open_needs_real_text_and_more_than_one_live_window() {
        let theme = theme();
        for (text, width, live, page) in [
            ("a\nb", 0, 1, 1),
            ("a\nb", 10, 0, 1),
            ("a\nb", 10, 1, 0),
            (" \n\t\n ", 10, 1, 1),
            ("\u{200b}\n\u{200b}", 10, 1, 1),
            ("a\nb", 10, 2, 1),
            ("a", 10, 2, 1),
        ] {
            assert!(open(text, width, &theme, live, page).is_none(), "{text:?}");
        }
        let mut review = open("a\nb\nc", 10, &theme, 2, 8).unwrap();
        assert_eq!(review.range(8), (1, 1, 3));
        assert!(review.page(Direction::Older, 2, 8));
        assert_eq!(review.range(8), (1, 1, 3));
        assert!(!review.page(Direction::Newer, 2, 8));
        assert!(review.rows(0).is_empty());
        assert_eq!(review.range(0), (0, 0, 3));
        assert!(!review.page(Direction::Older, 2, 0));
        assert!(!review.page(Direction::Newer, 0, 8));
    }

    #[test]
    fn pages_meet_without_overlapping_the_hidden_top_or_original_live_tail() {
        let text = (1..=12)
            .map(|i| format!("row {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let theme = theme();
        let all = assistant_review_rows(&text, 30, &theme);
        let mut review = open(&text, 30, &theme, 3, 4).unwrap();
        assert_eq!(review.range(4), (6, 9, 12));
        assert_eq!(review.rows(4), &all[5..9]);
        for (direction, start, end) in [
            (Direction::Older, 2, 5),
            (Direction::Older, 1, 1),
            (Direction::Older, 1, 1),
            (Direction::Newer, 2, 5),
            (Direction::Newer, 6, 9),
        ] {
            assert!(review.page(direction, 3, 4));
            assert_eq!(review.range(4), (start, end, 12));
            assert_eq!(review.rows(4), &all[start - 1..end]);
        }
        assert!(!review.page(Direction::Newer, 3, 4));
        assert!(!review.page(Direction::Newer, 1, 4));
        assert!(review.page(Direction::Older, 1, 3));
        assert!(review.page(Direction::Newer, 1, 8));
        assert_eq!(review.range(8), (6, 9, 12));
        assert!(!review.page(Direction::Newer, 1, 8));
    }

    #[test]
    fn resize_keeps_the_second_identical_chinese_quote_and_its_soft_offset() {
        let text = "> 甲乙   甲乙\n> 甲乙   甲乙\n\n尾";
        let theme = theme();
        let narrow = assistant_review_rows(text, 8, &theme);
        let wide = assistant_review_rows(text, 15, &theme);
        let mut review = open(text, 8, &theme, 2, 1).unwrap();
        assert_eq!(review.range(1), (4, 4, 6));
        assert_eq!(review.top, (1, 9)); // Initial quote bar counts once, repeated gutter never does.
        assert_eq!(review.rows(1), &narrow[3..4]);
        assert_eq!(review.rows(1)[0].copy.before, RowBreak::Soft(3));
        review.reflow(15, &theme);
        assert_eq!(review.range(1), (2, 2, 4));
        assert_eq!(review.rows(1), &wide[1..2]);
        review.reflow(8, &theme);
        assert_eq!(review.range(1), (4, 4, 6));
        assert_eq!(review.rows(1), &narrow[3..4]);
    }

    #[test]
    fn frozen_source_style_and_layout_are_reused_until_width_changes() {
        let mut live = String::from("**bold**\nsecond\nthird");
        let theme = theme();
        let mut review = open(&live, 10, &theme, 1, 2).unwrap();
        let frozen = review.clone();
        let calls = PARSER_CALLS.with(|calls| calls.get());
        live.clear();
        live.push_str("different next delta");
        for _ in 0..5 {
            review.reflow(10, &theme);
            assert_eq!(review.rows(2).as_ptr(), frozen.rows(2).as_ptr());
            assert_eq!(review.range(2), (1, 2, 3));
        }
        assert_eq!(PARSER_CALLS.with(|n| n.get()), calls);
        assert!(
            review.rows(2)[0]
                .line
                .spans
                .iter()
                .any(|s| s.content == "bold" && s.style.add_modifier.contains(Modifier::BOLD))
        );
        review.reflow(0, &theme);
        assert_eq!(review.range(2), (0, 0, 0));
        review.reflow(11, &theme);
        assert_eq!(PARSER_CALLS.with(|n| n.get()), calls + 1);
        assert_eq!(review.rows(2), frozen.rows(2));
    }

    #[test]
    fn an_oversized_input_keeps_only_the_utf8_safe_live_suffix() {
        let text = format!("outside界{}\nA\nB", "x".repeat(STREAM_BAND_MAX_BYTES - 6));
        let mut review = open(&text, 80, &theme(), 1, 3).unwrap();
        assert_eq!(review.text.raw().len(), STREAM_BAND_MAX_BYTES - 2);
        assert!(review.text.raw().starts_with('x'));
        assert!(review.text.raw().ends_with("\nA\nB"));
        assert!(review.page(Direction::Older, 1, 3));
        assert!(review.page(Direction::Newer, 1, 3));
        assert!(!review.page(Direction::Newer, 1, 3));
    }
}
