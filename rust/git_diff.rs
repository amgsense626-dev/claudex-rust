
//! Git diff parsers — port of the pure half of `src/utils/gitDiff.ts`.
//!
//! Legacy's module has three parsers plus three async fetchers:
//!
//! * [`parse_shortstat`] (`:371-382`) — the O(1) probe over
//!   `git diff --shortstat`.
//! * [`parse_git_numstat`] (`:148-189`) — `git diff --numstat` into totals and
//!   per-file counts, including git's `-`/`-` binary marker.
//! * [`parse_git_diff`] (`:200-298`) — unified `git diff` into per-file hunks,
//!   with the legacy 50-file / 1 MB / 400-line caps.
//! * [`parse_raw_diff_to_tool_use_diff`] (`:448-481`) and
//!   [`synthetic_diff_from_content`] (`:504-531`) — the pure builders behind
//!   `fetchSingleFileGitDiff`.
//!
//! The `/diff` dialog fetches through `tty::diff_dialog::DiffData::load` and
//! uses these parsers and bounds so its 50-file / 1 MB / 400-line behaviour is
//! shared with the pure parser tests. FileEdit/FileWrite use their own content
//! diff path; `fetchSingleFileGitDiff` remains unported.
//!
//! # JS fidelity
//!
//! Two behaviours are easy to get wrong and are pinned by the golden fixture:
//!
//! 1. **Maps keep insertion order.** `perFileStats` and `hunks` are JS `Map`s;
//!    [`OrderedMap`] preserves that order (and `set`'s replace-in-place rule)
//!    instead of sorting like `BTreeMap`.
//! 2. **JavaScript string semantics.** `trim`, `split`, regex `\s`, `\d`,
//!    `parseInt`, and `.` are all JS-defined, not Rust-defined. `trim` uses the
//!    JS whitespace set (U+FEFF included, U+0085 excluded); `\d` is `[0-9]`;
//!    `.` in the file header excludes all four JS line terminators, which is
//!    why a CRLF unified diff yields no files at all (the trailing `\r` makes
//!    the header regex fail); `.length` counts UTF-16 code units, not bytes;
//!    and the `diff --git` split recognizes `\n`, `\r`, U+2028 and U+2029 as
//!    line starts.

use std::sync::OnceLock;

use regex::Regex;

use crate::attachments::PatchHunk;

/// `MAX_FILES` (`src/utils/gitDiff.ts:36`): per-file detail cap.
pub const MAX_FILES: usize = 50;

/// `MAX_DIFF_SIZE_BYTES` (`src/utils/gitDiff.ts:37`): skip diffs larger than
/// 1 MB, measured the way JS measures `.length` (UTF-16 code units).
pub const MAX_DIFF_SIZE_BYTES: usize = 1_000_000;

/// `MAX_LINES_PER_FILE` (`src/utils/gitDiff.ts:38`): GitHub's auto-load limit.
/// `tty/diff.rs` carries its own copy for the renderer.
pub const MAX_LINES_PER_FILE: usize = 400;

/// `MAX_FILES_FOR_DETAILS` (`src/utils/gitDiff.ts:39`): above this many files
/// the fetcher returns totals only.
pub const MAX_FILES_FOR_DETAILS: usize = 500;

/// `GitDiffStats` (`src/utils/gitDiff.ts:16-20`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitDiffStats {
    pub files_count: usize,
    pub lines_added: i64,
    pub lines_removed: i64,
}

/// `PerFileStats` (`src/utils/gitDiff.ts:22-27`).
///
/// `is_untracked` is `Option<bool>` because legacy's field is optional
/// (`isUntracked?: boolean`): tracked entries omit the key entirely, and only
/// `fetchUntrackedFiles` sets it to `true`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerFileStats {
    pub added: i64,
    pub removed: i64,
    pub is_binary: bool,
    pub is_untracked: Option<bool>,
}

/// An insertion-ordered map with JS `Map`'s `set` semantics: assigning an
/// existing key replaces the value in place and keeps the original position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderedMap<T> {
    entries: Vec<(String, T)>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl<T> OrderedMap<T> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&T> {
        self.entries
            .iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, value)| value)
    }

    /// `Map.prototype.set`, including the replace-in-place rule.
    pub fn insert(&mut self, key: impl Into<String>, value: T) {
        let key = key.into();
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|(existing, _)| existing == &key)
        {
            entry.1 = value;
        } else {
            self.entries.push((key, value));
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &T)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_str(), value))
    }

    pub fn entries(&self) -> &[(String, T)] {
        &self.entries
    }
}

