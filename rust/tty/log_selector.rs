//! Session-list data core for the legacy `/resume` LogSelector
//! (`src/components/LogSelector.tsx`) and the underlying log-list
//! plumbing it renders (`src/types/logs.ts`, `src/utils/log.ts`,
//! `src/utils/format.ts`).
//!
//! This module is the **data core** for the `/resume` picker. The
//! interactive overlay lives in `rust/tty.rs`
//! ([`SessionPickerState`](crate::tty::SessionPickerState)); it mounts
//! from the slash dispatch, renders through
//! [`entries_from_session_summaries`] / [`format_log_metadata`] /
//! [`tag_tabs`] / [`filter_sessions_by_title_query`], renames through
//! `InteractiveRequest::RenameSession` (the `saveCustomTitle` arm at
//! `LogSelector.tsx:739-762`), and restores by dispatching the existing
//! `Action::Resume(Some(id))` host request.
//!
//! What is measured absent rather than unported:
//! `isDeepSearchEnabled` and `isAgenticSearchEnabled` are `false` in this
//! build (`LogSelector.tsx:172`, `:192`). The `Ctrl+B` branch filter has both
//! halves of its predicate: [`crate::session::SessionMetadata`] records
//! `git_branch` at creation and [`filter_sessions_by_branch`] applies the
//! strict equality. The `Ctrl+W` worktree filter is wired through
//! [`filter_sessions_by_worktree`]: the picker stores the current cwd and
//! whether the repository has more than one worktree
//! ([`crate::list_sessions::get_worktree_paths_portable`]), and until
//! `Ctrl+W` shows all worktrees a row is visible only when its recorded
//! `projectPath` equals that cwd (`LogSelector.tsx:400-417`). The
//! `TreeSelect` fork groups cannot produce a group row even in legacy: both
//! resume loaders call `deduplicateLogsBySessionId`
//! (`src/utils/sessionStorage.ts:4086`, `:4226`, `:5001-5014`) before
//! `LogSelector` sees the list, so `groupLogsBySessionId`
//! (`LogSelector.tsx:1544-1561`) always receives one entry per session id.
//! [`group_indices_by_session_id`] ports that grouping exactly for any caller
//! whose list is not unique.
//!
//! What remains pure data here carries several legacy quirks the port
//! must not smooth over:
//!
//! * `sortLogs` (`src/types/logs.ts:319-330`) sorts modified newest
//!   first and breaks ties on created newest first; a `None` mtime
//!   compares as 0, exactly like [`sort_session_files`].
//! * `getLogDisplayTitle` (`src/utils/log.ts:30-58`) is a strict `||`
//!   chain, not `??`: title fields it tries are
//!   `agentName → customTitle → summary → stripped firstPrompt`, so a
//!   zero-length `agentName` falls through to `customTitle` (JS
//!   `""` is falsy). The autonomous-prompt arm is reached **after**
//!   the stripped first prompt even when `useFirstPrompt` is falsy,
//!   so a `<tick>` prompt with no other title renders exactly
//!   `"Autonomous session"`, while a `<tick>` prompt plus a summary
//!   renders the summary (earlier in the chain). Command-only prompts
//!   (`/clear`) fall through because `stripDisplayTagsAllowEmpty`
//!   yields `""` for tag-wrapped content.
//! * The title filter (`LogSelector.tsx:421-442`) is a literal
//!   case-insensitive `includes`, not fuzzy: `Fuse` is only wired
//!   into the dead deep-search effect (`isDeepSearchEnabled = false`),
//!   so the visible search is `displayedTitle.includes(query) ||
//!   branch.includes(query) || tag.includes(query) ||
//!   prInfo.includes(query)` with `prInfo` exactly
//!   `` `pr #${prNumber} ${prRepository ?? ""}` `` (note: `undefined`
//!   renders as the empty string, not `"undefined"`).
//! * `groupLogsBySessionId` (`:1544-1562`) inserts in filter order and
//!   returns a `Map` (insertion-ordered iteration), sorting *within*
//!   each group newest-first but never sorting the groups themselves.
//! * `getUniqueTags` (`:1566-1573`) collects first-seen order then
//!   sorts with `localeCompare` — so `"Zebra"` sorts before `"apple"`
//!   (case-insensitive primary ordering, unlike Rust's `str::Ord`).
//! * `formatLogMetadata` (`src/utils/format.ts:203-233`) renders the
//!   relative time in **`short`** style via `Intl.RelativeTimeFormat`
//!   (`5 seconds ago`, `2 hours ago`, `1 day ago`), joined with `" · "`
//!   and the optional `#tag` / `@agent` / `owner#N` tails — not the
//!   narrow `5s ago` form `ResumeTask` uses. The port implements the
//!   long table from a Bun probe of `Intl` (below) rather than depending
//!   on a Rust Intl crate. `style: 'short'` falls through to the long
//!   formatter for every unit of one second or more.

use std::collections::BTreeMap;
use std::collections::HashSet;

use crate::session_jsonl::{LegacySessionFile, LiteSessionMetadata};

/// Constant budget constants from `LogSelector.tsx:71-77`, kept as
/// named constants so the future interactive port shares the same
/// arithmetic. `DEEP_SEARCH_ENABLED` is the value of
/// `isDeepSearchEnabled` (`:172`) — `false` in the legacy tree — and
/// `AGENTIC_SEARCH_ENABLED` is `isAgenticSearchEnabled` (`:192`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEEP_SEARCH_ENABLED: bool = false;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const AGENTIC_SEARCH_ENABLED: bool = false;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEEP_SEARCH_MAX_MESSAGES: usize = 2000;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEEP_SEARCH_CROP_SIZE: usize = 1000;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEEP_SEARCH_MAX_TEXT_LENGTH: usize = 50_000;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DATE_TIE_THRESHOLD_MS: u64 = 60_000;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SNIPPET_CONTEXT_CHARS: usize = 50;

/// The title-search predicate, `LogSelector.tsx:428-434`.
///
/// `query` is the *already-lowercased* caller query; the three
/// lower-cased fields are built the same way legacy builds them
/// (`getLogDisplayTitle(log).toLowerCase()`, `(gitBranch ?? "").toLowerCase()`,
/// `(tag ?? "").toLowerCase()`, and `prInfo` lower-cased after
/// formatting). `prInfo` is exactly `` `pr #${prNumber}
/// ${prRepository ?? ""}` `` when a PR number is present, `""`
/// otherwise — including the trailing space when the repository is
/// absent, so `pr #12 ` (with trailing space) is the searched
/// string. The port takes `display_title` / `git_branch` / `tag` /
/// `pr_number` / `pr_repository` as arguments rather than a whole
/// log so a caller holding only `LiteSessionMetadata` (or a
/// `LegacySessionFile` + `LiteSessionMetadata` pair from the list
/// builder) can evaluate it without materialising a full
/// `LogOption`.
pub fn title_search_matches(
    query: &str,
    display_title: &str,
    git_branch: Option<&str>,
    tag: Option<&str>,
    pr_number: Option<i64>,
    pr_repository: Option<&str>,
) -> bool {
    let pr_info = match pr_number {
        // Legacy tests `log.prNumber` for truthiness (`LogSelector.tsx:432`):
        // zero hides the field, a negative number would still render.
        Some(n) if n != 0 => format!("pr #{n} {}", pr_repository.unwrap_or("")),
        _ => String::new(),
    };
    display_title.to_lowercase().contains(query)
        || git_branch.unwrap_or("").to_lowercase().contains(query)
        || tag.unwrap_or("").to_lowercase().contains(query)
        || pr_info.to_lowercase().contains(query)
}

/// Filter a session list by the title predicate, preserving input
/// (list-builder) order. An empty query is the legacy fast path:
/// `if (!searchQuery) return baseFilteredLogs` (`:421-423`) — the
/// same slice, not a re-filtered copy.
pub fn filter_sessions_by_title_query(
    sessions: &[LogSessionEntry],
    query: &str,
) -> Vec<LogSessionEntry> {
    if query.is_empty() {
        return sessions.to_vec();
    }
    let lowered = query.to_lowercase();
    sessions
        .iter()
        .filter(|entry| {
            title_search_matches(
                &lowered,
                &entry.display_title,
                entry.git_branch.as_deref(),
                entry.tag.as_deref(),
                entry.pr_number,
                entry.pr_repository.as_deref(),
            )
        })
        .cloned()
        .collect()
}

/// The Ctrl+B predicate (`LogSelector.tsx:380-399`): a strict
/// `log.gitBranch === currentBranch` equality, not the title search's
/// case-insensitive substring. Rows without a recorded branch never match.
pub fn filter_sessions_by_branch(
    sessions: &[LogSessionEntry],
    branch: &str,
) -> Vec<LogSessionEntry> {
    sessions
        .iter()
        .filter(|entry| entry.git_branch.as_deref() == Some(branch))
        .cloned()
        .collect()
}

/// The Ctrl+W predicate (`LogSelector.tsx:400-417`): while the list is scoped
/// to the current worktree, keep only rows whose `projectPath` equals the
/// current cwd (`filter(log => log.projectPath === currentCwd)`).
///
/// [`LogSessionEntry::project_path`] carries the same value in both stores:
/// the transcript's own `cwd` for a legacy row (the walker's project path is
/// the fallback when the file has none) and the recorded working directory
/// for a native row. A row without a project path never matches, which is
/// legacy's `undefined === currentCwd`.
///
/// The comparison normalizes both sides to NFC and, on Windows, lowercases
/// them and unifies path separators. Legacy compares JS strings byte-for-byte, but on Windows `git
/// worktree list` and a transcript's recorded `cwd` can disagree on
/// drive-letter case and separator while naming the same directory; the
/// picker's default view must not hide every row over that spelling.
pub fn filter_sessions_by_worktree(
    sessions: &[LogSessionEntry],
    current_cwd: &str,
) -> Vec<LogSessionEntry> {
    let current = worktree_path_key(current_cwd);
    sessions
        .iter()
        .filter(|entry| {
            entry
                .project_path
                .as_deref()
                .is_some_and(|path| worktree_path_key(path) == current)
        })
        .cloned()
        .collect()
}

