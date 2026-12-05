//! `/logs` — the read-only diagnostic log pane.
//!
//! The process keeps two log surfaces that until this module had no UI at all:
//! [`crate::error_log`]'s in-memory ring (errors, MCP errors and MCP debug
//! lines, replayed into `error.log` and also what `--debug-to-stderr` prints)
//! and [`crate::diagnostics`]'s debug log file. Both were write-only from the
//! user's side: the only way to read them was to leave the TUI and open the
//! files. This module renders the ring as a filterable, scrollable pane and
//! names where the debug log lives.
//!
//! The pane is a *snapshot*: the host drains [`crate::error_log::in_memory_errors`]
//! when the command mounts, and `r` asks the host for a fresh snapshot through
//! [`LogPickerState::take_reload`]. That keeps the module free of process
//! globals, which is what makes it testable and what keeps a render pass from
//! acquiring the ring's lock.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use super::theme::Theme;

/// Rows the pane can hold. The ring is bounded (`MAX_ERROR_ENTRIES`), but a
/// pane sized for the whole ring would be megabytes of `Line`s; the pane keeps
/// the newest rows.
const MAX_ROWS: usize = 500;

/// Case-insensitive substring filter over the rendered row text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LogFilterQuery {
    text: String,
}

impl LogFilterQuery {
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn is_active(&self) -> bool {
        !self.text.is_empty()
    }

    fn push(&mut self, character: char) {
        if !character.is_control() {
            self.text.push(character);
        }
    }

    fn backspace(&mut self) {
        self.text.pop();
    }

