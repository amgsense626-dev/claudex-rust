//! Global Search dialog core (`src/components/GlobalSearchDialog.tsx`).
//!
//! The legacy QUICK_SEARCH surface is feature-gated off on the upstream build,
//! but this module pins the pure behavior the proposed dialog uses: bounded
//! workspace text search, ripgrep output parsing, client-side narrowing,
//! match-label and empty-state strings, the `FuzzyPicker` frame
//! (`direction='up'`, preview on the right at 140 columns, `selectAction`
//! "open in editor", `onTab`/`onShiftTab` mention/insert-path), and the
//! Enter-into-external-editor outcome (`openFileInExternalEditor`).
//!
//! `search_workspace` walks the tree itself (this port never spawns `rg`), so
//! [`parse_ripgrep_line`] — legacy's `parseRipgrepLine`, which only the
//! streaming path calls — is retained with its legacy anchor but has no
//! caller here. Its doc records why, and when to delete it.
//!
//! The dialog is mountable: [`GlobalSearchState`] owns the query, results,
//! focus, and preview slot; the host supplies the key events
//! ([`SearchKey`]), the workspace root ([`GlobalSearchState::run_search`],
//! [`GlobalSearchState::sync_preview`]), and the `openFileInExternalEditor`
//! spawn ([`SearchOutcome::Open`]). See `LANE-REPORT`/the mount note in
//! `tty.rs` for the wiring: `app:globalSearch` (`ctrl+shift+f`,
//! `defaultBindings.ts:54`) -> `InputEvent` -> [`SearchKey`] -> render.

use std::collections::HashSet;
use std::path::Path;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};

use super::theme;

pub const VISIBLE_RESULTS: usize = 12;
pub const MAX_MATCHES_PER_FILE: usize = 10;
pub const MAX_TOTAL_MATCHES: usize = 500;
pub const PREVIEW_CONTEXT_LINES: usize = 4;

/// `FuzzyPicker.tsx:66,67` — the picker's chrome budget (rows) and floor.
pub const CHROME_ROWS: usize = 10;
pub const MIN_VISIBLE: usize = 2;

/// `GlobalSearchDialog.tsx:31` — the `FuzzyPicker` title.
pub const TITLE: &str = "Global Search";
/// `FuzzyPicker.tsx` default placeholder and `GlobalSearchDialog.tsx`'s
/// explicit `placeholder={"Type to search…"}` — the same string.
pub const PLACEHOLDER: &str = "Type to search\u{2026}";
/// `GlobalSearchDialog.tsx`: `selectAction="open in editor"`.
pub const SELECT_ACTION: &str = "open in editor";
/// `FuzzyPicker.tsx:23-26` — `onTab`/`onShiftTab` hint labels.
pub const TAB_ACTION: &str = "mention";
pub const SHIFT_TAB_ACTION: &str = "insert path";

/// Legacy `Match` (`GlobalSearchDialog.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub file: String,
    pub line: u64,
    pub text: String,
}

impl Match {
    pub fn key(&self) -> String {
        format!("{}:{}", self.file, self.line)
    }
}

/// Parse one `rg -n --no-heading` line: `path:line:text`.
///
/// The legacy regex is `^(.*?):(\d+):(.*)$`, which captures up to the first
/// `:<digits>:` — the form Windows drive paths (`C:\...`) require.
///
/// Retained on purpose, not dead by oversight: this is the port of legacy
/// `parseRipgrepLine` (`src/components/GlobalSearchDialog.tsx:331`, marked
/// there `@internal exported for testing`), whose only caller is the streaming
/// `ripGrepStream` callback `_temp4` (`:274`, `rg` argv at `:268`). This port
/// does not spawn `rg` — [`search_workspace`]'s `walk`/`scan_file` build
/// [`Match`] values directly — so there is no second implementation to
/// converge with, and nothing to call it. Kept because the rule it encodes (a
/// colon that is not `:<digits>:` stays part of the path) is real, is not
/// implemented anywhere else in the crate, and is pinned only by its own test
/// `parses_ripgrep_lines_including_drive_paths` plus the round-trip test
/// `parsed_ripgrep_lines_round_trip_workspace_hits`, which keeps this parser's
/// accepted format identical to what the walker emits. Delete only together
/// with the streaming path's reinstatement note in [`GlobalSearchState::run_search`].
#[allow(dead_code)]
pub fn parse_ripgrep_line(line: &str) -> Option<Match> {
    let bytes = line.as_bytes();
    let mut colon = None;
    for i in 0..bytes.len() {
        if bytes[i] == b':' {
            // Find first colon whose remainder starts with digits then colon.
            let mut j = i + 1;
            let mut saw_digit = false;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
                saw_digit = true;
            }
            if saw_digit && j < bytes.len() && bytes[j] == b':' {
                colon = Some((i, j));
                break;
            }
            // A colon not forming `:digits:` is part of the path candidate;
            // keep scanning for a later `:<digits>:` (e.g. `C:\a:b:12:text`).
        }
    }
    let (c1, c2) = colon?;
    let file = &line[..c1];
    if file.is_empty() {
        return None;
    }
    let line_num: u64 = line[c1 + 1..c2].parse().ok()?;
    let text = &line[c2 + 1..];
    Some(Match {
        file: file.to_owned(),
        line: line_num,
        text: text.to_owned(),
    })
}

/// `matchesForQuery` client-side narrowing (`GlobalSearchDialog.tsx`):
/// case-insensitive substring over `m.text`, order-preserving.
pub fn narrow_matches(previous: &[Match], query: &str) -> Vec<Match> {
    let lowered = query.to_lowercase();
    if lowered.is_empty() {
        return previous.to_vec();
    }
    previous
        .iter()
        .filter(|m| m.text.to_lowercase().contains(&lowered))
        .cloned()
        .collect()
}

/// Append `incoming` to `previous`, deduped by `file:line`, capped at
/// [`MAX_TOTAL_MATCHES`] (`_temp4`).
pub fn append_matches(previous: &[Match], incoming: &[Match]) -> (Vec<Match>, bool) {
    let mut seen: HashSet<String> = previous.iter().map(Match::key).collect();
    let fresh: Vec<Match> = incoming
        .iter()
        .filter(|m| seen.insert(m.key()))
        .cloned()
        .collect();
    if fresh.is_empty() {
        return (previous.to_vec(), false);
    }
    let mut next = previous.to_vec();
    next.extend(fresh);
    let truncated = next.len() > MAX_TOTAL_MATCHES;
    if truncated {
        next.truncate(MAX_TOTAL_MATCHES);
    }
    (next, truncated)
}

/// The `matchLabel` string (`GlobalSearchDialog.tsx`).
pub fn match_label(count: usize, truncated: bool, searching: bool) -> String {
    if count == 0 {
        return " ".to_owned();
    }
    let mut s = format!("{count}{} matches", if truncated { "+" } else { "" });
    if searching {
        s.push('\u{2026}');
    }
    s
}

/// The picker empty message (`t12`).
pub fn empty_message(searching: bool, query: &str) -> String {
    if searching {
        "Searching\u{2026}".to_owned()
    } else if !query.is_empty() {
        "No matches".to_owned()
    } else {
        "Type to search\u{2026}".to_owned()
    }
}

/// Insert text: `mention ? \`@${file}#L${line} \` : \`${file}:${line} \``.
pub fn insert_text(m: &Match, mention: bool) -> String {
    if mention {
        format!("@{}#L{} ", m.file, m.line)
    } else {
        format!("{}:{} ", m.file, m.line)
    }
}

/// `insertWithSpacing` (`PromptInput.tsx`): prepend a space unless the char
/// before the cursor is whitespace.
pub fn insert_with_spacing(text: &str, cursor_char: Option<char>) -> String {
    match cursor_char {
        Some(c) if c.is_whitespace() => text.to_owned(),
        _ => format!(" {text}"),
    }
}

/// Visible result count: `min(12, max(4, rows - 14))`.
pub fn visible_results(rows: u16) -> usize {
    VISIBLE_RESULTS.min((rows as usize).saturating_sub(14).max(4))
}

/// `FuzzyPicker.tsx:100` caps the caller's `visibleCount` so the picker never
/// exceeds the terminal height: `max(MIN_VISIBLE, min(requested, rows -
/// CHROME_ROWS - (matchLabel ? 1 : 0)))`.
pub fn capped_visible_results(rows: u16, has_match_label: bool) -> usize {
    let chrome = CHROME_ROWS + usize::from(has_match_label);
    let available = (rows as usize).saturating_sub(chrome);
    MIN_VISIBLE.max(visible_results(rows).min(available))
}

/// `FuzzyPicker.tsx:169` — the first visible index:
/// `clamp(focused - visible + 1, 0, len - visible)`.
pub fn window_start(focused: Option<usize>, len: usize, visible: usize) -> usize {
    let visible = visible.max(1);
    let raw = focused
        .map(|index| index.saturating_sub(visible - 1))
        .unwrap_or(0);
    raw.min(len.saturating_sub(visible))
}