/// Normalize a project path for the worktree equality: drop trailing
/// separators, apply NFC, and ignore case on Windows.
fn worktree_path_key(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let normalized = crate::config::normalize_path_nfc(std::path::Path::new(trimmed))
        .to_string_lossy()
        .into_owned();
    if cfg!(windows) {
        normalized.replace('/', "\\").to_lowercase()
    } else {
        normalized
    }
}

/// The `fmt` for `formatRelativeTimeAgo(..., { style: 'short' })`
/// (`src/utils/format.ts:144-197`), past-only surface the log list renders.
///
/// `formatRelativeTime` only uses the hand-abbreviated table for
/// `style === 'narrow'`. In the `short` arm it falls through to
/// `Intl.RelativeTimeFormat('long', 'always')`, so the doge `/resume` frame
/// says `5 hours ago`, not `5 hr. ago`, and weeks/months/years are long too.
/// The zero/sub-second arm is the one `short` form: `0 sec. ago`.
pub fn format_relative_time_short(delta_seconds: i64) -> String {
    const INTERVALS: [(i64, &str); 7] = [
        (31_536_000, "year"),
        (2_592_000, "month"),
        (604_800, "week"),
        (86_400, "day"),
        (3_600, "hour"),
        (60, "minute"),
        (1, "second"),
    ];
    for (interval_seconds, unit) in INTERVALS {
        // `unsigned_abs`, not `abs`: `i64::MIN.abs()` panics in debug builds.
        if delta_seconds.unsigned_abs() >= interval_seconds as u64 {
            let value = delta_seconds / interval_seconds;
            return if delta_seconds < 0 {
                let count = value.unsigned_abs();
                let suffix = if count == 1 { "" } else { "s" };
                format!("{count} {unit}{suffix} ago")
            } else {
                let suffix = if value == 1 { "" } else { "s" };
                format!("in {value} {unit}{suffix}")
            };
        }
    }
    if delta_seconds <= 0 {
        "0 sec. ago".to_owned()
    } else {
        "in 0 sec.".to_owned()
    }
}

/// `formatLogMetadata` (`src/utils/format.ts:203-233`): the
/// relative time + git branch + size-or-count joined with `" · "`,
/// then the optional `#tag`, `@agentSetting`, and PR tails in that
/// order. The size-or-count arm is `formatFileSize` when a `fileSize`
/// is present, `${messageCount} messages` otherwise; the file-size
/// branch delegates to the shared `attachments` helper, exactly as
/// `resume_task::format_file_size` does, rather than a third copy.
pub fn format_log_metadata(
    modified_ms: u64,
    now_ms: u64,
    git_branch: Option<&str>,
    file_size: Option<u64>,
    message_count: usize,
    tag: Option<&str>,
    agent_setting: Option<&str>,
    pr_number: Option<i64>,
    pr_repository: Option<&str>,
) -> String {
    // Legacy subtracts JS numbers; the i64 cast of an extreme u64 stamp can
    // overflow, so widen the subtraction and clamp back into the formatter's
    // domain instead of panicking in debug builds.
    let delta_ms = (modified_ms as i128) - (now_ms as i128);
    let delta_seconds = (delta_ms / 1000).clamp(i64::MIN as i128, i64::MAX as i128) as i64;
    let size_or_count = match file_size {
        Some(size) => crate::attachments::format_file_size(size as f64),
        None => format!("{message_count} messages"),
    };
    let mut parts: Vec<String> = vec![format_relative_time_short(delta_seconds)];
    if let Some(branch) = git_branch {
        if !branch.is_empty() {
            parts.push(branch.to_owned());
        }
    }
    parts.push(size_or_count);
    let mut out = parts.join(" · ");
    if let Some(tag) = tag {
        if !tag.is_empty() {
            out = format!("{out} · #{tag}");
        }
    }
    if let Some(agent) = agent_setting {
        if !agent.is_empty() {
            out = format!("{out} · @{agent}");
        }
    }
    if let Some(n) = pr_number {
        // `if (log.prNumber)` (`format.ts:228`): truthiness, not `> 0`.
        if n != 0 {
            out = match pr_repository {
                Some(repo) if !repo.is_empty() => format!("{out} · {repo}#{n}"),
                _ => format!("{out} · #{n}"),
            };
        }
    }
    out
}

/// The `getLogDisplayTitle` `||` chain (`src/utils/log.ts:30-58`)
/// over the fields the list builder has. `is_autonomous` is
/// `log.firstPrompt?.startsWith("<tick>")`; `stripped_first_prompt`
/// is `stripDisplayTagsAllowEmpty(log.firstPrompt)` (empty for
/// command-only prompts). The chain is `agentName || customTitle ||
/// summary || (useFirstPrompt ? strippedFirstPrompt : undefined)
/// || defaultTitle || (isAutonomousPrompt ? "Autonomous session"
/// : undefined) || sessionId.slice(0, 8) || ""`, then
/// `stripDisplayTags(title).trim()` — so a zero-length `agentName`
/// falls through (JS `""` is falsy) while a zero-length
/// `customTitle` does not, and an empty final title stays `""`
/// rather than becoming `"Autonomous session"`.
pub fn get_log_display_title(
    agent_name: Option<&str>,
    custom_title: Option<&str>,
    summary: Option<&str>,
    is_autonomous: bool,
    stripped_first_prompt: &str,
    default_title: Option<&str>,
    session_id: Option<&str>,
) -> String {
    let use_first_prompt = !stripped_first_prompt.is_empty() && !is_autonomous;
    let title = [
        agent_name,
        custom_title,
        summary,
        if use_first_prompt {
            Some(stripped_first_prompt)
        } else {
            None
        },
        default_title,
        if is_autonomous {
            Some("Autonomous session")
        } else {
            None
        },
        // `sessionId.slice(0, 8)` (`src/utils/log.ts:54`) counts UTF-16 code
        // units; [utf16_prefix] keeps the visible prefix identical and never
        // splits a character.
        session_id.map(|id| utf16_prefix(id, 8)),
    ]
    .into_iter()
    .flatten()
    .find(|candidate| !candidate.is_empty())
    .unwrap_or("")
    .to_owned();
    crate::bridge_init::strip_display_tags_allow_empty(&title)
}

/// `getLogDisplayTitle`'s `sessionId.slice(0, 8)` (`src/utils/log.ts:54`)
/// counts UTF-16 code units and never splits on byte budget. Take whole
/// characters up to that budget; a surrogate pair that would straddle the
/// cut is dropped rather than split, because a Rust `String` cannot hold a
/// lone surrogate.
fn utf16_prefix(text: &str, max_units: usize) -> &str {
    let mut units = 0;
    let mut end = 0;
    for (offset, ch) in text.char_indices() {
        let width = ch.len_utf16();
        if units + width > max_units {
            break;
        }
        units += width;
        end = offset + ch.len_utf8();
    }
    &text[..end]
}

/// `getLogDisplayTitle` over a [`LiteSessionMetadata`]: `agentName`
/// is absent from lite metadata, so the chain is the same `||`
/// chain over `customTitle → summary → stripped firstPrompt`,
/// with the `"No prompt"` / `"(session)"` lite fallbacks applied
/// by the caller where legacy applies them. Kept thin so a reader
/// of the list builder does not have to tuple-unpack the metadata.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn display_title_for_lite(lite: &LiteSessionMetadata, session_id: &str) -> String {
    let raw_first = lite.first_prompt_or_placeholder();
    let stripped = if raw_first == "No prompt" {
        String::new()
    } else {
        crate::bridge_init::strip_display_tags_allow_empty(raw_first)
    };
    let is_autonomous = raw_first.starts_with("<tick>");
    get_log_display_title(
        None,
        lite.custom_title.as_deref(),
        lite.summary.as_deref(),
        is_autonomous,
        &stripped,
        None,
        Some(session_id),
    )
}

/// `groupLogsBySessionId` (`LogSelector.tsx:1544-1562`): insertion order
/// across groups (`Map` iteration order), newest-first inside each group
/// (`logs.sort((a, b) => b.modified - a.modified)`), and rows without a
/// session id dropped (`if (sessionId)`).
///
/// The Rust analog keeps the first-seen group order explicitly in `order`
/// because a `BTreeMap` would sort the ids. Each group's indices are sorted
/// by `modified_ms` descending with a stable sort — the same tie behaviour
/// as `Array.prototype.sort` on the legacy `Date` values.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn group_indices_by_session_id(sessions: &[LogSessionEntry]) -> Vec<(String, Vec<usize>)> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, entry) in sessions.iter().enumerate() {
        if entry.session_id.is_empty() {
            continue;
        }
        let entry_group = groups.entry(entry.session_id.clone()).or_insert_with(|| {
            order.push(entry.session_id.clone());
            Vec::new()
        });
        entry_group.push(idx);
    }
    order
        .into_iter()
        .filter_map(|id| {
            let mut indices = groups.remove(&id)?;
            indices.sort_by(|a, b| sessions[*b].modified_ms.cmp(&sessions[*a].modified_ms));
            Some((id, indices))
        })
        .collect()
}

