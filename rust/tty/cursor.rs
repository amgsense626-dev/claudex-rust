//! Portable core of legacy `src/utils/Cursor.ts`: grapheme-cluster motion,
//! display-width measurement and hard wrapping for the prompt buffer.
//!
//! The legacy file is 1,530 lines because it carries three things a terminal
//! prompt needs and one it does not:
//!
//! * `MeasuredText` (`:1125-1529`) — NFC-normalises the buffer, caches the
//!   grapheme boundaries produced by `Intl.Segmenter` (`granularity:
//!   'grapheme'`), wraps the text with `wrap-ansi({ hard: true, trim: false })`,
//!   and maps between character offsets, `(line, display column)` positions
//!   and grapheme boundaries.
//! * `Cursor` (`:151-1106`) — motion by grapheme, word, visual line and logical
//!   line, plus the kill operations. The emacs word motions and kills are
//!   already ported beside the prompt state (`tty::word_breaks` and
//!   `MultiLineInput::{word_left, word_right, kill_*}`); this module supplies
//!   the grapheme and line half.
//! * The Vim `word`/`WORD` motions (`:658-843`) — already ported in
//!   `tty::vim` and `tty::kill_ring`.
//! * The image-reference chip helpers (`:321-355`, `:930-978`) — already
//!   ported as `tty::snap_out_of_image_ref` / `image_ref_starting_at`.
//!
//! What is deliberately NOT reproduced:
//!
//! * ICU's word dictionaries. `word_breaks` documents that divergence at
//!   length; this module reuses its `next_word` / `prev_word` rather than
//!   inventing a second approximation.
//! * `wrap-ansi`'s ANSI-aware word wrapping. The prompt buffer holds plain
//!   text (pastes are ANSI-stripped in `tty::normalize_pasted_text`), and the
//!   viewport paints it as ratatui spans, so one cell model covers the buffer:
//!   [`MeasuredText`] wraps through [`super::wrap::wrap`] — `wrapAnsi(text,
//!   columns, { trim: false, hard: true })`, the exact call
//!   `markdown::wrap_styled` makes — and measures each row with the same cell
//!   rule that wrapper uses (control characters, tab included, are zero
//!   columns; wide characters and combining marks are measured by
//!   `unicode-width`). Hard breaks are per Unicode scalar, as that wrapper
//!   specifies, so wide characters, combining marks and tabs break where the
//!   transcript breaks them.
//!
//!   Two divergences from legacy's `MeasuredText`, both observable only
//!   through the painter: a continuation row keeps its leading spaces
//!   (legacy's `getWrappedText` trims them and `getOffsetFromPosition` adds
//!   them back), and an escape sequence in the buffer falls outside the
//!   row-offset walk below. The paste path cannot produce the latter, and
//!   legacy's own `indexOf` mapping throws on it.
//! * `Intl.Segmenter`'s full UAX#29 table. [`grapheme_boundaries`] implements
//!   the extended-grapheme-cluster rules the prompt actually meets — combining
//!   marks, emoji modifiers, ZWJ sequences, flags, Hangul syllables, CRLF and
//!   controls. Script-specific Prepend characters are a short explicit list.
//!
//! Display width comes from ratatui's `Span::width`, i.e. the `unicode-width`
//! crate already in this tree's dependency graph. That matters: unicode-width
//! 0.2 measures a well-formed ZWJ emoji sequence as one two-column glyph and a
//! combining mark as zero, which the per-codepoint range tables elsewhere in
//! this file's sibling modules do not.

use std::sync::OnceLock;

use regex::Regex;

/// The Unicode property regexes this module tests one character at a time.
/// Kept as three anchors rather than one alternation so the hot path pays for
/// exactly the table it needs.
fn property(name: &'static str) -> &'static Regex {
    static PROPERTIES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    let properties = PROPERTIES.get_or_init(|| {
        [
            ("mark", r"^\p{Mn}$|^\p{Me}$"),
            ("spacing", r"^\p{Mc}$"),
            ("pictographic", r"^\p{Extended_Pictographic}$"),
        ]
        .into_iter()
        .map(|(name, pattern)| {
            (
                name,
                Regex::new(pattern).expect("static grapheme property pattern"),
            )
        })
        .collect()
    });
    &properties
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .expect("seeded grapheme property")
        .1
}

fn is_property(name: &'static str, character: char) -> bool {
    let mut buffer = [0u8; 4];
    property(name).is_match(character.encode_utf8(&mut buffer))
}

/// UAX#29 `Grapheme_Cluster_Break` as far as this prompt needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Other,
    /// `CR` and `LF` break around themselves but join as one CRLF cluster.
    Cr,
    Lf,
    /// `Control`: C0/C1 controls, line/paragraph separators.
    Control,
    /// `Extend`: combining marks, variation selectors, emoji modifiers, ZWNJ,
    /// tag characters and halfwidth sound marks.
    Extend,
    /// `ZWJ` (U+200D), which has its own rule (GB9) and participates in GB11.
    Zwj,
    /// `SpacingMark`: spacing combining marks (Mc).
    SpacingMark,
    /// `Prepend`: a small explicit list, all in scripts this prompt can show.
    Prepend,
    HangulL,
    HangulV,
    HangulT,
    HangulLv,
    HangulLvt,
    /// `Regional_Indicator`: pairs form flags (GB12/GB13).
    RegionalIndicator,
    /// `Extended_Pictographic`: the base of an emoji ZWJ sequence (GB11).
    Pictographic,
}

