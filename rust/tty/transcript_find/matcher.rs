use std::collections::VecDeque;

use ratatui::{style::Style, text::Span};

use crate::tty::{copy_layout::RowBreak, ui::TranscriptRow};

const MAX_HITS: usize = 4096;

#[derive(Debug, Default)]
pub(in crate::tty) struct Matches {
    pub(in crate::tty) hits: Vec<Hit>,
    pub(in crate::tty) limited: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::tty) struct Hit {
    pub(in crate::tty) anchor: (usize, usize),
    pub(in crate::tty) start: (usize, usize),
    pub(in crate::tty) end: (usize, usize),
}

struct Glyph {
    byte_end: usize,
    row: usize,
    left: usize,
    right: usize,
}

struct Search<'a> {
    needle: &'a [u8],
    fallback: Vec<usize>,
    spaces_only: bool,
    matched: usize,
    segment: usize,
    offset: usize,
    painted: VecDeque<Glyph>,
    found: Matches,
}

fn advance(needle: &[u8], fallback: &[usize], mut matched: usize, byte: u8) -> usize {
    while matched > 0 && needle[matched] != byte {
        matched = fallback[matched - 1];
    }
    matched + usize::from(needle[matched] == byte)
}

impl<'a> Search<'a> {
    fn new(needle: &'a [u8]) -> Self {
        // KMP retains a literal prefix across spans and soft rows, not a copy of the segment.
        let mut fallback = vec![0; needle.len()];
        for i in 1..needle.len() {
            fallback[i] = advance(needle, &fallback, fallback[i - 1], needle[i]);
        }
        Self {
            needle,
            fallback,
            spaces_only: needle.iter().all(|&byte| byte == b' '),
            matched: 0,
            segment: 0,
            offset: 0,
            painted: VecDeque::new(),
            found: Matches::default(),
        }
    }

    fn hard_break(&mut self) {
        self.segment += 1;
        self.offset = 0;
        self.matched = 0;
        self.painted.clear();
    }

    fn byte(&mut self, byte: u8) {
        self.offset += 1;
        self.matched = advance(self.needle, &self.fallback, self.matched, byte);
        let start = self.offset - self.matched;
        while self
            .painted
            .front()
            .is_some_and(|glyph| glyph.byte_end <= start)
        {
            self.painted.pop_front();
        }
        if self.matched != self.needle.len() {
            return;
        }
        self.matched = 0;
        if let (Some(first), Some(last)) = (self.painted.front(), self.painted.back()) {
            if self.found.hits.len() == MAX_HITS {
                self.found.limited = true;
            } else {
                self.found.hits.push(Hit {
                    anchor: (self.segment, start),
                    start: (first.row, first.left),
                    end: (last.row, last.right),
                });
            }
        }
    }

    fn gap(&mut self, spaces: usize) {
        let scan = spaces.min(self.needle.len());
        for _ in 0..scan {
            self.byte(b' ');
            if self.found.limited {
                return;
            }
        }
        // After a whole needle of synthetic spaces no candidate can still reach
        // the previous row. Only an all-space needle can cycle in the remaining gap.
        let rest = spaces - scan;
        self.offset += rest;
        if rest > 0 && self.spaces_only {
            self.matched = (self.matched + rest % self.needle.len()) % self.needle.len();
        }
    }

    fn row(&mut self, row: &TranscriptRow, index: usize, width: usize) {
        let text = Span::raw(row.text_at_width(width));
        let mut left = 0;
        for glyph in text.styled_graphemes(Style::default()) {
            let right = left + Span::raw(glyph.symbol).width();
            if right > width {
                break;
            }
            if left >= row.copy.prefix {
                if left < right {
                    self.painted.push_back(Glyph {
                        byte_end: self.offset + glyph.symbol.len(),
                        row: index,
                        left,
                        right,
                    });
                }
                for byte in glyph.symbol.bytes() {
                    self.byte(byte);
                    if self.found.limited {
                        return;
                    }
                }
            }
            left = right;
        }
    }
}