impl<T> Default for OrderedMap<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// `NumstatResult` (`src/utils/gitDiff.ts:137-140`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NumstatResult {
    pub stats: GitDiffStats,
    pub per_file_stats: OrderedMap<PerFileStats>,
}

/// `GitDiffResult` (`src/utils/gitDiff.ts:29-33`). The fetcher returns the same
/// shape with empty maps when it only needs totals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct GitDiffResult {
    pub stats: GitDiffStats,
    pub per_file_stats: OrderedMap<PerFileStats>,
    pub hunks: OrderedMap<Vec<PatchHunk>>,
}

/// `ToolUseDiff['status']` (`src/utils/gitDiff.ts:388`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum ToolUseDiffStatus {
    Modified,
    Added,
}

impl ToolUseDiffStatus {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            ToolUseDiffStatus::Modified => "modified",
            ToolUseDiffStatus::Added => "added",
        }
    }
}

/// `ToolUseDiff` (`src/utils/gitDiff.ts:386-395`).
///
/// `repository` is the GitHub `owner/repo` from `getCachedRepository()`; the
/// pure parsers leave it `None` and `fetchSingleFileGitDiff` fills it in.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ToolUseDiff {
    pub filename: String,
    pub status: ToolUseDiffStatus,
    pub additions: i64,
    pub deletions: i64,
    pub changes: i64,
    pub patch: String,
    pub repository: Option<String>,
}

/// JS `String.prototype.trim`'s whitespace set: WhiteSpace ∪ LineTerminator.
fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

/// JavaScript `.length`: UTF-16 code units, not UTF-8 bytes.
fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `parseInt(text, 10) || 0`.
///
/// Accepts the same prefix JS does (leading whitespace, one sign, then decimal
/// digits, stopping at the first non-digit). `NaN` and `0` both collapse to 0
/// through `|| 0`. Accumulation saturates instead of wrapping for absurd
/// inputs; git's counters never approach the bound.
fn js_parse_int10(text: &str) -> i64 {
    let text = js_trim(text);
    let mut characters = text.chars().peekable();
    let negative = match characters.peek() {
        Some('-') => {
            characters.next();
            true
        }
        Some('+') => {
            characters.next();
            false
        }
        _ => false,
    };
    let mut value: i64 = 0;
    let mut saw_digit = false;
    for character in characters {
        let Some(digit) = character.to_digit(10) else {
            break;
        };
        saw_digit = true;
        value = value.saturating_mul(10).saturating_add(i64::from(digit));
    }
    if !saw_digit {
        return 0;
    }
    if negative {
        value.saturating_neg()
    } else {
        value
    }
}

/// JS `\s` as a regex character class (safe to interpolate with `{JS_WS}`).
const JS_WS: &str = r"[\t\n\x0b\x0c\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}]";

/// `/^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/` (`gitDiff.ts:234-236`).
fn hunk_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^@@ -([0-9]+)(?:,([0-9]+))? \+([0-9]+)(?:,([0-9]+))? @@")
            .expect("hunk header regex")
    })
}

/// `/^a\/(.+?) b\/(.+)$/` (`gitDiff.ts:221`).
///
/// JS `.` excludes `\n`, `\r`, U+2028 and U+2029; the explicit class keeps that
/// behaviour, so a CRLF header (whose second path ends in `\r`) does not match.
fn file_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^a/([^\n\r\x{2028}\x{2029}]+?) b/([^\n\r\x{2028}\x{2029}]+)\z")
            .expect("file header regex")
    })
}

