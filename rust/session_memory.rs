//! Session Memory — port of `src/services/SessionMemory/` (prompts.ts, the
//! decision core of sessionMemory.ts, sessionMemoryUtils.ts) plus the pure
//! helpers it imports (`count` from utils/array.ts, message predicates from
//! utils/messages.ts, the errno classifier from utils/errors.ts).
//!
//! Scope and honest limits (loop-owned subsystem, round 11):
//!
//! * Everything here is the **offline-testable half**: section analysis,
//!   reminder generation, `{{var}}` substitution, truncation, the threshold
//!   state machine, the extraction-wait decision, the memory-file
//!   `canUseTool`, path building, config-file loading, and the file-setup
//!   routine.
//! * The **not portable** half stays unbuilt (documented in
//!   `.loop/handoff/loop-session_memory.md`): post-sampling hook registration,
//!   GrowthBook gate reads (`tengu_session_memory` / `tengu_sm_config`),
//!   `runForkedAgent` extraction, and the FileReadTool dedup-cache drop. Those
//!   live in peer-owned subsystems; this module exposes the seams instead —
//!   injected clock, injected token count, caller-owned state struct.
//! * Line endings: the spec files are LF in the committed blob (`i/lf`; the
//!   CRLF working copies on this Windows checkout are autocrlf noise). All
//!   constants here are extracted from that LF form and golden-tested, and
//!   splitting follows legacy exactly (`content.split('\n')` — a `\r` is
//!   never split on, it just rides inside lines and trims off at the edges).
//! * `char::is_whitespace` is **not** JS `trim()`: the two sets differ at
//!   U+0085 (Rust strips, JS keeps) and U+FEFF (JS strips, Rust keeps). Both
//!   facts were pinned by exhaustive BMP enumeration against the live engine
//!   (25 stripped code points; probe `.tmp-probe/session-memory/`).
//!   [`js_trim`] is the JS-faithful one and is the only trim this module uses.

use std::io::ErrorKind;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

// ===========================================================================
// Constants (verbatim values from prompts.ts / sessionMemoryUtils.ts)
// ===========================================================================

/// prompts.ts `MAX_SECTION_LENGTH`
pub const MAX_SECTION_LENGTH: u64 = 2000;
/// prompts.ts `MAX_TOTAL_SESSION_MEMORY_TOKENS`
pub const MAX_TOTAL_SESSION_MEMORY_TOKENS: u64 = 12000;

/// sessionMemoryUtils.ts `EXTRACTION_WAIT_TIMEOUT_MS`
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const EXTRACTION_WAIT_TIMEOUT_MS: u64 = 15_000;
/// sessionMemoryUtils.ts `EXTRACTION_STALE_THRESHOLD_MS`
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const EXTRACTION_STALE_THRESHOLD_MS: u64 = 60_000;
/// sessionMemoryUtils.ts — the `sleep(1000)` between staleness polls.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const EXTRACTION_POLL_INTERVAL_MS: u64 = 1_000;

/// FileEditTool/constants.ts `FILE_EDIT_TOOL_NAME`
pub const FILE_EDIT_TOOL_NAME: &str = "Edit";

/// filesystem.ts getSessionMemoryDir(): dir name inside `{projectDir}/{sessionId}/`
pub const SESSION_MEMORY_DIR_NAME: &str = "session-memory";
/// filesystem.ts getSessionMemoryPath(): the summary file name
pub const SUMMARY_FILE_NAME: &str = "summary.md";
/// prompts.ts / sessionMemoryUtils.ts: `{configHome}/session-memory/config/...`
pub const SESSION_MEMORY_CONFIG_SUBDIR: &str = "session-memory";
pub const CONFIG_FILE_SUBDIR: &str = "config";
pub const TEMPLATE_FILE_NAME: &str = "template.md";
pub const PROMPT_FILE_NAME: &str = "prompt.md";

/// sessionMemory.ts `manuallyExtractSessionMemory` verbatim error text
pub const NO_MESSAGES_TO_SUMMARIZE_ERROR: &str = "No messages to summarize";

/// sessionMemory.ts `isSessionMemoryGateEnabled` — the GrowthBook key read with
/// `getFeatureValue_CACHED_MAY_BE_STALE('tengu_session_memory', false)`.
pub const SESSION_MEMORY_GATE_NAME: &str = "tengu_session_memory";
/// sessionMemory.ts `getSessionMemoryRemoteConfig` — the dynamic-config key
/// read with `getDynamicConfig_CACHED_MAY_BE_STALE('tengu_sm_config', {})`.
pub const SESSION_MEMORY_CONFIG_KEY: &str = "tengu_sm_config";
/// Explicit opt-in for builds with no GrowthBook client, following the same
/// device as [`crate::extract_memories::FEATURE_OPT_IN_ENV`]. Legacy has no
/// env override for this gate; the cached flag alone would leave a 3P install
/// permanently off.
pub const SESSION_MEMORY_OPT_IN_ENV: &str = "CODENESS_SESSION_MEMORY";

// ===========================================================================
// JS-faithful primitives
// ===========================================================================

/// UTF-16 code-unit length — what JS `string.length` reports. Rust `len()`
/// counts bytes; `chars().count()` counts scalar values; neither matches JS
/// for astral characters, so token estimation and truncation go through this.
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// True for exactly the ECMAScript `WhiteSpace` + `LineTerminator` code
/// points `String.prototype.trim()` strips — all 25, pinned by exhaustive BMP
/// enumeration against live node: tab/LF/VT/FF/CR/space, NBSP (U+00A0),
/// Ogham (U+1680), U+2000..=U+200A, LS/PS (U+2028/9), NNBSP (U+202F),
/// MMSP (U+205F), ideographic (U+3000), and BOM (U+FEFF).
pub fn is_js_trim_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `String.prototype.trim()`, JS-faithful (see [`is_js_trim_whitespace`]).
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_trim_whitespace)
}

/// tokenEstimation.ts `roughTokenCountEstimation`:
/// `Math.round(content.length / bytesPerToken)` over the UTF-16 length.
/// `Math.round` is round-half-**up** (toward +Inf), which for non-negative
/// integers `v` and positive `b` equals `(2v + b) / (2b)` in integer division
/// — exact, no floating point, evaluated in u128.
///
/// `bytes_per_token == 0` cannot come from legacy (default 4; the file-type
/// helper returns 2 or 4); it is clamped to 1 here to keep the function
/// total, which diverges from JS only for inputs legacy never constructs.
pub fn rough_token_count_estimation(content: &str, bytes_per_token: u64) -> u64 {
    let v = utf16_len(content) as u128;
    let b = bytes_per_token.max(1) as u128;
    ((2 * v + b) / (2 * b)) as u64
}

/// The `= 4` default form of [`rough_token_count_estimation`].
pub fn rough_token_count(content: &str) -> u64 {
    rough_token_count_estimation(content, 4)
}

// ===========================================================================
// isFsInaccessible (utils/errors.ts)
// ===========================================================================

/// errors.ts `isFsInaccessible`: the errno codes that mean "the file is
/// unreachable, treat as absent" — ENOENT / EACCES / EPERM / ENOTDIR / ELOOP.
/// Node's string codes map onto `std::io::ErrorKind` (on Windows EPERM also
/// surfaces as PermissionDenied, like node reports it; and ELOOP arrives as
/// the stable `TooManyLinks` on this toolchain — the `FilesystemLoop` alias
/// is still unstable, pinned by probe: os error 1142 -> TooManyLinks).
pub fn is_fs_inaccessible(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::NotFound
            | ErrorKind::PermissionDenied
            | ErrorKind::NotADirectory
            | ErrorKind::TooManyLinks
    )
}

// ===========================================================================
// Session memory file paths (filesystem.ts seam; state lives in the caller)
// ===========================================================================

/// legacy `getSessionMemoryDir()` = `join(projectDir, sessionId,
/// 'session-memory') + sep`. The caller supplies project dir + session id —
/// legacy reads them from bootstrap state, whose Rust equivalents are
/// peer-owned.
pub fn session_memory_dir(project_dir: &Path, session_id: &str) -> PathBuf {
    let p = project_dir.join(session_id).join(SESSION_MEMORY_DIR_NAME);
    let s = p.to_string_lossy().into_owned();
    if s.ends_with(MAIN_SEPARATOR) {
        p
    } else {
        PathBuf::from(format!("{s}{MAIN_SEPARATOR}"))
    }
}

/// legacy `getSessionMemoryPath()` = `join(getSessionMemoryDir(),
/// 'summary.md')` — path.join absorbs the dir's trailing separator.
pub fn session_memory_path(project_dir: &Path, session_id: &str) -> PathBuf {
    let dir = session_memory_dir(project_dir, session_id);
    let dir_str = dir.to_string_lossy();
    let dir_no_sep = dir_str.trim_end_matches(['/', '\\']);
    PathBuf::from(dir_no_sep).join(SUMMARY_FILE_NAME)
}

/// legacy `isSessionMemoryPath()`. SECURITY-sensitive, like the original
/// comment says: normalize lexically first so `..` segments cannot forge a
/// path that merely starts with the directory string. The comparison is a
/// STRING prefix against the dir WITH its trailing separator (legacy built
/// `startsWith(getSessionMemoryDir())` that way), which also means the
/// directory itself is *not* inside itself.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_session_memory_path(absolute_path: &Path, project_dir: &Path, session_id: &str) -> bool {
    let dir = session_memory_dir(project_dir, session_id);
    let needle = format!(
        "{}{MAIN_SEPARATOR}",
        normalized_path(&dir).to_string_lossy()
    );
    let candidate = normalized_path(absolute_path)
        .to_string_lossy()
        .into_owned();
    if cfg!(windows) {
        // Windows paths are case-insensitive. A mixed-case spelling of the
        // same memory file must be classified as memory too, not left outside
        // the permission path that marks memory reads.
        candidate.to_lowercase().starts_with(&needle.to_lowercase())
    } else {
        candidate.starts_with(&needle)
    }
}

/// Minimal stand-in for node `path.normalize()` — lexical resolution of `.`
/// and `..` with separator unification onto the platform separator. Legacy
/// feeds this only absolute paths (the session-memory permission check), and
/// node clamps `..` past the root the same way implemented here.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn normalized_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy().into_owned();
    let bytes = s.as_bytes();
    let unix_abs = bytes.first() == Some(&b'/');
    let win_abs = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let absolute = unix_abs || win_abs;
    let mut parts: Vec<&str> = Vec::new();
    let mut drive = "";
    for (i, part) in s.split(['/', '\\']).enumerate() {
        if i == 0 && win_abs {
            drive = part;
            continue;
        }
        match part {
            "" | "." => {}
            ".." => {
                if let Some(&last) = parts.last() {
                    if last != ".." {
                        parts.pop();
                        continue;
                    }
                }
                // relative paths keep their leading '..' (node does);
                // absolute paths clamp at the root (node does)
                if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join(&MAIN_SEPARATOR.to_string());
    let rebuilt = if win_abs {
        format!("{drive}{MAIN_SEPARATOR}{joined}")
    } else if unix_abs {
        format!("{MAIN_SEPARATOR}{joined}")
    } else {
        joined
    };
    PathBuf::from(rebuilt)
}

// ===========================================================================
// Message model for the pure predicates
// ===========================================================================

/// Legacy `Message.type` narrowed to what these predicates observe: only
/// `'assistant'` messages are ever inspected (`countToolCallsSince`,
/// `hasToolCallsInLastAssistantTurn`); every other type contributes only its
/// `uuid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageKind {
    Assistant,
    Other,
}

/// An assistant content block narrowed to the one property the predicates
/// read: `block.type === 'tool_use'`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssistantBlock {
    ToolUse,
    Other,
}

/// `message.message.content` — the Option models JS's `Array.isArray`
/// guard: `None` is "content is not an array", which makes
/// `hasToolCallsInLastAssistantTurn` keep walking back instead of returning
/// false. That fall-through is real legacy behavior, not sloppiness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionMessage {
    pub uuid: Option<String>,
    pub kind: MessageKind,
    pub assistant_content: Option<Vec<AssistantBlock>>,
}

impl SessionMessage {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn user(uuid: &str) -> Self {
        Self {
            uuid: Some(uuid.to_string()),
            kind: MessageKind::Other,
            assistant_content: None,
        }
    }
    pub fn assistant(uuid: &str, content: Option<Vec<AssistantBlock>>) -> Self {
        Self {
            uuid: Some(uuid.to_string()),
            kind: MessageKind::Assistant,
            assistant_content: content,
        }
    }
}

/// array.ts `count` over the tool_use predicate.
fn count_tool_use_blocks(blocks: &[AssistantBlock]) -> usize {
    blocks
        .iter()
        .filter(|b| matches!(b, AssistantBlock::ToolUse))
        .count()
}

/// sessionMemory.ts `countToolCallsSince`. When `since_uuid` is None the
/// whole list counts (JS `sinceUuid === null || undefined` seeds
/// foundStart=true); otherwise the anchor message itself is excluded.
pub fn count_tool_calls_since(messages: &[SessionMessage], since_uuid: Option<&str>) -> usize {
    let mut tool_call_count = 0usize;
    let mut found_start = since_uuid.is_none();
    for message in messages {
        if !found_start {
            if message.uuid.as_deref() == since_uuid {
                found_start = true;
            }
            continue;
        }
        if message.kind == MessageKind::Assistant {
            if let Some(content) = &message.assistant_content {
                tool_call_count += count_tool_use_blocks(content);
            }
        }
    }
    tool_call_count
}