pub(in crate::tty) fn find_hits(rows: &[TranscriptRow], width: usize, query: &str) -> Matches {
    if rows.is_empty() || width == 0 || query.is_empty() {
        return Matches::default();
    }
    let mut search = Search::new(query.as_bytes());
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            match row.copy.before {
                RowBreak::Hard => search.hard_break(),
                RowBreak::Soft(spaces) => search.gap(spaces),
            }
            if search.found.limited {
                break;
            }
        }
        search.row(row, index, width);
        if search.found.limited {
            break;
        }
    }
    search.found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tty::copy_layout::{
        CopyLayout,
        RowBreak::{Hard, Soft},
    };
    use ratatui::{style::Color, text::Line};

    fn row(line: impl Into<Line<'static>>, prefix: usize, before: RowBreak) -> TranscriptRow {
        TranscriptRow {
            line: line.into(),
            linkable: false,
            copy: CopyLayout { prefix, before },
        }
    }

    fn hit(anchor: (usize, usize), start: (usize, usize), end: (usize, usize)) -> Hit {
        Hit { anchor, start, end }
    }

    #[test]
    fn narrow_and_wide_views_share_the_logical_segment_and_byte_anchor() {
        let wide = [row("»,", 2, Hard), row("● 界 beta 猫", 2, Hard)];
        let narrow = [
            row("»,", 2, Hard),
            row("● 界", 2, Hard),
            row("   be", 3, Soft(1)),
            row(" ta", 1, Soft(0)),
            row("    猫", 4, Soft(1)),
        ];
        let anchor = (1, "界 ".len());
        assert_eq!(
            find_hits(&wide, 20, "beta 猫").hits,
            [hit(anchor, (1, 5), (1, 12))]
        );
        assert_eq!(
            find_hits(&narrow, 6, "beta 猫").hits,
            [hit(anchor, (2, 3), (4, 6))]
        );
        assert_eq!(
            find_hits(&narrow, 6, "界 beta").hits,
            [hit((1, 0), (1, 2), (3, 3))]
        );
        assert!(find_hits(&narrow, 6, "●").hits.is_empty());
    }

    #[test]
    fn partial_graphemes_across_style_spans_have_whole_cell_ranges() {
        let rows = [row(
            Line::from(vec![
                Span::raw("界 "),
                Span::styled("e", Color::Blue),
                Span::raw("\u{301}\u{301}"),
                Span::styled("👨", Color::Green),
                Span::raw("‍👩‍👧‍👦🇹🇼Z"),
            ]),
            3,
            Hard,
        )];
        let body = "e\u{301}\u{301}👨‍👩‍👧‍👦🇹🇼Z";
        assert_eq!(
            find_hits(&rows, 32, "\u{301}").hits,
            [hit((0, 1), (0, 3), (0, 4)), hit((0, 3), (0, 3), (0, 4)),]
        );
        for (query, left, right) in [("👩", 4, 6), ("🇹", 6, 8), ("👦🇹", 4, 8), ("Z", 8, 9)]
        {
            assert_eq!(
                find_hits(&rows, 32, query).hits,
                [hit((0, body.find(query).unwrap()), (0, left), (0, right))]
            );
        }
        assert!(find_hits(&rows, 32, "é").hits.is_empty());
    }

    #[test]
    fn empty_views_literal_nonoverlap_and_hard_boundaries() {
        let rows = [
            row("aa", 0, Soft(3)),
            row("aaa", 0, Soft(0)),
            row("", 0, Hard),
            row("A.a", 0, Hard),
        ];
        assert_eq!(
            find_hits(&rows, 3, "aa").hits,
            [hit((0, 0), (0, 0), (0, 2)), hit((0, 2), (1, 0), (1, 2))]
        );
        assert_eq!(find_hits(&rows, 3, ".").hits, [hit((2, 1), (3, 1), (3, 2))]);
        assert_eq!(find_hits(&rows, 3, "A").hits, [hit((2, 0), (3, 0), (3, 1))]);
        for (view, width, query) in [
            (&rows[..], 3, ""),
            (&[][..], 3, "a"),
            (&rows[..], 0, "a"),
            (&rows[..], 3, "aA"),
            (&rows[..], 3, "a\nA"),
        ] {
            let result = find_hits(view, width, query);
            assert!(result.hits.is_empty() && !result.limited);
        }
    }

    #[test]
    fn only_the_clipped_body_and_its_visible_ellipsis_are_searchable() {
        let rows = [row("● 界tail", 2, Hard), row("x", 9, Hard)];
        assert_eq!(
            find_hits(&rows, 5, "界…").hits,
            [hit((0, 0), (0, 2), (0, 5))]
        );
        for query in ["tail", "●", "x"] {
            assert!(find_hits(&rows, 5, query).hits.is_empty());
        }
        assert!(find_hits(&rows, 1, "…").hits.is_empty());
    }

    #[test]
    fn soft_gaps_have_logical_bytes_but_no_painted_columns() {
        let rows = [row("▪ A", 2, Hard), row(" ▎ B", 3, Soft(3))];
        assert!(find_hits(&rows, 6, " ").hits.is_empty());
        assert_eq!(
            find_hits(&rows, 6, "A ").hits,
            [hit((0, 0), (0, 2), (0, 3))]
        );
        assert_eq!(
            find_hits(&rows, 6, "  B").hits,
            [hit((0, 2), (1, 3), (1, 4))]
        );
        assert_eq!(
            find_hits(&rows, 6, "A   B").hits,
            [hit((0, 0), (0, 2), (1, 4))]
        );
        let huge_gap = [row("x ", 0, Hard), row(" y", 0, Soft(1_000_000))];
        assert_eq!(
            find_hits(&huge_gap, 6, "   ").hits,
            [
                hit((0, 1), (0, 1), (0, 2)),
                hit((0, 1_000_000), (1, 0), (1, 1))
            ]
        );
        assert_eq!(
            find_hits(&huge_gap, 6, "  y").hits,
            [hit((0, 1_000_001), (1, 0), (1, 2))]
        );
    }

    #[test]
    fn exactly_4096_is_not_limited_and_invisible_matches_do_not_count() {
        let mut rows = vec![
            row(" ".repeat(MAX_HITS), 0, Hard),
            row("", 0, Soft(MAX_HITS + 1)),
        ];
        let exact = find_hits(&rows, MAX_HITS, " ");
        assert_eq!(exact.hits.len(), MAX_HITS);
        assert!(!exact.limited);
        assert_eq!(
            exact.hits.last(),
            Some(&hit((0, MAX_HITS - 1), (0, MAX_HITS - 1), (0, MAX_HITS)))
        );
        rows.push(row(" ", 0, Hard));
        let truncated = find_hits(&rows, MAX_HITS, " ");
        assert!(truncated.limited);
        assert_eq!(truncated.hits, exact.hits);
    }

    #[test]
    fn a_large_near_miss_scan_terminates_without_matches() {
        let huge = format!("{}needle", "a".repeat(1_000_000));
        let rows = [row(huge, 0, Hard)];
        let query = format!("{}b", "a".repeat(100_000));
        let started = std::time::Instant::now();
        let result = find_hits(&rows, 2_000_000, &query);
        assert!(result.hits.is_empty());
        assert!(!result.limited);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "KMP scan should stay bounded"
        );
    }

    #[test]
    fn fallback_for_partial_prefixes_matches_str_match_indices_across_soft_rows() {
        let bytes = "ababaabababa aabbab";
        for split in 0..=bytes.len() {
            let rows = [
                row(bytes[..split].to_owned(), 0, Hard),
                row(bytes[split..].to_owned(), 0, Soft(0)),
            ];
            for len in 1..=8 {
                for start in 0..=bytes.len() - len {
                    let needle = &bytes[start..start + len];
                    let expected: Vec<_> = bytes
                        .match_indices(needle)
                        .map(|(i, _)| {
                            let end = i + len;
                            hit(
                                (0, i),
                                if i < split { (0, i) } else { (1, i - split) },
                                if end <= split {
                                    (0, end)
                                } else {
                                    (1, end - split)
                                },
                            )
                        })
                        .collect();
                    assert_eq!(find_hits(&rows, bytes.len(), needle).hits, expected);
                }
            }
        }
    }
}
