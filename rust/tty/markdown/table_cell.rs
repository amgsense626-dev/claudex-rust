use ratatui::{style::Style, text::Span};

use super::{MIN_COLUMN_WIDTH, TAB_SIZE};

struct Glyph {
    bytes: std::ops::Range<usize>,
    style: Style,
    width: usize,
}

pub(super) struct Cell {
    pub(super) text: String,
    glyphs: Vec<Glyph>,
    pub(super) min: usize,
    pub(super) ideal: usize,
}

#[derive(Default)]
pub(super) struct CellLine {
    pub(super) spans: Vec<Span<'static>>,
    pub(super) width: usize,
}

fn push_symbol(spans: &mut Vec<Span<'static>>, symbol: &str, style: Style) {
    if let Some(span) = spans.last_mut().filter(|span| span.style == style) {
        span.content.to_mut().push_str(symbol);
    } else {
        spans.push(Span::styled(symbol.to_owned(), style));
    }
}

impl CellLine {
    fn push(&mut self, symbol: &str, style: Style, width: usize) {
        push_symbol(&mut self.spans, symbol, style);
        self.width += width;
    }
}

/// Tabs must be expanded before segmentation: ratatui filters control characters,
/// and a combining mark after a tab may belong to the last inserted space.
fn cell_text(spans: &[Span<'_>]) -> (String, Vec<(usize, Style)>) {
    let mut text = String::new();
    let mut styles = Vec::with_capacity(spans.len());
    let mut last_tab = 0;
    for span in spans {
        for (i, part) in span.content.split('\t').enumerate() {
            if i > 0 {
                // The last tab ended at a tab stop. Only the following text, or
                // the suffix after its last hard break, can affect this stop.
                let since_stop = text[last_tab..].rsplit('\n').next().unwrap();
                let used: usize = Span::raw(since_stop)
                    .styled_graphemes(Style::default())
                    .map(|g| Span::raw(g.symbol).width())
                    .sum();
                text.extend(std::iter::repeat_n(' ', TAB_SIZE - used % TAB_SIZE));
                last_tab = text.len();
            }
            text.push_str(part);
        }
        styles.push((text.len(), span.style));
    }
    text.truncate(text.trim_end().len());
    (text, styles)
}

impl Cell {
    pub(super) fn new(spans: &[Span<'_>]) -> Self {
        let (text, styles) = cell_text(spans);
        let mut styles = styles.into_iter().peekable();
        let mut glyphs = Vec::new();
        let (mut min, mut ideal) = (MIN_COLUMN_WIDTH, MIN_COLUMN_WIDTH);
        let (mut word_width, mut line_width) = (0, 0);
        let mut start = 0;
        for part in text.split_inclusive(char::is_control) {
            let visible = part.trim_end_matches(char::is_control);
            for glyph in Span::raw(visible).styled_graphemes(Style::default()) {
                // Segment the whole logical line, not each source span. A cluster
                // crossing a style boundary is painted in the style of its base.
                while styles.next_if(|(end, _)| *end <= start).is_some() {}
                let style = styles.peek().unwrap().1;
                let end = start + glyph.symbol.len();
                let width = Span::raw(glyph.symbol).width();
                glyphs.push(Glyph {
                    bytes: start..end,
                    width,
                    style,
                });
                start = end;
                line_width += width;
                if glyph.symbol.chars().all(char::is_whitespace) {
                    word_width = 0;
                } else {
                    word_width += width;
                    min = min.max(word_width);
                }
            }
            ideal = ideal.max(line_width);
            if part.ends_with('\n') {
                glyphs.push(Glyph {
                    bytes: start..start + 1,
                    width: 0,
                    style: Style::default(),
                });
                word_width = 0;
                line_width = 0;
            }
            start += part.len() - visible.len();
        }
        Self {
            text,
            glyphs,
            min,
            ideal,
        }
    }

    fn symbol(&self, glyph: &Glyph) -> &str {
        &self.text[glyph.bytes.clone()]
    }

    pub(super) fn collapsed(&self) -> Self {
        let mut spans = Vec::new();
        let mut pending = None;
        for glyph in &self.glyphs {
            let symbol = self.symbol(glyph);
            if symbol.chars().all(char::is_whitespace) {
                if !spans.is_empty() {
                    pending.get_or_insert(glyph.style);
                }
            } else {
                if let Some(style) = pending.take() {
                    push_symbol(&mut spans, " ", style);
                }
                push_symbol(&mut spans, symbol, glyph.style);
            }
        }
        Self::new(&spans)
    }

    /// The vertical layout rejoins the remainder of its first pass with one
    /// space between trimmed rows. Its input already has collapsed whitespace.
    pub(super) fn rejoin_trimmed(lines: &[CellLine]) -> Self {
        let mut joined = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if index > 0 {
                push_symbol(&mut joined, " ", Style::default());
            }
            let mut seen_word = false;
            let mut space = None;
            for glyph in line
                .spans
                .iter()
                .flat_map(|span| span.styled_graphemes(Style::default()))
            {
                if glyph.symbol == " " {
                    if seen_word {
                        space = Some(glyph.style);
                    }
                } else {
                    if let Some(style) = space.take() {
                        push_symbol(&mut joined, " ", style);
                    }
                    push_symbol(&mut joined, glyph.symbol, glyph.style);
                    seen_word = true;
                }
            }
        }
        Self::new(&joined)
    }

    /// `wrap-ansi` with `trim: false`: split on ASCII spaces, keeping every
    /// separator, including a leading space on a continuation of a full row.
    pub(super) fn wrap(&self, columns: usize, hard: bool) -> Vec<CellLine> {
        debug_assert!(columns > 0);
        let mut lines = Vec::new();
        for segment in self.glyphs.split(|g| self.symbol(g) == "\n") {
            let mut row = CellLine::default();
            let mut flush = |row: &mut CellLine| {
                if !row.spans.is_empty() {
                    lines.push(std::mem::take(row));
                }
            };
            for (index, word) in segment.split(|g| self.symbol(g) == " ").enumerate() {
                if index > 0 {
                    if row.width >= columns {
                        flush(&mut row);
                    }
                    // wrap-ansi's separator takes the active style to its left.
                    let style = row.spans.last().map(|s| s.style).unwrap_or_default();
                    row.push(" ", style, 1);
                }
                let width: usize = word.iter().map(|g| g.width).sum();
                if hard && width > columns {
                    let remaining = columns.saturating_sub(row.width);
                    let this_line = 1 + width.saturating_sub(remaining).saturating_sub(1) / columns;
                    let next_line = width.saturating_sub(1) / columns;
                    if next_line < this_line {
                        flush(&mut row);
                    }
                } else if row.width > 0 && width > 0 && row.width + width > columns {
                    flush(&mut row);
                }
                for glyph in word {
                    if hard && row.width + glyph.width > columns {
                        flush(&mut row);
                    }
                    row.push(self.symbol(glyph), glyph.style, glyph.width);
                }
            }
            flush(&mut row);
        }
        if lines.is_empty() {
            lines.push(CellLine::default());
        }
        lines
    }
}