/// `/^diff --git /m` (`gitDiff.ts:207`).
///
/// Rust's `(?m)` only treats `\n` as a line start, while JS also starts lines
/// after `\r`, U+2028 and U+2029; this splitter implements the JS rule and
/// removes the marker, exactly like `String.prototype.split`.
fn split_file_diffs(stdout: &str) -> Vec<&str> {
    const MARKER: &str = "diff --git ";
    let mut starts = Vec::new();
    if stdout.starts_with(MARKER) {
        starts.push(0);
    }
    for (index, character) in stdout.char_indices() {
        if matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            let start = index + character.len_utf8();
            if stdout[start..].starts_with(MARKER) {
                starts.push(start);
            }
        }
    }
    if starts.is_empty() {
        return if stdout.is_empty() {
            Vec::new()
        } else {
            vec![stdout]
        };
    }
    let mut segments = Vec::new();
    let mut consumed = 0;
    for start in starts {
        if start > consumed {
            segments.push(&stdout[consumed..start]);
        }
        consumed = start + MARKER.len();
    }
    if consumed < stdout.len() {
        segments.push(&stdout[consumed..]);
    }
    // `.filter(Boolean)`: drop empty split segments.
    segments
        .into_iter()
        .filter(|segment| !segment.is_empty())
        .collect()
}

/// `parseGitNumstat` (`src/utils/gitDiff.ts:148-189`).
///
/// Format: `<added>\t<removed>\t<filename>`. Lines with fewer than three
/// tab-separated fields are ignored *and* do not count as files. A `-` in
/// either count marks a binary file and zeroes both counts. `filesCount` covers
/// every valid line; `per_file_stats` stores only the first [`MAX_FILES`] keys.
/// A filename may contain tabs and is rejoined from the remaining fields.
pub fn parse_git_numstat(stdout: &str) -> NumstatResult {
    // `stdout.trim().split('\n').filter(Boolean)` — note `.trim()` only strips
    // the *whole* output, so intermediate CRLF lines keep their `\r`.
    let mut stats = GitDiffStats::default();
    let mut per_file_stats = OrderedMap::new();

    for line in js_trim(stdout).split('\n').filter(|line| !line.is_empty()) {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        stats.files_count = stats.files_count.saturating_add(1);
        let add = parts[0];
        let remove = parts[1];
        let file_path = parts[2..].join("\t");
        let is_binary = add == "-" || remove == "-";
        let file_added = if is_binary { 0 } else { js_parse_int10(add) };
        let file_removed = if is_binary { 0 } else { js_parse_int10(remove) };
        // A crafted numstat document can repeat `i64::MAX`; saturate instead of
        // panicking in debug builds.
        stats.lines_added = stats.lines_added.saturating_add(file_added);
        stats.lines_removed = stats.lines_removed.saturating_add(file_removed);
        if per_file_stats.len() < MAX_FILES {
            per_file_stats.insert(
                file_path,
                PerFileStats {
                    added: file_added,
                    removed: file_removed,
                    is_binary,
                    is_untracked: None,
                },
            );
        }
    }

    NumstatResult {
        stats,
        per_file_stats,
    }
}

/// `parseGitDiff` (`src/utils/gitDiff.ts:200-298`).
///
/// Splits on `diff --git`, takes the `b/` path from each header (rename-safe:
/// the new path wins), and collects hunk content. Metadata lines (`index`,
/// `---`, `+++`, mode/new/deleted file, `Binary files`) are skipped, as is a
/// binary diff's missing hunk. A file without hunks is absent from the result.
///
/// Caps: at most [`MAX_FILES`] files, files whose diff exceeds
/// [`MAX_DIFF_SIZE_BYTES`] are skipped entirely, and only the first
/// [`MAX_LINES_PER_FILE`] content lines per file are retained.
pub fn parse_git_diff(stdout: &str) -> OrderedMap<Vec<PatchHunk>> {
    let mut result = OrderedMap::new();
    if js_trim(stdout).is_empty() {
        return result;
    }

    for file_diff in split_file_diffs(stdout) {
        if result.len() >= MAX_FILES {
            break;
        }
        if js_length(file_diff) > MAX_DIFF_SIZE_BYTES {
            continue;
        }
        let mut lines = file_diff.split('\n');
        let Some(header) = lines
            .next()
            .and_then(|line| file_header_re().captures(line))
        else {
            continue;
        };
        let file_path = header
            .get(2)
            .or_else(|| header.get(1))
            .map_or("", |capture| capture.as_str())
            .to_owned();

        let mut file_hunks: Vec<PatchHunk> = Vec::new();
        let mut current_hunk: Option<PatchHunk> = None;
        let mut line_count = 0usize;

        for line in lines {
            if let Some(captures) = hunk_header_re().captures(line) {
                if let Some(hunk) = current_hunk.take() {
                    file_hunks.push(hunk);
                }
                current_hunk = Some(PatchHunk {
                    old_start: capture_u64(&captures, 1, 0),
                    old_lines: capture_u64(&captures, 2, 1),
                    new_start: capture_u64(&captures, 3, 0),
                    new_lines: capture_u64(&captures, 4, 1),
                    lines: Vec::new(),
                });
                continue;
            }

            if line.starts_with("index ")
                || line.starts_with("---")
                || line.starts_with("+++")
                || line.starts_with("new file")
                || line.starts_with("deleted file")
                || line.starts_with("old mode")
                || line.starts_with("new mode")
                || line.starts_with("Binary files")
            {
                continue;
            }

            if let Some(hunk) = current_hunk.as_mut()
                && (line.starts_with('+')
                    || line.starts_with('-')
                    || line.starts_with(' ')
                    || line.is_empty())
            {
                if line_count >= MAX_LINES_PER_FILE {
                    continue;
                }
                hunk.lines.push((*line).to_owned());
                line_count += 1;
            }
        }

        if let Some(hunk) = current_hunk {
            file_hunks.push(hunk);
        }
        if !file_hunks.is_empty() {
            result.insert(file_path, file_hunks);
        }
    }

    result
}