/// `Prepend` (`Grapheme_Cluster_Break=Prepend`) in Unicode 16. The list is
/// short and stable; a character outside it falls through to `Other`, which
/// only means a break before it where UAX#29 would have joined.
fn is_prepend(character: char) -> bool {
    matches!(
        character as u32,
        0x0600..=0x0605
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x0D4E
            | 0x110BD
            | 0x110CD
            | 0x111C2..=0x111C3
            | 0x1193F
            | 0x11941
            | 0x11A3A
            | 0x11A84..=0x11A89
            | 0x11D46
            | 0x11F02
    )
}

fn classify(character: char) -> Class {
    let code = character as u32;
    match character {
        '\r' => Class::Cr,
        '\n' => Class::Lf,
        // Cc plus the two Unicode line/paragraph separators. `char::is_control`
        // is exactly the Cc category.
        _ if character.is_control() || code == 0x2028 || code == 0x2029 => Class::Control,
        '\u{200D}' => Class::Zwj,
        // Emoji modifiers are `Extend`, whether or not `\p{Mn}` reports them.
        _ if (0x1F3FB..=0x1F3FF).contains(&code)
            || character == '\u{200C}'
            || character == '\u{FF9E}'
            || character == '\u{FF9F}'
            || (0xFE00..=0xFE0F).contains(&code)
            || (0xE0100..=0xE01EF).contains(&code)
            || (0xE0020..=0xE007F).contains(&code) =>
        {
            Class::Extend
        }
        // U+0E33/U+0EB3 are Lo, not Mc, but UAX#29 lists them as SpacingMark.
        _ if character == '\u{0E33}'
            || character == '\u{0EB3}'
            || is_property("spacing", character) =>
        {
            Class::SpacingMark
        }
        _ if is_property("mark", character) => Class::Extend,
        _ if is_prepend(character) => Class::Prepend,
        _ => match code {
            0x1100..=0x115F | 0xA960..=0xA97C => Class::HangulL,
            0x1160..=0x11A7 | 0xD7B0..=0xD7C6 => Class::HangulV,
            0x11A8..=0x11FF | 0xD7CB..=0xD7FB => Class::HangulT,
            0xAC00..=0xD7A3 => {
                if (code - 0xAC00) % 28 == 0 {
                    Class::HangulLv
                } else {
                    Class::HangulLvt
                }
            }
            0x1F1E6..=0x1F1FF => Class::RegionalIndicator,
            _ if is_property("pictographic", character) => Class::Pictographic,
            _ => Class::Other,
        },
    }
}

/// The start char offset of every extended grapheme cluster in `text`, plus
/// the end of the text. Empty text yields `[0]`; `"ab"` yields `[0, 1, 2]`.
///
/// The rules are GB3 (CRLF), GB4/GB5 (controls), GB6-GB8 (Hangul), GB9/GB9a
/// (Extend, ZWJ, SpacingMark), GB9b (Prepend), GB11 (pictographic ZWJ) and
/// GB12/GB13 (regional-indicator pairs). Everything else breaks, GB999.
pub fn grapheme_boundaries(text: &str) -> Vec<usize> {
    let characters: Vec<char> = text.chars().collect();
    if characters.is_empty() {
        return vec![0];
    }
    let mut boundaries = vec![0];
    let mut previous: Option<Class> = None;
    // Consecutive regional indicators ending at the previous character.
    let mut regional_run = 0usize;
    // The sequence ending at the previous character matches
    // `Extended_Pictographic Extend*`.
    let mut pictographic_run = false;
    // Set while the previous character is a ZWJ that followed such a run.
    let mut zwj_after_pictographic = false;

    for (index, &character) in characters.iter().enumerate() {
        let class = classify(character);
        if let Some(before) = previous {
            let joins = match (before, class) {
                // GB3.
                (Class::Cr, Class::Lf) => true,
                // GB4/GB5: controls and line breaks break on both sides.
                (Class::Control | Class::Cr | Class::Lf, _)
                | (_, Class::Control | Class::Cr | Class::Lf) => false,
                // GB6-GB8.
                (
                    Class::HangulL,
                    Class::HangulL | Class::HangulV | Class::HangulLv | Class::HangulLvt,
                ) => true,
                (Class::HangulLv | Class::HangulV, Class::HangulV | Class::HangulT) => true,
                (Class::HangulLvt | Class::HangulT, Class::HangulT) => true,
                // GB9, GB9a, GB9b.
                (_, Class::Extend | Class::Zwj) => true,
                (_, Class::SpacingMark) => true,
                (Class::Prepend, _) => true,
                // GB11.
                (Class::Zwj, Class::Pictographic) if zwj_after_pictographic => true,
                // GB12/GB13: pair the indicators from the start of the run.
                (Class::RegionalIndicator, Class::RegionalIndicator) => regional_run % 2 == 1,
                _ => false,
            };
            if !joins {
                boundaries.push(index);
            }
        }

        zwj_after_pictographic = false;
        match class {
            Class::RegionalIndicator => regional_run += 1,
            _ => regional_run = 0,
        }
        match class {
            // GB4: Extend attaches to whatever precedes it, so it neither
            // starts nor ends a pictographic run.
            Class::Extend => {}
            Class::Pictographic => pictographic_run = true,
            Class::Zwj => {
                zwj_after_pictographic = pictographic_run;
                pictographic_run = false;
            }
            _ => pictographic_run = false,
        }
        previous = Some(class);
    }

    boundaries.push(characters.len());
    boundaries
}