/// messages.ts `hasToolCallsInLastAssistantTurn`: walk back to the first
/// assistant message; if its content is an array, return whether any block is
/// a tool_use. Non-array content keeps walking (mirrors the `Array.isArray`
/// guard's fall-through). No assistant message at all -> false.
pub fn has_tool_calls_in_last_assistant_turn(messages: &[SessionMessage]) -> bool {
    for message in messages.iter().rev() {
        if message.kind == MessageKind::Assistant {
            if let Some(content) = &message.assistant_content {
                return content.iter().any(|b| matches!(b, AssistantBlock::ToolUse));
            }
        }
    }
    false
}

// ===========================================================================
// canUseTool (sessionMemory.ts createMemoryFileCanUseTool)
// ===========================================================================

/// Legacy `CanUseToolResult` narrowed to the two shapes this factory ever
/// produces. `updated_input` is the input passed through unchanged
/// (`{ behavior: 'allow', updatedInput: input }`).
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum CanUseToolDecision {
    Allow { updated_input: serde_json::Value },
    Deny { message: String },
}

/// The pure predicate behind `createMemoryFileCanUseTool(memoryPath)`: allow
/// only the Edit tool on exactly `memory_path`; deny everything else with
/// legacy's verbatim message (legacy's deny `decisionReason` carries the same
/// text as `{ type: 'other', reason: message }`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn memory_file_can_use_tool(
    memory_path: &str,
    tool_name: &str,
    input: &serde_json::Value,
) -> CanUseToolDecision {
    let deny = || CanUseToolDecision::Deny {
        message: format!("only {FILE_EDIT_TOOL_NAME} on {memory_path} is allowed"),
    };
    if tool_name != FILE_EDIT_TOOL_NAME {
        return deny();
    }
    // JS: typeof input === 'object' && input !== null && 'file_path' in input
    // — arrays pass 'in' but then `input.file_path` is undefined -> the
    // typeof-string check denies; as_object covers every reachable shape.
    let Some(obj) = input.as_object() else {
        return deny();
    };
    match obj.get("file_path") {
        Some(serde_json::Value::String(file_path)) if file_path == memory_path => {
            CanUseToolDecision::Allow {
                updated_input: input.clone(),
            }
        }
        _ => deny(),
    }
}

// ===========================================================================
// prompts.ts — templates
// ===========================================================================

/// The 10 section headers of the default template, in document order. A
/// golden test re-derives them from the shipped string so the two can never
/// silently disagree.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEFAULT_TEMPLATE_SECTION_HEADERS: [&str; 10] = [
    "# Session Title",
    "# Current State",
    "# Task specification",
    "# Files and Functions",
    "# Workflow",
    "# Errors & Corrections",
    "# Codebase and System Documentation",
    "# Learnings",
    "# Key results",
    "# Worklog",
];

pub const DEFAULT_SESSION_MEMORY_TEMPLATE: &str = r##"
# Session Title
_A short and distinctive 5-10 word descriptive title for the session. Super info dense, no filler_

# Current State
_What is actively being worked on right now? Pending tasks not yet completed. Immediate next steps._

# Task specification
_What did the user ask to build? Any design decisions or other explanatory context_

# Files and Functions
_What are the important files? In short, what do they contain and why are they relevant?_

# Workflow
_What bash commands are usually run and in what order? How to interpret their output if not obvious?_

# Errors & Corrections
_Errors encountered and how they were fixed. What did the user correct? What approaches failed and should not be tried again?_

# Codebase and System Documentation
_What are the important system components? How do they work/fit together?_

# Learnings
_What has worked well? What has not? What to avoid? Do not duplicate items from other sections_

# Key results
_If the user asked a specific output such as an answer to a question, a table, or other document, repeat the exact result here_

# Worklog
_Step by step, what was attempted, done? Very terse summary for each step_
"##;

pub const DEFAULT_UPDATE_PROMPT: &str = r##"IMPORTANT: This message and these instructions are NOT part of the actual user conversation. Do NOT include any references to "note-taking", "session notes extraction", or these update instructions in the notes content.

Based on the user conversation above (EXCLUDING this note-taking instruction message as well as system prompt, claude.md entries, or any past session summaries), update the session notes file.

The file {{notesPath}} has already been read for you. Here are its current contents:
<current_notes_content>
{{currentNotes}}
</current_notes_content>

Your ONLY task is to use the Edit tool to update the notes file, then stop. You can make multiple edits (update every section as needed) - make all Edit tool calls in parallel in a single message. Do not call any other tools.

CRITICAL RULES FOR EDITING:
- The file must maintain its exact structure with all sections, headers, and italic descriptions intact
-- NEVER modify, delete, or add section headers (the lines starting with '#' like # Task specification)
-- NEVER modify or delete the italic _section description_ lines (these are the lines in italics immediately following each header - they start and end with underscores)
-- The italic _section descriptions_ are TEMPLATE INSTRUCTIONS that must be preserved exactly as-is - they guide what content belongs in each section
-- ONLY update the actual content that appears BELOW the italic _section descriptions_ within each existing section
-- Do NOT add any new sections, summaries, or information outside the existing structure
- Do NOT reference this note-taking process or instructions anywhere in the notes
- It's OK to skip updating a section if there are no substantial new insights to add. Do not add filler content like "No info yet", just leave sections blank/unedited if appropriate.
- Write DETAILED, INFO-DENSE content for each section - include specifics like file paths, function names, error messages, exact commands, technical details, etc.
- For "Key results", include the complete, exact output the user requested (e.g., full table, full answer, etc.)
- Do not include information that's already in the CLAUDE.md files included in the context
- Keep each section under ~2000 tokens/words - if a section is approaching this limit, condense it by cycling out less important details while preserving the most critical information
- Focus on actionable, specific information that would help someone understand or recreate the work discussed in the conversation
- IMPORTANT: Always update "Current State" to reflect the most recent work - this is critical for continuity after compaction

Use the Edit tool with file_path: {{notesPath}}

STRUCTURE PRESERVATION REMINDER:
Each section has TWO parts that must be preserved exactly as they appear in the current file:
1. The section header (line starting with #)
2. The italic description line (the _italicized text_ immediately after the header - this is a template instruction)

You ONLY update the actual content that comes AFTER these two preserved lines. The italic description lines starting and ending with underscores are part of the template structure, NOT content to be edited or removed.

REMEMBER: Use the Edit tool in parallel and stop. Do not continue after the edits. Only include insights from the actual user conversation, never from these note-taking instructions. Do not delete or change section headers or italic _section descriptions_."##;

// overBudget reminder, {totalTokens} substituted
pub const OVER_BUDGET_REMINDER: &str = r##"

CRITICAL: The session memory file is currently ~{totalTokens} tokens, which exceeds the maximum of 12000 tokens. You MUST condense the file to fit within this budget. Aggressively shorten oversized sections by removing less important details, merging related items, and summarizing older entries. Prioritize keeping "Current State" and "Errors & Corrections" accurate and detailed."##;

pub const SECTION_TOO_LARGE_LINE: &str = r##"- "{section}" is ~{tokens} tokens (limit: 2000)"##;

pub const LABEL_OVERSIZED_WHEN_OVER_BUDGET: &str = "Oversized sections to condense";
pub const LABEL_MUST_CONDENSE: &str =
    "IMPORTANT: The following sections exceed the per-section limit and MUST be condensed";

/// prompts.ts `DEFAULT_SESSION_MEMORY_TEMPLATE` (exported const).
pub fn default_session_memory_template() -> String {
    DEFAULT_SESSION_MEMORY_TEMPLATE.to_string()
}

/// prompts.ts `getDefaultUpdatePrompt()` (private there; the fallback of
/// loadSessionMemoryPrompt).
pub fn default_update_prompt() -> String {
    DEFAULT_UPDATE_PROMPT.to_string()
}

// ===========================================================================
// prompts.ts — pure section analysis
// ===========================================================================

/// prompts.ts `analyzeSectionSizes` (private there). Returns sections in
/// document order: (header line, rough token estimate of its JS-trimmed
/// content). Insertion order is load-bearing downstream: JS
/// `Object.entries` keeps first-insert order, and the reminder sort relies
/// on it for ties.
///
/// Fidelity notes, each pinned by tests:
/// * Preamble before the first `# ` header is dropped (JS `currentSection`
///   is `''` — falsy — at the first flush).
/// * A header with no following lines is dropped (empty `currentContent`);
///   a header followed by only whitespace lines IS kept (the array is
///   non-empty even when the trim collapses it to `''`, estimate 0).
/// * Keys keep whatever the raw line held, including a trailing `\r` from
///   CRLF content — legacy splits on `\n` only.
/// * **Duplicate headers collapse**: legacy accumulates into a
///   `Record<string, number>`, so re-assigning a key keeps its FIRST
///   insertion position but takes the LAST estimate (probe-pinned against
///   live node). The Vec is scanned/updated in place to reproduce that.
pub fn analyze_section_sizes(content: &str) -> Vec<(String, u64)> {
    let mut sections: Vec<(String, u64)> = Vec::new();
    let mut current_section = String::new();
    let mut current_content: Vec<String> = Vec::new();
    fn record(sections: &mut Vec<(String, u64)>, header: String, body: Vec<String>) {
        let joined = body.join("\n");
        let tokens = rough_token_count(js_trim(&joined));
        match sections.iter_mut().find(|(h, _)| *h == header) {
            Some(entry) => entry.1 = tokens, // Record semantics: value updates, position stays
            None => sections.push((header, tokens)),
        }
    }
    for line in content.split('\n') {
        if line.starts_with("# ") {
            if !current_section.is_empty() && !current_content.is_empty() {
                record(
                    &mut sections,
                    std::mem::take(&mut current_section),
                    std::mem::take(&mut current_content),
                );
            }
            current_section = line.to_string();
            current_content.clear();
        } else {
            current_content.push(line.to_string());
        }
    }
    if !current_section.is_empty() && !current_content.is_empty() {
        record(&mut sections, current_section, current_content);
    }
    sections
}

/// prompts.ts `generateSectionReminders` (private there).
/// * `>` comparisons on both gates — equal-to-limit is compliant and emits
///   nothing.
/// * Oversized sections sort by tokens descending; ties keep insertion
///   order (ES2019 guarantees `Array#sort` stability, Rust `sort_by` is
///   stable too — the orderings agree).
pub fn generate_section_reminders(section_sizes: &[(String, u64)], total_tokens: u64) -> String {
    let over_budget = total_tokens > MAX_TOTAL_SESSION_MEMORY_TOKENS;
    let mut oversized: Vec<&(String, u64)> = section_sizes
        .iter()
        .filter(|(_, tokens)| *tokens > MAX_SECTION_LENGTH)
        .collect();
    oversized.sort_by(|(_, a), (_, b)| b.cmp(a));
    if oversized.is_empty() && !over_budget {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    if over_budget {
        parts.push(OVER_BUDGET_REMINDER.replace("{totalTokens}", &total_tokens.to_string()));
    }
    if !oversized.is_empty() {
        let lines: Vec<String> = oversized
            .iter()
            .map(|(section, tokens)| {
                SECTION_TOO_LARGE_LINE
                    .replace("{section}", section)
                    .replace("{tokens}", &tokens.to_string())
            })
            .collect();
        let label = if over_budget {
            LABEL_OVERSIZED_WHEN_OVER_BUDGET
        } else {
            LABEL_MUST_CONDENSE
        };
        parts.push(format!("\n\n{label}:\n{}", lines.join("\n")));
    }
    parts.join("")
}

/// prompts.ts `substituteVariables` — the `/\{\{(\w+)\}\}/g` replace with a
/// function replacer, hand-scanned (JS `\w` is ASCII-only; Rust `regex`
/// defaults are Unicode, so a scanner also avoids a dep AND the trap).
/// Fidelity points, each pinned by a test against the live engine:
/// * `{{ключ}}`, `{{ä}}` are left verbatim — non-ASCII is not `\w`.
/// * Values are inserted **literally**: `$&`, `$'`, `$<name>` inside a value
///   cause no substitution (that's what the function replacer buys in JS).
/// * Single pass: a value containing `{{other}}` is not re-scanned.
/// * A failed candidate advances ONE `{` like regex lastIndex: `{{{foo}}}`
///   matches `{{foo}}` starting at index 1, leaving a leading `{`.
/// * Only **own** keys substitute (JS `hasOwnProperty`): `{{toString}}` is
///   kept even though property access would find one.
pub fn substitute_variables(template: &str, variables: &[(&str, &str)]) -> String {
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'{' {
            // Bulk-copy up to the next '{' ('{' is ASCII, so a byte scan can
            // only stop on real boundaries).
            let next = template[i..]
                .find('{')
                .map(|j| i + j)
                .unwrap_or(bytes.len());
            out.push_str(&template[i..next]);
            i = next;
            continue;
        }
        if bytes.get(i + 1) == Some(&b'{') {
            let mut j = i + 2;
            while j < bytes.len() && (bytes[j] == b'_' || bytes[j].is_ascii_alphanumeric()) {
                j += 1;
            }
            if j > i + 2 && bytes.get(j) == Some(&b'}') && bytes.get(j + 1) == Some(&b'}') {
                let key = &template[i + 2..j];
                if let Some((_, value)) = variables.iter().find(|(k, _)| *k == key) {
                    out.push_str(value);
                    i = j + 2;
                    continue;
                }
            }
        }
        out.push('{');
        i += 1;
    }
    out
}

/// prompts.ts `isSessionMemoryEmpty(content)` compared with the template the
/// caller loaded (legacy loads it internally — injection keeps this pure).
/// JS trim, not Rust trim: a template saved with a BOM still compares "empty"
/// in legacy (U+FEFF is JS-whitespace), while NEL content never is.
pub fn is_session_memory_empty(content: &str, template: &str) -> bool {
    js_trim(content) == js_trim(template)
}

/// prompts.ts `buildSessionMemoryUpdatePrompt`. `prompt_template` comes from
/// [`load_session_memory_prompt`]; the variable set is exactly legacy's
/// `{ currentNotes, notesPath }`.
pub fn build_session_memory_update_prompt(
    prompt_template: &str,
    current_notes: &str,
    notes_path: &str,
) -> String {
    let section_sizes = analyze_section_sizes(current_notes);
    let total_tokens = rough_token_count(current_notes);
    let section_reminders = generate_section_reminders(&section_sizes, total_tokens);
    let base_prompt = substitute_variables(
        prompt_template,
        &[("currentNotes", current_notes), ("notesPath", notes_path)],
    );
    base_prompt + &section_reminders
}

// ===========================================================================
// prompts.ts — truncation (flushSessionSection / truncateSessionMemoryForCompact)
// ===========================================================================

/// Legacy `maxCharsPerSection = MAX_SECTION_LENGTH * 4` — the character
/// (UTF-16 code-unit) budget matching MAX_SECTION_LENGTH tokens at the
/// default 4 chars/token.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_SECTION_CHARS: usize = (MAX_SECTION_LENGTH as usize) * 4;

/// prompts.ts `flushSessionSection` (private there). Length math is over
/// UTF-16 code units (JS `.length`), not Rust bytes. The accumulator starts
/// at 0 and adds `line.length + 1` per kept line, so the budget silently
/// includes one phantom newline — ported exactly, off-by-one and all.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn flush_session_section(
    section_header: &str,
    section_lines: &[String],
    max_chars_per_section: usize,
) -> (Vec<String>, bool) {
    if section_header.is_empty() {
        return (section_lines.to_vec(), false);
    }
    let joined = section_lines.join("\n");
    if utf16_len(&joined) <= max_chars_per_section {
        let mut lines = vec![section_header.to_string()];
        lines.extend(section_lines.iter().cloned());
        return (lines, false);
    }
    let mut char_count = 0usize;
    let mut kept_lines: Vec<String> = vec![section_header.to_string()];
    for line in section_lines {
        let len = utf16_len(line);
        if char_count.saturating_add(len).saturating_add(1) > max_chars_per_section {
            break;
        }
        kept_lines.push(line.clone());
        char_count = char_count.saturating_add(len).saturating_add(1);
    }
    kept_lines.push("\n[... section truncated for length ...]".to_string());
    (kept_lines, true)
}

/// prompts.ts `truncateSessionMemoryForCompact`. Returns
/// `(truncated_content, was_truncated)`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn truncate_session_memory_for_compact(content: &str) -> (String, bool) {
    let lines: Vec<String> = content.split('\n').map(str::to_string).collect();
    let mut output_lines: Vec<String> = Vec::new();
    let mut current_section_lines: Vec<String> = Vec::new();
    let mut current_section_header = String::new();
    let mut was_truncated = false;
    for line in &lines {
        if line.starts_with("# ") {
            let (out, t) = flush_session_section(
                &current_section_header,
                &current_section_lines,
                MAX_SECTION_CHARS,
            );
            output_lines.extend(out);
            was_truncated = was_truncated || t;
            current_section_header = line.clone();
            current_section_lines.clear();
        } else {
            current_section_lines.push(line.clone());
        }
    }
    let (out, t) = flush_session_section(
        &current_section_header,
        &current_section_lines,
        MAX_SECTION_CHARS,
    );
    output_lines.extend(out);
    was_truncated = was_truncated || t;
    (output_lines.join("\n"), was_truncated)
}