/// `readFileInRange`'s content for a match, or [`PREVIEW_UNAVAILABLE`] when the
/// read fails or the file looks binary (legacy's `catch` arm).
fn read_preview(root: &Path, matched: &Match) -> Vec<String> {
    let Ok(bytes) = std::fs::read(root.join(&matched.file)) else {
        return vec![PREVIEW_UNAVAILABLE.to_owned()];
    };
    if bytes.iter().take(8192).any(|byte| *byte == 0) {
        return vec![PREVIEW_UNAVAILABLE.to_owned()];
    }
    let text = String::from_utf8_lossy(&bytes);
    let content: Vec<String> = text.lines().map(str::to_owned).collect();
    preview_lines(&content, matched.line)
}

/// Preview is on the right when `columns >= 140`.
pub fn preview_on_right(columns: u16) -> bool {
    columns >= 140
}

/// Bounded case-insensitive literal search over the workspace.
///
/// Same caps as legacy: per-file matches are capped at
/// [`MAX_MATCHES_PER_FILE`], the merged list at [`MAX_TOTAL_MATCHES`]
/// (`truncated` is set exactly when the merge hits the cap).
/// Skips the directories [`file_suggestions`] skips, files > 1 MiB, and
/// binary content (best-effort NUL detection on the first 8 KiB).
/// Returns matches relative to `root` with `/` separators, text trimmed of
/// trailing `\r`, mirroring rg's line output choice.
pub fn search_workspace(root: &Path, query: &str) -> (Vec<Match>, bool) {
    if query.trim().is_empty() {
        return (Vec::new(), false);
    }
    let needle = query.to_lowercase();
    let mut out = Vec::new();
    let mut truncated = false;
    let mut visited = 0usize;
    walk(root, "", 0, &needle, &mut visited, &mut out, &mut truncated);
    (out, truncated)
}

const MAX_DEPTH: usize = 8;
const MAX_VISITED: usize = 20_000;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const SKIPPED_DIRECTORIES: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "__pycache__",
    "dist",
    "build",
];

fn walk(
    root: &Path,
    prefix: &str,
    depth: usize,
    needle: &str,
    visited: &mut usize,
    out: &mut Vec<Match>,
    truncated: &mut bool,
) {
    if depth > MAX_DEPTH || *visited >= MAX_VISITED || *truncated {
        return;
    }
    let directory = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(prefix)
    };
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if *visited >= MAX_VISITED || *truncated {
            return;
        }
        *visited += 1;
        let name = entry.file_name().to_string_lossy().into_owned();
        if SKIPPED_DIRECTORIES.contains(&name.as_str()) {
            continue;
        }
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            walk(root, &rel, depth + 1, needle, visited, out, truncated);
        } else if ft.is_file() {
            scan_file(&entry.path(), &rel, needle, out, truncated);
        }
    }
}

fn scan_file(path: &Path, rel: &str, needle: &str, out: &mut Vec<Match>, truncated: &mut bool) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() > MAX_FILE_BYTES {
        return;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return;
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut per_file = 0usize;
    for (i, raw) in text.lines().enumerate() {
        if raw.to_lowercase().contains(needle) {
            per_file += 1;
            if per_file > MAX_MATCHES_PER_FILE {
                break;
            }
            out.push(Match {
                file: rel.to_owned(),
                line: (i + 1) as u64,
                text: raw.to_owned(),
            });
            if out.len() >= MAX_TOTAL_MATCHES {
                out.truncate(MAX_TOTAL_MATCHES);
                *truncated = true;
                return;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Interactive dialog state (`GlobalSearchDialog.tsx` + `FuzzyPicker.tsx`)
// ---------------------------------------------------------------------------

/// Which face the dialog was opened from. Legacy mounts the same
/// `GlobalSearchDialog` for both (`PromptInput.tsx:1698-1715` —
/// `showGlobalSearch` for `app:globalSearch`); the two `QUICK_SEARCH`
/// bindings only differ in idle context, and this port models only the
/// `app:globalSearch` (`ctrl+shift+f`) face.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GlobalSearchOrigin {
    #[default]
    Hotkey,
}

/// What a keypress does to the dialog. Mirrors the `FuzzyPicker` keys
/// (`handleKeyDown`): arrows step the focus, Enter selects, Tab/Shift+Tab
/// are `onTab`/`onShiftTab`, and the search box itself is text input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchInput {
    Next,
    Previous,
    Accept,
    Cancel,
    Mention,
    InsertPath,
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    Ignore,
}

/// What the dialog hands back after an input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchOutcome {
    /// Re-render with the same committed state.
    Redraw,
    /// The `onCancel` arm ran (`Esc` / `ctrl+c` / `ctrl+d` / `onExit`):
    /// the dialog closes without any insertion.
    Cancel,
    /// `handleOpen` (`onSelect`): `openFileInExternalEditor` +
    /// `onDone`. Carries the focused match; the caller owns the spawn.
    Open(Match),
    /// `handleInsert` (`onTab` mention / `onShiftTab` path): the text to
    /// insert into the prompt is already built with `insert_text` — the
    /// caller adds spacing via [`insert_with_spacing`] and closes.
    Insert(String),
    /// A real interaction (typing/backspace) that the host must re-run the
    /// search for. Carries the new query; results are NOT yet refreshed.
    QueryChanged(String),
}

/// `useSearchInput`'s caret motion (`left` / `right` / `home` / `end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorMove {
    Left,
    Right,
    Home,
    End,
}

/// One terminal key, in terms of the picker's behavior.
///
/// The host translates its own key events onto this: `KeyCode::Char(c)` ->
/// [`SearchKey::Char`], `KeyCode::Backspace` -> [`SearchKey::Backspace`],
/// `KeyCode::Delete` -> [`SearchKey::Delete`], `KeyCode::Left`/`Right` ->
/// [`SearchKey::Left`]/[`SearchKey::Right`], `KeyCode::Home`/`End` ->
/// [`SearchKey::Home`]/[`SearchKey::End`], `KeyCode::Up`/`Down` ->
/// [`SearchKey::Up`]/[`SearchKey::Down`] (`ctrl+p`/`ctrl+n` alias them,
/// `FuzzyPicker.tsx:124-135`), `KeyCode::Enter` -> [`SearchKey::Enter`],
/// `KeyCode::Tab` -> [`SearchKey::Tab`], `KeyCode::BackTab` ->
/// [`SearchKey::BackTab`], and `KeyCode::Esc` / `ctrl+c` / `ctrl+d` ->
/// [`SearchKey::Escape`] (all three run `onCancel`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKey {
    Char(char),
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Up,
    Down,
    Enter,
    Tab,
    BackTab,
    Escape,
}

/// The focused match's preview lines (`readFileInRange` in legacy:
/// `PREVIEW_CONTEXT_LINES * 2 + 1` lines starting at
/// `max(0, line - PREVIEW_CONTEXT_LINES - 1)`, 0-based).
pub fn preview_lines(content: &[String], match_line: u64) -> Vec<String> {
    let start = (match_line as usize).saturating_sub(PREVIEW_CONTEXT_LINES + 1);
    content
        .iter()
        .skip(start)
        .take(PREVIEW_CONTEXT_LINES * 2 + 1)
        .cloned()
        .collect()
}

/// The `readFileInRange` failure arm in legacy: the preview pane shows this
/// literal instead of file content.
pub const PREVIEW_UNAVAILABLE: &str = "(preview unavailable)";

/// Width helper: `Span::width`, as [`crate::tty::truncate_to_width`] does.
fn span_width(text: &str) -> usize {
    Span::raw(text).width()
}

/// `truncateStartToWidth` (`truncate.ts:82`): keep the tail, prefix `…`.
///
/// Iterated by grapheme cluster, not scalar. A path or filename ending in a
/// ZWJ family emoji split across scalars leaves a dangling joiner in the tail
/// and measures wider than the budget, so the very truncation meant to fit the
/// pane overran it.
fn truncate_start_to_width(text: &str, max_width: usize) -> String {
    if span_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width <= 1 {
        return "\u{2026}".to_owned();
    }
    let span = Span::raw(text);
    let glyphs: Vec<_> = span.styled_graphemes(Style::default()).collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut width = 0usize;
    for glyph in glyphs.iter().rev() {
        let glyph_width = span_width(glyph.symbol);
        if width + glyph_width > max_width - 1 {
            break;
        }
        kept.push(glyph.symbol);
        width += glyph_width;
    }
    let tail: String = kept.into_iter().rev().collect();
    format!("\u{2026}{tail}")
}

/// `truncateToWidthNoEllipsis` (`truncate.ts:108`): a prefix that fits, no `…`.
fn truncate_to_width_no_ellipsis(text: &str, max_width: usize) -> String {
    if span_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    let mut kept = String::new();
    let mut width = 0usize;
    // Cluster-wise for the same reason as `truncate_start_to_width`: never
    // split a ZWJ/VS sequence and never exceed the measured budget.
    for glyph in Span::raw(text).styled_graphemes(Style::default()) {
        let glyph_width = span_width(glyph.symbol);
        if width + glyph_width > max_width {
            break;
        }
        kept.push_str(glyph.symbol);
        width += glyph_width;
    }
    kept
}