/// Terminal display width of a single grapheme cluster (or any newline-free
/// string). Delegates to ratatui, whose `unicode-width` 0.2 backend treats a
/// well-formed ZWJ sequence and a variation-selector sequence as one glyph.
pub fn display_width(text: &str) -> usize {
    ratatui::text::Span::raw(text).width()
}

/// The width a WRAPPED row is measured with: [`display_width`] over the text
/// with control characters removed.
///
/// `unicode-width` gives a tab (and every other C0 control) one column, while
/// [`super::wrap`]'s `visible_width` gives it zero — the Bun `wrapAnsi` rule
/// the wrapper is pinned to. Measuring a row through the raw [`display_width`]
/// would therefore report a tab row wider than the row the wrapper produced,
/// and `position`/`offset_at` would place the caret one cell off on it. The
/// painter still prints the tab itself; see the module note on tabs.
fn cell_width(text: &str) -> usize {
    let printable: String = text
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    display_width(&printable)
}

/// `String.prototype.normalize('NFC')`: Rust has no stable NFC, so use the
/// same `icu_normalizer` call `config::normalize_path_nfc` uses.
pub fn normalize_nfc(text: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(text)
        .into_owned()
}

/// One visual row produced by [`MeasuredText`]. `start`/`end` are char
/// offsets; `end` excludes the newline that terminates the row. `width` is the
/// row's own display width under the wrapper's cell model (control characters,
/// a tab included, are zero columns), measured over exactly the characters
/// [`MeasuredText::line_text`] returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrappedLine {
    start: usize,
    end: usize,
    width: usize,
    logical_row: usize,
    first_in_logical_row: bool,
    ends_with_newline: bool,
}

impl WrappedLine {
    pub fn start(&self) -> usize {
        self.start
    }

    pub fn end(&self) -> usize {
        self.end
    }

    /// Display width of this row.
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn logical_row(&self) -> usize {
        self.logical_row
    }

    /// `true` for the first visual row of a logical line, i.e. the row that
    /// carries the prompt marker rather than the wrap indent.
    pub fn first_in_logical_row(&self) -> bool {
        self.first_in_logical_row
    }

    pub fn ends_with_newline(&self) -> bool {
        self.ends_with_newline
    }
}

/// `MeasuredText` (`src/utils/Cursor.ts:1125-1529`): the buffer plus its
/// grapheme boundaries and the hard-wrapped visual rows.
///
/// `new` performs legacy's NFC normalisation; `without_normalization` is the
/// variant the TUI buffer uses, because [`super::MultiLineInput`] stores raw
/// characters and every caret offset in that type indexes the raw text. The two
/// classes differ only for decomposed input, where normalising would change
/// the char count and therefore move every offset after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeasuredText {
    text: String,
    columns: usize,
    /// Char offsets of grapheme boundaries, ascending, `[0, …, len]`.
    boundaries: Vec<usize>,
    /// `widths[i]` is the display width from the start of the text to
    /// `boundaries[i]`. Always one longer than `boundaries` would suggest:
    /// `widths.len() == boundaries.len()`.
    widths: Vec<usize>,
    lines: Vec<WrappedLine>,
}

impl MeasuredText {
    /// Legacy's constructor: `text.normalize('NFC')`, then measure.
    pub fn new(text: &str, columns: usize) -> Self {
        Self::from_text(normalize_nfc(text), columns)
    }

    /// Measure `text` exactly as given. The TUI uses this so its raw char
    /// offsets and the measured offsets are the same units.
    pub fn without_normalization(text: &str, columns: usize) -> Self {
        Self::from_text(text.to_owned(), columns)
    }