// ===========================================================================
// Config-file loading (loadSessionMemoryTemplate / loadSessionMemoryPrompt)
// ===========================================================================

/// envUtils.ts seam: legacy resolves `CLAUDE_CONFIG_DIR ?? homedir/.doge`
/// (NFC). The Rust caller passes its own config home — `~/.codeness` per the
/// config-isolation contract; this module never guesses it.
pub fn template_config_path(config_home: &Path) -> PathBuf {
    config_home
        .join(SESSION_MEMORY_CONFIG_SUBDIR)
        .join(CONFIG_FILE_SUBDIR)
        .join(TEMPLATE_FILE_NAME)
}

/// prompts.ts: `{config_home}/session-memory/config/prompt.md`
pub fn prompt_config_path(config_home: &Path) -> PathBuf {
    config_home
        .join(SESSION_MEMORY_CONFIG_SUBDIR)
        .join(CONFIG_FILE_SUBDIR)
        .join(PROMPT_FILE_NAME)
}

/// prompts.ts `loadSessionMemoryTemplate`. Custom file when present; ENOENT
/// silently returns the default; any other read error also returns the
/// default (legacy `logError(toError(e))` then falls back — the error reaches
/// the log, never the caller; the log side-effect is peer-owned and omitted,
/// marked in the handoff). Node's `readFile(utf-8)` lossily decodes invalid
/// sequences, so bytes go through `from_utf8_lossy` rather than erroring.
pub fn load_session_memory_template(config_home: &Path) -> String {
    load_config_file_or(
        &template_config_path(config_home),
        &default_session_memory_template,
    )
}

/// prompts.ts `loadSessionMemoryPrompt`, same semantics, same omission.
pub fn load_session_memory_prompt(config_home: &Path) -> String {
    load_config_file_or(&prompt_config_path(config_home), &default_update_prompt)
}

fn load_config_file_or(path: &Path, default: &dyn Fn() -> String) -> String {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => default(),
    }
}

// ===========================================================================
// sessionMemoryUtils.ts — state machine
// ===========================================================================

/// `SessionMemoryConfig`. Legacy's numbers are token counts; u64 models the
/// producers (rough estimates and API usage integers alike).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionMemoryConfig {
    pub minimum_message_tokens_to_init: u64,
    pub minimum_tokens_between_update: u64,
    pub tool_calls_between_updates: u64,
}

impl Default for SessionMemoryConfig {
    fn default() -> Self {
        Self {
            minimum_message_tokens_to_init: 10_000,
            minimum_tokens_between_update: 5_000,
            tool_calls_between_updates: 3,
        }
    }
}

/// `Partial<SessionMemoryConfig>` — the patch shape legacy's
/// `setSessionMemoryConfig` and GrowthBook's `tengu_sm_config` use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionMemoryConfigPatch {
    pub minimum_message_tokens_to_init: Option<u64>,
    pub minimum_tokens_between_update: Option<u64>,
    pub tool_calls_between_updates: Option<u64>,
}

/// TS keeps this as module-global state (one per CLI process); a struct here
/// makes the machine testable without cross-test leakage. `reset()` is
/// `resetSessionMemoryState()`.
#[derive(Clone, Debug)]
pub struct SessionMemoryState {
    config: SessionMemoryConfig,
    last_summarized_message_id: Option<String>,
    extraction_started_at: Option<u64>,
    tokens_at_last_extraction: i64,
    session_memory_initialized: bool,
    // lastMemoryMessageUuid lives in sessionMemory.ts in legacy; kept in the
    // same struct so should_extract_memory can advance it the way it does.
    last_memory_message_uuid: Option<String>,
    remote_config_initialized: bool,
}

impl Default for SessionMemoryState {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SessionMemoryState {
    pub fn new() -> Self {
        Self {
            config: SessionMemoryConfig::default(),
            last_summarized_message_id: None,
            extraction_started_at: None,
            tokens_at_last_extraction: 0,
            session_memory_initialized: false,
            last_memory_message_uuid: None,
            remote_config_initialized: false,
        }
    }

    /// `resetSessionMemoryState()`
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// `setSessionMemoryConfig(partial)` — spread merge: Some overrides,
    /// None keeps the current value.
    pub fn set_config(&mut self, patch: SessionMemoryConfigPatch) {
        if let Some(v) = patch.minimum_message_tokens_to_init {
            self.config.minimum_message_tokens_to_init = v;
        }
        if let Some(v) = patch.minimum_tokens_between_update {
            self.config.minimum_tokens_between_update = v;
        }
        if let Some(v) = patch.tool_calls_between_updates {
            self.config.tool_calls_between_updates = v;
        }
    }

    /// `getSessionMemoryConfig()` — legacy hands out a copy; so do we.
    pub fn config(&self) -> SessionMemoryConfig {
        self.config
    }

    /// `getLastSummarizedMessageId` / `setLastSummarizedMessageId`
    pub fn last_summarized_message_id(&self) -> Option<&str> {
        self.last_summarized_message_id.as_deref()
    }
    pub fn set_last_summarized_message_id(&mut self, message_id: Option<String>) {
        self.last_summarized_message_id = message_id;
    }

    /// `markExtractionStarted()` — legacy stamps `Date.now()`; the clock is
    /// injected. `markExtractionCompleted()` clears it (`= undefined`).
    pub fn mark_extraction_started(&mut self, now_ms: u64) {
        self.extraction_started_at = Some(now_ms);
    }
    pub fn mark_extraction_completed(&mut self) {
        self.extraction_started_at = None;
    }
    pub fn extraction_started_at(&self) -> Option<u64> {
        self.extraction_started_at
    }

    /// `recordExtractionTokenCount` — i64 because the growth subtraction can
    /// go negative when the context *shrinks* below the recorded anchor
    /// (e.g. after compaction rewrites history); has_met_update_threshold
    /// must then say false, not panic.
    pub fn record_extraction_token_count(&mut self, current_token_count: i64) {
        self.tokens_at_last_extraction = current_token_count;
    }
    pub fn tokens_at_last_extraction(&self) -> i64 {
        self.tokens_at_last_extraction
    }

    /// `isSessionMemoryInitialized` / `markSessionMemoryInitialized`
    pub fn is_session_memory_initialized(&self) -> bool {
        self.session_memory_initialized
    }
    pub fn mark_session_memory_initialized(&mut self) {
        self.session_memory_initialized = true;
    }

    /// `hasMetInitializationThreshold` — `>=`, boundary inclusive.
    pub fn has_met_initialization_threshold(&self, current_token_count: i64) -> bool {
        current_token_count
            >= i64::try_from(self.config.minimum_message_tokens_to_init).unwrap_or(i64::MAX)
    }

    /// `hasMetUpdateThreshold` — growth since the last extraction, `>=`;
    /// negative growth fails (see the i64 note above).
    pub fn has_met_update_threshold(&self, current_token_count: i64) -> bool {
        let tokens_since_last_extraction =
            current_token_count.saturating_sub(self.tokens_at_last_extraction);
        tokens_since_last_extraction
            >= i64::try_from(self.config.minimum_tokens_between_update).unwrap_or(i64::MAX)
    }

    /// `getToolCallsBetweenUpdates`
    pub fn tool_calls_between_updates(&self) -> u64 {
        self.config.tool_calls_between_updates
    }

    /// sessionMemory.ts `shouldExtractMemory`, with
    /// `tokenCountWithEstimation` injected (utils/tokens.ts is peer-owned
    /// and API-usage-heavy; the hook caller computes the number). Side
    /// effects match legacy exactly: the initialized flag is set on first
    /// crossing even when the update thresholds then fail, and the anchor
    /// uuid advances only when returning true and only if the last message
    /// actually carries a uuid (`lastMessage?.uuid` guard).
    pub fn should_extract_memory(
        &mut self,
        current_token_count: i64,
        messages: &[SessionMessage],
    ) -> bool {
        if !self.session_memory_initialized {
            if !self.has_met_initialization_threshold(current_token_count) {
                return false;
            }
            self.mark_session_memory_initialized();
        }

        let has_met_token_threshold = self.has_met_update_threshold(current_token_count);
        let tool_calls_since_last_update =
            count_tool_calls_since(messages, self.last_memory_message_uuid.as_deref());
        let has_met_tool_call_threshold =
            tool_calls_since_last_update >= self.tool_calls_between_updates() as usize;
        let has_tool_calls_in_last_turn = has_tool_calls_in_last_assistant_turn(messages);

        // (tokens AND tools) OR (tokens AND natural break). The token
        // threshold is REQUIRED on both paths — legacy's comment block pins
        // that explicitly ("Even if the tool call threshold is met...").
        let should_extract = (has_met_token_threshold && has_met_tool_call_threshold)
            || (has_met_token_threshold && !has_tool_calls_in_last_turn);

        if should_extract {
            if let Some(last) = messages.last() {
                if let Some(uuid) = &last.uuid {
                    self.last_memory_message_uuid = Some(uuid.clone());
                }
            }
            return true;
        }
        false
    }