/// `truncatePathMiddle` (`truncate.ts:16`): a long path keeps its filename and
/// as much of the directory head as fits — `directory + "…" + "/filename"`.
///
/// Measured against bun (`truncate.ts` transcribed verbatim, width = char
/// count for the ASCII fixtures):
///
/// | path | max | legacy |
/// |---|---|---|
/// | `src/very/long/path/to/file.txt` | 10 | `…/file.txt` |
/// | `a.rs` | 20 | `a.rs` |
/// | `src/components/deeply/nested/folder/MyComponent.tsx` | 30 | `src/component…/MyComponent.tsx` |
///
/// The first row takes the `truncateStartToWidth` arm rather than the directory
/// arm: the filename (`/file.txt`, width 9) is already `>= max_width - 1` (9).
/// The third row is the directory arm proper.
pub fn truncate_path_middle(path: &str, max_width: usize) -> String {
    if span_width(path) <= max_width {
        return path.to_owned();
    }
    if max_width == 0 {
        return "\u{2026}".to_owned();
    }
    if max_width < 5 {
        return truncate_start_to_width(path, max_width);
    }
    // `search_workspace` reports host-native paths. On Windows they use `\`,
    // and matching only `/` treated the whole path as a filename, so the
    // middle-truncation arm never ran and the directory context the tail is
    // supposed to keep was silently dropped.
    // Host-native separator only: on Unix a backslash is a legal filename byte,
    // so splitting on it would misread `a\b.rs` as a path suffix.
    let last_slash = if cfg!(windows) {
        path.rfind(['/', '\\'])
    } else {
        path.rfind('/')
    };
    let (directory, filename) = match last_slash {
        Some(index) => (&path[..index], &path[index..]),
        None => ("", path),
    };
    let filename_width = span_width(filename);
    if filename_width >= max_width - 1 {
        return truncate_start_to_width(path, max_width);
    }
    let available_for_dir = max_width - 1 - filename_width;
    if available_for_dir == 0 {
        return truncate_start_to_width(filename, max_width);
    }
    let truncated_dir = truncate_to_width_no_ellipsis(directory, available_for_dir);
    format!("{truncated_dir}\u{2026}{filename}")
}

/// `highlightMatch` (`highlightMatch.tsx`): every case-insensitive occurrence
/// of `query` in `text` becomes inverse video. Split into `(text, inverse)`
/// spans so tests can assert the segmentation without a terminal.
pub fn highlight_spans(text: &str, query: &str) -> Vec<(String, bool)> {
    if query.is_empty() {
        return vec![(text.to_owned(), false)];
    }
    let lowered_text = text.to_lowercase();
    let lowered_query = query.to_lowercase();
    if !lowered_text.contains(&lowered_query) {
        return vec![(text.to_owned(), false)];
    }

    // Each entry pairs the start byte of a source scalar with the start byte
    // of its lowercased spelling. For example, `İ` expands to `i\u{307}`.
    // Keep str::to_lowercase above to match the search's contextual Greek
    // sigma handling; both lowercase forms of sigma have the same byte width.
    let mut lowered_offset = 0;
    let mut boundaries: Vec<_> = text
        .char_indices()
        .map(|(source, character)| {
            let start = lowered_offset;
            lowered_offset += character.to_lowercase().map(char::len_utf8).sum::<usize>();
            (start, source)
        })
        .collect();
    boundaries.push((lowered_text.len(), text.len()));

    let mut matches: Vec<(usize, usize)> = Vec::new();
    for (start, matched) in lowered_text.match_indices(&lowered_query) {
        let end = start + matched.len();
        // If a hit covers only part of an expansion, highlight the whole
        // source scalar. Merge overlapping or adjacent source ranges.
        let first = boundaries.partition_point(|&(lower, _)| lower <= start) - 1;
        let last = boundaries.partition_point(|&(lower, _)| lower < end);
        let (source_start, source_end) = (boundaries[first].1, boundaries[last].1);
        if let Some(previous) = matches.last_mut()
            && source_start <= previous.1
        {
            previous.1 = previous.1.max(source_end);
        } else {
            matches.push((source_start, source_end));
        }
    }

    let mut spans = Vec::new();
    let mut offset = 0;
    for (start, end) in matches {
        if offset < start {
            spans.push((text[offset..start].to_owned(), false));
        }
        spans.push((text[start..end].to_owned(), true));
        offset = end;
    }
    if offset < text.len() {
        spans.push((text[offset..].to_owned(), false));
    }
    spans
}