/// `getUniqueTags` (`LogSelector.tsx:1566-1573`): first-seen set
/// then `localeCompare` sort. The Rust analog sorts
/// case-insensitively on the *first character's* lower-cased form
/// and secondarily on the full string so `"Zebra"` precedes
/// `"apple"` — matching `localeCompare`'s case-insensitive primary
/// ordering in en-US for ASCII tags. (Legacy `localeCompare`
/// without a locale uses the runtime default, which for the CLI is
/// en-US; the sort below reproduces the observed en-US ASCII
/// behavior rather than `str::Ord`'s byte ordering.)
pub fn unique_tags_sorted(sessions: &[LogSessionEntry]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut tags: Vec<String> = Vec::new();
    for entry in sessions {
        if let Some(tag) = entry.tag.as_deref() {
            if !tag.is_empty() && seen.insert(tag.to_owned()) {
                tags.push(tag.to_owned());
            }
        }
    }
    tags.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
    tags
}

/// The `"All"` pseudo-tab prepended when the list carries any tag
/// (`LogSelector.tsx:334-343`): `hasTags ? ["All", ...uniqueTags] :
/// []`. The interactive port shows the tab row iff this returns
/// non-empty.
pub fn tag_tabs(sessions: &[LogSessionEntry]) -> Vec<String> {
    let unique = unique_tags_sorted(sessions);
    if unique.is_empty() {
        Vec::new()
    } else {
        let mut tabs = vec!["All".to_owned()];
        tabs.extend(unique);
        tabs
    }
}

/// `extractSearchableText` (`LogSelector.tsx:1503-1523`): user/
/// assistant content only, string content verbatim, array content
/// blocks joined on `" "` keeping only the `.text` blocks (thinking
/// blocks and tool names are dropped). The Rust analog is over the
/// entry's text blocks as extracted by
/// [`TranscriptEntry::text_content`] — the caller supplies the
/// block texts; this helper joins the string-block case and
/// documents the array case so the interactive port does not
/// accidentally include thinking blocks.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn extract_searchable_text(block_texts: &[&str]) -> String {
    block_texts
        .iter()
        .filter(|text| !text.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `buildSearchableText` (`LogSelector.tsx:1528-1536`): message text
/// (cropped to first 1000 + last 1000 messages above 2000, then
/// capped at 50,000 chars) with the metadata prefix
/// (`customTitle`, `summary`, `firstPrompt`, `gitBranch`, `tag`,
/// `PR #N`, `prRepository` joined on `" "`). `message_texts` is
/// the per-message searchable text (already `extract_searchable_text`
/// per entry); the helper builds the cropped vector and joins.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_searchable_text(
    message_texts: &[String],
    custom_title: Option<&str>,
    summary: Option<&str>,
    first_prompt: Option<&str>,
    git_branch: Option<&str>,
    tag: Option<&str>,
    pr_number: Option<i64>,
    pr_repository: Option<&str>,
) -> String {
    let cropped: Vec<&String> = if message_texts.len() <= DEEP_SEARCH_MAX_MESSAGES {
        message_texts.iter().collect()
    } else {
        message_texts
            .iter()
            .take(DEEP_SEARCH_CROP_SIZE)
            .chain(message_texts.iter().rev().take(DEEP_SEARCH_CROP_SIZE).rev())
            .collect()
    };
    let message_text = cropped
        .iter()
        .filter(|text| !text.is_empty())
        .cloned()
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    let metadata_parts: Vec<String> = [
        custom_title,
        summary,
        first_prompt,
        git_branch,
        tag,
        // `log.prNumber ? \`PR #${...}\` : undefined` (`LogSelector.tsx:1540`):
        // zero is falsy and contributes nothing.
        pr_number
            .filter(|n| *n != 0)
            .map(|n| format!("PR #{n}"))
            .as_deref(),
        pr_repository,
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.is_empty())
    .map(|part| part.to_owned())
    .collect();
    let full = format!("{} {}", metadata_parts.join(" "), message_text)
        .trim()
        .to_owned();
    if full.len() > DEEP_SEARCH_MAX_TEXT_LENGTH {
        // Rust string indexes are bytes: a multi-byte character straddling the
        // cap must not be split (legacy's UTF-16 `substring` never panics).
        // Snap down to the nearest char boundary.
        let mut end = DEEP_SEARCH_MAX_TEXT_LENGTH;
        while !full.is_char_boundary(end) {
            end -= 1;
        }
        full[..end].to_owned()
    } else {
        full
    }
}

/// `extractSnippet` (`LogSelector.tsx:91-109`): first
/// case-insensitive occurrence, `contextChars` on each side,
/// whitespace collapsed with `\\s+ → " "`, an `"…"` prefix when the
/// window starts mid-text and an `"…"` suffix when it ends mid-text.
///
/// `context_chars` is a byte budget, the unit this port measures it in
/// (legacy's `slice` counts UTF-16 units). Every index is snapped to a
/// character boundary and the lowercase search's offsets are mapped back
/// onto the original string, so CJK text or a character whose lowercase
/// changes byte length cannot panic a mid-character slice.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn extract_snippet(text: &str, query: &str, context_chars: usize) -> Option<Snippet> {
    if query.is_empty() || text.is_empty() {
        return None;
    }
    let lowered_text = text.to_lowercase();
    let lowered_query = query.to_lowercase();
    if lowered_query.is_empty() {
        return None;
    }
    let lowered_start = lowered_text.find(&lowered_query)?;
    let lowered_end = lowered_start + lowered_query.len();
    let boundaries = lowercase_boundaries(text);
    let match_start = original_offset_at_or_before(&boundaries, lowered_start);
    let match_end = original_offset_at_or_after(&boundaries, lowered_end);
    let snippet_start = floor_char_boundary(text, match_start.saturating_sub(context_chars));
    let snippet_end = ceil_char_boundary(
        text,
        match_end.saturating_add(context_chars).min(text.len()),
    );
    let before_raw = &text[snippet_start..match_start];
    let after_raw = &text[match_end..snippet_end];
    let before = before_raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let after = after_raw.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(Snippet {
        before: if snippet_start > 0 {
            format!("…{before}")
        } else {
            before
        },
        match_text: text[match_start..match_end].trim().to_owned(),
        after: if snippet_end < text.len() {
            format!("{after}…")
        } else {
            after
        },
    })
}

/// Lowercased byte offset → original byte offset, one pair per original
/// character boundary plus the end. `char::to_lowercase` and
/// `str::to_lowercase` agree on byte lengths (they differ only in the
/// Greek final-sigma character), so a byte found in the lowered string
/// maps back to the character that produced it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn lowercase_boundaries(text: &str) -> Vec<(usize, usize)> {
    let mut boundaries = Vec::with_capacity(text.len() + 1);
    let mut lowered_len = 0;
    for (original, character) in text.char_indices() {
        boundaries.push((lowered_len, original));
        lowered_len += character.to_lowercase().map(char::len_utf8).sum::<usize>();
    }
    boundaries.push((lowered_len, text.len()));
    boundaries
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn original_offset_at_or_before(boundaries: &[(usize, usize)], lowered_offset: usize) -> usize {
    let mut original = 0;
    for &(lowered, index) in boundaries {
        if lowered > lowered_offset {
            break;
        }
        original = index;
    }
    original
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn original_offset_at_or_after(boundaries: &[(usize, usize)], lowered_offset: usize) -> usize {
    let mut original = boundaries.last().map_or(0, |&(_, index)| index);
    for &(lowered, index) in boundaries.iter().rev() {
        if lowered < lowered_offset {
            break;
        }
        original = index;
    }
    original
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `Snippet` (`LogSelector.tsx:79-83`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct Snippet {
    pub before: String,
    pub match_text: String,
    pub after: String,
}

/// One row of the LogSelector list builder: a discovered session
/// file joined with its lite metadata and the derived fields the
/// dialog renders / filters on. Carries the sort keys (`modified_ms`
/// / `created_ms`, mirroring `LogOption.modified` /
/// `LogOption.created`) and the title-search fields, so the hot
/// filter path never touches the filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSessionEntry {
    pub session_id: String,
    pub path: std::path::PathBuf,
    pub modified_ms: u64,
    pub created_ms: u64,
    pub message_count: usize,
    pub file_size: u64,
    pub is_sidechain: bool,
    pub display_title: String,
    pub first_prompt: String,
    pub git_branch: Option<String>,
    pub tag: Option<String>,
    pub pr_number: Option<i64>,
    pub pr_repository: Option<String>,
    pub project_path: Option<String>,
}

/// The list builder: join [`LegacySessionFile`]s with their
/// [`LiteSessionMetadata`] (from
/// [`read_lite_metadata`](crate::session_jsonl::read_lite_metadata)),
/// apply legacy's `isSidechain` / `teamName` resume filter, sort by
/// `sortLogs`, and number by the final index (`value: i` after
/// sorting, `loadLogList` at `src/utils/log.ts:279-282`). Input
/// must already be the discovered set for one project (or the
/// merged set when `showAllProjects` is on); filtering by project
/// path / branch / worktree happens at the `loadLogs` call site,
/// not here.
///
/// Correctly absent from the production path by design: `/resume` lists the
/// Rust-native session store through [`entries_from_session_summaries`]
/// (`rust/tty.rs:18758`), not legacy JSONL files. This builder stays as the
/// pinned port of `loadLogList` (`src/utils/log.ts:279-282`) exercised by the
/// legacy-parity tests below — not dead code to remove.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_session_list(
    files: &[(LegacySessionFile, LiteSessionMetadata)],
) -> Vec<LogSessionEntry> {
    let mut entries: Vec<LogSessionEntry> = files
        .iter()
        .filter(|(_, lite)| !lite.is_filtered_from_resume())
        .map(|(file, lite)| {
            let raw_first = lite.first_prompt_or_placeholder();
            let stripped = if raw_first == "No prompt" {
                String::new()
            } else {
                crate::bridge_init::strip_display_tags_allow_empty(raw_first)
            };
            LogSessionEntry {
                session_id: file.session_id.clone(),
                path: file.path.clone(),
                modified_ms: file.modified_ms.unwrap_or(0),
                created_ms: file.created_ms.unwrap_or(0),
                message_count: 0,
                file_size: file.size,
                is_sidechain: lite.is_sidechain,
                display_title: display_title_for_lite(lite, &file.session_id),
                first_prompt: stripped,
                git_branch: lite.git_branch.clone(),
                tag: lite.tag.clone(),
                pr_number: lite.pr_number,
                pr_repository: lite.pr_repository.clone(),
                project_path: lite.project_path.clone(),
            }
        })
        .collect();
    sort_entries_newest_first(&mut entries);
    entries
}

/// `sortLogs` (`src/types/logs.ts:319-330`): modified newest first,
/// then created newest first, with a `None` mtime already resolved to
/// zero by [`build_session_list`]. Stable in legacy
/// (`Array.prototype.sort`) and in Rust's `sort_by`.
pub fn sort_entries_newest_first(entries: &mut [LogSessionEntry]) {
    entries.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| b.created_ms.cmp(&a.created_ms))
    });
}