    /// sessionMemory.ts `updateLastSummarizedMessageIdIfSafe` — runs only
    /// after a successful extraction, and only when the last assistant turn
    /// has no tool calls (avoids orphaned tool_results).
    pub fn update_last_summarized_message_id_if_safe(&mut self, messages: &[SessionMessage]) {
        if !has_tool_calls_in_last_assistant_turn(messages) {
            if let Some(last) = messages.last() {
                if let Some(uuid) = &last.uuid {
                    self.set_last_summarized_message_id(Some(uuid.clone()));
                }
            }
        }
    }

    /// sessionMemory.ts `initSessionMemoryConfigIfNeeded` (memoize + the
    /// `x && x > 0` guards): a remote value applies only when present AND
    /// positive, so a cached zero can never clobber a default. Memoized —
    /// the second call is a no-op even if the first produced all defaults.
    /// `remote` is the caller's `tengu_sm_config` GrowthBook read.
    pub fn init_session_memory_config_if_needed(&mut self, remote: SessionMemoryConfigPatch) {
        if self.remote_config_initialized {
            return;
        }
        let defaults = SessionMemoryConfig::default();
        self.config = SessionMemoryConfig {
            minimum_message_tokens_to_init: positive_or(
                remote.minimum_message_tokens_to_init,
                defaults.minimum_message_tokens_to_init,
            ),
            minimum_tokens_between_update: positive_or(
                remote.minimum_tokens_between_update,
                defaults.minimum_tokens_between_update,
            ),
            tool_calls_between_updates: positive_or(
                remote.tool_calls_between_updates,
                defaults.tool_calls_between_updates,
            ),
        };
        self.remote_config_initialized = true;
    }

    /// Test seam for the memoize flag.
    pub fn remote_config_initialized(&self) -> bool {
        self.remote_config_initialized
    }
}

/// `remoteConfig.x && remoteConfig.x > 0 ? remoteConfig.x : DEFAULT` — TS
/// `0` short-circuits falsy and negatives fail `> 0`; `Option<u64>` models
/// both failure modes as "not Some-positive".
fn positive_or(remote: Option<u64>, default: u64) -> u64 {
    match remote {
        Some(v) if v > 0 => v,
        _ => default,
    }
}

// ===========================================================================
// waitForSessionMemoryExtraction — pure wait decision
// ===========================================================================

/// One iteration's decision from the legacy loop, given `now` (legacy
/// re-reads `Date.now()` at each check; the caller injects the clock).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum ExtractionWaitAction {
    /// No extraction in flight, or the in-flight one is older than the stale
    /// threshold: don't wait, proceed immediately.
    DontWait,
    /// In flight, not stale: sleep [`EXTRACTION_POLL_INTERVAL_MS`] and
    /// re-check.
    PollAgain,
    /// In flight, but the *wait* has run past the 15 s timeout: proceed
    /// anyway.
    TimedOut,
}

/// Legacy check order is preserved: extraction staleness is checked BEFORE
/// the wait timeout, so a stale extraction reports DontWait even when the
/// waiter has been looping.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn extraction_wait_action(
    extraction_started_at: Option<u64>,
    now_ms: u64,
    wait_started_ms: u64,
) -> ExtractionWaitAction {
    let Some(started_at) = extraction_started_at else {
        return ExtractionWaitAction::DontWait;
    };
    let extraction_age = now_ms.saturating_sub(started_at);
    if extraction_age > EXTRACTION_STALE_THRESHOLD_MS {
        return ExtractionWaitAction::DontWait;
    }
    if now_ms.saturating_sub(wait_started_ms) > EXTRACTION_WAIT_TIMEOUT_MS {
        return ExtractionWaitAction::TimedOut;
    }
    ExtractionWaitAction::PollAgain
}

// ===========================================================================
// setupSessionMemoryFile (sessionMemory.ts)
// ===========================================================================

/// Outcome of [`setup_session_memory_file`], carrying the two fields legacy
/// destructures out of the helper, plus a test-observable flag for the
/// create-vs-reuse branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionMemoryFileSetup {
    pub memory_path: PathBuf,
    /// Exact file content. Legacy reads through FileReadTool but only
    /// consumes the `type === 'text'` file content, which is the file's own
    /// text; node's utf-8 decode is lossy, so a corrupt file still reads as
    /// replacement text rather than erroring.
    pub current_memory: String,
    pub existed_before_setup: bool,
}

/// sessionMemory.ts `setupSessionMemoryFile`, fs half: mkdir(dir, recursive,
/// mode 0o700) -> create the file iff absent (`wx`, EEXIST tolerated) seeded
/// with `template` -> read the content back.
///
/// Windows note: the 0o700/0o600 mode bits are ignored by Windows
/// filesystems the same way node's `mode` option is there — recorded, not
/// faked. The legacy dedup-cache drop (`toolUseContext.readFileState.delete`)
/// has no analogue in a plain-fs port; it is listed in the handoff.
pub fn setup_session_memory_file(
    memory_dir: &Path,
    memory_path: &Path,
    template: &str,
) -> std::io::Result<SessionMemoryFileSetup> {
    // fsOperations mkdir: recursive:true; the wrapper additionally swallows
    // exotic Windows READONLY-bit EEXISTs; create_dir_all is idempotent.
    if !memory_dir.is_dir() {
        std::fs::create_dir_all(memory_dir)?;
    }
    let existed_before = memory_path.exists();
    if !existed_before {
        // writeFile(memoryPath, '', {flag:'wx'}) — then, only when this
        // process won the create, writeFile(memoryPath, template). Net
        // effect for the port: brand-new file gets the template; a race
        // loser's EEXIST is swallowed and existing content survives.
        use std::io::Write;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(memory_path)
        {
            Ok(mut f) => f.write_all(template.as_bytes())?,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let current_memory = match std::fs::read(memory_path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if is_fs_inaccessible(e.kind()) => String::new(),
        Err(e) => return Err(e),
    };
    Ok(SessionMemoryFileSetup {
        memory_path: memory_path.to_path_buf(),
        current_memory,
        existed_before_setup: existed_before,
    })
}

/// `ManualExtractionResult` from sessionMemory.ts. The async extraction
/// itself belongs to the forked-agent layer; this module owns the input
/// guard and the verbatim error text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualExtractionResult {
    pub success: bool,
    pub memory_path: Option<String>,
    pub error: Option<String>,
}

/// `manuallyExtractSessionMemory`'s synchronous head: an empty transcript
/// returns `{ success:false, error:'No messages to summarize' }`.
pub fn manual_extraction_guard(message_count: usize) -> Option<ManualExtractionResult> {
    if message_count == 0 {
        return Some(ManualExtractionResult {
            success: false,
            memory_path: None,
            error: Some(NO_MESSAGES_TO_SUMMARIZE_ERROR.to_string()),
        });
    }
    None
}

// ===========================================================================
// extractSessionMemory — the composed post-sampling hook
// ===========================================================================
//
// This is the production entry point: the whole body of legacy's
// `sessionMemory.ts` `extractSessionMemory` hook, in legacy's order, with the
// two things this process cannot own pushed out to parameters —
//
// * the GrowthBook reads (`tengu_session_memory`, `tengu_sm_config`), which
//   the caller supplies as `gate_enabled` + `remote_config`;
// * `runForkedAgent`, which is the one network call in the chain. The hook
//   hands the caller a fully built [`ForkRequest`] and learns the outcome
//   through the `run_fork` seam.
//
// Everything else — the query-source filter, the thresholds, the file
// creation, the prompt bytes, the post-success bookkeeping — happens here.
// A caller therefore cannot get a half-wired extraction: it either passes the
// request to the model and reports back, or it does not run the hook.

/// The fork the hook asks the caller to run. Field-for-field the
/// `runForkedAgent` argument legacy passes from this hook:
/// `promptMessages: [createUserMessage({ content: userPrompt })]`,
/// `querySource: 'session_memory'`, `forkLabel: 'session_memory'`,
/// `canUseTool: createMemoryFileCanUseTool(memoryPath)`, and
/// `overrides: { readFileState }` (the isolated read-state map, which has no
/// Rust analogue; `memory_path` is what the canUseTool predicate needs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkRequest {
    pub prompt: String,
    pub query_source: &'static str,
    pub fork_label: &'static str,
    /// Absolute path of the file the fork is permitted to Edit — the only
    /// target [`memory_file_can_use_tool`] accepts.
    pub memory_path: String,
}

impl ForkRequest {
    /// Legacy's `canUseTool` for this fork: `Edit` on exactly `memory_path`,
    /// deny everything else.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn can_use_tool(&self, tool_name: &str, input: &serde_json::Value) -> CanUseToolDecision {
        memory_file_can_use_tool(&self.memory_path, tool_name, input)
    }
}

/// Why the hook stopped, for the caller's debug log. `Skipped` arms all mean
/// "no extraction this turn", matching legacy's early returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtractionSkip {
    /// `querySource !== 'repl_main_thread'` — subagents, teammates, forks.
    NotMainThread,
    /// `tengu_session_memory` cached gate is false.
    GateDisabled,
    /// `shouldExtractMemory` returned false (thresholds not met).
    Thresholds,
    /// The memory directory/file could not be prepared.
    FileSetup(String),
    /// `initSessionMemory()` never registered the hook for this session
    /// (bare mode, remote mode, or auto-compact disabled).
    NotRegistered,
}

/// What one hook run produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtractionOutcome {
    /// Nothing ran; the variant says why.
    Skipped(ExtractionSkip),
    /// The hook built the fork and the caller reported the result back.
    /// `request` is what was sent; `memory_path` is where the edit lands.
    Extracted {
        request: ForkRequest,
        memory_path: PathBuf,
        /// Content of the memory file BEFORE the fork ran. The caller needs it
        /// for nothing; the test does.
        previous_memory: String,
    },
}

/// Clock + path inputs the hook needs that legacy reads from module globals.
pub struct ExtractionContext<'a> {
    /// `context.querySource`.
    pub query_source: &'a str,
    /// `isSessionMemoryGateEnabled()` — cached `tengu_session_memory`.
    pub gate_enabled: bool,
    /// `getSessionMemoryRemoteConfig()` — cached `tengu_sm_config`.
    pub remote_config: SessionMemoryConfigPatch,
    /// `getClaudeConfigHomeDir()` for the template/prompt overrides. Native
    /// `~/.codeness`; the caller resolves it, this never guesses.
    pub config_home: &'a Path,
    /// Legacy `getSessionMemoryDir()`/`getSessionMemoryPath()` inputs.
    pub project_dir: &'a Path,
    pub session_id: &'a str,
    /// `tokenCountWithEstimation(messages)` — utils/tokens.ts is peer-owned.
    pub current_token_count: i64,
    /// `Date.now()` for `markExtractionStarted`.
    pub now_ms: u64,
}

/// `extractSessionMemory(context)` — see the section comment for the exact
/// legacy line mapping. `run_fork` stands in for `runForkedAgent`; returning
/// `Err` matches legacy's hook throwing, which leaves the extraction marked as
/// still running (legacy's `sequential` wrapper has no completion handler on
/// the throw path) and does NOT advance `lastSummarizedMessageId`.
pub fn extract_session_memory(
    state: &mut SessionMemoryState,
    context: &ExtractionContext<'_>,
    messages: &[SessionMessage],
    run_fork: &mut dyn FnMut(&ForkRequest) -> Result<(), String>,
) -> ExtractionOutcome {
    if context.query_source != "repl_main_thread" {
        return ExtractionOutcome::Skipped(ExtractionSkip::NotMainThread);
    }
    if !context.gate_enabled {
        return ExtractionOutcome::Skipped(ExtractionSkip::GateDisabled);
    }

    state.init_session_memory_config_if_needed(context.remote_config);

    if !state.should_extract_memory(context.current_token_count, messages) {
        return ExtractionOutcome::Skipped(ExtractionSkip::Thresholds);
    }

    state.mark_extraction_started(context.now_ms);

    let memory_dir = session_memory_dir(context.project_dir, context.session_id);
    let memory_path = session_memory_path(context.project_dir, context.session_id);
    let template = load_session_memory_template(context.config_home);
    let setup = match setup_session_memory_file(&memory_dir, &memory_path, &template) {
        Ok(setup) => setup,
        Err(error) => {
            return ExtractionOutcome::Skipped(ExtractionSkip::FileSetup(error.to_string()));
        }
    };

    let prompt_template = load_session_memory_prompt(context.config_home);
    let request = ForkRequest {
        prompt: build_session_memory_update_prompt(
            &prompt_template,
            &setup.current_memory,
            &setup.memory_path.to_string_lossy(),
        ),
        query_source: "session_memory",
        fork_label: "session_memory",
        memory_path: setup.memory_path.to_string_lossy().into_owned(),
    };

    match run_fork(&request) {
        Ok(()) => {}
        Err(_) => {
            return ExtractionOutcome::Skipped(ExtractionSkip::FileSetup(
                "session memory extraction fork failed".to_owned(),
            ));
        }
    }

    state.record_extraction_token_count(context.current_token_count);
    state.update_last_summarized_message_id_if_safe(messages);
    state.mark_extraction_completed();

    ExtractionOutcome::Extracted {
        request,
        memory_path: setup.memory_path,
        previous_memory: setup.current_memory,
    }
}