    fn from_text(text: String, columns: usize) -> Self {
        let columns = columns.max(1);
        let boundaries = grapheme_boundaries(&text);
        let characters: Vec<char> = text.chars().collect();
        let mut widths = Vec::with_capacity(boundaries.len());
        widths.push(0);
        for pair in boundaries.windows(2) {
            let cluster: String = characters[pair[0]..pair[1]].iter().collect();
            let width = widths.last().copied().unwrap_or(0) + cell_width(&cluster);
            widths.push(width);
        }
        let lines = wrap_lines(&text, &characters, columns);
        Self {
            text,
            columns,
            boundaries,
            widths,
            lines,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    /// Char length of the measured text (legacy's `text.length` in code units;
    /// this port counts Unicode scalar values throughout its buffer).
    pub fn len(&self) -> usize {
        self.boundaries.last().copied().unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn lines(&self) -> &[WrappedLine] {
        &self.lines
    }

    pub fn line(&self, index: usize) -> Option<&WrappedLine> {
        self.lines.get(index)
    }

    fn line_or_last(&self, index: usize) -> &WrappedLine {
        self.lines
            .get(index)
            .unwrap_or_else(|| self.lines.last().expect("measured text has one line"))
    }

    fn boundary_index(&self, offset: usize) -> usize {
        // Largest boundary <= offset.
        self.boundaries
            .partition_point(|boundary| *boundary <= offset)
            .saturating_sub(1)
    }

    /// Display width from the start of the text to char `offset`.
    ///
    /// `offset` need not be a grapheme boundary: a `hard` break is per Unicode
    /// scalar, so a wrapped row can start or end inside a cluster (see
    /// [`super::wrap`]). A prefix that ends inside one adds the measured width
    /// of the cluster's own prefix, which is how the wrapper measures the row
    /// that begins there.
    fn width_at(&self, offset: usize) -> usize {
        let offset = offset.min(self.len());
        let index = self.boundary_index(offset);
        let boundary = self.boundaries[index];
        let base = self.widths[index];
        if boundary == offset {
            return base;
        }
        let prefix: String = self
            .text
            .chars()
            .skip(boundary)
            .take(offset - boundary)
            .collect();
        base + cell_width(&prefix)
    }

    fn byte_offset(&self, char_offset: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_offset)
            .map(|(byte, _)| byte)
            .unwrap_or(self.text.len())
    }

    /// The text of one visual row, newline excluded.
    pub fn line_text(&self, index: usize) -> &str {
        let line = self.line_or_last(index);
        &self.text[self.byte_offset(line.start)..self.byte_offset(line.end)]
    }

    /// Display width of one visual row.
    pub fn line_width(&self, index: usize) -> usize {
        self.line_or_last(index).width
    }

    /// `getPositionFromOffset` (`:1429-1481`): the visual row containing
    /// `offset` and the display column inside it.
    ///
    /// One deliberate difference from legacy: an offset exactly at a *hard*
    /// wrap boundary belongs to the end of the earlier row, not the start of
    /// the next. Legacy's `offset < nextLine.startOffset` test maps it forward,
    /// which makes End on a wrapped row paint the caret on the following row
    /// and makes Up skip a row. Logical newlines keep legacy's answer because
    /// their next row starts one char later.
    pub fn position(&self, offset: usize) -> (usize, usize) {
        let offset = self.snap(offset);
        let mut line_index = self.lines.len() - 1;
        for (index, line) in self.lines.iter().enumerate() {
            let next_start = self
                .lines
                .get(index + 1)
                .map(|next| next.start)
                .unwrap_or(usize::MAX);
            let at_hard_wrap_end =
                offset == line.end && !line.ends_with_newline && index + 1 < self.lines.len();
            if offset >= line.start && (offset < next_start || at_hard_wrap_end) {
                line_index = index;
                break;
            }
        }
        let line = &self.lines[line_index];
        let column = self
            .width_at(offset.min(line.end))
            .saturating_sub(self.width_at(line.start));
        (line_index, column)
    }

    /// `getOffsetFromPosition` (`:1386-1422`): the char offset at display
    /// `column` on visual row `line`, clamped to that row.
    ///
    /// A row may begin or end inside a grapheme cluster, because the shared
    /// wrapper breaks per Unicode scalar. The walk below therefore starts at
    /// the row's own offset (not at the containing cluster's start) and clips
    /// every step to `line.end`, so a partial cluster still measures with the
    /// text the row actually paints.
    pub fn offset_at(&self, line: usize, column: usize) -> usize {
        let index = line.min(self.lines.len() - 1);
        let line = &self.lines[index];
        let mut offset = line.start;
        let mut width = 0usize;
        while offset < line.end {
            let next = self.boundaries[self.boundary_index(offset) + 1].min(line.end);
            let cluster_width = self.width_at(next).saturating_sub(self.width_at(offset));
            if width + cluster_width > column {
                return offset;
            }
            width += cluster_width;
            offset = next;
        }
        if column > width && line.ends_with_newline {
            // Past the end of a logical line: the next row's start is the
            // position after the newline (both for `\n` and for `\r\n`).
            return self
                .lines
                .get(index + 1)
                .map_or((line.end + 1).min(self.len()), |next| next.start);
        }
        line.end
    }

    /// `nextOffset` (`:1496-1501`): first grapheme boundary after `offset`,
    /// else the end of the text.
    pub fn next_offset(&self, offset: usize) -> usize {
        self.boundaries
            .iter()
            .copied()
            .find(|boundary| *boundary > offset)
            .unwrap_or_else(|| self.len())
    }

    /// `prevOffset` (`:1503-1510`): last grapheme boundary before `offset`,
    /// else 0.
    pub fn prev_offset(&self, offset: usize) -> usize {
        if offset == 0 {
            return 0;
        }
        self.boundaries
            .iter()
            .copied()
            .rev()
            .find(|boundary| *boundary < offset)
            .unwrap_or(0)
    }

    /// `snapToGraphemeBoundary` (`:1516-1529`): the start of the cluster
    /// containing `offset`, unchanged when already on a boundary.
    pub fn snap(&self, offset: usize) -> usize {
        if offset == 0 {
            return 0;
        }
        let offset = offset.min(self.len());
        self.boundaries[self.boundary_index(offset)]
    }
}

/// Wrap `text` with the tree's one wrapper and map the produced rows back onto
/// char offsets.
///
/// The wrapper is [`super::wrap::wrap`] — `wrapAnsi(text, columns, { trim:
/// false, hard: true })`, the same call [`super::markdown::wrap_styled`] makes
/// — which is what legacy's `measureWrappedText` (`Cursor.ts:1293-1297`) runs
/// before splitting on `\n`. It inserts a `\n` at every break and folds
/// `\r`/`\r\n` into one break; it never edits another character, so each output
/// row is exactly the next `row.chars().count()` characters of the source.
/// That identity is the mapping: no second wrapping implementation, and no
/// `indexOf` search (legacy's throws when a row cannot be found).
///
/// Newlines force a row; a trailing newline produces a trailing empty row,
/// which is what lets the caret sit on the blank line after `foo\n`.
fn wrap_lines(text: &str, characters: &[char], columns: usize) -> Vec<WrappedLine> {
    let wrapped = super::wrap::wrap(text, columns);
    let rows: Vec<&str> = wrapped.split('\n').collect();
    let mut lines = Vec::with_capacity(rows.len());
    let mut offset = 0usize;
    let mut logical_row = 0usize;
    let mut first_in_logical_row = true;
    for (index, row) in rows.iter().enumerate() {
        let start = offset;
        let end = (start + row.chars().count()).min(characters.len());
        let mut next = end;
        let mut ends_with_newline = false;
        if index + 1 < rows.len() {
            // A CRLF pair is one break, exactly as the wrapper treats it.
            if characters.get(next) == Some(&'\r') {
                next += 1;
                ends_with_newline = true;
            }
            if characters.get(next) == Some(&'\n') {
                next += 1;
                ends_with_newline = true;
            }
        }
        lines.push(WrappedLine {
            start,
            end,
            width: cell_width(row),
            logical_row,
            first_in_logical_row,
            ends_with_newline,
        });
        offset = next;
        logical_row += usize::from(ends_with_newline);
        first_in_logical_row = ends_with_newline;
    }
    lines
}

/// Wrap plain text into painted rows with the same break points as the prompt
/// and the styled transcript: [`super::wrap::wrap`], the call
/// [`super::markdown::wrap_styled`] makes.
///
/// This is the seam for the live band. `tty::wrap_band_text` is the remaining
/// caller that packs words by hand; swapping its body for this function moves
/// the band onto the shared cell model (tab zero columns, hard breaks per
/// scalar, word-wrap preference) without touching the erase accounting. The
/// band measures rows with `Span::width`, which charges a tab one column while
/// the wrapper charges it none, so a band caller must expand tabs before
/// painting (its current packer already does, at four spaces) — no row here is
/// wider than `columns` under the wrapper's own measure. `tty.rs` is outside
/// this lane's write set, so the swap is V1's wiring step; the `dead_code`
/// allowance marks the delivered-but-unapplied window until then.
///
/// Unlike the band's current packer this keeps leading and repeated spaces
/// (`trim: false`), because a row that the band prints must be the row the
/// wrapper measured; a caller that wants the band's space collapse trims the
/// row itself. Empty text yields one empty row (the wrapper's own split), so a
/// caller that paints nothing for an empty answer must guard before calling —
/// `wrap_band_text` returns no rows there today.
#[allow(dead_code)]
pub(crate) fn wrap_plain_rows(text: &str, columns: usize) -> Vec<String> {
    super::wrap::wrap(text, columns)
        .split('\n')
        .map(str::to_owned)
        .collect()
}

/// `Cursor` (`src/utils/Cursor.ts:151-1106`), reduced to the prompt's portable
/// motion set. Every moving method returns a cursor; offsets always land on a
/// grapheme boundary.
///
/// `preferred_column` is the one deliberate extension: legacy recomputes the
/// column from the actual caret on every `up()`/`down()`, so stepping into a
/// short line loses the column. The prompt keeps the requested column instead
/// (the "desired column" rule) and clears it on any horizontal move or edit.
#[derive(Clone, Copy, Debug)]
pub struct Cursor<'a> {
    measured: &'a MeasuredText,
    offset: usize,
    preferred_column: Option<usize>,
}

impl<'a> Cursor<'a> {
    pub fn new(measured: &'a MeasuredText, offset: usize) -> Self {
        Self {
            measured,
            offset: measured.snap(offset),
            preferred_column: None,
        }
    }