fn capture_u64(captures: &regex::Captures<'_>, index: usize, default: u64) -> u64 {
    match captures.get(index) {
        // The hunk-header regex only admits ASCII digits. Accumulate with
        // saturation so a crafted header cannot panic or silently wrap.
        Some(capture) => capture.as_str().bytes().fold(0u64, |value, byte| {
            value
                .saturating_mul(10)
                .saturating_add(u64::from(byte - b'0'))
        }),
        None => default,
    }
}

/// `parseShortstat` (`src/utils/gitDiff.ts:371-382`).
///
/// Matches `"N files changed[, N insertions(+)][, N deletions(-)]"` anywhere in
/// the output, with JS `\s` between tokens and optional counts defaulting to 0.
/// Returns `None` when the line does not match at all.
pub fn parse_shortstat(stdout: &str) -> Option<GitDiffStats> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let regex = RE.get_or_init(|| {
        Regex::new(&format!(
            r"([0-9]+){JS_WS}+files?{JS_WS}+changed(?:,{JS_WS}+([0-9]+){JS_WS}+insertions?\(\+\))?(?:,{JS_WS}+([0-9]+){JS_WS}+deletions?\(-\))?"
        ))
        .expect("shortstat regex")
    });
    let captures = regex.captures(stdout)?;
    Some(GitDiffStats {
        // `[0-9]+` can describe more than the destination type holds in a
        // malformed/hostile output; saturate rather than wrap.
        files_count: usize::try_from(capture_u64(&captures, 1, 0)).unwrap_or(usize::MAX),
        lines_added: i64::try_from(capture_u64(&captures, 2, 0)).unwrap_or(i64::MAX),
        lines_removed: i64::try_from(capture_u64(&captures, 3, 0)).unwrap_or(i64::MAX),
    })
}

/// `parseRawDiffToToolUseDiff` (`src/utils/gitDiff.ts:448-481`).
///
/// Keeps only the hunk content (from the first `@@`) as `patch` and counts
/// `+`/`-` lines, excluding the `+++`/`---` file headers. A diff without hunks
/// yields an empty patch and zero counts.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn parse_raw_diff_to_tool_use_diff(
    filename: &str,
    raw_diff: &str,
    status: ToolUseDiffStatus,
) -> ToolUseDiff {
    let mut patch_lines: Vec<&str> = Vec::new();
    let mut in_hunks = false;
    let mut additions = 0i64;
    let mut deletions = 0i64;
    for line in raw_diff.split('\n') {
        if line.starts_with("@@") {
            in_hunks = true;
        }
        if in_hunks {
            patch_lines.push(line);
            if line.starts_with('+') && !line.starts_with("+++") {
                additions = additions.saturating_add(1);
            } else if line.starts_with('-') && !line.starts_with("---") {
                deletions = deletions.saturating_add(1);
            }
        }
    }
    ToolUseDiff {
        filename: filename.to_owned(),
        status,
        additions,
        deletions,
        changes: additions.saturating_add(deletions),
        patch: patch_lines.join("\n"),
        repository: None,
    }
}