    fn matches(&self, row: &str) -> bool {
        if self.text.is_empty() {
            return true;
        }
        row.to_lowercase().contains(&self.text.to_lowercase())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LogPickerKey {
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
    /// `/` starts or ends filter typing.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    Filter,
    Char(char),
    Backspace,
    /// `Esc` clears an active filter, then closes.
    Cancel,
    /// `r` asks the host for a fresh snapshot.
    Reload,
    /// Any other key: the pane swallows it rather than letting it fall through
    /// to the chat, which is what every other modal does.
    Other,
}

pub(crate) struct LogPickerState {
    rows: Vec<Line<'static>>,
    /// Row texts in the same order as `rows`; the filter and the copy action
    /// both walk these.
    texts: Vec<String>,
    /// Indices into `rows` that pass the filter.
    visible: Vec<usize>,
    focus: usize,
    filter: LogFilterQuery,
    /// A filter being typed (started by `/`).
    editing: bool,
    debug_log: Option<String>,
    /// Set by `r`; the host drains it, re-reads the ring and calls
    /// [`Self::reload`].
    reload_requested: bool,
}

impl LogPickerState {
    /// Prepare the pane from the entries the host hands over.
    pub(crate) fn open(
        entries: &[crate::error_log::ErrorLogEntry],
        debug_log: Option<String>,
    ) -> Self {
        let mut state = Self {
            rows: Vec::new(),
            texts: Vec::new(),
            visible: Vec::new(),
            focus: 0,
            filter: LogFilterQuery::default(),
            editing: false,
            debug_log,
            reload_requested: false,
        };
        state.load(entries);
        state
    }

    fn load(&mut self, entries: &[crate::error_log::ErrorLogEntry]) {
        let (rows, texts) = build_rows(entries);
        self.rows = rows;
        self.texts = texts;
        self.refresh();
        // Opening lands on the newest row, which is the bottom of the list.
        self.focus = self.visible.len().saturating_sub(1);
    }

    /// Re-read the ring after the host drained a fresh snapshot.
    pub(crate) fn reload(&mut self, entries: &[crate::error_log::ErrorLogEntry]) {
        let kept = self.focus;
        let (rows, texts) = build_rows(entries);
        self.rows = rows;
        self.texts = texts;
        self.focus = kept;
        self.refresh();
    }

    /// `true` once, after `r`. The host re-reads the ring and calls
    /// [`Self::reload`].
    pub(crate) fn take_reload(&mut self) -> bool {
        std::mem::replace(&mut self.reload_requested, false)
    }

    fn refresh(&mut self) {
        self.visible = self
            .texts
            .iter()
            .enumerate()
            .filter(|(_, text)| self.filter.matches(text))
            .map(|(index, _)| index)
            .collect();
        let last = self.visible.len().saturating_sub(1);
        self.focus = self.focus.min(last);
    }

    pub(crate) fn filter_active(&self) -> bool {
        self.editing || self.filter.is_active()
    }

    /// One keystroke. Returns `true` when the pane wants to be closed.
    pub(crate) fn handle(&mut self, key: LogPickerKey) -> bool {
        if self.editing {
            match key {
                LogPickerKey::Char(character) => {
                    self.filter.push(character);
                    self.refresh();
                    self.focus = self.visible.len().saturating_sub(1);
                }
                LogPickerKey::Backspace => {
                    self.filter.backspace();
                    self.refresh();
                    self.focus = self.visible.len().saturating_sub(1);
                }
                LogPickerKey::Filter => self.editing = false,
                LogPickerKey::Cancel => {
                    if self.filter.is_active() {
                        self.filter = LogFilterQuery::default();
                        self.refresh();
                        self.focus = self.visible.len().saturating_sub(1);
                    } else {
                        return true;
                    }
                    self.editing = false;
                }
                _ => {}
            }
            return false;
        }
        let last = self.visible.len().saturating_sub(1);
        match key {
            LogPickerKey::Up => self.focus = self.focus.saturating_sub(1),
            LogPickerKey::Down => self.focus = (self.focus + 1).min(last),
            LogPickerKey::PageUp => self.focus = self.focus.saturating_sub(10),
            LogPickerKey::PageDown => self.focus = (self.focus + 10).min(last),
            LogPickerKey::Top => self.focus = 0,
            LogPickerKey::Bottom => self.focus = last,
            LogPickerKey::Filter => self.editing = true,
            LogPickerKey::Reload => self.reload_requested = true,
            LogPickerKey::Char('r' | 'R') => self.reload_requested = true,
            LogPickerKey::Cancel => return true,
            LogPickerKey::Char(_) | LogPickerKey::Backspace | LogPickerKey::Other => {}
        }
        false
    }

    /// The row under the cursor as plain text, for copy and for the footer.
    /// The row under the cursor as plain text, for copy and for the footer.
    /// `focus` is an ordinal into `visible`, so it must be translated twice:
    /// ordinal → row index → row text.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub(crate) fn focused_text(&self) -> Option<&str> {
        let row = *self.visible.get(self.focus)?;
        self.texts.get(row).map(String::as_str)
    }

    /// The rows the pane would paint, already windowed to `height - chrome`.
    /// `render` paints these; tests read them.
    pub(crate) fn visible_window(&self, height: usize) -> std::ops::Range<usize> {
        let body = height.saturating_sub(CHROME_ROWS).max(1);
        let start = window_start(self.visible.len(), self.focus, body);
        start..(start + body).min(self.visible.len())
    }

    pub(crate) fn render(&self, width: u16, height: usize, theme: &Theme) -> Vec<Line<'static>> {
        let dim = || theme.style("dim").unwrap_or_default();
        let mut lines = Vec::new();
        lines.push(self.header(theme));
        if self.rows.is_empty() {
            lines.push(Line::from(Span::styled(
                "No log entries in this session.",
                dim(),
            )));
            lines.push(Line::from(Span::styled(
                format!(
                    "The pane watches the error ring; it fills as errors, MCP errors and MCP debug lines arrive."
                ),
                dim(),
            )));
        } else if self.visible.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("No entry matches \"{}\".", self.filter.text()),
                dim(),
            )));
        } else if self.filter_active() {
            // The body keeps the writer's screen below the filter bar.
        }
        let window = self.visible_window(height);
        for index in self
            .visible
            .iter()
            .copied()
            .skip(window.start)
            .take(window.len())
        {
            let mut row = self.rows[index].clone();
            if index == self.visible[self.focus] {
                let style = theme.style("selection").unwrap_or_default();
                row = Line::from(
                    row.spans
                        .into_iter()
                        .map(|span| Span::styled(span.content, style))
                        .collect::<Vec<_>>(),
                );
            }
            lines.push(row);
        }
        if let Some(path) = &self.debug_log {
            lines.push(Line::from(Span::styled(
                format!("Debug log: {path}"),
                dim(),
            )));
        }
        fit(lines, width as usize, height)
    }

    fn header(&self, theme: &Theme) -> Line<'static> {
        let dim = theme.style("dim").unwrap_or_default();
        if self.filter_active() {
            let cursor = if self.editing { "▏" } else { "" };
            return Line::from(vec![
                Span::styled("filter: ", dim),
                Span::styled(
                    format!("{}{cursor}", self.filter.text()),
                    theme.style("interactive").unwrap_or_default(),
                ),
                Span::styled(
                    format!("  {}/{}", self.visible.len(), self.texts.len()),
                    dim,
                ),
            ]);
        }
        Line::from(vec![
            Span::styled(
                format!("{} entries", self.texts.len()),
                theme.style("interactive").unwrap_or_default(),
            ),
            Span::styled(
                "   ↑↓ scroll   PgUp/PgDn   g/G   / filter   r reload   Esc close",
                dim,
            ),
        ])
    }
}

/// Rows above the scrolling body: the header/help line. The debug-log path is
/// printed *after* the body rather than counted here, so it is clipped by
/// [`fit`] on a short terminal instead of starving the body.
const CHROME_ROWS: usize = 1;

/// Keep the caret inside the viewport: the first row to paint so that
/// `caret_row` is in `0..body`.
fn window_start(total_rows: usize, caret_row: usize, body: usize) -> usize {
    if body == 0 || total_rows <= body {
        return 0;
    }
    let caret_row = caret_row.min(total_rows - 1);
    if caret_row < body {
        0
    } else {
        (caret_row + 1).saturating_sub(body)
    }
}