    pub fn offset(&self) -> usize {
        self.offset
    }

    pub fn preferred_column(&self) -> Option<usize> {
        self.preferred_column
    }

    /// Builder for the deliberate `preferred_column` extension documented on
    /// [`Cursor`] (the "desired column" rule, `src/utils/Cursor.ts:151-1106`
    /// has no counterpart). No production caller yet — the prompt mutates the
    /// column through its motion methods — but kept as the extension's entry
    /// point rather than removed as dead code.
    pub fn with_preferred_column(mut self, column: Option<usize>) -> Self {
        self.preferred_column = column;
        self
    }

    pub fn position(&self) -> (usize, usize) {
        self.measured.position(self.offset)
    }

    pub fn text(&self) -> &str {
        self.measured.text()
    }

    pub fn is_at_start(&self) -> bool {
        self.offset == 0
    }

    pub fn is_at_end(&self) -> bool {
        self.offset >= self.measured.len()
    }

    fn at(self, offset: usize) -> Self {
        Self {
            measured: self.measured,
            offset: self.measured.snap(offset),
            preferred_column: None,
        }
    }

    /// `left()` (`:301-309`).
    pub fn left(self) -> Self {
        if self.offset == 0 {
            return self;
        }
        self.at(self.measured.prev_offset(self.offset))
    }

    /// `right()` (`:311-319`).
    pub fn right(self) -> Self {
        if self.is_at_end() {
            return self;
        }
        self.at(self.measured.next_offset(self.offset))
    }

    fn characters(&self) -> Vec<char> {
        self.measured.text().chars().collect()
    }