/// `generateSyntheticDiff` (`src/utils/gitDiff.ts:504-531`), with the file read
/// lifted out.
///
/// For an untracked file every line is an addition. The only trailing line
/// dropped is the empty string a final newline produces; a genuinely blank last
/// line is kept. `content` is assumed to have passed the caller's
/// [`MAX_DIFF_SIZE_BYTES`] check.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn synthetic_diff_from_content(filename: &str, content: &str) -> ToolUseDiff {
    let mut lines: Vec<&str> = content.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let line_count = lines.len();
    let added_lines = lines
        .iter()
        .map(|line| format!("+{line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let patch = format!("@@ -0,0 +1,{line_count} @@\n{added_lines}");
    ToolUseDiff {
        filename: filename.to_owned(),
        status: ToolUseDiffStatus::Added,
        additions: i64::try_from(line_count).unwrap_or(i64::MAX),
        deletions: 0,
        changes: i64::try_from(line_count).unwrap_or(i64::MAX),
        patch,
        repository: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn fixture() -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/r138_git_diff_parsers.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        serde_json::from_str(&text).expect("git diff fixture is JSON")
    }

    fn stats_json(stats: &GitDiffStats) -> Value {
        json!({
            "filesCount": stats.files_count,
            "linesAdded": stats.lines_added,
            "linesRemoved": stats.lines_removed,
        })
    }

    fn numstat_json(result: &NumstatResult) -> Value {
        let per_file: Vec<Value> = result
            .per_file_stats
            .iter()
            .map(|(path, stats)| {
                json!([path, {
                    "added": stats.added,
                    "removed": stats.removed,
                    "isBinary": stats.is_binary,
                }])
            })
            .collect();
        json!({
            "stats": stats_json(&result.stats),
            "perFile": per_file,
        })
    }

    fn hunk_json(hunk: &PatchHunk) -> Value {
        json!({
            "oldStart": hunk.old_start,
            "oldLines": hunk.old_lines,
            "newStart": hunk.new_start,
            "newLines": hunk.new_lines,
            "lines": hunk.lines,
        })
    }

    fn diff_json(hunks: &OrderedMap<Vec<PatchHunk>>) -> Value {
        Value::Array(
            hunks
                .iter()
                .map(|(path, file_hunks)| {
                    json!([path, file_hunks.iter().map(hunk_json).collect::<Vec<_>>()])
                })
                .collect(),
        )
    }

    #[test]
    fn parse_shortstat_matches_the_legacy_oracle() {
        let fixture = fixture();
        let cases = fixture["shortstat"].as_array().expect("shortstat cases");
        assert_eq!(cases.len(), 10);
        for case in cases {
            let input = case["input"].as_str().expect("input string");
            let actual = parse_shortstat(input).map_or(Value::Null, |stats| stats_json(&stats));
            assert_eq!(actual, case["expected"], "input {input:?}");
        }
    }

    #[test]
    fn parse_git_numstat_matches_the_legacy_oracle() {
        let fixture = fixture();
        let cases = fixture["numstat"].as_array().expect("numstat cases");
        assert_eq!(cases.len(), 12);
        for case in cases {
            let input = case["input"].as_str().expect("input string");
            assert_eq!(
                numstat_json(&parse_git_numstat(input)),
                case["expected"],
                "input {input:?}"
            );
        }
    }

    #[test]
    fn parse_git_diff_matches_the_legacy_oracle_for_every_shape() {
        let fixture = fixture();
        let cases = fixture["diff"].as_array().expect("diff cases");
        assert_eq!(cases.len(), 21);
        for case in cases {
            let name = case["name"].as_str().expect("case name");
            let input = case["input"].as_str().expect("input string");
            assert_eq!(
                diff_json(&parse_git_diff(input)),
                case["expected"],
                "case {name}"
            );
        }
    }

    #[test]
    fn parse_git_diff_keeps_insertion_order_and_the_b_path_for_renames() {
        let parsed = parse_git_diff(
            "diff --git a/zzz b/zzz\n@@ -1 +1 @@\n-a\n+b\n\
             diff --git a/aaa b/aaa\n@@ -1 +1 @@\n-a\n+b\n",
        );
        assert_eq!(
            parsed.iter().map(|(path, _)| path).collect::<Vec<_>>(),
            vec!["zzz", "aaa"],
            "JS Map order, not sorted"
        );
    }

    #[test]
    fn ordered_map_set_replaces_in_place_and_keeps_the_original_position() {
        let mut map = OrderedMap::new();
        map.insert("second", 2);
        map.insert("first", 1);
        map.insert("second", 22);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("second"), Some(&22));
        assert_eq!(
            map.iter().map(|(key, _)| key).collect::<Vec<_>>(),
            vec!["second", "first"]
        );
    }

    #[test]
    fn parse_git_diff_caps_lines_and_files_like_legacy() {
        let header = "diff --git a/big b/big\n@@ -1 +1 @@\n";
        let input = format!("{header}{}", "+line\n".repeat(500));
        let parsed = parse_git_diff(&input);
        let big = parsed.get("big").expect("big file parsed");
        assert_eq!(big[0].lines.len(), MAX_LINES_PER_FILE);

        let mut files = String::new();
        for index in 0..(MAX_FILES + 5) {
            files.push_str(&format!(
                "diff --git a/f{index} b/f{index}\n@@ -1 +1 @@\n-a\n+b\n"
            ));
        }
        let parsed = parse_git_diff(&files);
        assert_eq!(parsed.len(), MAX_FILES);
        assert_eq!(parsed.entries()[0].0, "f0");
        assert_eq!(parsed.entries()[MAX_FILES - 1].0, "f49");
    }

    #[test]
    fn parse_git_diff_skips_a_file_over_the_size_limit_but_keeps_the_next() {
        let huge = format!(
            "diff --git a/huge b/huge\n@@ -1 +1 @@\n-{}\n+small\n",
            "x".repeat(MAX_DIFF_SIZE_BYTES)
        );
        let input = format!("{huge}diff --git a/ok b/ok\n@@ -1 +1 @@\n-a\n+b\n");
        let parsed = parse_git_diff(&input);
        assert_eq!(parsed.len(), 1);
        assert!(parsed.get("huge").is_none());
        assert!(parsed.get("ok").is_some());
    }

    #[test]
    fn parse_raw_diff_to_tool_use_diff_keeps_only_hunk_content() {
        let raw = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n context\n-old\n+new\n";
        let parsed = parse_raw_diff_to_tool_use_diff("x", raw, ToolUseDiffStatus::Modified);
        assert_eq!(parsed.filename, "x");
        assert_eq!(parsed.status.as_str(), "modified");
        assert_eq!(parsed.additions, 1);
        assert_eq!(parsed.deletions, 1);
        assert_eq!(parsed.changes, 2);
        // The trailing empty split line is part of the joined patch, matching
        // `patchLines.join('\n')`.
        assert_eq!(parsed.patch, "@@ -1,2 +1,2 @@\n context\n-old\n+new\n");
        assert_eq!(parsed.repository, None);

        let empty = parse_raw_diff_to_tool_use_diff(
            "x",
            "diff --git a/x b/x\n",
            ToolUseDiffStatus::Modified,
        );
        assert_eq!(empty.patch, "");
        assert_eq!(empty.changes, 0);
    }

    #[test]
    fn synthetic_diff_matches_legacy_line_handling() {
        let diff = synthetic_diff_from_content("new.ts", "one\ntwo\n");
        assert_eq!(diff.status, ToolUseDiffStatus::Added);
        assert_eq!(diff.additions, 2);
        assert_eq!(diff.deletions, 0);
        assert_eq!(diff.changes, 2);
        assert_eq!(diff.patch, "@@ -0,0 +1,2 @@\n+one\n+two");

        // No trailing newline: both lines are kept.
        let diff = synthetic_diff_from_content("new.ts", "one\ntwo");
        assert_eq!(diff.patch, "@@ -0,0 +1,2 @@\n+one\n+two");

        // Empty file: `split('\n')` is [""], the final empty line is dropped,
        // and lineCount is 0.
        let diff = synthetic_diff_from_content("empty.ts", "");
        assert_eq!(diff.additions, 0);
        assert_eq!(diff.patch, "@@ -0,0 +1,0 @@\n");

        // A file containing one blank line keeps that line as an addition.
        let diff = synthetic_diff_from_content("blank.ts", "\n");
        assert_eq!(diff.additions, 1);
        assert_eq!(diff.patch, "@@ -0,0 +1,1 @@\n+");
    }

    #[test]
    fn js_parse_int10_matches_parse_int_semantics() {
        assert_eq!(js_parse_int10("12abc"), 12);
        assert_eq!(js_parse_int10("+4"), 4);
        assert_eq!(js_parse_int10("-2"), -2);
        assert_eq!(js_parse_int10("abc"), 0);
        assert_eq!(js_parse_int10("0x10"), 0);
        assert_eq!(js_parse_int10("\u{a0} 7"), 7);
        assert_eq!(js_parse_int10(""), 0);
    }

    #[test]
    fn numstat_saturates_absurd_counts_instead_of_overflowing() {
        let huge = "9".repeat(30);
        let input = format!("{huge}\t{huge}\ta\n{huge}\t1\tb\n");
        let parsed = parse_git_numstat(&input);
        assert_eq!(parsed.stats.files_count, 2);
        assert_eq!(parsed.stats.lines_added, i64::MAX);
        assert_eq!(parsed.stats.lines_removed, i64::MAX);
    }

    #[test]
    fn numstat_skips_malformed_lines_and_keeps_tabbed_filenames() {
        let input = "1\t2\ta\nonly-one-field\n\n3\t4\tpath\twith\ttabs\n";
        let parsed = parse_git_numstat(input);
        assert_eq!(parsed.stats.files_count, 2);
        assert_eq!(parsed.stats.lines_added, 4);
        assert_eq!(parsed.stats.lines_removed, 6);
        assert!(parsed.per_file_stats.get("a").is_some());
        assert!(parsed.per_file_stats.get("path\twith\ttabs").is_some());
    }

    #[test]
    fn shortstat_saturates_absurd_counts_instead_of_wrapping() {
        let huge = "9".repeat(40);
        let parsed = parse_shortstat(&format!(
            " {huge} files changed, {huge} insertions(+), {huge} deletions(-)"
        ))
        .expect("matches");
        assert_eq!(parsed.files_count, usize::MAX);
        assert_eq!(parsed.lines_added, i64::MAX);
        assert_eq!(parsed.lines_removed, i64::MAX);
    }

    #[test]
    fn unusual_paths_are_returned_verbatim_and_never_resolved() {
        let input = concat!(
            "diff --git a/../outside.txt b/../outside.txt\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git a/naïve 文件.txt b/naïve 文件.txt\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git a/old name.txt b/new name.txt\n@@ -1 +1 @@\n-a\n+b\n",
        );
        let parsed = parse_git_diff(input);
        assert!(parsed.get("../outside.txt").is_some());
        assert!(parsed.get("naïve 文件.txt").is_some());
        // Renames keep the `b/` side, exactly like the legacy parser.
        assert!(parsed.get("new name.txt").is_some());
    }

    #[test]
    fn binary_and_header_only_diffs_produce_no_hunks() {
        let input = concat!(
            "diff --git a/img.png b/img.png\n",
            "index 111..222 100644\n",
            "Binary files a/img.png and b/img.png differ\n",
            "diff --git a/mode.sh b/mode.sh\n",
            "old mode 100644\nnew mode 100755\n",
        );
        assert!(parse_git_diff(input).is_empty());
    }

    #[test]
    fn malformed_hunk_headers_are_ignored_without_panicking() {
        let input = concat!(
            "diff --git a/x b/x\n",
            "@@ broken @@\n",
            "+content\n",
            "diff --git a/y b/y\n",
            "@@ -1,999999999999999999999999 +1 @@\n",
            "-a\n+b\n",
        );
        let parsed = parse_git_diff(input);
        assert!(parsed.get("x").is_none());
        let y = parsed.get("y").expect("the valid header still parses");
        assert_eq!(y[0].old_start, 1);
        assert_eq!(y[0].old_lines, u64::MAX, "a too-large count saturates");
    }
}