/// The production `/resume` list, built from the Rust-native session
/// store's summaries instead of legacy JSONL files.
///
/// Legacy's `ResumeCommand` loads `LogOption`s from `sessionStorage`
/// and renders them through `LogSelector`; this port's `/resume`
/// restores through [`crate::session::SessionLocator`], so the
/// picker must list the same store the restore path reads. The
/// projection keeps every field the dialog renders or filters on:
///
/// * `display_title` follows the full `getLogDisplayTitle` `||` chain:
///   `name` (the custom title), then the stripped first prompt, then the
///   first eight characters of the id.
/// * `first_prompt` is [`crate::session::SessionSummary::first_prompt`],
///   the same meaningful-prompt projection the legacy list builder puts
///   in `LogOption.firstPrompt`.
/// * `modified_ms` / `created_ms` are [`crate::session::SessionSummary`]'s
///   millisecond stamps, so [`format_log_metadata`]'s relative-time
///   column is computed the same way for both stores.
/// * `message_count` feeds `formatLogMetadata`'s `${n} messages`
///   branch (there is no file-size stat on the summary path).
/// * `git_branch` is the branch recorded when the session was created,
///   the field the Ctrl+B filter compares with the checked-out branch.
/// * `current_session_id` is excluded exactly like
///   `filterResumableSessions` (`src/commands/resume/resume.tsx:191-193`)
///   excludes the running session, so `/resume` never offers itself.
///
/// The resume-with-rename row filter (`LogSelector.tsx:1485-1503`) runs
/// here too: a session with neither a custom title nor a meaningful user
/// prompt has nothing to show, so it is dropped rather than painted as a
/// bare id. `isCustomTitleEnabled()` is `true` in this build
/// (`sessionStorage.ts:473`), so the filter is always active.
///
/// A summary still carries no PR fields, so those arms stay `None`.
pub fn entries_from_session_summaries(
    summaries: &[crate::session::SessionSummary],
    current_session_id: Option<&str>,
) -> Vec<LogSessionEntry> {
    let mut entries: Vec<LogSessionEntry> = summaries
        .iter()
        .filter(|summary| current_session_id != Some(summary.id.as_str()))
        .filter(|summary| has_resume_title_or_prompt(summary))
        .map(|summary| {
            let first_prompt = summary.first_prompt.as_deref().unwrap_or_default();
            let is_autonomous = first_prompt.starts_with("<tick>");
            let stripped = crate::bridge_init::strip_display_tags_allow_empty(first_prompt);
            // The same `||` chain and tag strip the legacy dialog uses,
            // with `name` in the `customTitle` slot.
            let display_title = get_log_display_title(
                None,
                summary.name.as_deref(),
                None,
                is_autonomous,
                &stripped,
                None,
                Some(&summary.id),
            );
            LogSessionEntry {
                session_id: summary.id.clone(),
                // The picker restores by id through the session locator;
                // this field is only the legacy JSONL path and is never
                // read for a Rust-native row.
                path: std::path::PathBuf::new(),
                modified_ms: summary.updated_at,
                created_ms: summary.created_at,
                message_count: summary.message_count,
                file_size: 0,
                is_sidechain: false,
                first_prompt: stripped,
                display_title,
                git_branch: summary.git_branch.clone(),
                tag: summary.tag.clone(),
                pr_number: None,
                pr_repository: None,
                project_path: summary.working_directory.clone(),
            }
        })
        .collect();
    sort_entries_newest_first(&mut entries);
    entries
}

/// [`entries_from_session_summaries`]' counterpart for the legacy JSONL walker
/// ([`crate::list_sessions::list_sessions_impl`]).
///
/// The `/resume` picker shows both stores: the Rust-native session store and
/// the legacy `~/.doge/projects/<sanitized cwd>` transcripts the walker finds
/// for the current project (and its git worktrees). Selecting a legacy row
/// hands its id to `Action::Resume(Some(id))`, whose legacy fallback imports
/// the transcript (`resume_from_legacy` in `main.rs`) and then restores it
/// exactly like a native session.
///
/// [`crate::list_sessions::SessionInfo`] has already applied the metadata
/// precedence this dialog renders, including the `isSidechain`/`teamName`
/// filter, so `is_sidechain` is always false here. It also carries the
/// transcript path the row imports; a native row leaves `path` empty.
pub fn entries_from_session_infos(
    infos: &[crate::list_sessions::SessionInfo],
    current_session_id: Option<&str>,
) -> Vec<LogSessionEntry> {
    let mut entries: Vec<LogSessionEntry> = infos
        .iter()
        .filter(|info| current_session_id != Some(info.session_id.as_str()))
        .map(|info| {
            let first_prompt = info.first_prompt.as_deref().unwrap_or_default();
            let is_autonomous = first_prompt.starts_with("<tick>");
            let stripped = crate::bridge_init::strip_display_tags_allow_empty(first_prompt);
            let display_title = get_log_display_title(
                None,
                info.custom_title.as_deref(),
                Some(info.summary.as_str()),
                is_autonomous,
                &stripped,
                None,
                Some(&info.session_id),
            );
            LogSessionEntry {
                session_id: info.session_id.clone(),
                path: info.file_path.clone(),
                modified_ms: info.last_modified,
                created_ms: info.created_at.unwrap_or(0),
                // The lite read does not count messages; the picker renders
                // the file size for a legacy row.
                message_count: 0,
                file_size: info.file_size,
                is_sidechain: false,
                first_prompt: stripped,
                display_title,
                git_branch: info.git_branch.clone(),
                tag: info.tag.clone(),
                pr_number: None,
                pr_repository: None,
                project_path: info.cwd.clone(),
            }
        })
        .collect();
    sort_entries_newest_first(&mut entries);
    entries
}

/// Merge the two `/resume` candidate sources.
///
/// A native row wins an id collision: it is the row [`crate::session::SessionLocator`]
/// restores without an import, and an already-imported legacy transcript keeps
/// its id, so showing both would duplicate the session. The order is
/// `sortLogs` — newest `modified` first, `created` as the tie break — so the
/// merged list interleaves the two stores rather than concatenating them.
pub fn merge_entries(
    native: Vec<LogSessionEntry>,
    legacy: Vec<LogSessionEntry>,
) -> Vec<LogSessionEntry> {
    let mut seen: HashSet<String> = native
        .iter()
        .map(|entry| entry.session_id.clone())
        .collect();
    let mut merged = native;
    for entry in legacy {
        if seen.insert(entry.session_id.clone()) {
            merged.push(entry);
        }
    }
    sort_entries_newest_first(&mut merged);
    merged
}

/// `_temp2` (`LogSelector.tsx:1485-1503`): the resume-with-rename filter
/// keeps a log carrying a custom title or a first prompt. The running
/// session arm is already handled by the current-id exclusion above, and
/// `log.firstPrompt || log.customTitle` is the same predicate over the
/// summary projection.
fn has_resume_title_or_prompt(summary: &crate::session::SessionSummary) -> bool {
    summary.name.as_deref().is_some_and(|name| !name.is_empty())
        || summary
            .first_prompt
            .as_deref()
            .is_some_and(|prompt| !prompt.is_empty())
}