    /// `prevWord()` (`:620-650`), via the measured UAX#29 word rules already
    /// living in [`super::word_breaks`].
    pub fn word_left(self) -> Self {
        if self.is_at_start() {
            return self;
        }
        let characters = self.characters();
        let target = super::word_breaks::prev_word(&characters, self.offset);
        if target == self.offset {
            return self;
        }
        self.at(target)
    }

    /// `nextWord()` (`:561-579`).
    pub fn word_right(self) -> Self {
        if self.is_at_end() {
            return self;
        }
        let characters = self.characters();
        let target = super::word_breaks::next_word(&characters, self.offset);
        if target == self.offset {
            return self;
        }
        self.at(target)
    }

    /// `up()` (`:353-375`) with the desired column retained across consecutive
    /// vertical moves. At the first visual row the cursor is unchanged.
    pub fn up(self) -> Self {
        let (line, column) = self.position();
        if line == 0 {
            return self;
        }
        self.vertical(line - 1, column)
    }

    /// `down()` (`:377-408`), same desired-column rule.
    pub fn down(self) -> Self {
        let (line, column) = self.position();
        if line + 1 >= self.measured.line_count() {
            return self;
        }
        self.vertical(line + 1, column)
    }

    fn vertical(self, line: usize, column: usize) -> Self {
        let desired = self.preferred_column.unwrap_or(column);
        let target_column = desired.min(self.measured.line_width(line));
        let offset = self.measured.offset_at(line, target_column);
        if offset == self.offset {
            return self;
        }
        Self {
            measured: self.measured,
            offset,
            preferred_column: Some(desired),
        }
    }

    /// `startOfLine()`/`endOfLine()` reduced to the visual row containing the
    /// caret.
    pub fn line_start(self) -> Self {
        let (line, _) = self.position();
        self.at(self.measured.line_or_last(line).start)
    }

    pub fn line_end(self) -> Self {
        let (line, _) = self.position();
        self.at(self.measured.line_or_last(line).end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clusters(text: &str) -> Vec<String> {
        let boundaries = grapheme_boundaries(text);
        let characters: Vec<char> = text.chars().collect();
        boundaries
            .windows(2)
            .map(|pair| characters[pair[0]..pair[1]].iter().collect())
            .collect()
    }

    #[test]
    fn combining_marks_stay_with_their_base() {
        assert_eq!(clusters("e\u{0301}x"), ["e\u{0301}", "x"]);
        // The two-mark Thai case: a base plus a spacing mark plus a combining
        // mark is one cluster.
        assert_eq!(clusters("ก\u{0E33}\u{0E48}"), ["ก\u{0E33}\u{0E48}"]);
    }

    #[test]
    fn crlf_is_one_cluster_and_lone_controls_break() {
        assert_eq!(clusters("a\r\nb"), ["a", "\r\n", "b"]);
        assert_eq!(clusters("a\tb"), ["a", "\t", "b"]);
    }

    #[test]
    fn emoji_zwj_and_skin_tone_sequences_are_single_clusters() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
        assert_eq!(clusters(&format!("a{family}b")), ["a", family, "b"]);
        let wave = "\u{1F44B}\u{1F3FD}";
        assert_eq!(clusters(wave), [wave]);
        // Two flags pair by regional indicator, a third starts a new cluster.
        assert_eq!(
            clusters("\u{1F1E8}\u{1F1F3}\u{1F1FA}\u{1F1F8}"),
            ["\u{1F1E8}\u{1F1F3}", "\u{1F1FA}\u{1F1F8}"]
        );
    }

    #[test]
    fn hangul_syllables_join_jamo_sequences() {
        // L + V + T forms one cluster; two precomposed syllables do not.
        assert_eq!(
            clusters("\u{1100}\u{1161}\u{11A8}"),
            ["\u{1100}\u{1161}\u{11A8}"]
        );
        assert_eq!(clusters("한글"), ["한", "글"]);
    }

    #[test]
    fn display_width_counts_cells_not_scalar_values() {
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width("日本語"), 6);
        assert_eq!(display_width("e\u{0301}"), 1);
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
        assert_eq!(display_width(family), 2);
        assert_eq!(display_width("\u{1F44B}\u{1F3FD}"), 2);
    }

    #[test]
    fn measured_text_normalises_nfc_for_the_legacy_constructor() {
        let measured = MeasuredText::new("e\u{0301}", 10);
        assert_eq!(measured.text(), "\u{00E9}");
        assert_eq!(measured.len(), 1);
        // The raw constructor keeps the offsets the TUI buffer uses.
        let raw = MeasuredText::without_normalization("e\u{0301}", 10);
        assert_eq!(raw.text(), "e\u{0301}");
        assert_eq!(raw.len(), 2);
    }

    #[test]
    fn wrapping_counts_cjk_as_two_columns() {
        let measured = MeasuredText::without_normalization("日本語", 4);
        assert_eq!(measured.line_count(), 2);
        assert_eq!(measured.line_text(0), "日本");
        assert_eq!(measured.line_text(1), "語");
        assert_eq!(measured.line_width(0), 4);
        assert_eq!(measured.line_width(1), 2);
    }

    fn rows(measured: &MeasuredText) -> Vec<String> {
        (0..measured.line_count())
            .map(|index| measured.line_text(index).to_owned())
            .collect()
    }