/// Trim each line to `width` cells and pad the list to `height` rows, so the
/// pane never overruns the box the modal shell gave it.
fn fit(lines: Vec<Line<'static>>, width: usize, height: usize) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::with_capacity(height);
    for line in lines.into_iter().take(height) {
        if line.width() <= width {
            out.push(line);
        } else {
            // Width-measured, not char-counted: a CJK/emoji row cut by
            // `.chars().take(width)` occupied up to twice the pane and made
            // the modal taller than the height `fit` promises the shell.
            out.push(Line::from(super::truncate_to_width(
                &line.to_string(),
                width,
            )));
        }
    }
    while out.len() < height {
        out.push(Line::default());
    }
    out
}

/// `Widget` bridge so the modal shell can paint this with the same
/// `render_area` helper every other dialog uses.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) struct LogTextView<'a> {
    pub(crate) lines: &'a [Line<'static>],
}

impl Widget for LogTextView<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        use ratatui::widgets::Paragraph;
        Paragraph::new(self.lines.to_vec()).render(area, buffer);
    }
}

/// `<timestamp>\t<error text>`, in ring order (oldest first — that is the
/// order [`crate::error_log::in_memory_errors`] returns and the order the pane
/// scrolls): `visible` is then an ascending index list and `focus == len - 1`
/// is the newest row. The ring stores one string per entry; MCP rows already
/// carry their server prefix.
fn build_rows(entries: &[crate::error_log::ErrorLogEntry]) -> (Vec<Line<'static>>, Vec<String>) {
    let mut rows = Vec::new();
    let mut texts = Vec::new();
    let start = entries.len().saturating_sub(MAX_ROWS);
    for entry in &entries[start..] {
        let text = format!("{}\t{}", entry.timestamp, entry.error);
        rows.push(Line::from(text.clone()));
        texts.push(text);
    }
    (rows, texts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error_log::ErrorLogEntry;

    fn entry(error: &str) -> ErrorLogEntry {
        // `for_display(error, timestamp)` — the argument order here used to be
        // reversed, which put the row text in the timestamp column and made the
        // ordering assertions compare the wrong field.
        ErrorLogEntry::for_display(error, "12:00:00")
    }

    #[test]
    fn opens_on_the_newest_entry_and_filters_case_insensitively() {
        let entries = [entry("alpha"), entry("Beta"), entry("gamma")];
        let mut state = LogPickerState::open(&entries, None);
        assert_eq!(state.focused_text().unwrap(), "12:00:00\tgamma");
        assert!(!state.handle(LogPickerKey::Filter));
        for character in "beta".chars() {
            state.handle(LogPickerKey::Char(character));
        }
        assert_eq!(state.visible.len(), 1);
        assert_eq!(state.focused_text().unwrap(), "12:00:00\tBeta");
        assert!(!state.handle(LogPickerKey::Cancel));
        assert!(!state.filter.is_active());
        assert!(state.handle(LogPickerKey::Cancel));
    }

    #[test]
    fn an_empty_ring_renders_a_placeholder_with_the_debug_log_path() {
        let state = LogPickerState::open(&[], Some("C:/x/debug.log".into()));
        let lines = state.render(80, 8, &Theme::default());
        assert_eq!(lines.len(), 8);
        let text = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("No log entries"), "{text}");
        assert!(text.contains("C:/x/debug.log"), "{text}");
    }

    #[test]
    fn the_viewport_follows_the_caret_and_reload_is_a_one_shot_request() {
        let entries: Vec<_> = (0..40).map(|i| entry(&format!("row {i}"))).collect();
        let mut state = LogPickerState::open(&entries, None);
        // Opens at the bottom, on the newest row.
        assert_eq!(state.focused_text().unwrap(), "12:00:00\trow 39");
        state.handle(LogPickerKey::Top);
        assert_eq!(state.focused_text().unwrap(), "12:00:00\trow 0");
        assert_eq!(state.visible_window(5), 0..4);
        for _ in 0..20 {
            state.handle(LogPickerKey::Down);
        }
        let window = state.visible_window(5);
        assert!(window.contains(&20), "{window:?}");
        assert!(!state.take_reload());
        state.handle(LogPickerKey::Reload);
        assert!(state.take_reload());
        assert!(!state.take_reload());
    }

    #[test]
    fn wide_glyph_rows_are_clipped_by_display_cells_not_characters() {
        let entries = [entry("测试错误🚀测试错误🚀测试错误🚀")];
        let state = LogPickerState::open(&entries, None);
        for width in [1u16, 4, 8, 12, 20] {
            let lines = state.render(width, 6, &Theme::default());
            assert!(
                lines.iter().all(|line| line.width() <= usize::from(width)),
                "{width}: {lines:?}"
            );
            // `fit` promises the modal shell exactly `height` rows; a wide
            // glyph counted by chars would have reflowed a row and broken it.
            assert_eq!(lines.len(), 6);
        }
    }

    #[test]
    fn a_filter_with_no_match_says_so_instead_of_painting_a_blank_body() {
        let entries = [entry("alpha")];
        let mut state = LogPickerState::open(&entries, None);
        state.handle(LogPickerKey::Filter);
        for character in "zzz".chars() {
            state.handle(LogPickerKey::Char(character));
        }
        let text = state
            .render(60, 6, &Theme::default())
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("No entry matches \"zzz\""), "{text}");
    }
}