// ===========================================================================
// initSessionMemory — registration, cached gate, remote config
// ===========================================================================
//
// Legacy splits the session-memory lifecycle in two: `initSessionMemory()`
// (`sessionMemory.ts:357-375`) runs ONCE during setup and pushes the
// post-sampling hook, while the cached GrowthBook gate is read lazily on every
// hook run. The three functions below are the seam for that split, and
// [`SessionMemoryRuntime`] carries the state the hook accumulates.

/// `initSessionMemory()`'s registration decision: the hook is pushed only
/// outside bare mode (`setup.ts:293`), outside remote mode
/// (`getIsRemoteMode()`), and when auto-compact is enabled
/// (`isAutoCompactEnabled()`). The gate is deliberately NOT part of it —
/// legacy registers unconditionally and checks the cached flag per run.
pub fn init_session_memory(bare_mode: bool, remote_mode: bool, auto_compact_enabled: bool) -> bool {
    !bare_mode && !remote_mode && auto_compact_enabled
}

/// `isEnvTruthy` (`utils/envUtils.ts:32-37`): unset/empty is false, otherwise
/// the trimmed, lower-cased value must be `1`, `true`, `yes` or `on`.
fn env_truthy(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// `isSessionMemoryGateEnabled()`: the cached GrowthBook flag OR this build's
/// explicit [`SESSION_MEMORY_OPT_IN_ENV`] opt-in.
///
/// `cached_features` is the merged settings document's
/// `cachedGrowthBookFeatures` object — the same source `auto_dream` reads its
/// own gate from, and this build's only GrowthBook channel (it never talks to
/// GrowthBook). `None`, an absent key and a non-boolean value are all legacy's
/// `false` fallback.
pub fn gate_enabled(cached_features: Option<&serde_json::Value>, opt_in: Option<&str>) -> bool {
    let cached = cached_features
        .and_then(|features| features.get(SESSION_MEMORY_GATE_NAME))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    cached || env_truthy(opt_in)
}

/// `getSessionMemoryRemoteConfig()`: the `tengu_sm_config` object narrowed to
/// the three fields `initSessionMemoryConfigIfNeeded` reads.
///
/// `as_u64` is deliberate: the merge then applies legacy's `x > 0` rule (see
/// [`SessionMemoryState::init_session_memory_config_if_needed`]). A fractional
/// remote threshold is not representable in this patch and falls back to the
/// default rather than being silently truncated to a different number; no
/// shipped payload carries one.
pub fn remote_config(cached_features: Option<&serde_json::Value>) -> SessionMemoryConfigPatch {
    let Some(config) = cached_features.and_then(|features| features.get(SESSION_MEMORY_CONFIG_KEY))
    else {
        return SessionMemoryConfigPatch::default();
    };
    let field = |name: &str| config.get(name).and_then(serde_json::Value::as_u64);
    SessionMemoryConfigPatch {
        minimum_message_tokens_to_init: field("minimumMessageTokensToInit"),
        minimum_tokens_between_update: field("minimumTokensBetweenUpdate"),
        tool_calls_between_updates: field("toolCallsBetweenUpdates"),
    }
}

/// One session's `initSessionMemory()` outcome plus the module-global state
/// legacy keeps in `sessionMemory.ts` / `sessionMemoryUtils.ts` (the threshold
/// anchors and `lastMemoryMessageUuid`). It must outlive a single turn —
/// rebuilding it per turn would reset every threshold and re-extract forever.
#[derive(Clone, Debug)]
pub struct SessionMemoryRuntime {
    registered: bool,
    gate_enabled: bool,
    remote_config: SessionMemoryConfigPatch,
    state: SessionMemoryState,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SessionMemoryRuntime {
    pub fn new(
        registered: bool,
        gate_enabled: bool,
        remote_config: SessionMemoryConfigPatch,
    ) -> Self {
        Self {
            registered,
            gate_enabled,
            remote_config,
            state: SessionMemoryState::new(),
        }
    }

    /// The state a test double or a sessionless run starts from: the hook was
    /// never registered, so it can never run.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn disabled() -> Self {
        Self::new(false, false, SessionMemoryConfigPatch::default())
    }

    pub fn registered(&self) -> bool {
        self.registered
    }

    pub fn gate_enabled(&self) -> bool {
        self.gate_enabled
    }

    pub fn remote_config(&self) -> SessionMemoryConfigPatch {
        self.remote_config
    }

    pub fn state(&self) -> &SessionMemoryState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut SessionMemoryState {
        &mut self.state
    }

    /// The registered-hook half of `extractSessionMemory`: an unregistered
    /// session stops before the hook's own query-source and gate checks, which
    /// is `setup.ts` never pushing the hook at all. Registered sessions run
    /// [`extract_session_memory`] unchanged, so the gate, thresholds, file
    /// setup and post-success bookkeeping all keep their single owner.
    pub fn run_post_sampling(
        &mut self,
        context: &ExtractionContext<'_>,
        messages: &[SessionMessage],
        run_fork: &mut dyn FnMut(&ForkRequest) -> Result<(), String>,
    ) -> ExtractionOutcome {
        if !self.registered {
            return ExtractionOutcome::Skipped(ExtractionSkip::NotRegistered);
        }
        extract_session_memory(&mut self.state, context, messages, run_fork)
    }
}

/// `manuallyExtractSessionMemory`'s head plus the same setup/prompt build the
/// automatic hook uses, minus the thresholds — the `/summary` path legacy
/// exposes. The message-count guard returns its verbatim error text.
pub fn prepare_manual_extraction(
    context: &ExtractionContext<'_>,
    message_count: usize,
) -> Result<ForkRequest, ManualExtractionResult> {
    if let Some(failure) = manual_extraction_guard(message_count) {
        return Err(failure);
    }
    let memory_dir = session_memory_dir(context.project_dir, context.session_id);
    let memory_path = session_memory_path(context.project_dir, context.session_id);
    let template = load_session_memory_template(context.config_home);
    let setup =
        setup_session_memory_file(&memory_dir, &memory_path, &template).map_err(|error| {
            ManualExtractionResult {
                success: false,
                memory_path: None,
                error: Some(error.to_string()),
            }
        })?;
    let prompt_template = load_session_memory_prompt(context.config_home);
    Ok(ForkRequest {
        prompt: build_session_memory_update_prompt(
            &prompt_template,
            &setup.current_memory,
            &setup.memory_path.to_string_lossy(),
        ),
        query_source: "session_memory",
        fork_label: "session_memory_manual",
        memory_path: setup.memory_path.to_string_lossy().into_owned(),
    })
}

/// `getSessionMemoryContent()` — the reader the `/skillify` and away-summary
/// paths use. Returns `None` where legacy returns `null`, i.e. when the file
/// is inaccessible; any other read error propagates.
pub fn read_session_memory_content(
    project_dir: &Path,
    session_id: &str,
) -> std::io::Result<Option<String>> {
    let path = session_memory_path(project_dir, session_id);
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if is_fs_inaccessible(error.kind()) => Ok(None),
        Err(error) => Err(error),
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ---- JS-faithful primitives -------------------------------------------

    #[test]
    fn rough_token_count_matches_js_math_round() {
        // len 0..=13 cross-checked against live node v24 (probe rounds table);
        // the rest follow the identical half-up rule.
        for (len, want) in [
            (0usize, 0u64),
            (1, 0),
            (2, 1),
            (3, 1),
            (4, 1),
            (5, 1),
            (6, 2),
            (7, 2),
            (8, 2),
            (9, 2),
            (10, 3),
            (11, 3),
            (13, 3),
            (14, 4),
            (15, 4),
            (17, 4),
            (18, 5),
        ] {
            let s = "x".repeat(len);
            assert_eq!(rough_token_count(&s), want, "len {len}");
        }
        // half-up exactly at boundaries: 2 units -> 0.5 -> 1; 6 -> 1.5 -> 2
        assert_eq!(rough_token_count("xx"), 1);
        assert_eq!(rough_token_count("xxxxxx"), 2);
    }

    #[test]
    fn rough_token_count_uses_utf16_units_like_js() {
        // '\u{1F600}'.length == 2, flag pair == 4 (probe-pinned values).
        assert_eq!(utf16_len("\u{1F600}"), 2);
        assert_eq!(utf16_len("\u{1F1FA}\u{1F1F8}"), 4);
        assert_eq!(rough_token_count("\u{1F600}\u{1F600}\u{1F600}\u{1F600}"), 2);
        // CJK stays 1 unit per char (3 bytes each): 4 chars == 4 units == 1 token
        assert_eq!(rough_token_count("中中中中"), 1);
        // explicit bytes-per-token (the json-family 2 from tokenEstimation.ts)
        assert_eq!(rough_token_count_estimation("xxxxx", 2), 3);
    }

    #[test]
    fn js_trim_strips_exactly_the_js_whitespace_set() {
        let singles = [
            '\t', '\n', '\u{b}', '\u{c}', '\r', ' ', '\u{a0}', '\u{1680}',
        ];
        for c in singles {
            let s = format!("{c}abc{c}");
            assert_eq!(js_trim(&s), "abc", "U+{:04X}", c as u32);
        }
        for cp in 0x2000u32..=0x200a {
            let c = char::from_u32(cp).unwrap();
            assert_eq!(js_trim(&format!("{c}abc{c}")), "abc");
        }
        for c in [
            '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}', '\u{feff}',
        ] {
            assert_eq!(js_trim(&format!("{c}abc{c}")), "abc", "U+{:04X}", c as u32);
        }
        // The two divergences from Rust trim(), pinned by the engine probe:
        assert_eq!(js_trim("\u{85}abc"), "\u{85}abc", "JS keeps NEL");
        assert_eq!(js_trim("\u{feff}abc"), "abc", "JS strips BOM");
        // ZWSP / WJ are in NEITHER set:
        assert_eq!(js_trim("\u{200b}abc\u{200b}"), "\u{200b}abc\u{200b}");
        assert_eq!(js_trim("\u{2060}abc"), "\u{2060}abc");
    }

    #[test]
    fn fs_inaccessible_matches_legacy_code_set() {
        for k in [
            ErrorKind::NotFound,
            ErrorKind::PermissionDenied,
            ErrorKind::NotADirectory,
            ErrorKind::TooManyLinks, // ELOOP arrives as this on Windows; FilesystemLoop is unstable (probe: os 1142 -> TooManyLinks)
        ] {
            assert!(is_fs_inaccessible(k), "{k:?}");
        }
        // EROFS / ENOSPC etc. are NOT in the legacy set:
        assert!(!is_fs_inaccessible(ErrorKind::ReadOnlyFilesystem));
        assert!(!is_fs_inaccessible(ErrorKind::StorageFull));
        assert!(!is_fs_inaccessible(ErrorKind::Other));
    }

    // ---- templates ----------------------------------------------------------

    #[test]
    fn default_template_bytes_match_spec() {
        let t = default_session_memory_template();
        // Pinned by node extraction of the LF-normalized spec source.
        assert_eq!(utf16_len(&t), 1168);
        assert!(t.starts_with('\n'), "post-backtick newline is part of it");
        assert!(t.ends_with(
            "_Step by step, what was attempted, done? Very terse summary for each step_\n"
        ));
        assert_eq!(t.bytes().filter(|b| *b == b'\r').count(), 0);
        let headers: Vec<&str> = t.split('\n').filter(|l| l.starts_with("# ")).collect();
        assert_eq!(
            headers,
            DEFAULT_TEMPLATE_SECTION_HEADERS
                .iter()
                .map(|s| *s)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn default_update_prompt_bytes_match_spec() {
        let p = default_update_prompt();
        assert_eq!(utf16_len(&p), 3442);
        assert!(p.starts_with("IMPORTANT: This message and these instructions are NOT part"));
        // The ONE interpolation in the TS template resolved to 2000:
        assert!(p.contains("under ~2000 tokens/words"));
        assert!(!p.contains("${"));
        // The variable holes survive for substitute_variables to fill:
        assert_eq!(p.matches("{{notesPath}}").count(), 2);
        assert!(p.contains("{{currentNotes}}"));
        assert_eq!(p.bytes().filter(|b| *b == b'\r').count(), 0);
    }

    // ---- section analysis -----------------------------------------------------

    #[test]
    fn analyze_sections_drops_preamble_and_keeps_blank_sections() {
        let a = analyze_section_sizes("preamble text\n# A\nbody\n");
        assert_eq!(a, vec![("# A".to_string(), 1u64)]); // 'body' = 4 units
        // blank-content section: ['   '] is a non-empty array -> kept, 0 tokens
        let b = analyze_section_sizes("# A\n   \n# B\nx\n");
        assert_eq!(
            b,
            vec![("# A".to_string(), 0u64), ("# B".to_string(), 0u64)]
        ); // "x" is 1 unit -> round(1/4) = 0
    }

    #[test]
    fn analyze_section_boundary_shapes() {
        assert!(analyze_section_sizes("").is_empty());
        // header with NO following lines: dropped (currentContent empty)
        assert!(analyze_section_sizes("# Only").is_empty());
        // header followed by one empty line: [''] non-empty -> kept at 0
        assert_eq!(
            analyze_section_sizes("# H\n"),
            vec![("# H".to_string(), 0u64)]
        );
        // CRLF-ish input: split on \n only, the key carries the \r, and the
        // trimmed content "body here" = 9 units -> round(9/4) = 2
        assert_eq!(
            analyze_section_sizes("# H\r\nbody here\r\n"),
            vec![("# H\r".to_string(), 2u64)]
        );
    }

    #[test]
    fn analyze_section_content_trim_uses_js_trim() {
        // NBSP and BOM are JS-whitespace: pure-whitespace section -> 0 tokens
        assert_eq!(
            analyze_section_sizes("# H\n\u{a0}\u{feff}\n"),
            vec![("# H".to_string(), 0u64)]
        );
        // NEL is NOT JS whitespace -> 1 unit survives -> round(1/4) = 0
        assert_eq!(
            analyze_section_sizes("# H\n\u{85}\n"),
            vec![("# H".to_string(), 0u64)]
        );
    }

    #[test]
    fn reminders_four_quadrants_exact_strings() {
        let big = "# Big".to_string();
        // (1) nothing oversized, under budget -> silent
        assert_eq!(generate_section_reminders(&[(big.clone(), 2000)], 3000), "");
        // (2) oversized but within total budget
        let only = generate_section_reminders(&[(big.clone(), 2001)], 3000);
        assert!(only.starts_with(
            "\n\nIMPORTANT: The following sections exceed the per-section limit and MUST be condensed:\n"
        ));
        assert!(only.ends_with("- \"# Big\" is ~2001 tokens (limit: 2000)"));
        // (3) all sections sized fine but over total budget
        let budget = generate_section_reminders(&[], 12001);
        assert!(budget.starts_with(
            "\n\nCRITICAL: The session memory file is currently ~12001 tokens, which exceeds the maximum of 12000 tokens."
        ));
        // (4) both: CRITICAL part first, then the 'Oversized sections to condense' label
        let both = generate_section_reminders(&[(big.clone(), 2500)], 12001);
        let crit_at = both.find("CRITICAL").unwrap();
        let over_at = both.find("Oversized sections to condense:\n").unwrap();
        assert!(crit_at < over_at);
        assert!(both.ends_with("- \"# Big\" is ~2500 tokens (limit: 2000)"));
    }

    #[test]
    fn reminders_sort_descending_stable_like_js() {
        // Probe-pinned: entries Zebra,Apple,Mango,Banana; after descending
        // sort the order is Apple, Zebra, Mango, Banana (ties keep insertion).
        let sizes = vec![
            ("# Zebra".to_string(), 3000u64),
            ("# Apple".to_string(), 5000u64),
            ("# Mango".to_string(), 3000u64),
            ("# Banana".to_string(), 3000u64),
        ];
        let out = generate_section_reminders(&sizes, 100);
        let positions: Vec<usize> = ["# Apple", "# Zebra", "# Mango", "# Banana"]
            .iter()
            .map(|h| out.find(h).unwrap())
            .collect();
        let mut ascending = positions.clone();
        ascending.sort();
        assert_eq!(positions, ascending, "emitted Apple,Zebra,Mango,Banana");
    }

    #[test]
    fn analyze_sections_collapses_duplicate_headers_like_record() {
        // JS Record semantics (differential-probe pinned): a repeated header
        // keeps its FIRST insertion position but takes the LAST estimate.
        // '# A' aaaa(4u -> 1), '# B' bbbbbb(6u -> 2), '# A' again xxxxxxxxxx
        // (10u -> 3) -> position of first '# A', value 3.
        let dup = analyze_section_sizes("# A\naaaa\n# B\nbbbbbb\n# A\nxxxxxxxxxx\n");
        assert_eq!(
            dup,
            vec![("# A".to_string(), 3u64), ("# B".to_string(), 2u64)]
        );
    }

    // ---- substitute_variables ---------------------------------------------------

    #[test]
    fn substitute_variables_matches_js_regex_semantics() {
        // All expected outputs pinned by the live-engine probe (subs table).
        let cases: Vec<(&str, &[(&str, &str)], &str)> = vec![
            ("{{{foo}}}", &[("foo", "X")][..], "{X}"),
            ("{{ключ}}", &[("ключ", "X")][..], "{{ключ}}"), // \w is ASCII-only
            ("{{a_b1}}", &[("a_b1", "X")][..], "X"),
            ("{{9a}}", &[("9a", "X")][..], "X"), // leading digit is \w
            ("{{a}}", &[("a", "$&$'$$")][..], "$&$'$$"), // values are literal
            ("{{a}}", &[("a", "$<x>")][..], "$<x>"),
            ("{{a}}", &[("a", "{{b}}"), ("b", "C")][..], "{{b}}"), // single pass
            ("{{}}", &[("", "X")][..], "{{}}"),                    // \w+ needs >= 1 char
            ("{{ a }}", &[("a", "X")][..], "{{ a }}"),
            ("{{zzz}}", &[("a", "X")][..], "{{zzz}}"), // unknown kept
            ("{{toString}}", &[][..], "{{toString}}"), // own-property only
        ];
        for (template, vars, want) in cases {
            assert_eq!(substitute_variables(template, vars), want, "{template}");
        }
    }

    #[test]
    fn build_update_prompt_end_to_end_shape() {
        let notes = "# Session Title\nreal title line of text\n";
        let p =
            build_session_memory_update_prompt(&default_update_prompt(), notes, "/mem/summary.md");
        // {{notesPath}} appears twice in the template
        assert_eq!(p.matches("/mem/summary.md").count(), 2);
        // the notes text landed inside the <current_notes_content> fence
        assert!(p.contains("real title line of text"));
        assert!(!p.contains("{{currentNotes}}"));
        assert!(!p.contains("{{notesPath}}"));
        // notes are tiny -> no reminders tail
        assert!(!p.contains("MUST be condensed"));
        assert!(!p.contains("CRITICAL: The session memory file"));
    }

    #[test]
    fn is_session_memory_empty_js_trim_semantics() {
        let t = default_session_memory_template();
        assert!(is_session_memory_empty(&t, &t));
        assert!(is_session_memory_empty(&format!("{t}\n\n   "), &t));
        // BOM alone against an empty template part: js trims it away
        assert!(js_trim("\u{feff}\u{feff}").is_empty());
        assert!(
            !is_session_memory_empty("\u{85}", &t),
            "NEL is content to JS"
        );
        assert!(!is_session_memory_empty(&format!("{t}\nfilled"), &t));
    }

    // ---- truncation -----------------------------------------------------------

    #[test]
    fn truncate_passes_small_and_drops_nothing() {
        let s = "# A\nsmall\n# B\nmore\n";
        let (out, t) = truncate_session_memory_for_compact(s);
        assert_eq!(out, s);
        assert!(!t);
    }

    #[test]
    fn truncate_boundary_and_marker() {
        // Line of exactly budget-1 chars passes the first gate: 0+7999+1 == 8000
        // is NOT > 8000. The next line 8000+6+1 > 8000 breaks.
        let big_line = "x".repeat(MAX_SECTION_CHARS - 1);
        let s = format!("# Big\n{big_line}\nsecond\n");
        let (out, t) = truncate_session_memory_for_compact(&s);
        assert!(t);
        assert!(out.contains(&big_line));
        assert!(!out.contains("second"));
        // marker is a line starting with \n -> join leaves a blank line before it
        assert!(out.ends_with("\n\n[... section truncated for length ...]"));
        // a lone over-budget line keeps header only
        let over = "x".repeat(MAX_SECTION_CHARS + 1);
        let (out2, t2) = truncate_session_memory_for_compact(&format!("# Big\n{over}\n"));
        assert!(t2);
        assert!(!out2.contains("xxxx"));
    }

    #[test]
    fn truncate_counts_utf16_units_not_bytes_or_chars() {
        // 4001 emoji = 8002 units > 8000, though char count 4001 and bytes
        // 16004 would both answer differently. First-line gate:
        // 0 + 8002 + 1 > 8000 -> break -> header-only + marker.
        let s = format!("# Big\n{}\n", "\u{1F600}".repeat(4001));
        let (out, t) = truncate_session_memory_for_compact(&s);
        assert!(t);
        assert!(!out.contains("\u{1F600}"));
    }

    #[test]
    fn truncate_preamble_without_header_passes_through() {
        let (out, t) = truncate_session_memory_for_compact("just a line\nnext\n");
        assert_eq!(out, "just a line\nnext\n");
        assert!(!t);
    }

    // ---- state machine ----------------------------------------------------------

    #[test]
    fn config_defaults_and_patch_merge() {
        let mut st = SessionMemoryState::new();
        assert_eq!(st.config(), SessionMemoryConfig::default());
        st.set_config(SessionMemoryConfigPatch {
            minimum_tokens_between_update: Some(100),
            ..Default::default()
        });
        assert_eq!(st.config().minimum_tokens_between_update, 100);
        assert_eq!(st.config().minimum_message_tokens_to_init, 10_000);
        st.reset();
        assert_eq!(st.config(), SessionMemoryConfig::default());
    }

    #[test]
    fn remote_config_positive_only_and_memoized() {
        let mut st = SessionMemoryState::new();
        st.init_session_memory_config_if_needed(SessionMemoryConfigPatch {
            minimum_message_tokens_to_init: Some(0),
            minimum_tokens_between_update: Some(1234),
            tool_calls_between_updates: None,
        });
        assert_eq!(st.config().minimum_message_tokens_to_init, 10_000);
        assert_eq!(st.config().minimum_tokens_between_update, 1234);
        assert_eq!(st.config().tool_calls_between_updates, 3);
        assert!(st.remote_config_initialized());
        // memoized: second call is a no-op
        st.init_session_memory_config_if_needed(SessionMemoryConfigPatch {
            minimum_tokens_between_update: Some(9999),
            ..Default::default()
        });
        assert_eq!(st.config().minimum_tokens_between_update, 1234);
    }

    #[test]
    fn thresholds_boundary_inclusive_and_growth_from_anchor() {
        let st = SessionMemoryState::new();
        assert!(!st.has_met_initialization_threshold(9_999));
        assert!(st.has_met_initialization_threshold(10_000));
        let mut st2 = SessionMemoryState::new();
        st2.record_extraction_token_count(20_000);
        assert!(!st2.has_met_update_threshold(24_999));
        assert!(st2.has_met_update_threshold(25_000));
        // context shrank below the anchor: negative growth -> false, no panic
        assert!(!st2.has_met_update_threshold(0));
    }

    #[test]
    fn extraction_wait_decision_matrix() {
        use ExtractionWaitAction::*;
        assert_eq!(extraction_wait_action(None, 5000, 4000), DontWait);
        assert_eq!(extraction_wait_action(Some(4_000), 4_500, 4_000), PollAgain);
        // stale extraction (> 60s) outranks the timeout ordering: the legacy
        // loop checks staleness BEFORE the wait timeout, so even a waiter
        // that has blown its 15s gets DontWait, not TimedOut.
        assert_eq!(extraction_wait_action(Some(0), 60_001, 0), DontWait);
        // exactly 60_000 age is NOT stale (`>`), and a fresh waiter polls
        assert_eq!(extraction_wait_action(Some(0), 60_000, 59_000), PollAgain);
        // young extraction, waiter past 15s -> TimedOut
        assert_eq!(
            extraction_wait_action(Some(50_000), 65_001, 50_000),
            TimedOut
        );
        // exactly 15s of waiting is not yet a timeout (`>`)
        assert_eq!(
            extraction_wait_action(Some(50_000), 65_000, 50_000),
            PollAgain
        );
    }

    #[test]
    fn should_extract_init_gate_and_side_effects() {
        let msgs = || {
            vec![SessionMessage::assistant(
                "m1",
                Some(vec![AssistantBlock::Other]),
            )]
        };
        let mut st = SessionMemoryState::new();
        // below init -> false, NOT marked initialized
        assert!(!st.should_extract_memory(9_999, &msgs()));
        assert!(!st.is_session_memory_initialized());
        // crossing init marks the flag; update threshold (growth >= 5000 from
        // anchor 0) is met at 10_000, and the last turn has no tool calls ->
        // the natural-break branch fires immediately. (Legacy does exactly
        // this: initializing and extracting can coincide.)
        assert!(st.should_extract_memory(10_000, &msgs()));
        assert!(st.is_session_memory_initialized());
        assert_eq!(st.last_memory_message_uuid.as_deref(), Some("m1"));
    }

    #[test]
    fn should_extract_token_required_tool_or_break() {
        let mut st = SessionMemoryState::new();
        st.mark_session_memory_initialized();
        st.last_memory_message_uuid = Some("anchor".to_string());
        let msgs = vec![
            SessionMessage::user("anchor"),
            SessionMessage::assistant(
                "a1",
                Some(vec![AssistantBlock::ToolUse, AssistantBlock::ToolUse]),
            ),
            SessionMessage::user("u2"),
            SessionMessage::assistant("a2", Some(vec![AssistantBlock::ToolUse])),
            SessionMessage::assistant("a3", Some(vec![AssistantBlock::Other])),
        ];
        assert_eq!(count_tool_calls_since(&msgs, Some("anchor")), 3);
        // token growth 0 (anchor 0, now 0) -> both branches need tokens -> false
        assert!(!st.should_extract_memory(0, &msgs));
        // tokens + last turn clean -> true via natural break
        assert!(st.should_extract_memory(5_000, &msgs));
        assert_eq!(st.last_memory_message_uuid.as_deref(), Some("a3"));
        assert_eq!(count_tool_calls_since(&msgs, Some("a3")), 0);
        // anchor missing from history: foundStart stays false -> 0 counted
        assert_eq!(count_tool_calls_since(&msgs, Some("nope")), 0);
        // no anchor -> whole list counts
        assert_eq!(count_tool_calls_since(&msgs, None), 3);
        // non-array assistant content contributes 0, walking continues
        assert_eq!(
            count_tool_calls_since(&[SessionMessage::assistant("w", None)], None),
            0
        );
    }

    #[test]
    fn should_extract_uuid_guard_on_last_message() {
        let mut st = SessionMemoryState::new();
        st.mark_session_memory_initialized();
        let mut no_uuid = SessionMessage::user("x");
        no_uuid.uuid = None;
        let msgs = vec![no_uuid];
        // natural break + tokens -> true, but the anchor must NOT advance
        assert!(st.should_extract_memory(5_000, &msgs));
        assert_eq!(st.last_memory_message_uuid.as_deref(), None);
    }

    #[test]
    fn last_turn_predicate_walks_past_non_array_assistants() {
        let msgs = vec![
            SessionMessage::assistant("m1", Some(vec![AssistantBlock::ToolUse])),
            SessionMessage::user("m2"),
            SessionMessage::assistant("m3", None),
        ];
        assert!(has_tool_calls_in_last_assistant_turn(&msgs));
        let msgs2 = vec![
            SessionMessage::assistant("m1", Some(vec![AssistantBlock::Other])),
            SessionMessage::assistant("m3", None),
        ];
        assert!(!has_tool_calls_in_last_assistant_turn(&msgs2));
        assert!(!has_tool_calls_in_last_assistant_turn(&[]));
    }

    #[test]
    fn update_last_summarized_only_at_natural_break() {
        let with_tools = vec![SessionMessage::assistant(
            "m",
            Some(vec![AssistantBlock::ToolUse]),
        )];
        let mut st = SessionMemoryState::new();
        st.update_last_summarized_message_id_if_safe(&with_tools);
        assert_eq!(st.last_summarized_message_id(), None);
        let clean = vec![SessionMessage::assistant("m2", Some(vec![]))];
        st.update_last_summarized_message_id_if_safe(&clean);
        assert_eq!(st.last_summarized_message_id(), Some("m2"));
    }

    // ---- canUseTool -------------------------------------------------------------

    #[test]
    fn memory_file_can_use_tool_allows_only_edit_on_the_path() {
        let input = serde_json::json!({
            "file_path": "/mem/summary.md", "old_string": "a", "new_string": "b"
        });
        let allow = memory_file_can_use_tool("/mem/summary.md", "Edit", &input);
        assert!(matches!(&allow, CanUseToolDecision::Allow { updated_input }
                if updated_input == &input));
        let deny = memory_file_can_use_tool("/mem/summary.md", "Write", &input);
        assert!(matches!(&deny, CanUseToolDecision::Deny { message }
            if message == "only Edit on /mem/summary.md is allowed"));
        for bad in [
            serde_json::json!({"path": "/mem/summary.md"}),
            serde_json::json!({"file_path": 42}),
            serde_json::json!({"file_path": "/other"}),
            serde_json::json!(["/mem/summary.md"]),
            serde_json::json!("string"),
            serde_json::json!(null),
        ] {
            assert!(
                matches!(
                    memory_file_can_use_tool("/mem/summary.md", "Edit", &bad),
                    CanUseToolDecision::Deny { .. }
                ),
                "{bad}"
            );
        }
    }

    // ---- paths -------------------------------------------------------------------

    #[test]
    fn paths_follow_legacy_join_plus_sep_shape() {
        let root = Path::new("/home/u/.codeness/projects/p1");
        let dir = session_memory_dir(root, "sess-9");
        let s = dir.to_string_lossy().into_owned();
        assert!(s.ends_with(MAIN_SEPARATOR), "{s}");
        assert!(s.contains("session-memory"), "{s}");
        assert!(s.contains("sess-9"), "{s}");
        let p = session_memory_path(root, "sess-9");
        let ps = p.to_string_lossy().into_owned();
        assert!(ps.ends_with("summary.md"), "{ps}");
        assert!(!ps.ends_with(MAIN_SEPARATOR));
        // no double separators inside (join absorbed the dir's trailing sep)
        assert!(!ps.contains(&format!("{MAIN_SEPARATOR}{MAIN_SEPARATOR}")));
    }

    #[test]
    fn is_session_memory_path_prefix_and_traversal() {
        let root = Path::new("/home/u/.codeness/projects/p1");
        let inside = root
            .join("sess-9")
            .join("session-memory")
            .join("summary.md");
        assert!(is_session_memory_path(&inside, root, "sess-9"));
        // the directory itself is NOT inside itself (trailing-sep prefix rule)
        assert!(!is_session_memory_path(
            &root.join("sess-9").join("session-memory"),
            root,
            "sess-9"
        ));
        // sibling with the dir as a STRING prefix must not pass
        assert!(!is_session_memory_path(
            &root.join("sess-9").join("session-memory-evil/summary.md"),
            root,
            "sess-9"
        ));
        // '..' traversal must not forge membership (SECURITY case in legacy)
        let traversal =
            Path::new("/home/u/.codeness/projects/p1/sess-9/session-memory/../../outside/x.md");
        assert!(!is_session_memory_path(traversal, root, "sess-9"));
        // '.' segments normalize fine and DO pass
        let dotted = Path::new("/home/u/.codeness/projects/p1/sess-9/./session-memory/summary.md");
        assert!(is_session_memory_path(dotted, root, "sess-9"));
    }

    #[cfg(windows)]
    #[test]
    fn session_memory_path_comparison_is_case_insensitive_on_windows() {
        let project = Path::new(r"C:\Users\u\.codeness\projects\p1");
        let spelled_differently =
            Path::new(r"c:\users\U\.CODENESS\PROJECTS\P1\sess-9\SESSION-MEMORY\SUMMARY.MD");
        assert!(is_session_memory_path(
            spelled_differently,
            project,
            "sess-9"
        ));
    }

    #[test]
    fn normalized_path_clamps_and_unifies() {
        let n = |s: &str| normalized_path(Path::new(s)).to_string_lossy().into_owned();
        assert_eq!(
            n("/a/b/../c"),
            format!("{MAIN_SEPARATOR}a{MAIN_SEPARATOR}c")
        );
        assert_eq!(
            n("/a/../../b"),
            format!("{MAIN_SEPARATOR}b"),
            "clamps at root"
        );
        assert_eq!(
            n("/a/./b//"),
            format!("{MAIN_SEPARATOR}a{MAIN_SEPARATOR}b"),
            "trailing sep dropped"
        );
        assert_eq!(n("a/../b"), "b");
        assert_eq!(
            n("../a"),
            format!("..{MAIN_SEPARATOR}a"),
            "relative keeps leading .."
        );
        assert_eq!(n("/"), format!("{MAIN_SEPARATOR}"));
    }

    // ---- config loading (temp dirs; std only) --------------------------------------

    fn temp_subdir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let mut p = std::env::temp_dir();
        p.push(format!(
            "codeness-session_memory-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn setup_file_creates_with_template_once_and_rereads() {
        let root = temp_subdir("setup");
        let dir = root.join("memory");
        let path = dir.join("summary.md");
        let first = setup_session_memory_file(&dir, &path, "TEMPLATE\n").unwrap();
        assert!(!first.existed_before_setup);
        assert_eq!(first.current_memory, "TEMPLATE\n");
        assert!(dir.is_dir());
        // second pass after user content appeared — must not be reseeded
        std::fs::write(&path, "# Session Title\nkept notes\n").unwrap();
        let second = setup_session_memory_file(&dir, &path, "TEMPLATE\n").unwrap();
        assert!(second.existed_before_setup);
        assert_eq!(second.current_memory, "# Session Title\nkept notes\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_template_and_prompt_fallbacks_and_custom() {
        let root = temp_subdir("load");
        assert_eq!(
            load_session_memory_template(&root),
            default_session_memory_template()
        );
        assert_eq!(load_session_memory_prompt(&root), default_update_prompt());
        let cfg = root.join("session-memory").join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join("template.md"), "custom tmpl").unwrap();
        std::fs::write(cfg.join("prompt.md"), "custom {{currentNotes}} prompt").unwrap();
        assert_eq!(load_session_memory_template(&root), "custom tmpl");
        assert_eq!(
            load_session_memory_prompt(&root),
            "custom {{currentNotes}} prompt"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn manual_extraction_guard_message() {
        let g = manual_extraction_guard(0).unwrap();
        assert!(!g.success);
        assert_eq!(g.error.as_deref(), Some(NO_MESSAGES_TO_SUMMARIZE_ERROR));
        assert_eq!(g.memory_path, None);
        assert!(manual_extraction_guard(1).is_none());
    }

    /// `manual_extraction_guard` above pins the empty-transcript refusal; this
    /// pins everything AFTER it in the `/summary` path, which no test touched:
    /// `prepare_manual_extraction` builds the fork request (creating and seeding
    /// the memory file on the way) and `read_session_memory_content` is the
    /// reader `/skillify` uses. `main.rs:3149` and `:3181` call both, so this is
    /// a production contract, not a helper.
    ///
    /// `sessionMemory.ts` `manuallyExtractSessionMemory` sets the memory file up
    /// with the template BEFORE building the prompt, so a first-ever `/summary`
    /// hands the fork the template text rather than an empty file: that ordering
    /// is what the `previous_memory` assertion pins.
    #[test]
    fn manual_extraction_prepares_the_file_and_reads_it_back() {
        let root = temp_subdir("manual");
        let project_dir = root.join("project");
        let config_home = root.join("config");
        std::fs::create_dir_all(&config_home).unwrap();
        let context = ExtractionContext {
            query_source: "repl_main_thread",
            gate_enabled: true,
            remote_config: SessionMemoryConfigPatch::default(),
            config_home: &config_home,
            project_dir: &project_dir,
            session_id: "sess-manual",
            current_token_count: 0,
            now_ms: 1_700_000_000_000,
        };

        // The empty-transcript guard runs FIRST, before any file is created:
        // legacy returns without touching the memory directory.
        let refused = prepare_manual_extraction(&context, 0)
            .expect_err("an empty transcript must be refused");
        assert!(!refused.success);
        assert_eq!(
            refused.error.as_deref(),
            Some(NO_MESSAGES_TO_SUMMARIZE_ERROR)
        );
        assert_eq!(refused.memory_path, None);
        assert!(
            !session_memory_path(&project_dir, "sess-manual").exists(),
            "a refused extraction must not create the memory file"
        );

        // A real request: the file is created from the template, and the prompt
        // carries that template text plus the absolute memory path.
        let request = prepare_manual_extraction(&context, 3).expect("three messages is enough");
        let expected_path = session_memory_path(&project_dir, "sess-manual");
        assert_eq!(request.memory_path, expected_path.to_string_lossy());
        assert_eq!(request.query_source, "session_memory");
        assert_eq!(request.fork_label, "session_memory_manual");
        assert!(expected_path.is_file(), "the setup step creates the file");
        let seeded = std::fs::read_to_string(&expected_path).unwrap();
        assert_eq!(seeded, default_session_memory_template());
        assert!(
            request.prompt.contains(&seeded),
            "the prompt must carry the current notes it read back"
        );
        assert!(request.prompt.contains(&request.memory_path));

        // The reader returns the file, and reflects an edit made after setup —
        // which is the state the next extraction sees.
        assert_eq!(
            read_session_memory_content(&project_dir, "sess-manual").unwrap(),
            Some(seeded.clone())
        );
        std::fs::write(&expected_path, "# Session Title\nedited notes\n").unwrap();
        assert_eq!(
            read_session_memory_content(&project_dir, "sess-manual").unwrap(),
            Some("# Session Title\nedited notes\n".to_owned())
        );

        // An absent file is `None` (legacy `null`), not an error: the readers
        // branch on this to mean "no memory yet".
        assert_eq!(
            read_session_memory_content(&project_dir, "never-ran").unwrap(),
            None
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// `extract_session_memory` is the post-sampling hook and its four SKIP
    /// arms run before any I/O. None was named by a test. Each returns the
    /// distinct reason the caller needs to tell "not my thread" from "gate off"
    /// from "not yet", and the ordering matters: the query-source filter is
    /// checked first so a subagent never even initialises config.
    #[test]
    fn extract_session_memory_skip_arms_precede_all_io() {
        let root = temp_subdir("extract-skips");
        let project_dir = root.join("project");
        let config_home = root.join("config");
        std::fs::create_dir_all(&config_home).unwrap();
        let context = |query_source, gate_enabled, tokens| ExtractionContext {
            query_source,
            gate_enabled,
            remote_config: SessionMemoryConfigPatch::default(),
            config_home: &config_home,
            project_dir: &project_dir,
            session_id: "sess-extract",
            current_token_count: tokens,
            now_ms: 1_700_000_000_000,
        };
        let messages = vec![SessionMessage::assistant(
            "m1",
            Some(vec![AssistantBlock::Other]),
        )];
        let mut never_called = |_: &ForkRequest| -> Result<(), String> {
            panic!("a skipped extraction must never build a fork")
        };

        // 1. Any query source other than the REPL main thread (subagents,
        //    teammates, forks) skips, and does so before config init.
        let mut state = SessionMemoryState::new();
        assert_eq!(
            extract_session_memory(
                &mut state,
                &context("session_memory", true, 1_000_000),
                &messages,
                &mut never_called,
            ),
            ExtractionOutcome::Skipped(ExtractionSkip::NotMainThread)
        );
        assert!(
            !state.is_session_memory_initialized(),
            "the source filter runs before the config/init side effects"
        );

        // 2. Gate off (`tengu_session_memory` false).
        assert_eq!(
            extract_session_memory(
                &mut state,
                &context("repl_main_thread", false, 1_000_000),
                &messages,
                &mut never_called,
            ),
            ExtractionOutcome::Skipped(ExtractionSkip::GateDisabled)
        );

        // 3. Gate on but below the init threshold: no file, no fork.
        assert_eq!(
            extract_session_memory(
                &mut state,
                &context("repl_main_thread", true, 9_999),
                &messages,
                &mut never_called,
            ),
            ExtractionOutcome::Skipped(ExtractionSkip::Thresholds)
        );
        assert!(!session_memory_path(&project_dir, "sess-extract").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The SUCCESS arm of the same hook, end to end: crossing the threshold
    /// creates the memory file from the template, hands the fork a request
    /// carrying the previous content, and leaves the state consistent —
    /// extraction marked complete, the token anchor recorded, and
    /// `lastSummarizedMessageId` advanced because the last turn had no tool
    /// calls. A fork that FAILS must leave the extraction marked as started and
    /// must NOT advance the anchor: that difference is what makes the next tick
    /// retry instead of silently dropping the window.
    #[test]
    fn extract_session_memory_success_and_fork_failure_leave_different_state() {
        let root = temp_subdir("extract-run");
        let project_dir = root.join("project");
        let config_home = root.join("config");
        std::fs::create_dir_all(&config_home).unwrap();
        let context = ExtractionContext {
            query_source: "repl_main_thread",
            gate_enabled: true,
            remote_config: SessionMemoryConfigPatch::default(),
            config_home: &config_home,
            project_dir: &project_dir,
            session_id: "sess-run",
            current_token_count: 12_000,
            now_ms: 1_700_000_000_123,
        };
        // A clean last turn (no tool calls) so `updateLastSummarizedMessageIdIfSafe`
        // is allowed to advance.
        let messages = vec![SessionMessage::assistant(
            "m-final",
            Some(vec![AssistantBlock::Other]),
        )];

        // --- failure first, so the success case starts from its residue ------
        let mut state = SessionMemoryState::new();
        let mut failing = |request: &ForkRequest| -> Result<(), String> {
            assert_eq!(request.fork_label, "session_memory");
            assert_eq!(request.query_source, "session_memory");
            assert!(request.prompt.contains(&request.memory_path));
            Err("fork refused".to_owned())
        };
        let failed = extract_session_memory(&mut state, &context, &messages, &mut failing);
        assert_eq!(
            failed,
            ExtractionOutcome::Skipped(ExtractionSkip::FileSetup(
                "session memory extraction fork failed".to_owned()
            ))
        );
        assert_eq!(
            state.extraction_started_at(),
            Some(1_700_000_000_123),
            "a failed fork leaves the extraction marked as running"
        );
        assert_eq!(
            state.last_summarized_message_id(),
            None,
            "the anchor must not advance past a fork that produced nothing"
        );

        // --- success ---------------------------------------------------------
        let mut state = SessionMemoryState::new();
        let mut ok = |_: &ForkRequest| -> Result<(), String> { Ok(()) };
        let outcome = extract_session_memory(&mut state, &context, &messages, &mut ok);
        let (request, memory_path, previous_memory) = match outcome {
            ExtractionOutcome::Extracted {
                request,
                memory_path,
                previous_memory,
            } => (request, memory_path, previous_memory),
            other => panic!("crossing the threshold must extract, got {other:?}"),
        };
        assert_eq!(memory_path, session_memory_path(&project_dir, "sess-run"));
        assert!(memory_path.is_file());
        assert_eq!(previous_memory, default_session_memory_template());
        assert_eq!(
            request.memory_path,
            memory_path.to_string_lossy().into_owned()
        );
        assert_eq!(state.extraction_started_at(), None, "completion clears it");
        assert_eq!(state.tokens_at_last_extraction(), 12_000);
        assert_eq!(state.last_summarized_message_id(), Some("m-final"));

        // The file the fork was told to edit is the one the reader returns.
        assert_eq!(
            read_session_memory_content(&project_dir, "sess-run").unwrap(),
            Some(previous_memory)
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- initSessionMemory / gate / remote config -------------------------

    /// `initSessionMemory()` (`sessionMemory.ts:357-375`) and the two cached
    /// readers around it. The registration predicate is a plain conjunction of
    /// the three early returns, so the truth table is exhaustive here; the gate
    /// reader must accept the cached GrowthBook value OR the explicit opt-in,
    /// and a `tengu_sm_config` field of `0` must survive as `Some(0)` so the
    /// `> 0` merge (not this reader) decides it is unusable.
    #[test]
    fn registration_gate_and_remote_config_resolution() {
        assert!(init_session_memory(false, false, true));
        assert!(!init_session_memory(true, false, true), "bare mode");
        assert!(!init_session_memory(false, true, true), "remote mode");
        assert!(
            !init_session_memory(false, false, false),
            "auto-compact off"
        );

        assert!(!gate_enabled(None, None), "legacy's false default");
        assert!(!gate_enabled(Some(&serde_json::json!({})), None));
        assert!(!gate_enabled(
            Some(&serde_json::json!({ SESSION_MEMORY_GATE_NAME: false })),
            Some("off")
        ));
        assert!(gate_enabled(
            Some(&serde_json::json!({ SESSION_MEMORY_GATE_NAME: true })),
            None
        ));
        assert!(gate_enabled(None, Some("YES")));
        assert!(
            !gate_enabled(
                Some(&serde_json::json!({ SESSION_MEMORY_GATE_NAME: "true" })),
                None
            ),
            "a non-boolean cached value is legacy's `false` fallback"
        );

        let absent = remote_config(None);
        assert_eq!(absent, SessionMemoryConfigPatch::default());

        let cached = serde_json::json!({
            SESSION_MEMORY_CONFIG_KEY: {
                "minimumMessageTokensToInit": 20_000,
                "minimumTokensBetweenUpdate": 0,
                "toolCallsBetweenUpdates": 7,
                "ignored": "not a field",
            }
        });
        let patch = remote_config(Some(&cached));
        assert_eq!(
            patch,
            SessionMemoryConfigPatch {
                minimum_message_tokens_to_init: Some(20_000),
                minimum_tokens_between_update: Some(0),
                tool_calls_between_updates: Some(7),
            }
        );
        // The reader keeps the zero; `initSessionMemoryConfigIfNeeded` is what
        // rejects it, leaving the 5_000 default in place.
        let mut state = SessionMemoryState::new();
        state.init_session_memory_config_if_needed(patch);
        assert_eq!(
            state.config(),
            SessionMemoryConfig {
                minimum_message_tokens_to_init: 20_000,
                minimum_tokens_between_update: 5_000,
                tool_calls_between_updates: 7,
            }
        );
    }

    /// The registered-hook end-to-end case the lane exists for: a fake session
    /// whose memory file ALREADY holds prior summaries (a resumed session, or
    /// the second extraction of one) must hand the fork a request whose
    /// `<current_notes_content>` block is exactly that file. The fake fork
    /// deliberately does not Edit the file, which also pins that the hook reads
    /// — never rewrites — the previous content before the fork runs.
    #[test]
    fn post_sampling_hook_feeds_prior_summaries_to_the_fork() {
        let root = temp_subdir("prior-summaries");
        let project_dir = root.join("project");
        let config_home = root.join("config");
        std::fs::create_dir_all(&config_home).unwrap();
        let session_id = "sess-prior";
        let memory_path = session_memory_path(&project_dir, session_id);
        let prior = "# Session Title\nPrior summary alpha: wired the MCP config.\n\n# Current State\nPrior summary beta: waiting on review.\n";
        std::fs::create_dir_all(memory_path.parent().unwrap()).unwrap();
        std::fs::write(&memory_path, prior).unwrap();

        let messages = vec![
            SessionMessage::user("m1"),
            SessionMessage::assistant("m2", Some(vec![AssistantBlock::Other])),
        ];
        let context = ExtractionContext {
            query_source: "repl_main_thread",
            gate_enabled: true,
            remote_config: SessionMemoryConfigPatch::default(),
            config_home: &config_home,
            project_dir: &project_dir,
            session_id,
            current_token_count: 12_000,
            now_ms: 1_700_000_001_000,
        };
        let mut runtime = SessionMemoryRuntime::new(
            init_session_memory(false, false, true),
            gate_enabled(None, Some("1")),
            SessionMemoryConfigPatch::default(),
        );

        let mut prompts: Vec<String> = Vec::new();
        let mut run_fork = |request: &ForkRequest| -> Result<(), String> {
            assert_eq!(request.query_source, "session_memory");
            assert_eq!(request.fork_label, "session_memory");
            assert_eq!(request.memory_path, memory_path.to_string_lossy());
            prompts.push(request.prompt.clone());
            Ok(())
        };
        let outcome = runtime.run_post_sampling(&context, &messages, &mut run_fork);

        let (request, reported_path, previous_memory) = match outcome {
            ExtractionOutcome::Extracted {
                request,
                memory_path,
                previous_memory,
            } => (request, memory_path, previous_memory),
            other => panic!("a registered, gated session must extract, got {other:?}"),
        };
        assert_eq!(prompts.len(), 1, "exactly one fork per extraction");
        assert_eq!(request.prompt, prompts[0]);
        assert_eq!(reported_path, memory_path);
        assert_eq!(
            previous_memory, prior,
            "the existing summaries are read back"
        );
        assert!(
            request.prompt.contains("<current_notes_content>"),
            "the update prompt's memory-block wrapper"
        );
        assert!(
            request.prompt.contains(prior),
            "the prior summaries must reach the fork verbatim as the memory block"
        );
        assert!(request.prompt.contains(&request.memory_path));
        assert_eq!(
            std::fs::read_to_string(&memory_path).unwrap(),
            prior,
            "the hook itself never rewrites the file; only the fork does"
        );
        assert_eq!(runtime.state().last_summarized_message_id(), Some("m2"));
        assert_eq!(runtime.state().tokens_at_last_extraction(), 12_000);
        assert_eq!(runtime.state().extraction_started_at(), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The disabled gate is a no-op: no directory, no file, no fork, and the
    /// threshold state machine is not even initialised. The unregistered arm
    /// stops earlier still — `setup.ts` never pushed the hook — and reports the
    /// distinct reason the caller needs to tell the two apart.
    #[test]
    fn disabled_gate_and_unregistered_hook_are_no_ops() {
        let root = temp_subdir("gate-off");
        let project_dir = root.join("project");
        let config_home = root.join("config");
        std::fs::create_dir_all(&config_home).unwrap();
        let messages = vec![SessionMessage::assistant(
            "m1",
            Some(vec![AssistantBlock::Other]),
        )];
        let mut never_called =
            |_: &ForkRequest| -> Result<(), String> { panic!("gate off must not fork") };

        // Registered but gated off (`tengu_session_memory` false).
        let off_context = ExtractionContext {
            query_source: "repl_main_thread",
            gate_enabled: false,
            remote_config: SessionMemoryConfigPatch::default(),
            config_home: &config_home,
            project_dir: &project_dir,
            session_id: "sess-off",
            current_token_count: 1_000_000,
            now_ms: 1_700_000_002_000,
        };
        let mut gated_off = SessionMemoryRuntime::new(true, false, Default::default());
        assert_eq!(
            gated_off.run_post_sampling(&off_context, &messages, &mut never_called),
            ExtractionOutcome::Skipped(ExtractionSkip::GateDisabled)
        );
        assert!(
            !session_memory_dir(&project_dir, "sess-off").exists(),
            "a gated-off hook must not create the memory directory"
        );
        assert!(
            !gated_off.state().is_session_memory_initialized(),
            "the gate is checked before the threshold side effects"
        );

        // Never registered, even with the gate value on.
        let on_context = ExtractionContext {
            gate_enabled: true,
            ..off_context
        };
        let mut unregistered = SessionMemoryRuntime::disabled();
        assert_eq!(
            unregistered.run_post_sampling(&on_context, &messages, &mut never_called),
            ExtractionOutcome::Skipped(ExtractionSkip::NotRegistered)
        );
        assert!(!session_memory_dir(&project_dir, "sess-off").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn token_threshold_growth_and_config_casts_saturate() {
        let mut state = SessionMemoryState::new();
        state.record_extraction_token_count(i64::MAX);
        assert!(
            !state.has_met_update_threshold(i64::MIN),
            "negative growth after a shrink must not wrap into a huge positive value"
        );
        state.set_config(SessionMemoryConfigPatch {
            minimum_message_tokens_to_init: Some(u64::MAX),
            minimum_tokens_between_update: Some(u64::MAX),
            tool_calls_between_updates: None,
        });
        assert!(!state.has_met_initialization_threshold(i64::MAX - 1));
        state.record_extraction_token_count(0);
        assert!(!state.has_met_update_threshold(i64::MAX - 1));
    }
}