/// `deduplicateLogsBySessionId` (`src/utils/sessionStorage.ts`):
/// one entry per session id, keeping the newest `modified`. The
/// list builder calls this before [`build_session_list`] when the
/// discovery set may contain duplicate forks of one session
/// (legacy dedupes by file, the Rust path dedupes by id via
/// [`deduplicate_by_session_id`]).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn deduplicate_entries(entries: Vec<LogSessionEntry>) -> Vec<LogSessionEntry> {
    let mut by_id: BTreeMap<String, LogSessionEntry> = BTreeMap::new();
    for entry in entries {
        match by_id.get_mut(&entry.session_id) {
            Some(existing) => {
                if entry.modified_ms > existing.modified_ms {
                    *existing = entry;
                }
            }
            None => {
                by_id.insert(entry.session_id.clone(), entry);
            }
        }
    }
    let mut kept: Vec<LogSessionEntry> = by_id.into_values().collect();
    sort_entries_newest_first(&mut kept);
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        id: &str,
        modified_ms: u64,
        title: &str,
        git_branch: Option<&str>,
        tag: Option<&str>,
        pr_number: Option<i64>,
    ) -> LogSessionEntry {
        LogSessionEntry {
            session_id: id.to_owned(),
            path: std::path::PathBuf::from(format!("{id}.jsonl")),
            modified_ms,
            created_ms: modified_ms.saturating_sub(1_000),
            message_count: 3,
            file_size: 512,
            is_sidechain: false,
            display_title: title.to_owned(),
            first_prompt: title.to_owned(),
            git_branch: git_branch.map(|value| value.to_owned()),
            tag: tag.map(|value| value.to_owned()),
            pr_number,
            pr_repository: pr_number.map(|_| "owner/repo".to_owned()),
            project_path: Some("/repo".to_owned()),
        }
    }

    // --- sort: `sortLogs` (`src/types/logs.ts:319-330`) -------------

    #[test]
    fn sort_is_modified_desc_then_created_desc() {
        let files = vec![
            (
                LegacySessionFile {
                    path: std::path::PathBuf::from("a.jsonl"),
                    session_id: "a".to_owned(),
                    project_dir: std::path::PathBuf::new(),
                    modified_ms: Some(100),
                    created_ms: Some(90),
                    size: 0,
                },
                LiteSessionMetadata {
                    first_prompt: "alpha".to_owned(),
                    custom_title: None,
                    ..LiteSessionMetadata::default()
                },
            ),
            (
                LegacySessionFile {
                    path: std::path::PathBuf::from("b.jsonl"),
                    session_id: "b".to_owned(),
                    project_dir: std::path::PathBuf::new(),
                    modified_ms: Some(200),
                    created_ms: Some(10),
                    size: 0,
                },
                LiteSessionMetadata {
                    first_prompt: "beta".to_owned(),
                    custom_title: None,
                    ..LiteSessionMetadata::default()
                },
            ),
            (
                LegacySessionFile {
                    path: std::path::PathBuf::from("c.jsonl"),
                    session_id: "c".to_owned(),
                    project_dir: std::path::PathBuf::new(),
                    modified_ms: Some(200),
                    created_ms: Some(80),
                    size: 0,
                },
                LiteSessionMetadata {
                    first_prompt: "gamma".to_owned(),
                    custom_title: None,
                    ..LiteSessionMetadata::default()
                },
            ),
        ];
        let list = build_session_list(&files);
        assert_eq!(list.len(), 3);
        // modified desc: b and c (200) before a (100); tie broken
        // by created desc: c (80) before b (10).
        assert_eq!(list[0].session_id, "c");
        assert_eq!(list[1].session_id, "b");
        assert_eq!(list[2].session_id, "a");
    }

    #[test]
    fn sort_puts_missing_mtime_at_the_epoch() {
        let files = vec![
            (
                LegacySessionFile {
                    path: std::path::PathBuf::from("a.jsonl"),
                    session_id: "a".to_owned(),
                    project_dir: std::path::PathBuf::new(),
                    modified_ms: None,
                    created_ms: None,
                    size: 0,
                },
                LiteSessionMetadata {
                    first_prompt: "old".to_owned(),
                    ..LiteSessionMetadata::default()
                },
            ),
            (
                LegacySessionFile {
                    path: std::path::PathBuf::from("b.jsonl"),
                    session_id: "b".to_owned(),
                    project_dir: std::path::PathBuf::new(),
                    modified_ms: Some(1),
                    created_ms: Some(1),
                    size: 0,
                },
                LiteSessionMetadata {
                    first_prompt: "new".to_owned(),
                    ..LiteSessionMetadata::default()
                },
            ),
        ];
        let list = build_session_list(&files);
        assert_eq!(list[0].session_id, "b");
        assert_eq!(list[1].session_id, "a");
    }

    #[test]
    fn list_drops_sidechain_and_team_sessions() {
        let files = vec![
            (
                LegacySessionFile {
                    path: std::path::PathBuf::from("a.jsonl"),
                    session_id: "keep".to_owned(),
                    project_dir: std::path::PathBuf::new(),
                    modified_ms: Some(300),
                    created_ms: Some(1),
                    size: 0,
                },
                LiteSessionMetadata {
                    first_prompt: "kept".to_owned(),
                    ..LiteSessionMetadata::default()
                },
            ),
            (
                LegacySessionFile {
                    path: std::path::PathBuf::from("b.jsonl"),
                    session_id: "drop-side".to_owned(),
                    project_dir: std::path::PathBuf::new(),
                    modified_ms: Some(400),
                    created_ms: Some(1),
                    size: 0,
                },
                LiteSessionMetadata {
                    first_prompt: "dropped".to_owned(),
                    is_sidechain: true,
                    ..LiteSessionMetadata::default()
                },
            ),
            (
                LegacySessionFile {
                    path: std::path::PathBuf::from("c.jsonl"),
                    session_id: "drop-team".to_owned(),
                    project_dir: std::path::PathBuf::new(),
                    modified_ms: Some(500),
                    created_ms: Some(1),
                    size: 0,
                },
                LiteSessionMetadata {
                    first_prompt: "dropped".to_owned(),
                    team_name: Some("teammate".to_owned()),
                    ..LiteSessionMetadata::default()
                },
            ),
        ];
        let list = build_session_list(&files);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].session_id, "keep");
    }

    // --- title chain: `getLogDisplayTitle` --------------------------

    #[test]
    fn title_chain_is_a_falsy_or_chain() {
        // agentName is falsy when empty, so customTitle wins.
        assert_eq!(
            get_log_display_title(
                Some(""),
                Some("my title"),
                Some("summary"),
                false,
                "prompt",
                None,
                Some("abcdef123456")
            ),
            "my title"
        );
        // An empty customTitle would also fall through in JS; the
        // port matches: `Some("")` is dropped by the find.
        assert_eq!(
            get_log_display_title(None, Some(""), Some("summary"), false, "prompt", None, None),
            "summary"
        );
        // A command-only prompt (`/clear`, whole content tag-wrapped)
        // strips to "", so the chain falls to the truncated id.
        assert_eq!(
            get_log_display_title(None, None, None, false, "", None, Some("abcdef123456")),
            "abcdef12"
        );
    }

    #[test]
    fn session_id_title_prefix_counts_utf16_units_without_panicking() {
        // A byte slice at offset 8 landed inside a CJK character and
        // panicked; `slice(0, 8)` counts UTF-16 units.
        assert_eq!(
            get_log_display_title(None, None, None, false, "", None, Some("会话abcdefgh")),
            "会话abcdef"
        );
        assert_eq!(
            get_log_display_title(None, None, None, false, "", None, Some("12345678")),
            "12345678"
        );
        assert_eq!(
            get_log_display_title(None, None, None, false, "", None, Some("abc")),
            "abc"
        );
        // A surrogate pair that would straddle the cut is dropped whole: a
        // Rust String cannot hold the lone surrogate JS would produce.
        assert_eq!(
            get_log_display_title(None, None, None, false, "", None, Some("1234567\u{1f600}")),
            "1234567"
        );
    }

    #[test]
    fn autonomous_prompt_title_is_exact() {
        // `<tick>` prompt with no other title renders the exact
        // literal; a summary (earlier in the chain) still wins.
        assert_eq!(
            get_log_display_title(None, None, None, true, "", None, None),
            "Autonomous session"
        );
        assert_eq!(
            get_log_display_title(None, None, Some("real summary"), true, "", None, None),
            "real summary"
        );
    }

    // --- search: `LogSelector.tsx:428-434` --------------------------

    #[test]
    fn title_search_matches_all_four_fields_case_insensitively() {
        let base = entry(
            "id1",
            100,
            "Hello World",
            Some("main"),
            Some("infra"),
            Some(12),
        );
        // Title arm.
        assert!(title_search_matches(
            "hello",
            &base.display_title,
            base.git_branch.as_deref(),
            base.tag.as_deref(),
            base.pr_number,
            base.pr_repository.as_deref()
        ));
        // Branch arm.
        assert!(title_search_matches(
            "main",
            &base.display_title,
            base.git_branch.as_deref(),
            base.tag.as_deref(),
            base.pr_number,
            base.pr_repository.as_deref()
        ));
        // Tag arm.
        assert!(title_search_matches(
            "infra",
            &base.display_title,
            base.git_branch.as_deref(),
            base.tag.as_deref(),
            base.pr_number,
            base.pr_repository.as_deref()
        ));
        // PR arm: `pr #12 owner/repo`.
        assert!(title_search_matches(
            "pr #12",
            &base.display_title,
            base.git_branch.as_deref(),
            base.tag.as_deref(),
            base.pr_number,
            base.pr_repository.as_deref()
        ));
        assert!(!title_search_matches(
            "nope",
            &base.display_title,
            base.git_branch.as_deref(),
            base.tag.as_deref(),
            base.pr_number,
            base.pr_repository.as_deref()
        ));
    }

    #[test]
    fn pr_info_formats_without_repository() {
        let base = entry("id1", 100, "Title", None, None, Some(7));
        let base_no_repo = LogSessionEntry {
            pr_repository: None,
            ..base
        };
        // `pr #7 ` with trailing space — the legacy
        // `` `pr #${prNumber} ${prRepository ?? ""}` `` form.
        assert!(title_search_matches(
            "pr #7",
            &base_no_repo.display_title,
            None,
            None,
            base_no_repo.pr_number,
            None
        ));
    }

    #[test]
    fn pr_number_uses_js_truthiness() {
        // `log.prNumber ? … : ""` (LogSelector.tsx:432, format.ts:228,
        // :1531): zero is falsy and hidden, a negative number is truthy.
        assert!(!title_search_matches(
            "pr #0",
            "Title",
            None,
            None,
            Some(0),
            Some("owner/repo")
        ));
        assert!(title_search_matches(
            "pr #-3",
            "Title",
            None,
            None,
            Some(-3),
            Some("owner/repo")
        ));

        let now = 1_000_000u64;
        assert_eq!(
            format_log_metadata(
                now,
                now,
                None,
                None,
                1,
                None,
                None,
                Some(0),
                Some("owner/repo")
            ),
            "0 sec. ago · 1 messages"
        );
        assert!(
            format_log_metadata(
                now,
                now,
                None,
                None,
                1,
                None,
                None,
                Some(-3),
                Some("owner/repo")
            )
            .ends_with("owner/repo#-3")
        );

        assert_eq!(
            build_searchable_text(
                &[],
                None,
                None,
                None,
                None,
                None,
                Some(0),
                Some("owner/repo")
            ),
            "owner/repo"
        );
        assert_eq!(
            build_searchable_text(&[], None, None, None, None, None, Some(-3), None),
            "PR #-3"
        );
    }

    #[test]
    fn empty_query_returns_the_same_slice_in_order() {
        let sessions = vec![
            entry("a", 300, "first", None, None, None),
            entry("b", 200, "second", None, None, None),
        ];
        let filtered = filter_sessions_by_title_query(&sessions, "");
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].session_id, "a");
    }

    #[test]
    fn filter_preserves_list_order() {
        let sessions = vec![
            entry("a", 300, "alpha", None, None, None),
            entry("b", 200, "beta", None, None, None),
            entry("c", 100, "alphabetic", None, None, None),
        ];
        let filtered = filter_sessions_by_title_query(&sessions, "ALPH");
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].session_id, "a");
        assert_eq!(filtered[1].session_id, "c");
    }

    // --- grouping / tags --------------------------------------------

    #[test]
    fn group_preserves_first_seen_order_and_sorts_within_group() {
        let sessions = vec![
            entry("s1", 100, "old s1", None, None, None),
            entry("s2", 400, "s2", None, None, None),
            entry("s1", 300, "new s1", None, None, None),
            // Legacy drops rows without a session id (`if (sessionId)`).
            entry("", 500, "no id", None, None, None),
        ];
        let groups = group_indices_by_session_id(&sessions);
        // First-seen order: s1 (index 0) then s2 (index 1); the empty id
        // never becomes a group.
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "s1");
        assert_eq!(groups[1].0, "s2");
        // `logs.sort((a, b) => b.modified - a.modified)`: newest first.
        assert_eq!(groups[0].1, vec![2, 0]);
        assert_eq!(groups[1].1, vec![1]);
    }

    #[test]
    fn group_sort_is_stable_for_equal_timestamps() {
        let sessions = vec![
            entry("s", 100, "first", None, None, None),
            entry("s", 100, "second", None, None, None),
        ];
        assert_eq!(group_indices_by_session_id(&sessions)[0].1, vec![0, 1]);
    }

    #[test]
    fn unique_tags_sort_locale_compare_not_byte_order() {
        let sessions = vec![
            entry("a", 100, "x", None, Some("apple"), None),
            entry("b", 90, "y", None, Some("Zebra"), None),
            entry("c", 80, "z", None, Some("apple"), None),
        ];
        // "Zebra" precedes "apple": localeCompare's
        // case-insensitive primary ordering, not `str::Ord`.
        assert_eq!(unique_tags_sorted(&sessions), vec!["apple", "Zebra"]);
    }

    #[test]
    fn tag_tabs_prepends_all_only_when_tags_exist() {
        let plain = vec![entry("a", 100, "x", None, None, None)];
        assert!(tag_tabs(&plain).is_empty());
        let tagged = vec![entry("a", 100, "x", None, Some("infra"), None)];
        assert_eq!(tag_tabs(&tagged), vec!["All", "infra"]);
    }

    // --- relative time / metadata -----------------------------------

    #[test]
    fn relative_time_short_matches_the_bun_probe() {
        assert_eq!(format_relative_time_short(-5), "5 seconds ago");
        assert_eq!(format_relative_time_short(-65), "1 minute ago");
        assert_eq!(format_relative_time_short(-7_200), "2 hours ago");
        assert_eq!(format_relative_time_short(-259_200), "3 days ago");
        assert_eq!(format_relative_time_short(-1_209_600), "2 weeks ago");
        assert_eq!(format_relative_time_short(-2_592_000), "1 month ago");
        assert_eq!(format_relative_time_short(-31_536_000), "1 year ago");
        assert_eq!(format_relative_time_short(0), "0 sec. ago");
        assert_eq!(format_relative_time_short(60), "in 1 minute");
    }

    #[test]
    fn metadata_join_matches_legacy_order() {
        let now_ms = 1_000_000_000_000u64;
        let modified_ms = now_ms - 3_600_000; // 1h ago
        let out = format_log_metadata(
            modified_ms,
            now_ms,
            Some("main"),
            None,
            42,
            Some("infra"),
            Some("planner"),
            Some(12),
            Some("owner/repo"),
        );
        assert_eq!(
            out,
            "1 hour ago · main · 42 messages · #infra · @planner · owner/repo#12"
        );
        // Without file size and without options, just count.
        let bare = format_log_metadata(modified_ms, now_ms, None, None, 1, None, None, None, None);
        assert_eq!(bare, "1 hour ago · 1 messages");
    }

    // --- searchable text / snippets ---------------------------------

    #[test]
    fn searchable_text_crops_and_caps() {
        let long_messages: Vec<String> = (0..3000).map(|i| format!("m{i}")).collect();
        let text = build_searchable_text(
            &long_messages,
            Some("title"),
            None,
            None,
            None,
            None,
            Some(3),
            Some("owner/repo"),
        );
        // Metadata prefix first, then the cropped messages, capped.
        assert!(text.starts_with("title PR #3 owner/repo"));
        assert!(text.len() <= DEEP_SEARCH_MAX_TEXT_LENGTH);
        // Crop kept the last message (`m2999`).
        assert!(text.contains("m2999"));
    }

    #[test]
    fn extract_snippet_window_and_ellipsis() {
        let text = "the quick brown fox jumps over the lazy dog";
        let snippet = extract_snippet(text, "fox", 5).expect("fox snippet");
        assert_eq!(snippet.match_text, "fox");
        // "fox" at index 16, window [11, 24): before_raw = "rown "
        // (window starts mid-word), after_raw = " jump".
        assert_eq!(snippet.before.trim_start_matches('…'), "rown");
        assert!(snippet.after.starts_with("jump"));
        // No match at the start: no leading ellipsis. With the query
        // at offset 0, `snippetStart == 0` so no `…` prefix.
        let head = extract_snippet("hello world", "hello", 5).expect("head");
        assert!(!head.before.starts_with('…'));
        // Query longer than the text: no match.
        assert!(extract_snippet("short", "a longer query", 5).is_none());
    }

    // --- the Rust-native summary adapter ---------------------------

    fn summary(
        id: &str,
        name: Option<&str>,
        first_prompt: Option<&str>,
        updated_at: u64,
        created_at: u64,
        tag: Option<&str>,
        message_count: usize,
        cwd: Option<&str>,
    ) -> crate::session::SessionSummary {
        crate::session::SessionSummary {
            id: id.to_owned(),
            name: name.map(str::to_owned),
            created_at,
            updated_at,
            tag: tag.map(str::to_owned),
            first_prompt: first_prompt.map(str::to_owned),
            git_branch: None,
            message_count,
            rich_message_count: 0,
            working_directory: cwd.map(str::to_owned),
            worktree: None,
            checkpoint_count: 0,
            migration_warning_count: 0,
            transcript_entry_count: 0,
            has_compact_boundary: false,
        }
    }

    #[test]
    fn deduped_resume_rows_make_legacy_groups_singletons() {
        // `deduplicateLogsBySessionId` (`sessionStorage.ts:5001-5014`) runs
        // before LogSelector in both resume loaders, so the grouping pass
        // sees one row per id and can never paint a fork group. The Rust
        // store has one file per id; `deduplicate_entries` is that same
        // guard for any merged list.
        let summaries = vec![
            summary("same-id", Some("newer"), None, 300, 100, None, 1, None),
            summary("same-id", Some("older"), None, 200, 50, None, 1, None),
            summary("other-id", Some("other"), None, 100, 25, None, 1, None),
        ];
        let entries = deduplicate_entries(entries_from_session_summaries(&summaries, None));
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries
                .iter()
                .find(|entry| entry.session_id == "same-id")
                .map(|entry| entry.display_title.as_str()),
            Some("newer")
        );
        assert!(
            group_indices_by_session_id(&entries)
                .iter()
                .all(|(_, indices)| indices.len() == 1),
            "legacy's TreeSelect fork groups cannot render a group row here"
        );
    }

    #[test]
    fn summary_adapter_projects_title_tag_count_and_cwd() {
        let summaries = vec![
            summary(
                "abcdef1234567890",
                Some("My named session"),
                None,
                300,
                100,
                Some("infra"),
                42,
                Some("E:/repo"),
            ),
            // The resume-with-rename filter keeps this row because the
            // raw prompt is non-empty, but the command-only prompt strips
            // to empty, so the title still falls back to the id.
            summary(
                "fedcba9876543210",
                None,
                Some("<command-name>/clear</command-name>"),
                200,
                50,
                None,
                3,
                None,
            ),
        ];
        let entries = entries_from_session_summaries(&summaries, None);
        assert_eq!(entries.len(), 2);
        // newest first
        assert_eq!(entries[0].session_id, "abcdef1234567890");
        assert_eq!(entries[0].display_title, "My named session");
        assert_eq!(entries[0].message_count, 42);
        assert_eq!(entries[0].tag.as_deref(), Some("infra"));
        assert_eq!(entries[0].project_path.as_deref(), Some("E:/repo"));
        // a command-only prompt falls back to the first eight id characters
        assert_eq!(entries[1].display_title, "fedcba98");
        assert_eq!(entries[1].first_prompt, "");
        assert_eq!(entries[1].tag, None);
    }

    // --- the legacy JSONL walker adapter ---------------------------

    fn session_info(
        id: &str,
        summary: &str,
        custom_title: Option<&str>,
        first_prompt: Option<&str>,
        modified_ms: u64,
        created_at: Option<u64>,
        tag: Option<&str>,
        cwd: Option<&str>,
    ) -> crate::list_sessions::SessionInfo {
        crate::list_sessions::SessionInfo {
            session_id: id.to_owned(),
            summary: summary.to_owned(),
            last_modified: modified_ms,
            file_size: 1_024,
            custom_title: custom_title.map(str::to_owned),
            first_prompt: first_prompt.map(str::to_owned),
            git_branch: None,
            cwd: cwd.map(str::to_owned),
            tag: tag.map(str::to_owned),
            created_at,
            file_path: std::path::PathBuf::from(format!("{id}.jsonl")),
        }
    }

    #[test]
    fn walker_adapter_carries_path_title_and_size() {
        let infos = vec![
            session_info(
                "aaaaaaaa-1111-4111-8111-111111111111",
                "user title",
                Some("user title"),
                Some("first prompt"),
                300,
                Some(250),
                Some("infra"),
                Some("E:/repo"),
            ),
            session_info(
                "bbbbbbbb-2222-4222-8222-222222222222",
                "summary only",
                None,
                None,
                200,
                None,
                None,
                None,
            ),
        ];
        let entries = entries_from_session_infos(&infos, None);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].display_title, "user title");
        assert_eq!(entries[0].first_prompt, "first prompt");
        assert_eq!(entries[0].file_size, 1_024);
        assert_eq!(
            entries[0].path,
            std::path::PathBuf::from("aaaaaaaa-1111-4111-8111-111111111111.jsonl")
        );
        assert_eq!(entries[0].created_ms, 250);
        assert_eq!(entries[0].tag.as_deref(), Some("infra"));
        assert_eq!(entries[0].project_path.as_deref(), Some("E:/repo"));
        // A summary-only row still renders its summary as the title, and a
        // missing `createdAt` reads as the epoch.
        assert_eq!(entries[1].display_title, "summary only");
        assert_eq!(entries[1].first_prompt, "");
        assert_eq!(entries[1].created_ms, 0);
    }

    #[test]
    fn walker_adapter_excludes_the_running_session() {
        let infos = vec![
            session_info(
                "current",
                "current",
                None,
                Some("current"),
                300,
                None,
                None,
                None,
            ),
            session_info("other", "other", None, Some("other"), 200, None, None, None),
        ];
        let entries = entries_from_session_infos(&infos, Some("current"));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].session_id, "other");
    }

    #[test]
    fn merge_entries_keeps_the_native_row_on_an_id_collision() {
        let native = vec![entry("shared", 100, "native title", None, None, None)];
        let legacy = vec![
            entry("shared", 900, "legacy title", None, None, None),
            entry("legacy-only", 800, "legacy only", None, None, None),
        ];
        let merged = merge_entries(native, legacy);
        assert_eq!(merged.len(), 2);
        // `sortLogs` interleaves the stores: the legacy-only row is newer.
        assert_eq!(merged[0].session_id, "legacy-only");
        assert_eq!(merged[1].session_id, "shared");
        assert_eq!(merged[1].display_title, "native title");
    }

    #[test]
    fn summary_adapter_excludes_the_running_session() {
        let summaries = vec![
            summary(
                "current-session",
                Some("current"),
                None,
                300,
                100,
                None,
                1,
                None,
            ),
            summary("other-session", Some("other"), None, 200, 50, None, 1, None),
        ];
        let entries = entries_from_session_summaries(&summaries, Some("current-session"));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].session_id, "other-session");
        // the adapter's rows are searchable by the same title predicate —
        // `name` is the display title, so a query matches it.
        let filtered = filter_sessions_by_title_query(&entries, "OTH");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].session_id, "other-session");
    }

    #[test]
    fn summary_adapter_metadata_uses_the_same_formatter() {
        let summaries = vec![summary(
            "abcdef1234567890",
            Some("named"),
            None,
            1_000_000,
            900_000,
            Some("infra"),
            7,
            None,
        )];
        let entries = entries_from_session_summaries(&summaries, None);
        assert_eq!(
            format_log_metadata(
                entries[0].modified_ms,
                1_000_000 + 3_600_000,
                entries[0].git_branch.as_deref(),
                None,
                entries[0].message_count,
                entries[0].tag.as_deref(),
                None,
                None,
                None,
            ),
            "1 hour ago · 7 messages · #infra"
        );
    }

    #[test]
    fn summary_adapter_titles_from_the_first_prompt_and_drops_empty_rows() {
        let summaries = vec![
            summary(
                "prompt-title",
                None,
                Some("Fix the parser"),
                300,
                100,
                None,
                2,
                None,
            ),
            // `_temp2` (`LogSelector.tsx:1485-1503`): no custom title and
            // no first prompt means there is nothing to show.
            summary("empty-session", None, None, 200, 50, None, 0, None),
            // A title keeps a session even before its first turn.
            summary("named-empty", Some("Named"), None, 100, 25, None, 0, None),
        ];
        let entries = entries_from_session_summaries(&summaries, None);
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .all(|entry| entry.session_id != "empty-session")
        );
        let prompt = entries
            .iter()
            .find(|entry| entry.session_id == "prompt-title")
            .expect("prompt-titled row kept");
        assert_eq!(prompt.display_title, "Fix the parser");
        assert_eq!(prompt.first_prompt, "Fix the parser");
        assert!(
            entries
                .iter()
                .any(|entry| entry.session_id == "named-empty")
        );
    }

    #[test]
    fn summary_adapter_titles_an_autonomous_tick_prompt() {
        let summaries = vec![summary(
            "tick-id",
            None,
            Some("<tick>2026-01-01</tick>"),
            300,
            100,
            None,
            1,
            None,
        )];
        let entries = entries_from_session_summaries(&summaries, None);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].display_title, "Autonomous session");
    }

    #[test]
    fn summary_adapter_carries_the_recorded_branch() {
        let mut summaries = vec![summary(
            "on-branch",
            None,
            Some("prompt"),
            300,
            100,
            None,
            1,
            None,
        )];
        summaries[0].git_branch = Some("main".to_owned());
        let entries = entries_from_session_summaries(&summaries, None);
        assert_eq!(entries[0].git_branch.as_deref(), Some("main"));
        assert_eq!(filter_sessions_by_branch(&entries, "main").len(), 1);
        assert!(filter_sessions_by_branch(&entries, "feature").is_empty());
    }

    #[test]
    fn branch_filter_is_a_strict_equality() {
        let sessions = vec![
            entry("a", 300, "a", Some("main"), None, None),
            entry("b", 200, "b", Some("Main"), None, None),
            entry("c", 100, "c", None, None, None),
        ];
        // `log.gitBranch === currentBranch` (`LogSelector.tsx:380-399`)
        // is case-sensitive and never matches an absent branch.
        let filtered = filter_sessions_by_branch(&sessions, "main");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].session_id, "a");
        assert_eq!(
            filter_sessions_by_branch(&sessions, "Main")[0].session_id,
            "b"
        );
        assert!(filter_sessions_by_branch(&sessions, "").is_empty());
    }

    #[test]
    fn branch_filter_keeps_merged_legacy_rows_by_their_recorded_branch() {
        // `/resume` lists both the native store and the legacy JSONL walker
        // (`tty::load_session_picker` -> `merge_entries`). A legacy row keeps
        // the `gitBranch` the walker read; a transcript written without one
        // stays branchless and never matches, exactly like legacy's strict
        // `log.gitBranch === currentBranch` (`LogSelector.tsx:380-399`).
        let native = vec![entry(
            "native-on-branch",
            400,
            "native on branch",
            Some("r139-picker-branch"),
            None,
            None,
        )];
        let mut legacy_on_branch = session_info(
            "legacy-on-branch",
            "legacy on branch",
            None,
            Some("legacy on-branch prompt"),
            300,
            Some(250),
            None,
            None,
        );
        legacy_on_branch.git_branch = Some("r139-picker-branch".to_owned());
        let mut legacy_off_branch = session_info(
            "legacy-off-branch",
            "legacy off branch",
            None,
            Some("legacy off-branch prompt"),
            200,
            None,
            None,
            None,
        );
        legacy_off_branch.git_branch = Some("other-branch".to_owned());
        // The walker leaves `git_branch` unset when the transcript has no
        // `gitBranch` line; this is legacy data, not a projection loss.
        let legacy_branchless = session_info(
            "legacy-branchless",
            "legacy branchless",
            None,
            Some("legacy branchless prompt"),
            100,
            None,
            None,
            None,
        );
        let legacy = entries_from_session_infos(
            &[legacy_off_branch, legacy_on_branch, legacy_branchless],
            None,
        );

        let filtered =
            filter_sessions_by_branch(&merge_entries(native, legacy), "r139-picker-branch");
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].session_id, "native-on-branch");
        assert_eq!(filtered[1].session_id, "legacy-on-branch");
        assert_eq!(
            filtered[1].git_branch.as_deref(),
            Some("r139-picker-branch")
        );
        assert!(
            filtered
                .iter()
                .all(|entry| entry.git_branch.as_deref() == Some("r139-picker-branch")),
            "the off-branch and branchless legacy rows must be filtered out"
        );
    }

    #[test]
    fn worktree_filter_matches_the_rows_recorded_project_path() {
        let mut current = entry("current", 300, "current", None, None, None);
        current.project_path = Some("E:/repo".to_owned());
        let mut linked = entry("linked", 200, "linked", None, None, None);
        linked.project_path = Some("E:/repo-worktree".to_owned());
        let mut child = entry("child", 150, "child", None, None, None);
        // A trailing separator still names the same directory.
        child.project_path = Some("E:/repo/".to_owned());
        let mut missing = entry("missing", 100, "missing", None, None, None);
        missing.project_path = None;
        let sessions = vec![current, linked, child, missing];

        // `filter(log => log.projectPath === currentCwd)`
        // (`LogSelector.tsx:400-417`).
        let filtered = filter_sessions_by_worktree(&sessions, "E:/repo");
        let ids: Vec<&str> = filtered
            .iter()
            .map(|entry| entry.session_id.as_str())
            .collect();
        assert_eq!(ids, vec!["current", "child"]);
        assert!(
            filter_sessions_by_worktree(&sessions, "E:/other").is_empty(),
            "a row from another worktree never matches"
        );
        assert!(
            filter_sessions_by_worktree(&sessions, "E:/repo-").is_empty(),
            "the equality must not degrade to a prefix match"
        );
    }

    #[test]
    fn worktree_filter_ignores_drive_letter_case_on_windows() {
        let mut row = entry("row", 300, "row", None, None, None);
        row.project_path = Some("E:/Repo".to_owned());
        let filtered = filter_sessions_by_worktree(&[row], "e:/repo");
        if cfg!(windows) {
            assert_eq!(filtered.len(), 1);
            assert_eq!(filtered[0].session_id, "row");
        } else {
            assert!(
                filtered.is_empty(),
                "legacy's string equality is case-sensitive on POSIX"
            );
        }
    }

    #[test]
    fn worktree_filter_unifies_git_and_native_separators_on_windows() {
        let mut git_path = entry("git", 300, "git path", None, None, None);
        git_path.project_path =
            Some("E:/codeness/codeness rust/target/lane-r120-tuipty/resume-worktree-linked".into());
        let mut native_path = entry("native", 200, "native path", None, None, None);
        native_path.project_path = Some(
            r"E:\codeness\codeness rust\target\lane-r120-tuipty\resume-worktree-linked".into(),
        );
        let sessions = [git_path, native_path];
        let cwd = r"E:\codeness\codeness rust\target\lane-r120-tuipty\resume-worktree-linked";
        let filtered = filter_sessions_by_worktree(&sessions, cwd);

        if cfg!(windows) {
            assert_eq!(
                filtered
                    .iter()
                    .map(|entry| entry.session_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["git", "native"]
            );
        } else {
            assert_eq!(
                filtered
                    .iter()
                    .map(|entry| entry.session_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["native"],
                "POSIX keeps the legacy separator-sensitive equality"
            );
        }
    }

    #[test]
    fn worktree_filter_keeps_legacy_walker_rows_by_their_recorded_cwd() {
        // A legacy row's project path is the transcript's own `cwd`, with the
        // walker's project directory as the fallback (`parse_session_info_from_lite`:
        // `cwd || projectPath`). Both stores therefore feed the same predicate.
        let native = entries_from_session_summaries(
            &[
                summary(
                    "native-here",
                    Some("native here"),
                    None,
                    300,
                    100,
                    None,
                    1,
                    Some("E:/repo"),
                ),
                summary(
                    "native-elsewhere",
                    Some("native elsewhere"),
                    None,
                    200,
                    50,
                    None,
                    1,
                    Some("E:/other"),
                ),
            ],
            None,
        );
        let legacy = entries_from_session_infos(
            &[
                session_info(
                    "legacy-here",
                    "legacy here",
                    None,
                    Some("legacy prompt"),
                    250,
                    None,
                    None,
                    Some("E:/repo"),
                ),
                session_info(
                    "legacy-elsewhere",
                    "legacy elsewhere",
                    None,
                    Some("legacy prompt"),
                    150,
                    None,
                    None,
                    Some("E:/other"),
                ),
            ],
            None,
        );
        let merged = merge_entries(native, legacy);
        let filtered = filter_sessions_by_worktree(&merged, "E:/repo");
        let ids: Vec<&str> = filtered
            .iter()
            .map(|entry| entry.session_id.as_str())
            .collect();
        assert_eq!(ids, vec!["native-here", "legacy-here"]);
    }

    #[test]
    fn deduplicate_keeps_newest_per_session() {
        let entries = vec![
            entry("s1", 100, "old", None, None, None),
            entry("s1", 300, "new", None, None, None),
            entry("s2", 200, "s2", None, None, None),
        ];
        let kept = deduplicate_entries(entries);
        assert_eq!(kept.len(), 2);
        // Newest-first overall: s1 (300), then s2 (200).
        assert_eq!(kept[0].session_id, "s1");
        assert_eq!(kept[0].display_title, "new");
        assert_eq!(kept[1].session_id, "s2");
    }

    // --- empty / oversized lists -----------------------------------------

    #[test]
    fn empty_list_survives_every_filter_and_builder() {
        assert!(build_session_list(&[]).is_empty());
        let mut empty: Vec<LogSessionEntry> = Vec::new();
        sort_entries_newest_first(&mut empty);
        assert!(empty.is_empty());
        assert!(tag_tabs(&empty).is_empty());
        assert!(unique_tags_sorted(&empty).is_empty());
        assert!(group_indices_by_session_id(&empty).is_empty());
        assert!(deduplicate_entries(empty.clone()).is_empty());
        assert!(filter_sessions_by_title_query(&empty, "x").is_empty());
        assert!(filter_sessions_by_branch(&empty, "main").is_empty());
        assert!(filter_sessions_by_worktree(&empty, "E:/repo").is_empty());
        // The metadata formatter still answers for a zero-row list.
        assert_eq!(
            format_log_metadata(0, 0, None, None, 0, None, None, None, None),
            "0 sec. ago · 0 messages"
        );
    }

    #[test]
    fn two_thousand_rows_sort_filter_and_dedupe_without_panicking() {
        let many: Vec<LogSessionEntry> = (0..2_000u64)
            .map(|index| {
                entry(
                    &format!("s{}", index % 500),
                    index,
                    &format!("title {index}"),
                    (index % 2 == 0).then_some("main"),
                    (index % 3 == 0).then_some("infra"),
                    None,
                )
            })
            .collect();
        let mut sorted = many.clone();
        sort_entries_newest_first(&mut sorted);
        assert_eq!(sorted.first().unwrap().modified_ms, 1_999);
        assert_eq!(sorted.last().unwrap().modified_ms, 0);
        assert_eq!(deduplicate_entries(many.clone()).len(), 500);
        assert_eq!(filter_sessions_by_title_query(&many, "title 1999").len(), 1);
        assert_eq!(filter_sessions_by_branch(&many, "main").len(), 1_000);
        assert_eq!(tag_tabs(&many), vec!["All".to_owned(), "infra".to_owned()]);
        // Every row keeps its own id while grouping; no index is reused.
        let groups = group_indices_by_session_id(&many);
        assert_eq!(groups.len(), 500);
        assert_eq!(
            groups.iter().map(|(_, rows)| rows.len()).sum::<usize>(),
            2_000
        );
    }

    #[test]
    fn metadata_survives_extreme_timestamps() {
        // The old i64 subtraction overflowed for a u64 stamp above i64::MAX
        // against a small `now`.
        let out = format_log_metadata(u64::MAX, 0, None, None, 0, None, None, None, None);
        assert!(out.ends_with("0 messages"), "{out}");
        let out = format_log_metadata(0, u64::MAX, None, None, 0, None, None, None, None);
        assert!(out.ends_with("0 messages"), "{out}");
        // `i64::MIN.abs()` panicked; both formatters must answer instead.
        assert!(format_relative_time_short(i64::MIN).ends_with(" ago"));
        assert!(format_relative_time_short(i64::MAX).starts_with("in "));
    }

    #[test]
    fn snippet_window_snaps_to_char_boundaries() {
        // ASCII query inside CJK text, one-byte context: `match_start - 1`
        // lands inside `語`, which the old byte slice panicked on.
        let text = "日本語abc英語";
        let snippet = extract_snippet(text, "abc", 1).expect("abc snippet");
        assert_eq!(snippet.match_text, "abc");
        assert!(snippet.before.starts_with('…'), "{snippet:?}");
        assert!(snippet.after.ends_with('…'), "{snippet:?}");

        // CJK query, no context: the match is exact and both sides mark
        // the cut with the ellipsis.
        let snippet = extract_snippet("前後テスト後", "テスト", 0).expect("cjk snippet");
        assert_eq!(snippet.match_text, "テスト");
        assert_eq!(snippet.before, "…");
        assert_eq!(snippet.after, "…");
    }

    #[test]
    fn snippet_maps_lowercased_offsets_back_to_the_original() {
        // `İ` (2 bytes) lowercases to `i` + combining dot (3 bytes); a raw
        // lowered offset of 1 used to slice inside the character.
        let snippet = extract_snippet("İstanbul", "i", 0).expect("dotted i");
        assert_eq!(snippet.match_text, "İ");
        // `ẞ` (3 bytes) lowercases to `ß` (2 bytes): the query is *shorter*
        // than its match, so `match_start + query.len()` was also wrong.
        let snippet = extract_snippet("ẞ", "ß", 0).expect("sharp s");
        assert_eq!(snippet.match_text, "ẞ");
    }

    #[test]
    fn searchable_text_cap_never_splits_a_character() {
        // 60,000 bytes of 3-byte CJK; 50,000 is not a char boundary.
        let full = build_searchable_text(
            &["日".repeat(20_000)],
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(full.len(), 49_998);
        assert!(full.is_char_boundary(full.len()));
    }
}