    #[test]
    fn wrapping_uses_the_shared_wrap_ansi_break_points() {
        // The rows are the shared wrapper's rows, joined back up: every
        // character survives (the wrapper only inserts `\n` and folds
        // `\r`/`\r\n` into one break) and every row fits the room. This is the
        // same call `markdown::wrap_styled` makes, so a prompt row and a
        // transcript row break at the same cell.
        for (text, columns) in [
            ("hello world foo", 10),
            ("abc def", 3),
            ("supercalifragilistic", 5),
            ("a\tb\tc", 4),
            ("日本語 テスト", 8),
            ("e\u{0301}e\u{0301}e", 2),
            ("a\r\nb\rc\nd", 80),
            ("one\n\nthree", 4),
            ("", 12),
        ] {
            let measured = MeasuredText::without_normalization(text, columns);
            let expected = crate::tty::wrap::wrap(text, columns);
            assert_eq!(
                rows(&measured).join("\n"),
                expected,
                "{text:?} at {columns} columns"
            );
            for index in 0..measured.line_count() {
                assert!(
                    measured.line_width(index) <= columns,
                    "row {index} of {text:?} is {} wide at {columns} columns",
                    measured.line_width(index)
                );
            }
        }
    }

    #[test]
    fn plain_rows_break_where_the_styled_transcript_breaks() {
        // The live band's seam: `wrap_plain_rows` must agree with the styled
        // transcript path, which is `wrap_styled` over one unstyled span.
        // `wrap_styled` trims trailing cells off every row (`ansi_to_rows`
        // calls `trim_end`), so the comparison applies the same trim.
        use ratatui::text::Span;
        for (text, columns) in [
            ("hello world foo", 10),
            ("abc def", 3),
            ("supercalifragilistic", 5),
            ("日本語 テスト", 8),
            ("a\tb\tc", 4),
            ("e\u{0301}e\u{0301}e", 2),
            ("a\r\nb\rc\nd", 80),
            ("one\n\nthree", 4),
        ] {
            let plain: Vec<String> = wrap_plain_rows(text, columns)
                .iter()
                .map(|row| row.trim_end().to_owned())
                .collect();
            let styled: Vec<String> =
                crate::tty::markdown::wrap_styled(&[Span::raw(text.to_owned())], columns)
                    .into_iter()
                    .map(|spans| {
                        spans
                            .iter()
                            .map(|span| span.content.as_ref())
                            .collect::<String>()
                    })
                    .collect();
            assert_eq!(plain, styled, "{text:?} at {columns} columns");
        }
    }

    #[test]
    fn wrapping_keeps_grapheme_clusters_whole_when_they_fit() {
        // Two clusters of width 2 in a 4-column row: the wrapper does not look
        // for a narrower break.
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
        let measured = MeasuredText::without_normalization(&format!("{family}{family}"), 4);
        assert_eq!(measured.line_count(), 1);
        assert_eq!(measured.line_text(0), format!("{family}{family}"));
        let measured = MeasuredText::without_normalization("e\u{0301}e\u{0301}", 2);
        assert_eq!(measured.line_count(), 1);
        assert_eq!(measured.line_text(0), "e\u{0301}e\u{0301}");
    }

    #[test]
    fn a_hard_break_splits_a_cluster_exactly_where_wrap_breaks_it() {
        // `hard: true` breaks per Unicode scalar, so a row can END inside the
        // `e` + U+0301 cluster (the pinned Bun rule in `tty::wrap`). The row
        // offsets and the caret maths must both survive that: the second row
        // starts on the combining mark, and column 0 on it lands on the `e`
        // that actually paints a cell.
        let measured = MeasuredText::without_normalization("e\u{0301}e\u{0301}e", 2);
        assert_eq!(rows(&measured), ["e\u{0301}e", "\u{0301}e"]);
        assert_eq!(measured.line(1).unwrap().start(), 3);
        assert_eq!(measured.line_width(0), 2);
        assert_eq!(measured.line_width(1), 1);
        assert_eq!(measured.position(4), (1, 0));
        assert_eq!(measured.offset_at(1, 0), 4);
        assert_eq!(measured.offset_at(1, 1), 5);
    }

    #[test]
    fn word_wrap_prefers_the_last_separator_like_wrap_ansi() {
        let measured = MeasuredText::without_normalization("hello world foo", 10);
        assert_eq!(rows(&measured), ["hello ", "world foo"]);
        // An offset exactly at a hard-wrap boundary stays on the earlier row
        // (the port's documented rule); the first character of the next row
        // is one past it.
        assert_eq!(measured.position(6), (0, 6));
        assert_eq!(measured.position(7), (1, 1));
        assert_eq!(measured.offset_at(1, 0), 6);
        assert!(!measured.line(1).unwrap().first_in_logical_row());
        assert_eq!(measured.line(0).unwrap().logical_row(), 0);
        assert_eq!(measured.offset_at(0, 99), 6);
    }

    #[test]
    fn crlf_and_lone_cr_are_one_break_with_real_char_offsets() {
        // `tty::normalize_pasted_text` rewrites CR to LF, but an external
        // editor's file (Ctrl-E) can reach `set_text` with CRLF, so the row
        // offsets must skip the whole pair and still let the caret sit after
        // it.
        let measured = MeasuredText::without_normalization("a\r\nb\rc", 80);
        assert_eq!(rows(&measured), ["a", "b", "c"]);
        assert_eq!(measured.line(1).unwrap().start(), 3);
        assert_eq!(measured.line(2).unwrap().start(), 5);
        assert_eq!(measured.position(3), (1, 0));
        assert_eq!(measured.position(5), (2, 0));
        assert_eq!(measured.offset_at(0, 99), 3);
        assert_eq!(measured.offset_at(1, 99), 5);
    }