/// The dialog model: query, results, focus, and the preview slot.
///
/// Pure value — no terminal, no filesystem, no spawning. The caller owns the
/// search (`search_workspace` / `narrow_matches`), the preview read
/// (`readFileInRange` in legacy), and the `openFileInExternalEditor` spawn.
#[derive(Clone, Debug, Default)]
pub struct GlobalSearchState {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub origin: GlobalSearchOrigin,
    pub query: String,
    /// Flat char offset of the search-box cursor (`cursorOffset` in
    /// `useSearchInput`).
    pub cursor: usize,
    pub matches: Vec<Match>,
    pub truncated: bool,
    pub searching: bool,
    /// `undefined` in legacy until the first arrow — `focusedIndex` only
    /// exists once the user navigates or a result list exists. `None` means
    /// "nothing focused yet", which is what `focused()` reports as `None`
    /// and render draws rows with no pointer.
    pub focused: Option<usize>,
    /// Preview content lines for the focused match (`null` in legacy while
    /// loading). `None` renders the `Loading…` arm.
    pub preview: Option<Vec<String>>,
    /// `preview.file` / `preview.line` in legacy: the match the rows in
    /// [`Self::preview`] belong to. `renderPreview` only draws them when they
    /// equal the focused key, so a moved focus shows `Loading…` instead of the
    /// previous match's context.
    pub preview_for: Option<(String, u64)>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl GlobalSearchState {
    pub fn new(origin: GlobalSearchOrigin) -> Self {
        Self {
            origin,
            ..Default::default()
        }
    }

    /// The focused match (`focused = items[focusedIndex]` in legacy).
    pub fn focused(&self) -> Option<&Match> {
        self.focused.and_then(|index| self.matches.get(index))
    }

    /// Replace the result list (the `_temp4` / `handleQueryChange` merge).
    pub fn apply_results(&mut self, matches: Vec<Match>, truncated: bool, searching: bool) {
        self.matches = matches;
        self.truncated = truncated;
        self.searching = searching;
        // `useEffect` on `items.length`: clamp the focus into the new list.
        self.focused = self
            .focused
            .and_then(|index| (index < self.matches.len()).then_some(index));
        if self.focused.is_none() {
            // `onFocus(undefined)` -> `setPreview(null)`: the pane falls back to
            // the focus arm rather than keeping the dropped match's rows.
            self.preview = None;
            self.preview_for = None;
        }
    }

    fn step(&mut self, next: bool) {
        if self.matches.is_empty() {
            return;
        }
        // `direction='up'` (`GlobalSearchDialog.tsx`): arrows always match
        // screen direction, so `up` walks to `focusedIndex + 1` (items[0] is
        // nearest the input at the bottom).
        let target = match self.focused {
            None => 0,
            Some(index) => {
                if next {
                    // Visual down = next in the list order for `up` (the list
                    // is column-reversed, items[0] at the bottom).
                    if index + 1 < self.matches.len() {
                        index + 1
                    } else {
                        index
                    }
                } else if index > 0 {
                    index - 1
                } else {
                    index
                }
            }
        };
        self.focused = Some(target);
    }

    /// Type one char at the cursor like `useSearchInput` does, reporting
    /// that the host must re-run the search.
    pub fn insert_char(&mut self, character: char) -> SearchOutcome {
        let mut text = [0; 4];
        self.insert_text(character.encode_utf8(&mut text))
    }

    pub(super) fn insert_text(&mut self, text: &str) -> SearchOutcome {
        if text.is_empty() {
            return SearchOutcome::Redraw;
        }
        let offset = self.cursor.min(self.query.chars().count());
        self.query.insert_str(
            self.query
                .char_indices()
                .nth(offset)
                .map_or(self.query.len(), |(index, _)| index),
            text,
        );
        self.cursor = offset + text.chars().count();
        // Focus resets to the top of the new list (`setFocusedIndex(0)`).
        self.focused = None;
        self.preview = None;
        self.preview_for = None;
        SearchOutcome::QueryChanged(self.query.clone())
    }

    pub fn backspace(&mut self) -> SearchOutcome {
        if self.cursor == 0 || self.query.is_empty() {
            return SearchOutcome::Redraw;
        }
        let offset = self.cursor.min(self.query.chars().count());
        let remove = self
            .query
            .char_indices()
            .nth(offset - 1)
            .map(|(index, _)| index)
            .unwrap_or(0);
        self.query.remove(remove);
        self.cursor = offset - 1;
        self.focused = None;
        self.preview = None;
        self.preview_for = None;
        SearchOutcome::QueryChanged(self.query.clone())
    }

    pub fn apply(&mut self, input: SearchInput) -> SearchOutcome {
        match input {
            SearchInput::Next => {
                self.step(true);
                SearchOutcome::Redraw
            }
            SearchInput::Previous => {
                self.step(false);
                SearchOutcome::Redraw
            }
            SearchInput::Accept => match self.focused().cloned() {
                Some(matched) => SearchOutcome::Open(matched),
                None => SearchOutcome::Redraw,
            },
            SearchInput::Cancel => SearchOutcome::Cancel,
            SearchInput::Mention => match self.focused().cloned() {
                Some(matched) => SearchOutcome::Insert(insert_text(&matched, true)),
                None => SearchOutcome::Redraw,
            },
            SearchInput::InsertPath => match self.focused().cloned() {
                Some(matched) => SearchOutcome::Insert(insert_text(&matched, false)),
                None => SearchOutcome::Redraw,
            },
            SearchInput::Ignore => SearchOutcome::Redraw,
        }
    }

    /// Frame geometry (`GlobalSearchDialog.tsx`): `previewOnRight` at 140+
    /// columns, `listWidth` half the terminal on the right, `maxPathWidth` 40%
    /// of the list, `maxTextWidth` the rest.
    pub fn list_width(columns: u16) -> usize {
        if preview_on_right(columns) {
            ((columns as usize).saturating_sub(10) / 2).max(1)
        } else {
            (columns as usize).saturating_sub(8).max(1)
        }
    }

    /// `useSearchInput`'s caret motion: the query is unchanged, so the host
    /// must NOT re-run the search.
    pub fn move_cursor(&mut self, movement: CursorMove) -> SearchOutcome {
        let length = self.query.chars().count();
        self.cursor = match movement {
            CursorMove::Left => self.cursor.min(length).saturating_sub(1),
            CursorMove::Right => (self.cursor.min(length) + 1).min(length),
            CursorMove::Home => 0,
            CursorMove::End => length,
        };
        SearchOutcome::Redraw
    }

    /// Forward delete at the caret (`Delete`). A no-op at end of line.
    pub fn delete_forward(&mut self) -> SearchOutcome {
        let length = self.query.chars().count();
        let offset = self.cursor.min(length);
        if offset >= length {
            return SearchOutcome::Redraw;
        }
        let remove = self
            .query
            .char_indices()
            .nth(offset)
            .map(|(index, _)| index)
            .unwrap_or(0);
        self.query.remove(remove);
        // `useEffect` on `[query]`: `onQueryChange` + `setFocusedIndex(0)`.
        self.focused = None;
        self.preview = None;
        self.preview_for = None;
        SearchOutcome::QueryChanged(self.query.clone())
    }

    /// One terminal key, translated to the picker's behavior.
    ///
    /// The host maps its own key events onto [`SearchKey`]; see its doc for the
    /// one-to-one table. [`SearchOutcome::QueryChanged`] is the host's cue to
    /// call [`Self::run_search`], and any outcome that moves the focus is its
    /// cue to call [`Self::sync_preview`].
    pub fn handle_key(&mut self, key: SearchKey) -> SearchOutcome {
        match key {
            // `useSearchInput` does not treat control characters as text.
            SearchKey::Char(character) if character.is_control() => SearchOutcome::Redraw,
            SearchKey::Char(character) => self.insert_char(character),
            SearchKey::Backspace => self.backspace(),
            SearchKey::Delete => self.delete_forward(),
            SearchKey::Left => self.move_cursor(CursorMove::Left),
            SearchKey::Right => self.move_cursor(CursorMove::Right),
            SearchKey::Home => self.move_cursor(CursorMove::Home),
            SearchKey::End => self.move_cursor(CursorMove::End),
            // `direction='up'`: the up arrow is `step(+1)`.
            SearchKey::Up => self.apply(SearchInput::Next),
            SearchKey::Down => self.apply(SearchInput::Previous),
            // `onSelect`, `onTab` (`mention`), `onShiftTab` (`insert path`).
            SearchKey::Enter => self.apply(SearchInput::Accept),
            SearchKey::Tab => self.apply(SearchInput::Mention),
            SearchKey::BackTab => self.apply(SearchInput::InsertPath),
            SearchKey::Escape => self.apply(SearchInput::Cancel),
        }
    }

    /// `handleQueryChange`'s terminal half: refresh the list for the query.
    ///
    /// Legacy streams `rg` in 100 ms-debounced chunks and merges them with
    /// [`append_matches`]; this port searches synchronously and merges the same
    /// way, so the end state matches once `rg` has closed. The previous list is
    /// narrowed client-side first — `setMatches` filters it before the debounce
    /// fires — so something stays on screen instead of a blank flash.
    ///
    /// Wiring the streaming path means calling [`parse_ripgrep_line`] on each
    /// `rg -n --no-heading` chunk (legacy `_temp4`,
    /// `GlobalSearchDialog.tsx:268-282`) instead of walk-then-parse; that is
    /// the one change this port has deferred, which is why the parser is
    /// retained but unused.
    pub fn run_search(&mut self, root: &Path) {
        if self.query.trim().is_empty() {
            self.matches.clear();
            self.truncated = false;
            self.searching = false;
            self.focused = None;
            self.preview = None;
            self.preview_for = None;
            return;
        }
        self.matches = narrow_matches(&self.matches, &self.query);
        if self
            .focused
            .is_some_and(|index| index >= self.matches.len())
        {
            self.focused = None;
        }
        self.searching = true;
        let (found, truncated) = search_workspace(root, &self.query);
        let (merged, capped) = append_matches(&self.matches, &found);
        self.apply_results(merged, truncated || capped, false);
        self.sync_preview(root);
    }

    /// `readFileInRange` for the focused match, idempotent per `file:line`.
    ///
    /// The host calls this after any input that can move the focus; a repeat
    /// call for the match already on screen is a no-op, and an unreadable file
    /// (or binary content) lands on [`PREVIEW_UNAVAILABLE`] — legacy's `catch`
    /// arm for the preview pane.
    pub fn sync_preview(&mut self, root: &Path) {
        let Some(matched) = self.focused().cloned() else {
            self.preview = None;
            self.preview_for = None;
            return;
        };
        let key = (matched.file.clone(), matched.line);
        if self.preview.is_some() && self.preview_for.as_ref() == Some(&key) {
            return;
        }
        self.preview = Some(read_preview(root, &matched));
        self.preview_for = Some(key);
    }

    /// The visible query and the caret column within it. Align both ends of
    /// the scrolling window to graphemes so a wide character stays whole.
    fn query_window(&self, room: usize) -> (String, usize) {
        if self.query.is_empty() {
            return (crate::tty::truncate_to_width(PLACEHOLDER, room), 0);
        }
        let span = Span::raw(self.query.as_str());
        let mut glyphs = std::collections::VecDeque::new();
        // styled_graphemes omits control characters, including pasted tabs.
        let mut before_caret = self
            .query
            .chars()
            .take(self.cursor)
            .filter(|c| !c.is_control())
            .count();
        let mut cells = 0;
        let mut caret_cells = 0;
        let mut found_caret = false;
        for glyph in span.styled_graphemes(Style::default()) {
            let width = span_width(glyph.symbol);
            let chars = glyph.symbol.chars().count();
            if found_caret && cells + width > room {
                break;
            }
            cells += width;
            glyphs.push_back((glyph.symbol, width));
            if found_caret {
                continue;
            }
            found_caret = before_caret < chars;
            before_caret = before_caret.saturating_sub(chars);
            // An insertion point after the last glyph needs one free cell.
            // Within the query the cursor overlays the following glyph.
            let budget = room - usize::from(!found_caret);
            while cells > budget {
                cells -= glyphs
                    .pop_front()
                    .expect("window contains a visible glyph")
                    .1;
            }
            if found_caret && width > room {
                return ("…".into(), 0);
            }
            caret_cells = if found_caret { cells - width } else { cells };
        }
        (
            glyphs.into_iter().map(|(symbol, _)| symbol).collect(),
            caret_cells,
        )
    }

    fn render_inner(&self, width: u16, rows: u16, theme: &theme::Theme) -> super::ui::Rendered {
        let dim = Style::default().add_modifier(Modifier::DIM);
        let subtle = theme.style("subtle").unwrap_or(dim);
        let permission = theme
            .style("permission")
            .unwrap_or_default()
            .add_modifier(Modifier::BOLD);
        let suggestion = theme.style("suggestion").unwrap_or(dim);
        let inverse = Style::default().add_modifier(Modifier::REVERSED);
        let indent = Span::raw("  ");
        let w = usize::from(width.max(1));
        let on_right = preview_on_right(width);
        let list_w = Self::list_width(width);
        let max_path_width = (list_w.saturating_mul(2) / 5).max(20);
        let max_text_width = list_w.saturating_sub(max_path_width + 4).max(20);
        let preview_width = if on_right {
            (w.saturating_sub(list_w + 16)).max(40)
        } else {
            w.saturating_sub(6).max(1)
        };
        // `GlobalSearchDialog.tsx:50` then `FuzzyPicker.tsx:100`, which caps
        // the caller's count at the terminal height.
        let visible = capped_visible_results(rows, true);
        let start = window_start(self.focused, self.matches.len(), visible);
        let window_end = (start + visible).min(self.matches.len());

        // `Pane.tsx:55-80`: divider above the content, `paddingTop={1}`.
        let divider = Line::from(Span::styled(
            "\u{2500}".repeat(w.max(1)),
            theme.style("permission").unwrap_or(Style::default()),
        ));
        let mut lines = vec![Line::default(), divider];
        lines.push(Line::from(vec![
            indent.clone(),
            Span::styled(TITLE, permission),
        ]));
        lines.push(Line::default());
        // `direction='up'`: the list is column-reversed (`column-reverse`), so
        // items[0] renders nearest the search box at the bottom. Chrome rows
        // follow `CHROME_ROWS` + matchLabel when the list is empty.
        let mut list_rows: Vec<Line> = Vec::new();
        if self.matches.is_empty() {
            let empty = empty_message(self.searching, &self.query);
            list_rows.push(Line::from(vec![
                indent.clone(),
                Span::styled(empty, subtle),
            ]));
            for _ in 1..visible.max(1) {
                list_rows.push(Line::default());
            }
        } else {
            // Visible slice in reverse index order (items[0] at the bottom).
            for index in (start..window_end).rev() {
                let Some(matched) = self.matches.get(index) else {
                    continue;
                };
                let focused = self.focused == Some(index);
                let mut row = vec![indent.clone()];
                if focused {
                    row.push(Span::styled("\u{276f}", suggestion));
                    row.push(Span::raw(" "));
                } else {
                    row.push(Span::raw("  "));
                }
                let path = format!(
                    "{}:{}",
                    truncate_path_middle(&matched.file, max_path_width),
                    matched.line
                );
                row.push(Span::styled(path, subtle));
                row.push(Span::raw(" "));
                let snippet = crate::tty::truncate_to_width(
                    matched.text.trim_start(),
                    max_text_width.min(w.saturating_sub(4)),
                );
                for (text, inverse_) in highlight_spans(&snippet, &self.query) {
                    if inverse_ {
                        row.push(Span::styled(text, inverse));
                    } else {
                        row.push(Span::raw(text));
                    }
                }
                list_rows.push(Line::from(row));
            }
            // Pad the column to the full visible height (`Box height`).
            while list_rows.len() < visible {
                list_rows.push(Line::default());
            }
        }
        // `matchLabel` (`matches.length` > 0 ? "N+ matches…" : " ").
        let label = match_label(self.matches.len(), self.truncated, self.searching);
        let label_row = if self.matches.is_empty() {
            Line::from(vec![indent.clone(), Span::styled(label, subtle)])
        } else {
            Line::from(vec![indent.clone(), Span::styled(label, subtle)])
        };
        let focused_key = self
            .focused()
            .map(|matched| (matched.file.clone(), matched.line));
        // `renderPreview`'s gate: `preview.file === m.file && preview.line ===
        // m.line`, else the Loading arm. Without it a stale pane kept showing
        // the previous match's context after an arrow key.
        let preview_ready =
            self.preview.is_some() && self.preview_for.as_ref() == focused_key.as_ref();
        let mut preview_lines_buf: Vec<Line> = Vec::new();
        if preview_ready {
            if let (Some(content), Some(matched)) = (&self.preview, self.focused()) {
                let path = truncate_path_middle(&matched.file, preview_width);
                preview_lines_buf.push(Line::from(vec![
                    indent.clone(),
                    Span::styled(format!("{path}:{}", matched.line), subtle),
                ]));
                // One row per file line: legacy maps each content line to a
                // single `<Text>` holding all of its highlight spans. Emitting
                // a row per span split a matching line across three rows.
                for line in content {
                    let shown = crate::tty::truncate_to_width(line, preview_width.min(w));
                    let mut row = vec![indent.clone()];
                    for (text, inverse_) in highlight_spans(&shown, &self.query) {
                        if inverse_ {
                            row.push(Span::styled(text, inverse));
                        } else {
                            row.push(Span::raw(text));
                        }
                    }
                    preview_lines_buf.push(Line::from(row));
                }
            }
        } else if self.focused().is_some() {
            // `LoadingState message="Loading…"`: a match is focused but its
            // context has not been read yet, or the rows on hand belong to a
            // different match.
            preview_lines_buf.push(Line::from(vec![
                indent.clone(),
                Span::styled("Loading\u{2026}", subtle),
            ]));
        }
        // Compose: right preview = row, bottom preview = column.
        if on_right {
            let total = list_rows.len().max(preview_lines_buf.len());
            for row in 0..total.max(1) {
                let left = list_rows.get(row).cloned().unwrap_or_default();
                let right = preview_lines_buf.get(row).cloned().unwrap_or_default();
                let mut combined = left;
                combined.spans.push(Span::raw("  "));
                combined.extend(right.spans);
                lines.push(combined);
            }
            // matchLabel sits under the list block on the right arm.
            lines.push(label_row);
        } else {
            lines.extend(list_rows);
            lines.push(label_row);
            lines.extend(preview_lines_buf);
        }
        // The search box (`SearchBox.tsx`): first row inside its rounded
        // border, placeholder when empty, caret at the cursor offset.
        let (query_indent, budget) = if w > 8 { (2, w - 8) } else { (0, w) };
        let (shown, caret_cells) = self.query_window(budget);
        let search_row = lines.len() as u16;
        lines.push(Line::from(vec![
            Span::raw(" ".repeat(query_indent)),
            Span::styled(shown, subtle),
        ]));
        // `Byline.tsx` hints: `↑/↓ navigate · Enter open in editor · Tab
        // mention · shift+tab insert path · Esc cancel`.
        let compact = width < 120;
        let mut hints = vec![
            Span::styled("\u{2191}/\u{2193}", subtle),
            Span::raw(if compact { " nav" } else { " navigate" }),
            Span::styled(" · Enter ", subtle),
            Span::raw(if compact { "open" } else { SELECT_ACTION }),
            Span::styled(" · Tab ", subtle),
            Span::raw(TAB_ACTION),
        ];
        if !compact {
            hints.push(Span::styled(" · shift+tab ", subtle));
            hints.push(Span::raw(SHIFT_TAB_ACTION));
        }
        hints.push(Span::styled(" · Esc ", subtle));
        hints.push(Span::raw("cancel"));
        lines.push(Line::from({
            let mut row = vec![indent.clone()];
            row.extend(hints);
            row
        }));
        let height = lines.len() as u16;
        let mut buffer = Buffer::empty(Rect::new(0, 0, width.max(1), height));
        Paragraph::new(lines).render(Rect::new(0, 0, width.max(1), height), &mut buffer);
        super::ui::Rendered::new(
            buffer,
            Some(((query_indent + caret_cells) as u16, search_row)),
        )
    }

    /// [`Self::render`] with an explicit palette (see
    /// `ModelPickerState::render_with_theme`).
    pub fn render_with_theme(
        &self,
        width: u16,
        rows: u16,
        theme: &theme::Theme,
    ) -> super::ui::Rendered {
        self.render_inner(width, rows, theme)
    }

    pub fn render(&self, width: u16, rows: u16) -> super::ui::Rendered {
        self.render_with_theme(width, rows, &theme::current())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(file: &str, line: u64, text: &str) -> Match {
        Match {
            file: file.into(),
            line,
            text: text.into(),
        }
    }

    #[test]
    fn parses_ripgrep_lines_including_drive_paths() {
        assert_eq!(
            parse_ripgrep_line("src/a.txt:12:hello world"),
            Some(m("src/a.txt", 12, "hello world"))
        );
        assert_eq!(
            parse_ripgrep_line("C:\\repo\\a.txt:3:drive letter"),
            Some(m("C:\\repo\\a.txt", 3, "drive letter"))
        );
        assert_eq!(
            parse_ripgrep_line("a:b:12:text"),
            Some(m("a:b", 12, "text"))
        );
        assert_eq!(parse_ripgrep_line("no digits:text"), None);
        assert_eq!(parse_ripgrep_line(":5:text"), None);
        assert_eq!(parse_ripgrep_line("f:1x:text"), None);
        // Empty text after the second colon is legitimate.
        assert_eq!(parse_ripgrep_line("f.txt:9:"), Some(m("f.txt", 9, "")));
    }

    /// The retained parser accepts exactly the format the walker's hits render
    /// to (`path:line:text`), so a change to either side of that format shows
    /// up here. Legacy couples them the same way: `_temp4`
    /// (`GlobalSearchDialog.tsx:268-282`) parses `rg`'s line and pushes the
    /// `{file, line, text}` triple unchanged after relativizing `file`.
    #[test]
    fn parsed_ripgrep_lines_round_trip_workspace_hits() {
        let root = workspace("rg-round-trip");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.txt"), "one\nsay hello:2:world\n").unwrap();
        let (hits, _) = search_workspace(&root, "hello");
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(hits.len(), 1);
        let line = format!("{}:{}:{}", hits[0].file, hits[0].line, hits[0].text);
        assert_eq!(line, "src/a.txt:2:say hello:2:world");
        // The text carries its own `:2:`, yet the split still lands on the
        // line separator rather than on that colon.
        assert_eq!(parse_ripgrep_line(&line), Some(hits[0].clone()));
    }

    #[test]
    fn narrows_case_insensitively_and_preserves_order() {
        let prev = vec![
            m("a", 1, "Hello"),
            m("b", 2, "world"),
            m("c", 3, "HELLO there"),
        ];
        let narrowed = narrow_matches(&prev, "hello");
        assert_eq!(narrowed.len(), 2);
        assert_eq!(narrowed[0].file, "a");
        assert_eq!(narrowed[1].file, "c");
        assert_eq!(narrow_matches(&prev, ""), prev);
        assert!(narrow_matches(&prev, "zzz").is_empty());
    }

    #[test]
    fn append_dedupes_by_file_line_and_caps_total() {
        let prev = vec![m("a.txt", 1, "one")];
        let (next, truncated) =
            append_matches(&prev, &[m("a.txt", 1, "dup"), m("b.txt", 2, "two")]);
        assert_eq!(next.len(), 2);
        assert!(!truncated);
        // Re-appending the same set is a no-op (returns the previous slice).
        let (again, _) = append_matches(&next, &[m("a.txt", 1, "dup")]);
        assert_eq!(again.len(), 2);

        let big: Vec<Match> = (0..MAX_TOTAL_MATCHES + 5)
            .map(|i| m("f.txt", i as u64, "x"))
            .collect();
        let (capped, hit) = append_matches(&[], &big);
        assert_eq!(capped.len(), MAX_TOTAL_MATCHES);
        assert!(hit);
    }

    #[test]
    fn labels_and_empty_messages_match_legacy_strings() {
        assert_eq!(match_label(0, false, false), " ");
        assert_eq!(match_label(3, false, false), "3 matches");
        assert_eq!(match_label(500, true, true), "500+ matches\u{2026}");
        assert_eq!(match_label(2, false, true), "2 matches\u{2026}");
        assert_eq!(empty_message(true, "x"), "Searching\u{2026}");
        assert_eq!(empty_message(false, "x"), "No matches");
        assert_eq!(empty_message(false, ""), "Type to search\u{2026}");
    }

    #[test]
    fn insert_and_spacing_formats_match_prompt_input() {
        let hit = m("src/a.rs", 42, "x");
        // `GlobalSearchDialog.tsx:178`: `onInsert(mention ? `@${file}#L${line} `
        // : `${file}:${line} `)` — the `L` is legacy's, the earlier expectation
        // here dropped it.
        assert_eq!(insert_text(&hit, true), "@src/a.rs#L42 ");
        assert_eq!(insert_text(&hit, false), "src/a.rs:42 ");
        assert_eq!(insert_with_spacing("text", Some(' ')), "text");
        assert_eq!(insert_with_spacing("text", Some('a')), " text");
        assert_eq!(insert_with_spacing("text", None), " text");
    }

    #[test]
    fn layout_helpers_match_legacy_arithmetic() {
        assert_eq!(visible_results(30), 12);
        assert_eq!(visible_results(18), 4);
        assert_eq!(visible_results(20), 6);
        assert!(preview_on_right(140));
        assert!(!preview_on_right(139));
    }

    #[test]
    fn workspace_search_finds_literal_case_insensitive_hits() {
        let dir = std::env::temp_dir().join("codeness-global-search-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.txt"), "Hello World\nfoo bar\nhello again\n").unwrap();
        std::fs::write(dir.join("src/b.txt"), "nothing here\n").unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("target/c.txt"), "hello skipped\n").unwrap();

        let (hits, truncated) = search_workspace(&dir, "HELLO");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(hits.len(), 2);
        assert!(!truncated);
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[1].line, 3);
        assert!(hits.iter().all(|h| h.file == "src/a.txt"));
    }

    #[test]
    fn workspace_search_caps_per_file_and_total() {
        let dir = std::env::temp_dir().join("codeness-global-search-cap-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let many: String = (0..(MAX_MATCHES_PER_FILE + 5))
            .map(|_| "needle one\n")
            .collect();
        std::fs::write(dir.join("a.txt"), many).unwrap();
        let (hits, truncated) = search_workspace(&dir, "needle");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(hits.len(), MAX_MATCHES_PER_FILE);
        assert!(!truncated);
    }

    #[test]
    fn workspace_search_blank_query_is_empty() {
        let dir = std::env::temp_dir().join("codeness-global-search-empty-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (hits, truncated) = search_workspace(&dir, "   ");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(hits.is_empty());
        assert!(!truncated);
    }
    #[test]
    fn dialog_navigation_clamps_at_edges_like_fuzzy_picker() {
        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        state.apply_results(
            vec![m("a", 1, "x"), m("b", 2, "y"), m("c", 3, "z")],
            false,
            false,
        );
        assert_eq!(state.focused, None);
        // First Down focuses items[0] — `direction='up'` renders items[0]
        // nearest the input (column-reverse).
        assert_eq!(state.apply(SearchInput::Next), SearchOutcome::Redraw);
        assert_eq!(state.focused, Some(0));
        state.apply(SearchInput::Next);
        assert_eq!(state.focused, Some(1));
        state.apply(SearchInput::Next);
        assert_eq!(state.focused, Some(2));
        // Clamped at the end, never wraps (`clamp(i + delta, 0, len - 1)`).
        state.apply(SearchInput::Next);
        assert_eq!(state.focused, Some(2));
        state.apply(SearchInput::Previous);
        assert_eq!(state.focused, Some(1));
        state.apply(SearchInput::Previous);
        assert_eq!(state.focused, Some(0));
        state.apply(SearchInput::Previous);
        assert_eq!(state.focused, Some(0));
    }

    #[test]
    fn dialog_accept_mention_and_insert_path_carry_the_focused_match() {
        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        let hit = m("src/a.rs", 42, "hello");
        state.apply_results(vec![hit.clone()], false, false);
        // Nothing focused yet: Accept/Mention/Insert are no-ops (legacy's
        // `selected = items[focusedIndex]` is undefined until navigation).
        assert_eq!(state.apply(SearchInput::Accept), SearchOutcome::Redraw);
        assert_eq!(state.apply(SearchInput::Mention), SearchOutcome::Redraw);
        assert_eq!(state.apply(SearchInput::InsertPath), SearchOutcome::Redraw);
        state.apply(SearchInput::Next);
        assert_eq!(
            state.apply(SearchInput::Accept),
            SearchOutcome::Open(hit.clone())
        );
        assert_eq!(
            state.apply(SearchInput::Mention),
            SearchOutcome::Insert("@src/a.rs#L42 ".to_owned())
        );
        assert_eq!(
            state.apply(SearchInput::InsertPath),
            SearchOutcome::Insert("src/a.rs:42 ".to_owned())
        );
    }

    #[test]
    fn dialog_typing_reports_query_changed_and_resets_focus() {
        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        state.apply_results(vec![m("a", 1, "x")], false, false);
        state.apply(SearchInput::Next);
        assert_eq!(state.focused, Some(0));
        assert_eq!(
            state.insert_char('n'),
            SearchOutcome::QueryChanged("n".to_owned())
        );
        assert_eq!(state.focused, None);
        assert_eq!(
            state.insert_char('e'),
            SearchOutcome::QueryChanged("ne".to_owned())
        );
        // Backspace reports the shrunk query and stays focused-none.
        assert_eq!(
            state.backspace(),
            SearchOutcome::QueryChanged("n".to_owned())
        );
        // Empty query backspace is a redraw, never a search.
        state.query = String::new();
        state.cursor = 0;
        assert_eq!(state.backspace(), SearchOutcome::Redraw);
    }

    #[test]
    fn preview_lines_window_matches_read_file_in_range() {
        let content: Vec<String> = (1..=10).map(|n| format!("line {n}")).collect();
        // Match at line 5: start = max(0, 5-4-1) = 0, 9 lines.
        let window = preview_lines(&content, 5);
        assert_eq!(window[0], "line 1");
        assert_eq!(window.len(), 9);
        // Match at line 10: start = 5, 5 lines remain.
        let tail = preview_lines(&content, 10);
        assert_eq!(tail[0], "line 6");
        assert_eq!(tail.len(), 5);
        assert_eq!(PREVIEW_UNAVAILABLE, "(preview unavailable)");
    }

    #[test]
    fn highlight_spans_inverse_every_occurrence_case_insensitively() {
        let spans = highlight_spans("Hello hello HELLO", "hello");
        // Three occurrences, so 5 spans: a match, a gap, a match, a gap, a match.
        // The string starts with a match, so index 0 is inverse and there is no
        // leading plain span (the earlier expectation here assumed one).
        assert_eq!(spans.len(), 5);
        assert_eq!(spans[0], ("Hello".to_owned(), true));
        assert_eq!(spans[1], (" ".to_owned(), false));
        assert_eq!(spans[2], ("hello".to_owned(), true));
        assert_eq!(spans[4], ("HELLO".to_owned(), true));
        assert_eq!(highlight_spans("abc", ""), vec![("abc".to_owned(), false)]);
        assert_eq!(highlight_spans("abc", "z"), vec![("abc".to_owned(), false)]);
    }

    #[test]
    fn highlight_spans_maps_unicode_lowercase_offsets_to_original_characters() {
        assert_eq!(
            highlight_spans("İA", "a"),
            vec![("İ".to_owned(), false), ("A".to_owned(), true)]
        );
        // A hit on part of an expansion still highlights the entire source
        // character. Adjacent source hits form one continuous highlight.
        assert_eq!(
            highlight_spans("İ", "\u{307}"),
            vec![("İ".to_owned(), true)]
        );
        assert_eq!(highlight_spans("İİ", "i"), vec![("İİ".to_owned(), true)]);
        // Kelvin sign lowercases to a one-byte ASCII letter. It also makes a
        // longer original query match a shorter original source string.
        assert_eq!(
            highlight_spans("Kx", "x"),
            vec![("K".to_owned(), false), ("x".to_owned(), true)]
        );
        assert_eq!(highlight_spans("k", "K"), vec![("k".to_owned(), true)]);
        assert_eq!(
            highlight_spans("ΟΣ", "ς"),
            vec![("Ο".to_owned(), false), ("Σ".to_owned(), true)]
        );
        assert_eq!(
            highlight_spans("你好ＡＢ", "ｂ"),
            vec![("你好Ａ".to_owned(), false), ("Ｂ".to_owned(), true)]
        );
    }

    #[test]
    fn truncate_path_middle_keeps_the_tail() {
        // Measured against `truncate.ts:16` transcribed under bun: with a
        // 10-column budget the filename (`/file.txt`, width 9) is already
        // `>= max - 1`, so legacy takes its truncate-from-start arm and keeps
        // the filename intact. The third row is the directory arm.
        assert_eq!(
            truncate_path_middle("src/very/long/path/to/file.txt", 10),
            "\u{2026}/file.txt"
        );
        assert_eq!(
            truncate_path_middle("src/components/deeply/nested/folder/MyComponent.tsx", 30),
            "src/component\u{2026}/MyComponent.tsx"
        );
        assert_eq!(truncate_path_middle("a.rs", 20), "a.rs");
    }

    #[test]
    fn truncate_path_middle_reads_windows_separators() {
        // `search_workspace` yields host-native paths; on Windows that is `\`.
        // Splitting only on `/` treated the whole path as a filename and took
        // the from-start arm, dropping the directory the middle arm keeps.
        assert_eq!(
            truncate_path_middle(r"src\components\deeply\nested\folder\MyComponent.tsx", 30),
            "src\\component\u{2026}\\MyComponent.tsx"
        );
    }

    #[test]
    fn truncation_never_splits_a_zwj_cluster_or_overruns_the_budget() {
        // Scalars in a ZWJ family are `👩 ZWJ 💻`. Cutting between them leaves
        // a dangling joiner whose painted width exceeds `max_width`.
        let text = "a\u{1f469}\u{200d}\u{1f4bb}b";
        let start = truncate_start_to_width(text, 3);
        assert!(span_width(&start) <= 3, "{start:?}");
        assert!(
            !start.starts_with('\u{200d}') && !start.ends_with('\u{200d}'),
            "dangling joiner: {start:?}"
        );
        let head = truncate_to_width_no_ellipsis(text, 3);
        assert!(span_width(&head) <= 3, "{head:?}");
        // A complete ZWJ cluster legitimately contains the joiner; only a joiner
        // at the cut boundary is a dangling half-cluster.
        assert!(
            !head.starts_with('\u{200d}') && !head.ends_with('\u{200d}'),
            "dangling joiner: {head:?}"
        );
    }

    #[test]
    fn render_frame_carries_title_query_and_hints() {
        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        state.query = "hello".to_owned();
        state.cursor = 5;
        state.apply_results(vec![m("src/a.rs", 3, "say hello world")], false, false);
        state.apply(SearchInput::Next);
        // Wide frame first: `compact = columns < 120` (`FuzzyPicker.tsx:104`),
        // and `shift+tab` renders only when `!compact` (`:210`). The dialog is
        // 140 columns in legacy's own default (`previewPosition` needs width),
        // so the full hint row is the wide-frame contract.
        let rendered = state.render_with_theme(140, 24, &theme::Theme::from_name("dark"));
        let rows = super::super::ui::lines(&rendered.buffer);
        let text = rows.join("\n");
        assert!(text.contains("Global Search"), "{text}");
        assert!(text.contains("hello"), "{text}");
        assert!(text.contains("1 matches"), "{text}");
        assert!(text.contains("open in editor"), "{text}");
        assert!(text.contains("mention"), "{text}");
        assert!(text.contains("insert path"), "{text}");
        assert!(text.contains("cancel"), "{text}");
        // direction='up': the single match sits above the search box row.
        let title_row = rows
            .iter()
            .position(|row| row.contains("Global Search"))
            .unwrap();
        let search_row = rows.iter().position(|row| row.contains("hello")).unwrap();
        assert!(search_row > title_row, "{text}");

        // Narrow frame: `compact` drops "insert path" and shortens the select
        // hint to its first word — the same rule, asserted rather than assumed.
        let narrow = state.render_with_theme(80, 24, &theme::Theme::from_name("dark"));
        let narrow_text = super::super::ui::lines(&narrow.buffer).join("\n");
        assert!(!narrow_text.contains("insert path"), "{narrow_text}");
        assert!(narrow_text.contains("nav"), "{narrow_text}");
    }

    /// Hermetic workspace root: a fresh directory under the OS temp dir,
    /// removed and recreated so a rerun never inherits fixtures.
    fn workspace(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("codeness-global-search-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn handle_key_types_edits_and_moves_the_caret() {
        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        assert_eq!(
            state.handle_key(SearchKey::Char('a')),
            SearchOutcome::QueryChanged("a".to_owned())
        );
        assert_eq!(
            state.handle_key(SearchKey::Char('b')),
            SearchOutcome::QueryChanged("ab".to_owned())
        );
        // Caret edits move the offset without re-running the search.
        assert_eq!(state.handle_key(SearchKey::Left), SearchOutcome::Redraw);
        assert_eq!(state.cursor, 1);
        assert_eq!(
            state.handle_key(SearchKey::Char('X')),
            SearchOutcome::QueryChanged("aXb".to_owned())
        );
        assert_eq!(state.cursor, 2);
        assert_eq!(state.handle_key(SearchKey::Home), SearchOutcome::Redraw);
        assert_eq!(state.cursor, 0);
        // Delete removes forward at the caret, Backspace behind it.
        assert_eq!(
            state.handle_key(SearchKey::Delete),
            SearchOutcome::QueryChanged("Xb".to_owned())
        );
        assert_eq!(state.handle_key(SearchKey::End), SearchOutcome::Redraw);
        assert_eq!(state.cursor, 2);
        assert_eq!(
            state.handle_key(SearchKey::Backspace),
            SearchOutcome::QueryChanged("X".to_owned())
        );
        assert_eq!(state.cursor, 1);
        // `useSearchInput` ignores control characters as text.
        assert_eq!(
            state.handle_key(SearchKey::Char('\u{1}')),
            SearchOutcome::Redraw
        );
        assert_eq!(state.query, "X");

        // Backspace on an empty box is a redraw, never a cancel
        // (`backspaceExitsOnEmpty: false` in `FuzzyPicker.tsx:121`).
        let mut empty = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        assert_eq!(
            empty.handle_key(SearchKey::Backspace),
            SearchOutcome::Redraw
        );
        assert_eq!(empty.handle_key(SearchKey::Delete), SearchOutcome::Redraw);
        assert!(empty.query.is_empty());
        assert_eq!(empty.cursor, 0);
    }

    #[test]
    fn narrow_query_follows_the_caret_when_editing_and_resizing() {
        fn query_row(state: &GlobalSearchState, width: u16) -> (String, u16) {
            let frame = state.render_with_theme(width, 24, &theme::Theme::from_name("dark"));
            let (col, row) = frame.caret.expect("the search field has a caret");
            assert!(col < width, "caret column {col} outside {width} columns");
            let text = super::super::ui::plain_rows(&frame.buffer)[usize::from(row)].clone();
            (text, col)
        }

        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        state.insert_text("abcdefghijklmnop中文");
        assert_eq!(query_row(&state, 24), ("  fghijklmnop中文".into(), 17));
        state.handle_key(SearchKey::Left);
        let (row, col) = query_row(&state, 24);
        assert!(row.ends_with("中文"));
        assert_eq!(col, 16);
        state.handle_key(SearchKey::Home);
        assert_eq!(query_row(&state, 24), ("  abcdefghijklmnop".into(), 2));
        state.handle_key(SearchKey::End);
        assert_eq!(query_row(&state, 48), ("  abcdefghijklmnop中文".into(), 22));
        assert_eq!(query_row(&state, 1).1, 0);
        assert_eq!(query_row(&state, 2).1, 0);

        state.insert_text("👩‍💻e\u{301}");
        assert_eq!(query_row(&state, 4), ("👩‍💻e\u{301}".into(), 3));
    }

    #[test]
    fn handle_key_maps_arrows_to_screen_direction() {
        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        state.apply_results(
            vec![m("a", 1, "x"), m("b", 2, "y"), m("c", 3, "z")],
            false,
            false,
        );
        // `direction='up'` (`FuzzyPicker.tsx:124-135`): the up arrow is
        // `step(+1)` because items[0] renders nearest the input at the bottom.
        state.handle_key(SearchKey::Up);
        assert_eq!(state.focused, Some(0));
        state.handle_key(SearchKey::Up);
        assert_eq!(state.focused, Some(1));
        state.handle_key(SearchKey::Down);
        assert_eq!(state.focused, Some(0));
        // Clamped, never wrapped.
        state.handle_key(SearchKey::Down);
        assert_eq!(state.focused, Some(0));
    }

    #[test]
    fn handle_key_enter_tab_and_escape_match_the_picker_actions() {
        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        let hit = m("src/a.rs", 42, "hello");
        // Nothing focused: `if (selected)` leaves Enter/Tab as no-ops.
        state.apply_results(vec![hit.clone()], false, false);
        assert_eq!(state.handle_key(SearchKey::Enter), SearchOutcome::Redraw);
        assert_eq!(state.handle_key(SearchKey::Tab), SearchOutcome::Redraw);
        assert_eq!(state.handle_key(SearchKey::BackTab), SearchOutcome::Redraw);
        state.handle_key(SearchKey::Up);
        assert_eq!(
            state.handle_key(SearchKey::Enter),
            SearchOutcome::Open(hit.clone())
        );
        assert_eq!(
            state.handle_key(SearchKey::Tab),
            SearchOutcome::Insert("@src/a.rs#L42 ".to_owned())
        );
        assert_eq!(
            state.handle_key(SearchKey::BackTab),
            SearchOutcome::Insert("src/a.rs:42 ".to_owned())
        );
        // Esc, ctrl+c and ctrl+d all land on `onCancel`.
        assert_eq!(state.handle_key(SearchKey::Escape), SearchOutcome::Cancel);
    }

    #[test]
    fn visible_count_and_window_follow_the_picker_caps() {
        // `GlobalSearchDialog.tsx:50` then `FuzzyPicker.tsx:100`, which caps
        // the caller's count at `rows - CHROME_ROWS - (matchLabel ? 1 : 0)`
        // with a `MIN_VISIBLE` floor.
        assert_eq!(capped_visible_results(30, true), 12);
        assert_eq!(capped_visible_results(24, true), 10);
        assert_eq!(capped_visible_results(18, true), 4);
        assert_eq!(capped_visible_results(12, true), 2);
        assert_eq!(capped_visible_results(9, false), 2);
        assert_eq!(capped_visible_results(12, false), 2);

        // `clamp(focusedIndex - visibleCount + 1, 0, items.length - visibleCount)`
        // (`FuzzyPicker.tsx:169`).
        assert_eq!(window_start(None, 3, 12), 0);
        assert_eq!(window_start(Some(0), 3, 12), 0);
        assert_eq!(window_start(Some(9), 10, 4), 6);
        assert_eq!(window_start(Some(5), 10, 4), 2);
        assert_eq!(window_start(Some(4), 10, 4), 1);
        // A list shorter than the window never scrolls.
        assert_eq!(window_start(Some(1), 3, 12), 0);
    }

    #[test]
    fn empty_loading_and_no_match_states_render_their_messages() {
        let palette = theme::Theme::from_name("dark");
        let fresh = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        let rows = super::super::ui::lines(&fresh.render_with_theme(80, 24, &palette).buffer);
        assert!(rows.join("\n").contains(PLACEHOLDER), "{:?}", rows);

        let mut searching = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        searching.query = "needle".to_owned();
        searching.cursor = 6;
        searching.searching = true;
        let rows = super::super::ui::lines(&searching.render_with_theme(80, 24, &palette).buffer);
        assert!(rows.join("\n").contains("Searching\u{2026}"), "{:?}", rows);

        let mut none = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        none.query = "needle".to_owned();
        none.cursor = 6;
        none.apply_results(Vec::new(), false, false);
        let rows = super::super::ui::lines(&none.render_with_theme(80, 24, &palette).buffer);
        assert!(rows.join("\n").contains("No matches"), "{:?}", rows);
    }

    #[test]
    fn sync_preview_reads_context_lines_and_renders_one_row_per_line() {
        let root = workspace("preview");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let content: String = (1..=10)
            .map(|n| {
                if n == 3 {
                    "aaa hello bbb 3\n".to_owned()
                } else {
                    format!("line {n}\n")
                }
            })
            .collect();
        std::fs::write(root.join("src/a.txt"), &content).unwrap();

        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        state.query = "hello".to_owned();
        state.cursor = 5;
        // The list row shows the match text; the preview row shows the whole
        // file line, so a "one row per source line" regression is visible.
        state.apply_results(vec![m("src/a.txt", 3, "hello")], false, false);
        state.handle_key(SearchKey::Up);
        state.sync_preview(&root);

        // `readFileInRange(abs, max(0, 3 - 4 - 1) = 0, 4 * 2 + 1)`.
        let preview = state.preview.clone().expect("preview loaded");
        assert_eq!(preview.len(), 9);
        assert_eq!(preview[0], "line 1");
        assert_eq!(preview[2], "aaa hello bbb 3");
        assert_eq!(state.preview_for, Some(("src/a.txt".to_owned(), 3)));

        // Idempotent: a second sync for the same match keeps the same rows.
        state.sync_preview(&root);
        assert_eq!(state.preview.clone().unwrap(), preview);

        let rendered = state.render_with_theme(80, 24, &theme::Theme::from_name("dark"));
        assert!(rendered.caret.is_some(), "the search box carries the caret");
        let rows = super::super::ui::lines(&rendered.buffer);
        // `ui::lines` keeps the SGR escapes, so the highlight splits the row
        // into spans; the pin is that the whole source line stays on ONE row
        // (the pre-fix renderer emitted one row per span).
        let hit_rows: Vec<&String> = rows
            .iter()
            .filter(|row| row.contains("aaa") && row.contains("bbb"))
            .collect();
        assert_eq!(hit_rows.len(), 1, "{:?}", rows);
        assert!(hit_rows[0].contains("hello"), "{:?}", hit_rows);
        assert!(
            rows.iter().any(|row| row.contains("src/a.txt:3")),
            "{:?}",
            rows
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_preview_falls_back_to_the_unavailable_message() {
        let root = workspace("preview-missing");
        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        state.query = "x".to_owned();
        state.cursor = 1;
        state.apply_results(vec![m("gone.txt", 1, "x")], false, false);
        state.handle_key(SearchKey::Up);
        state.sync_preview(&root);
        assert_eq!(state.preview, Some(vec![PREVIEW_UNAVAILABLE.to_owned()]));
        let rows = super::super::ui::lines(
            &state
                .render_with_theme(80, 24, &theme::Theme::from_name("dark"))
                .buffer,
        );
        assert!(rows.join("\n").contains(PREVIEW_UNAVAILABLE), "{:?}", rows);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_preview_renders_the_loading_arm() {
        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        state.query = "x".to_owned();
        state.cursor = 1;
        state.apply_results(vec![m("a.txt", 1, "x"), m("b.txt", 2, "x")], false, false);
        state.handle_key(SearchKey::Up);
        state.preview = Some(vec!["alpha".to_owned()]);
        state.preview_for = Some(("a.txt".to_owned(), 1));
        // The focus moved to `b.txt`, so `renderPreview`'s `preview.file ===
        // m.file` gate fails and the pane must not show `a.txt`'s rows.
        state.handle_key(SearchKey::Up);
        let rows = super::super::ui::lines(
            &state
                .render_with_theme(80, 24, &theme::Theme::from_name("dark"))
                .buffer,
        )
        .join("\n");
        assert!(rows.contains("Loading\u{2026}"), "{rows}");
        assert!(!rows.contains("alpha"), "{rows}");
    }

    #[test]
    fn run_search_walks_the_root_and_clears_on_a_blank_query() {
        let root = workspace("run");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.txt"), "needle one\nnothing\nneedle two\n").unwrap();
        let mut state = GlobalSearchState::new(GlobalSearchOrigin::Hotkey);
        state.query = "needle".to_owned();
        state.cursor = 6;
        state.run_search(&root);
        assert!(!state.searching);
        assert_eq!(state.matches.len(), 2);
        assert_eq!(state.matches[0].file, "src/a.txt");
        assert_eq!(state.matches[1].line, 3);
        assert!(!state.truncated);

        // A blank query clears the list and the label (`setMatches(m => m.length
        // ? [] : m)`).
        state.query = "   ".to_owned();
        state.run_search(&root);
        assert!(state.matches.is_empty());
        assert!(!state.searching);
        assert!(!state.truncated);
        assert_eq!(state.preview, None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