    #[test]
    fn tabs_are_zero_columns_for_the_prompt_too() {
        // The shared wrapper keeps a tab verbatim and measures it as zero
        // columns (the Bun rule `tty::wrap` pins), so a prompt row can hold a
        // tab without it spending a cell budget.
        let measured = MeasuredText::without_normalization("a\tb", 1);
        assert_eq!(rows(&measured), ["a", "\tb"]);
        assert_eq!(measured.line_width(0), 1);
        assert_eq!(measured.line_width(1), 1);
        assert_eq!(measured.position(2), (1, 0));
    }

    #[test]
    fn newlines_force_rows_and_leave_a_trailing_blank() {
        let measured = MeasuredText::without_normalization("ab\ncd\n", 80);
        assert_eq!(measured.line_count(), 3);
        assert_eq!(measured.line_text(0), "ab");
        assert_eq!(measured.line_text(1), "cd");
        assert_eq!(measured.line_text(2), "");
        assert!(measured.line(0).unwrap().ends_with_newline());
        assert_eq!(measured.line(2).unwrap().start(), 6);
        assert!(measured.line(2).unwrap().first_in_logical_row());
    }

    #[test]
    fn position_and_offset_round_trip_across_a_wrap() {
        let measured = MeasuredText::without_normalization("abcdefgh", 4);
        assert_eq!(measured.position(0), (0, 0));
        // The hard-wrap boundary stays at the end of the earlier row.
        assert_eq!(measured.position(4), (0, 4));
        assert_eq!(measured.position(8), (1, 4));
        assert_eq!(measured.offset_at(0, 4), 4);
        assert_eq!(measured.offset_at(1, 0), 4);
        assert_eq!(measured.offset_at(1, 99), 8);
    }

    #[test]
    fn offset_at_uses_display_columns_for_cjk() {
        let measured = MeasuredText::without_normalization("日本\nabc", 80);
        assert_eq!(measured.position(2), (0, 4));
        // Column 3 is inside the second CJK glyph, so the caret snaps back to
        // its start (char 1); column 1 is inside the first, so it stays at 0.
        assert_eq!(measured.offset_at(0, 3), 1);
        assert_eq!(measured.offset_at(0, 1), 0);
        assert_eq!(measured.offset_at(1, 2), 5);
    }

    #[test]
    fn cursor_moves_by_grapheme_and_word() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
        let text = format!("a{family} b");
        let measured = MeasuredText::without_normalization(&text, 80);
        let end = measured.len();
        let cursor = Cursor::new(&measured, end);
        let cursor = cursor.left();
        assert_eq!(cursor.offset(), 9);
        let cursor = cursor.left();
        assert_eq!(cursor.offset(), 8);
        let cursor = cursor.left();
        assert_eq!(cursor.offset(), 1);
        let cursor = cursor.left();
        assert_eq!(cursor.offset(), 0);
        assert_eq!(cursor.left().offset(), 0);
        assert_eq!(cursor.right().offset(), measured.next_offset(0));
        // The emoji is not a word-like segment; the next word is `b` at 9.
        assert_eq!(cursor.word_right().offset(), 9);
        assert_eq!(Cursor::new(&measured, end).word_left().offset(), 9);
    }

    #[test]
    fn cursor_up_and_down_keep_the_desired_column() {
        let measured = MeasuredText::without_normalization("abcdef\nxy\nabcdef", 80);
        let mut cursor = Cursor::new(&measured, 6);
        assert_eq!(cursor.position(), (0, 6));
        cursor = cursor.down();
        assert_eq!(cursor.position(), (1, 2));
        assert_eq!(cursor.offset(), 9);
        // The short line clamps the caret, but the desired column is 6.
        cursor = cursor.down();
        assert_eq!(cursor.position(), (2, 6));
        assert_eq!(cursor.offset(), 16);
        assert_eq!(cursor.preferred_column(), Some(6));
        // A horizontal move forgets the column.
        assert_eq!(cursor.left().preferred_column(), None);
    }

    #[test]
    fn cursor_up_and_down_cross_a_soft_wrap() {
        let measured = MeasuredText::without_normalization("abcdefgh", 4);
        let cursor = Cursor::new(&measured, 8);
        assert_eq!(cursor.position(), (1, 4));
        assert_eq!(cursor.up().position(), (0, 4));
        assert_eq!(cursor.up().up().position(), (0, 4));
    }

    #[test]
    fn cursor_clamps_to_the_short_line_on_the_way_up() {
        let measured = MeasuredText::without_normalization("ab\nabcdef", 80);
        let cursor = Cursor::new(&measured, 8);
        let cursor = cursor.up();
        assert_eq!(cursor.position(), (0, 2));
        assert_eq!(cursor.offset(), 2);
    }

    #[test]
    fn snap_and_next_prev_offsets_respect_clusters() {
        let text = "e\u{0301}x";
        let measured = MeasuredText::without_normalization(text, 80);
        assert_eq!(measured.snap(1), 0);
        assert_eq!(measured.snap(2), 2);
        assert_eq!(measured.next_offset(0), 2);
        assert_eq!(measured.prev_offset(2), 0);
        assert_eq!(measured.prev_offset(0), 0);
    }
}
