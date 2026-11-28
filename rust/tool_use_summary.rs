//! Tool-use *batch* summary generation — the Haiku-backed service port.
//!
//! Spec: `src/services/toolUseSummary/toolUseSummaryGenerator.ts` (112 physical
//! lines), called from `src/query.ts:1469`.
//!
//! # Do not confuse this with `crate::tty::tool_use_summary`
//!
//! [`crate::tty::tool_use_summary`] is legacy's **`Tool.getToolUseSummary`** —
//! a purely local, per-tool call that reads one field out of one tool's input
//! (`description`, `file_path`, `pattern`, …) and caps it at 50 columns for the
//! transcript row. It never calls a model.
//!
//! This module is legacy's **`generateToolUseSummary`** — a *batch* summarizer
//! that takes every tool call of a completed round, renders them into a prompt,
//! and asks the small/fast model for a one-line label for the mobile UI. It is
//! named [`generate_tool_use_summary`] for exactly that reason: the two features
//! share a legacy word ("tool use summary") and do not share an implementation,
//! a caller, or an output.
//!
//! # What is and is not ported here
//!
//! Ported (pure, byte-exact against the legacy service via a bun probe — see the
//! tests): the system prompt, the user-prompt template, the 300-unit JSON
//! preview truncation, the 200-unit assistant-context prefix, the caller's
//! four-part skip predicate, the tool_use→tool_result pairing that builds the
//! batch, the last-text-block extraction, and the reply-text shaping.
//!
//! NOT ported (and still missing after wiring — see the WIRED section): the
//! `querySource` request attribution, the mobile-only cache marker
//! (`toolUseIDsToKeep`), and threading the turn's abort signal into the in-flight
//! request (the worker holds a fresh, never-cancelled token; a cancelled run
//! simply never drains the pending summary).
//!
//! # WIRED (this round) — the production caller
//!
//! The seam above is now driven from the main turn loop:
//! `ask_rich` (crate root, `rust/main.rs`) fires [`spawn_generation`] after a
//! dispatched tool
//! batch (gated by `crate::config::env_truthy` on
//! [`EMIT_TOOL_USE_SUMMARIES_ENV`], mirroring `src/query/config.ts:36-38`), and
//! drains the pending result at the top of the next provider round through
//! [`PendingGeneration::resolve`], exactly where legacy awaits the previous
//! round's summary before issuing the next request
//! (`src/query.ts:1054-1060`). On the stream-json wire the resolved summary
//! is emitted as a legacy-shaped `tool_use_summary` envelope
//! (`src/QueryEngine.ts:959-965`); with the plain-text output format the
//! generation still runs (the gate is the env var, not the format) but no
//! envelope surfaces, because the message is SDK-only
//! (`src/utils/messages.ts:2963-2966` ignores it outside the SDK stream) and it
//! is never a transcript message. The model is resolved per
//! `getSmallFastModel()` (`src/utils/model/model.ts:49-55`) through
//! [`small_fast_model`]; a fresh [`crate::api::ApiClient`] is rebuilt from the
//! parent's [`crate::config::Settings`] snapshot inside the worker thread —
//! `ApiClient` itself is not `Clone`, and `send_rich` reads the model from
//! `settings.model` (`rust/api.rs:1993`), so the clone-and-`set_model` step the
//! old header asked for happens here.

//!
//! # Known divergences from legacy, both reachable
//!
//! 1. **Object key order.** `serde_json` here is built without the
//!    `preserve_order` feature (`Cargo.toml:33`), so `serde_json::Value` stores
//!    object keys in a `BTreeMap` and re-serializes them **sorted**. Legacy's
//!    `JSON.stringify` keeps insertion order. `Serialized::Preformatted` exists
//!    so a caller that has the verbatim provider JSON can keep legacy's order;
//!    `Serialized::Value` cannot. Pinned by
//!    [`tests::serde_json_sorts_object_keys_unlike_json_stringify`].
//! 2. **A cut inside a surrogate pair.** Legacy slices UTF-16 code units, so it
//!    can leave a lone half of a surrogate pair at the cut. Rust `String` cannot
//!    hold one; this port emits U+FFFD, which is what the lone surrogate becomes
//!    once encoded as UTF-8 (the probe's own on-disk bytes). `Serialized::Value`
//!    also cannot round-trip it, because `serde_json` refuses to parse an
//!    unpaired surrogate in the first place. Pinned by
//!    [`tests::astral_cut_becomes_replacement_text`].
//!
//! Two further legacy behaviors are **unreachable** from a provider-JSON value
//! and so are documented rather than emulated: `undefined`/circular/`BigInt`
//! inputs yielding `'[unable to serialize]'` (modeled by `Serialized::Undefined`,
//! which no JSON parse can produce), and `Date`/`Map`/`Set` custom
//! `toJSON` shapes (the provider has already sent strings/objects).

#![allow(dead_code)] // several pure helpers stay test-only pins after the wiring.

use crate::{
    api::{ApiClient, CancellationToken, ContentBlock, RichMessage, RichOptions},
    config::Settings,
};
use serde_json::{Value, json};
use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread::JoinHandle,
    time::Duration,
};

/// The exact text of legacy `TOOL_USE_SUMMARY_SYSTEM_PROMPT`,
/// `src/services/toolUseSummary/toolUseSummaryGenerator.ts:15-24`.
///
/// Byte-exact: no trailing newline (the template literal ends after
/// `- Ran failing tests`), LF-only line endings, and the example lines are
/// markdown-ish `- ` bullets with no code fencing.
pub const TOOL_USE_SUMMARY_SYSTEM_PROMPT: &str = "Write a short summary label describing what these tool calls accomplished. It appears as a single-line row in a mobile app and truncates around 30 characters, so think git-commit-subject, not sentence.\n\nKeep the verb in past tense and the most distinctive noun. Drop articles, connectors, and long location context first.\n\nExamples:\n- Searched in auth/\n- Fixed NPE in UserService\n- Created signup endpoint\n- Read config.json\n- Ran failing tests";

/// Legacy `truncateJson(value, 300)` — the per-tool input/output preview cap,
/// `src/services/toolUseSummary/toolUseSummaryGenerator.ts:59-60`.
pub const JSON_PREVIEW_MAX_UNITS: usize = 300;

/// Legacy `lastAssistantText.slice(0, 200)`,
/// `src/services/toolUseSummary/toolUseSummaryGenerator.ts:66`.
pub const ASSISTANT_CONTEXT_MAX_UNITS: usize = 200;

/// Legacy's `err.cause.errorId`, `src/constants/errorIds.ts:15`. Kept because
/// the future effecting wrapper logs under it.
pub const E_TOOL_USE_SUMMARY_GENERATION_FAILED: u32 = 344;

/// The `querySource` tag legacy passes to `queryHaiku`,
/// `src/services/toolUseSummary/toolUseSummaryGenerator.ts:74`.
pub const QUERY_SOURCE: &str = "tool_use_summary_generation";

/// The three ways a tool's `input`/`output` can arrive for the prompt.
///
/// Legacy types both as `unknown` and runs `JSON.stringify` (`:104`); the
/// variants exist so the two *reachable* divergences in the header are a
/// caller's choice rather than a silent surprise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Serialized<'a> {
    /// Re-serialize through `serde_json`. Key order will be **sorted**, unlike
    /// legacy. Convenient, and what a caller holding a parsed `Value` has.
    Value(&'a Value),
    /// Use these bytes verbatim, truncated as usual. Preserves legacy's
    /// insertion order; use it when the raw provider substring is at hand.
    Preformatted(&'a str),
    /// Legacy `undefined`, whose `JSON.stringify` returns `undefined` and so
    /// makes the `str.length` read throw into `'[unable to serialize]'`
    /// (`:109-110`). Reachable in Rust only when the caller says so.
    Undefined,
}

impl Serialized<'_> {
    /// Legacy `jsonStringify(value)` followed by its `catch` arm: the literal
    /// `'[unable to serialize]'` (`:104`, `:110`).
    fn stringify(&self) -> String {
        match self {
            Serialized::Value(value) => crate::json::stringify_js(value),
            Serialized::Preformatted(raw) => (*raw).to_owned(),
            Serialized::Undefined => "[unable to serialize]".to_owned(),
        }
    }
}

/// One entry of legacy's `tools: ToolInfo[]` (`:26-30`, `:33`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolInfo<'a> {
    pub name: &'a str,
    pub input: Serialized<'a>,
    pub output: Serialized<'a>,
}

/// Legacy `truncateJson` (`:102-112`): keep the whole string when it is at or
/// under `max_length` UTF-16 code units, else `slice(0, max_length - 3)` plus
/// the three literal dots.
///
/// The comparison is `<=` (`:105`), so a 300-unit value is NOT truncated, and
/// the returned truncated string is always exactly `max_length` units long.
pub fn truncate_json_text(raw: &str, max_length: usize) -> String {
    if utf16_len(raw) <= max_length {
        return raw.to_owned();
    }
    // `max_length >= 3` is a caller invariant (the two constants above); a
    // saturating subtraction keeps a nonsensical cap from underflowing rather
    // than panicking inside a non-critical UI decoration.
    let keep = max_length.saturating_sub(3);
    let mut out = utf16_prefix(raw, keep);
    out.push_str("...");
    out
}

/// Legacy `String.prototype.length` — UTF-16 code units, not bytes and not
/// code points. `字` counts 1 and `😀` counts 2, which is what makes the
/// probe's `cjk-50` case pass untruncated and its `astral-*` cases cut in half.
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// Legacy `String.prototype.slice(0, end)` over UTF-16 units.
///
/// When `end` lands between the two units of a surrogate pair, legacy keeps a
/// lone surrogate; a Rust `String` cannot, so U+FFFD is pushed in its place —
/// exactly one unit, so the length contract still holds. See the header for
/// where those bytes are (and are not) identical to legacy.
fn utf16_prefix(text: &str, end: usize) -> String {
    let mut out = String::with_capacity(text.len().min(end * 3));
    let mut units = 0usize;
    for ch in text.chars() {
        let width = ch.len_utf16();
        if units + width > end {
            if units < end {
                out.push('\u{FFFD}');
            }
            break;
        }
        out.push(ch);
        units += width;
    }
    out
}

/// Legacy's per-tool line, `:61`: `` `Tool: ${name}\nInput: ${in}\nOutput: ${out}` ``.
///
/// The three lines are literal; the labels are not localized and the value
/// lines carry the truncated JSON with no indentation and no code fence.
pub fn render_tool_line(tool: &ToolInfo<'_>) -> String {
    format!(
        "Tool: {}\nInput: {}\nOutput: {}",
        tool.name,
        truncate_json_text(&tool.input.stringify(), JSON_PREVIEW_MAX_UNITS,),
        truncate_json_text(&tool.output.stringify(), JSON_PREVIEW_MAX_UNITS,),
    )
}

/// Legacy's `contextPrefix`, `:65-67`.
///
/// The guard is JS truthiness on `lastAssistantText`, so the empty string gets
/// NO prefix line at all (probe case `assistant-empty`) — an empty string is
/// falsy. A non-empty value is cut at [`ASSISTANT_CONTEXT_MAX_UNITS`] units and
/// the prefix ends with a blank line.
pub fn render_context_prefix(last_assistant_text: Option<&str>) -> String {
    match last_assistant_text {
        Some(text) if !text.is_empty() => format!(
            "User's intent (from assistant's last message): {}\n\n",
            utf16_prefix(text, ASSISTANT_CONTEXT_MAX_UNITS)
        ),
        _ => String::new(),
    }
}

/// Legacy's `userPrompt`, `:71`:
/// `` `${contextPrefix}Tools completed:\n\n${toolSummaries}\n\nLabel:` ``
///
/// Tools are joined with exactly one blank line (`:63`) in the order the
/// provider sent them; there is no reordering, dedup, cap on batch size, or
/// chunking into multiple requests anywhere in this module or at
/// `src/query.ts:1469` — the whole completed batch goes into one prompt. The
/// prompt ends with `Label:` and no trailing newline, which is the nudge that
/// makes the model complete the line rather than explain itself.
pub fn build_user_prompt(tools: &[ToolInfo<'_>], last_assistant_text: Option<&str>) -> String {
    let tool_summaries = tools
        .iter()
        .map(render_tool_line)
        .collect::<Vec<_>>()
        .join("\n\n");
    format!(
        "{}Tools completed:\n\n{}\n\nLabel:",
        render_context_prefix(last_assistant_text),
        tool_summaries
    )
}

/// Everything the future model call needs, as data.
///
/// This is the seam, not a request: building it touches no network, no config,
/// no clock. Legacy's call is `queryHaiku({systemPrompt, userPrompt, signal,
/// options})` (`:69-81`) with `options = {querySource:
/// 'tool_use_summary_generation', enablePromptCaching: true, agents: [],
/// isNonInteractiveSession, hasAppendSystemPrompt: false, mcpTools: []}`.
///
/// `queryHaiku` then pins `model: getSmallFastModel()`
/// (`src/services/api/claude.ts:3416`), which resolves as
/// `ANTHROPIC_SMALL_FAST_MODEL` → configured `fast` tier → default Haiku
/// (`src/utils/model/model.ts:49-55`), with `thinking: disabled`, `tools: []`,
/// an empty permission context, and no streaming (`:3392-3428`).
///
/// To wire this, a later commit needs all of:
/// 1. a Rust `getSmallFastModel` (absent — 0 hits),
/// 2. a cloned [`crate::api::ApiClient`] with `set_model` applied, since
///    `send_rich` reads `self.settings.model` (`rust/api.rs:1993`),
/// 3. a spawn + channel, because `ApiClient::send*` is blocking and legacy
///    explicitly does not await this before the next API call
///    (`src/query.ts:1468-1481` assigns the promise and keeps going),
/// 4. a `tool_use_summary` message type (`src/types/message.ts:78-82`,
///    built by `src/utils/messages.ts:5110-5121` from `summary` +
///    `precedingToolUseIds` + a uuid + an ISO timestamp) and a place for it in
///    Rust's transcript stream — neither exists today,
/// 5. the `querySource` attribution on Rust's request accounting, and
/// 6. legacy's swallow: `catch { logError; return null }` (`:90-96`), under
///    [`E_TOOL_USE_SUMMARY_GENERATION_FAILED`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolUseSummaryRequest {
    /// Legacy wraps one string with `asSystemPrompt([…])`, so exactly one entry.
    pub system_prompt: Vec<String>,
    pub user_prompt: String,
    pub is_non_interactive_session: bool,
    /// Legacy hardcodes `true` at `:75`.
    pub enable_prompt_caching: bool,
}

/// Legacy's whole argument object except `signal` (`:69-81`).
///
/// `is_non_interactive_session` is a parameter because legacy reads it from the
/// tool-use context at `src/query.ts:1472`; it is not a constant.
pub fn build_request(
    tools: &[ToolInfo<'_>],
    last_assistant_text: Option<&str>,
    is_non_interactive_session: bool,
) -> ToolUseSummaryRequest {
    ToolUseSummaryRequest {
        system_prompt: vec![TOOL_USE_SUMMARY_SYSTEM_PROMPT.to_owned()],
        user_prompt: build_user_prompt(tools, last_assistant_text),
        is_non_interactive_session,
        enable_prompt_caching: true,
    }
}

/// The four-part predicate at `src/query.ts:1415-1420`, in that order.
///
/// All four must hold. Note what is *not* here: no `feature()` gate (those are
/// tree-shaking boundaries and this one has none), no `USER_TYPE === 'ant'`
/// check, and no batch-size check. The gate is
/// `isEnvTruthy(process.env.CLAUDE_CODE_EMIT_TOOL_USE_SUMMARIES)`
/// (`src/query/config.ts:36-38`) — a plain env var, so this path is reachable
/// in an external build. Subagents (`agent_id` set) are skipped because they
/// never surface in the mobile UI (`:1419`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallerGate<'a> {
    pub emit_tool_use_summaries: bool,
    pub tool_use_block_count: usize,
    pub aborted: bool,
    pub agent_id: Option<&'a str>,
}

impl CallerGate<'_> {
    /// `true` when legacy would call `generateToolUseSummary` at all.
    pub fn should_generate(&self) -> bool {
        self.emit_tool_use_summaries
            && self.tool_use_block_count > 0
            && !self.aborted
            && self.agent_id.is_none()
    }
}

/// The first skip inside the service: `tools.length === 0 → null` (`:51-53`).
///
/// This one is *not* redundant with [`CallerGate::should_generate`] — legacy
/// checks both, and the service returns before building any prompt.
pub fn service_skips_empty_batch(tools: &[ToolInfo<'_>]) -> bool {
    tools.is_empty()
}

/// `src/query.ts:1437-1466`: pair each `tool_use` block with the
/// `tool_result` that answers its id, keeping provider order.
///
/// The pairing is a linear `find` per block, so the FIRST result carrying that
/// `tool_use_id` wins and later duplicates are ignored. A block with no
/// matching result — or a result without a `content` field — gets legacy's
/// `null` (`:1461-1464`), which serializes to the four characters `null`, not
/// to `[unable to serialize]`.
pub fn collect_tool_infos<'a>(
    blocks: &[(&'a str, &'a str, &'a Value)], // (id, name, input)
    results: &[(&'a str, &'a Value)],         // (tool_use_id, result block)
) -> Vec<ToolInfo<'a>> {
    blocks
        .iter()
        .map(|&(id, name, input)| {
            static NO_OUTPUT: Value = Value::Null;
            let output = results
                .iter()
                .find(|&&(result_id, _)| result_id == id)
                .and_then(|(_, block)| block.get("content"))
                .unwrap_or(&NO_OUTPUT);
            ToolInfo {
                name,
                input: Serialized::Value(input),
                output: Serialized::Value(output),
            }
        })
        .collect()
}

/// `src/query.ts:1421-1434`: the last assistant message's LAST text block.
///
/// Empty content, content with no text block, and a text block whose `text`
/// field is absent all yield `None`, which means no prefix line (`:65`).
pub fn extract_last_assistant_text(blocks: Option<&[Value]>) -> Option<&str> {
    let text_blocks: Vec<&Value> = blocks?
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .collect();
    text_blocks
        .last()
        .and_then(|block| block.get("text"))
        .and_then(Value::as_str)
}

/// `src/services/toolUseSummary/toolUseSummaryGenerator.ts:83-89`: keep the
/// `text` blocks, join with no separator, trim, and turn an empty result into
/// `None` (`summary || null`).
///
/// The `filter` runs on `response.message.content`, so a missing content array
/// is legacy's `TypeError` into the outer `catch` — which also yields `None`.
/// Modeled here by returning `None` from the caller's `Option`, not by
/// inventing an error.
///
/// Trim caveat, recorded rather than emulated: JS `String.trim()` strips
/// U+FEFF, Rust's does not. Not pinned because the probe could not reach it
/// through `queryHaiku`'s typed content.
pub fn shape_summary_text(blocks: &[Value]) -> Option<String> {
    let joined = blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .map(|block| {
            block
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
        })
        .collect::<String>();
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

// ---------------------------------------------------------------------------
// Effecting layer — the wired production seam
// ---------------------------------------------------------------------------

/// Legacy `process.env.CLAUDE_CODE_EMIT_TOOL_USE_SUMMARIES`, tested with
/// `isEnvTruthy` at `src/query/config.ts:36-38`. Exported so the turn loop
/// gates on the same name the service documents.
pub const EMIT_TOOL_USE_SUMMARIES_ENV: &str = "CLAUDE_CODE_EMIT_TOOL_USE_SUMMARIES";

/// The worker's own provider-request ceiling. Legacy inherits `queryHaiku`'s
/// request timeout; Rust caps the advisory call explicitly so a wedged
/// provider cannot hold the pending slot past the next round.
pub const GENERATION_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the next round waits on the worker. Legacy does `await
/// pendingToolUseSummary` with no extra cap (`query.ts:1055-1059`) — the
/// promise's own request timeout bounds it — so the Rust drain waits past
/// the worker's request ceiling rather than inventing a shorter budget:
/// dropping a summary that legacy would deliver (a slow-but-successful
/// Haiku call) would be a silent divergence.
pub const DEFAULT_DRAIN_WAIT: Duration = Duration::from_secs(31);

/// Serialization for tests that pin `ANTHROPIC_SMALL_FAST_MODEL` —
/// `spawn_generation`'s worker reads it at request time, and cargo runs
/// tests in threads, so the value a test asserts on is unstable without
/// this lock. Shared with `main.rs`'s wiring tests through
/// `crate::tool_use_summary::TEST_ENV_LOCK`.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The SDK wire shape — legacy yields exactly this from
/// `src/QueryEngine.ts:959-965` (`type`, `summary`, `preceding_tool_use_ids`,
/// `session_id`), plus the `uuid` the message itself carries
/// (`src/utils/messages.ts:5108-5119`), which
/// `SDKToolUseSummaryMessageSchema` requires. The main loop writes it to the
/// stream-json stdout directly (best-effort like legacy's SDK enqueue); the
/// `output` module has no `StructuredMessage` arm for it on purpose — the
/// message is SDK-only, never a transcript entry, and `output.rs` is another
/// lane's file.
pub fn summary_envelope(
    summary: &str,
    preceding_tool_use_ids: &[String],
    uuid: &str,
    session_id: Option<&str>,
) -> Value {
    json!({
        "type": "tool_use_summary",
        "summary": summary,
        "preceding_tool_use_ids": preceding_tool_use_ids,
        "uuid": uuid,
        "session_id": session_id,
    })
}

/// Legacy `getSmallFastModel()` (`src/utils/model/model.ts:49-55`), reduced to
/// the chain this build can reach: `ANTHROPIC_SMALL_FAST_MODEL` env →
/// `ANTHROPIC_DEFAULT_HAIKU_MODEL` env → the default Haiku. The middle legacy
/// tier, `resolveConfiguredTierModel('fast')`, reads the provider model-profile
/// system (`src/utils/model/modelStrings.ts`), which has no Rust equivalent in
/// this tree — recorded as a documented gap rather than invented. The default
/// is the value `getDefaultHaikuModel()` returns unconditionally below its env
/// branch (`model.ts:55-59`): Haiku 4.5, the same string
/// `crate::api::subagent_runner::resolve_agent_model` maps `haiku` to.
pub fn small_fast_model() -> String {
    if let Ok(value) = std::env::var("ANTHROPIC_SMALL_FAST_MODEL") {
        if !value.trim().is_empty() {
            return value;
        }
    }
    if let Ok(value) = std::env::var("ANTHROPIC_DEFAULT_HAIKU_MODEL") {
        if !value.trim().is_empty() {
            return value;
        }
    }
    "claude-haiku-4-5".to_owned()
}

/// One spawned, not-yet-drained summary generation — legacy's
/// `nextPendingToolUseSummary` promise (`src/query.ts:1469-1481`).
pub struct PendingGeneration {
    join: JoinHandle<()>,
    rx: Receiver<Option<String>>,
}

/// Spawn the model call behind [`generate_with`], mirroring the legacy
/// fire-and-forget: `query.ts:1468` assigns the promise and the loop keeps
/// going without awaiting it. The worker owns its own
/// [`crate::api::CancellationToken`], rebuilt client, and model override —
/// `send_rich` is blocking, so a synchronous "don't block the next API call"
/// needs a thread. A panic or send failure inside the worker surfaces through
/// the dropped channel and resolves to `None`, which is legacy's
/// `catch { logError; return null }` (`:90-96`) under
/// [`E_TOOL_USE_SUMMARY_GENERATION_FAILED`]: the summary is advisory, and no
/// generation failure may ever fail the turn that awaits it.
pub fn spawn_generation(
    settings: Settings,
    request: ToolUseSummaryRequest,
    timeout: Duration,
) -> PendingGeneration {
    let (tx, rx) = mpsc::channel();
    let join = std::thread::spawn(move || {
        let summary = generate_with(&settings, &request, timeout).ok().flatten();
        // A dropped receiver means the run ended before the next drain — the
        // summary was advisory, so nothing here escalates.
        let _ = tx.send(summary);
    });
    PendingGeneration { join, rx }
}

/// The turn loop's one-slot summary register: the pending worker plus the
/// tool ids its label describes (what legacy's `createToolUseSummaryMessage`
/// stamps into `precedingToolUseIds`, `src/utils/messages.ts:5108-5119`). The
/// slot is single because legacy keeps exactly one `nextPendingToolUseSummary`
/// per query-loop state, and a round that spawns overwrites nothing — the
/// previous round's slot was already drained at its top.
#[derive(Default)]
pub struct SummaryTurnState {
    pending: Option<PendingGeneration>,
    tool_use_ids: Vec<String>,
}

impl SummaryTurnState {
    pub fn set(&mut self, pending: PendingGeneration, tool_use_ids: Vec<String>) {
        self.pending = Some(pending);
        self.tool_use_ids = tool_use_ids;
    }

    /// Take the slot for draining (legacy reads `pendingToolUseSummary` and
    /// clears it in the same state transition, `src/query.ts:318,1096`).
    pub fn take(&mut self) -> Option<(PendingGeneration, Vec<String>)> {
        self.pending
            .take()
            .map(|worker| (worker, std::mem::take(&mut self.tool_use_ids)))
    }
}

impl PendingGeneration {
    /// Resolve the pending summary, waiting at most `wait` for the worker
    /// (legacy awaits the promise at the top of the next round, `:1055-1059`;
    /// the worker's own request is capped by the `timeout` handed to
    /// [`spawn_generation`], so this cannot hang past it). A timed-out or
    /// panicked worker yields `None` and the turn proceeds without a label.
    pub fn resolve(self, wait: Duration) -> Option<String> {
        match self.rx.recv_timeout(wait) {
            Ok(summary) => summary,
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                // Dropping the handle detaches the worker (standard
                // `JoinHandle` semantics): the thread holds only an owned
                // client + request, its send is already ignored, and its
                // HTTP call is bounded by the `GENERATION_TIMEOUT` the
                // client was built with — so it terminates on its own.
                // This toolchain exposes neither `abort` nor `detach`.
                drop(self.join);
                None
            }
        }
    }
}

/// The wired equivalent of legacy's `generateToolUseSummary`
/// (`src/services/toolUseSummary/toolUseSummaryGenerator.ts:45-97`): build the
/// request, pin `getSmallFastModel()`, send one non-streaming, toolless,
/// thinking-disabled turn, and shape the reply text. `Ok(None)` is legacy's
/// `null` — the service's own "failed but harmless" answer, which every caller
/// swallows.
pub fn generate_with(
    settings: &Settings,
    request: &ToolUseSummaryRequest,
    timeout: Duration,
) -> anyhow::Result<Option<String>> {
    let mut settings = settings.clone();
    settings.model = small_fast_model();
    let client = match settings.provider {
        Some(kind) => ApiClient::new_for_provider(settings.clone(), kind)?,
        None => ApiClient::new(settings.clone())?,
    };
    // Legacy caps this call by its own budget, not the main request's; the
    // per-client timeout is the closest Rust knob and keeps a wedged provider
    // from stalling the next drain.
    let client = client.with_timeout(timeout)?;
    // Legacy tags this call `querySource: 'tool_use_summary_generation'`
    // (`src/services/toolUseSummary/toolUseSummaryGenerator.ts:74`), which is
    // NOT on `FOREGROUND_529_RETRY_SOURCES` — during a capacity cascade the
    // summary is dropped on the first 529 rather than retried
    // (`src/services/api/withRetry.ts:317-325`). The tag is what makes the
    // transport apply that rule; an untagged client would retry.
    let client = client.with_query_source("tool_use_summary_generation");
    // Legacy wraps one string with `asSystemPrompt([…])`; the provider adapters
    // lift a single-text system RichMessage into the wire's system field
    // (`providers.rs:789-794`), which is how the `system` array in the test's
    // captured body arrives.
    let history = vec![
        RichMessage {
            role: "system".into(),
            content: request
                .system_prompt
                .iter()
                .map(|part| ContentBlock::Text(part.clone()))
                .collect(),
            is_meta: None,
        },
        RichMessage::user(request.user_prompt.clone()),
    ];
    let options = RichOptions {
        tools: Vec::new(),
        tool_choice: None,
        reasoning_effort: None,
        // `queryHaiku` disables thinking: `:3392-3428` sends
        // `thinking: {type:'disabled'}` with `tools: []` and no streaming.
        thinking_mode: Some("disabled".into()),
        thinking_budget_tokens: None,
        task_budget: None,
    };
    let cancel = CancellationToken::new();
    let turn = client.send_rich(&history, &options, &cancel)?;
    // Legacy reads `response.message.content` and catches everything else
    // (`:83-96`); a failed/cancelled provider turn has no blocks to shape, so
    // both fall into the same `Ok(None)` the caller swallows.
    if !matches!(turn.status, crate::api::TurnStatus::Completed) {
        return Ok(None);
    }
    let blocks: Vec<Value> = turn
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(json!({"type": "text", "text": text})),
            _ => None,
        })
        .collect();
    Ok(shape_summary_text(&blocks))
}

#[cfg(test)]
mod effecting_tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // The env pinning serializes on `TEST_ENV_LOCK` (module level, shared
    // with main.rs's wiring tests): cargo runs tests in threads, so pinning
    // a process-global env var races without it.

    fn settings_for(url: &str) -> Settings {
        Settings {
            api_format: crate::config::ApiFormat::Anthropic,
            provider: None,
            base_url: url.to_owned(),
            model: "parent-model".to_owned(),
            max_tokens: Some(64),
            api_key: "test-key".to_owned(),
            bearer_auth: false,
            headers: Default::default(),
            config_dir: std::env::temp_dir(),
            data_dir: std::env::temp_dir(),
        }
    }

    fn anthropic_reply(text: &str) -> String {
        json!({
            "id": "msg_test",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": text}],
            "model": "claude-haiku-4-5",
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 3}
        })
        .to_string()
    }

    /// One-request loopback provider: records the request body, replies with
    /// `reply`, and lets the test inspect what was actually sent.
    fn provider(
        reply: String,
    ) -> (
        String,
        std::sync::mpsc::Receiver<Value>,
        std::thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let size = socket.read(&mut chunk).unwrap();
                assert!(size > 0);
                data.extend_from_slice(&chunk[..size]);
                if let Some(end) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break end + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while data.len() < header_end + length {
                let size = socket.read(&mut chunk).unwrap();
                assert!(size > 0);
                data.extend_from_slice(&chunk[..size]);
            }
            let body: Value =
                serde_json::from_slice(&data[header_end..header_end + length]).unwrap();
            let _ = tx.send(body);
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        });
        (url, rx, handle)
    }

    fn fixture_request() -> ToolUseSummaryRequest {
        build_request(
            &[ToolInfo {
                name: "Read",
                input: Serialized::Value(&json!({"file_path": "src/app.ts"})),
                output: Serialized::Value(&json!("contents")),
            }],
            Some("I will read the file"),
            true,
        )
    }

    #[test]
    fn generate_with_pins_the_small_fast_model_and_sends_the_service_prompt() {
        let _env_guard = TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // SAFETY: process-global env; `TEST_ENV_LOCK` keeps the two
        // model-pinning tests from racing each other.
        let previous = std::env::var("ANTHROPIC_SMALL_FAST_MODEL").ok();
        unsafe { std::env::set_var("ANTHROPIC_SMALL_FAST_MODEL", "fast-pin-model") };
        let (url, rx, handle) = provider(anthropic_reply("Read app.ts"));
        let request = fixture_request();
        let summary = generate_with(&settings_for(&url), &request, Duration::from_secs(5))
            .unwrap()
            .expect("a shaped summary");
        assert_eq!(summary, "Read app.ts");
        let body = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        handle.join().unwrap();
        // The pinned model reaches the wire even though the parent settings
        // carried a different one — the whole reason the header demanded a
        // clone-and-override instead of a borrowed client.
        assert_eq!(body["model"], "fast-pin-model");
        // `system` is a joined string, or a cache-marked block array depending
        // on the provider's cache gates; read the text through both shapes.
        // Block 0 is legacy's attribution header (`claude.ts:1364-1371`), not
        // part of the service prompt this test pins.
        let system = match &body["system"] {
            Value::String(text) => text.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .filter(|text| !text.starts_with("x-anthropic-billing-header"))
                .collect::<Vec<_>>()
                .join("\n"),
            other => panic!("no system on the wire: {other}"),
        };
        assert_eq!(system, TOOL_USE_SUMMARY_SYSTEM_PROMPT);
        assert_eq!(body["messages"][0]["role"], "user");
        let user_text = serde_json::to_string(&body["messages"][0]["content"]).unwrap();
        assert!(user_text.contains("Tool: Read"), "{user_text}");
        assert!(user_text.contains("User's intent"), "{user_text}");
        assert!(
            body.get("tools").is_none_or(|tools| {
                tools.is_null() || tools.as_array().is_some_and(|t| t.is_empty())
            }),
            "queryHaiku sends no tools: {body}"
        );
        match previous {
            Some(value) => unsafe { std::env::set_var("ANTHROPIC_SMALL_FAST_MODEL", value) },
            None => unsafe { std::env::remove_var("ANTHROPIC_SMALL_FAST_MODEL") },
        }
    }

    #[test]
    fn spawn_generation_resolves_the_summary_without_blocking_the_caller() {
        // Same env race as the pin test: the worker reads
        // `ANTHROPIC_SMALL_FAST_MODEL` at request time and the assertion
        // compares against `small_fast_model()`.
        let _env_guard = TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (url, rx, handle) = provider(anthropic_reply("Ran the tests"));
        let request = fixture_request();
        let pending = spawn_generation(settings_for(&url), request, Duration::from_secs(5));
        // Fire-and-forget: spawning returned immediately while the worker is
        // still mid-request, exactly the non-await legacy comments at
        // `query.ts:1468`.
        let summary = pending.resolve(Duration::from_secs(10));
        assert_eq!(summary.as_deref(), Some("Ran the tests"));
        let body = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        handle.join().unwrap();
        assert_eq!(body["model"], small_fast_model());
    }

    #[test]
    fn a_provider_error_resolves_to_none_and_never_fails_the_turn() {
        // A 400 JSON error: legacy's `catch { logError; return null }`
        // (`:90-96`). Non-retryable status, so the worker finishes fast
        // without burning the retry-backoff budget of the transport.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let responder = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let size = match socket.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(size) => size,
                };
                data.extend_from_slice(&chunk[..size]);
                if data.windows(4).any(|part| part == b"\r\n\r\n") {
                    break;
                }
            }
            let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"fixture rejection"}}"#;
            let _ = write!(
                socket,
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        let pending = spawn_generation(
            settings_for(&url),
            fixture_request(),
            Duration::from_secs(5),
        );
        assert_eq!(pending.resolve(Duration::from_secs(20)), None);
        responder.join().unwrap();
    }

    #[test]
    fn empty_reply_text_resolves_like_legacy_null_summary() {
        let (url, _rx, handle) = provider(anthropic_reply("   \n "));
        let summary = generate_with(
            &settings_for(&url),
            &fixture_request(),
            Duration::from_secs(5),
        )
        .unwrap();
        handle.join().unwrap();
        assert_eq!(summary, None, "JS `summary || null` trims to falsy");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The system prompt is asserted as a whole string, not by fragments,
    /// because a single dropped newline changes what the model outputs.
    #[test]
    fn system_prompt_is_the_exact_legacy_template() {
        assert_eq!(
            TOOL_USE_SUMMARY_SYSTEM_PROMPT,
            "Write a short summary label describing what these tool calls accomplished. It appears as a single-line row in a mobile app and truncates around 30 characters, so think git-commit-subject, not sentence.\n\nKeep the verb in past tense and the most distinctive noun. Drop articles, connectors, and long location context first.\n\nExamples:\n- Searched in auth/\n- Fixed NPE in UserService\n- Created signup endpoint\n- Read config.json\n- Ran failing tests"
        );
        // Probe: JSON.stringify of the captured systemPrompt was a 1-element
        // array whose only entry equals this string.
        assert_eq!(
            build_request(
                &[tool(
                    "Read",
                    json!({"file_path": "src/a.ts"}),
                    json!("hello")
                )],
                None,
                false,
            )
            .system_prompt,
            vec![TOOL_USE_SUMMARY_SYSTEM_PROMPT.to_owned()]
        );
        assert_eq!(utf16_len(TOOL_USE_SUMMARY_SYSTEM_PROMPT), 444);
    }

    /// Reference-taking twin of [`tool`], for cases that build the `Value`
    /// first (a `json!` in an argument position cannot be borrowed in place).
    fn tool2<'a>(name: &'static str, input: &'a Value, output: &'a Value) -> ToolInfo<'a> {
        ToolInfo {
            name,
            input: Serialized::Value(input),
            output: Serialized::Value(output),
        }
    }

    fn tool(name: &str, input: Value, output: Value) -> ToolInfo<'static> {
        // Leaked so the helper stays ergonomic; tests never free it.
        let input: &'static Value = Box::leak(Box::new(input));
        let output: &'static Value = Box::leak(Box::new(output));
        ToolInfo {
            name: Box::leak(name.to_owned().into_boxed_str()),
            input: Serialized::Value(input),
            output: Serialized::Value(output),
        }
    }

    /// Probe case `single-small` — captured verbatim from the legacy run.
    #[test]
    fn prompt_bytes_single_tool() {
        assert_eq!(
            build_user_prompt(
                &[tool(
                    "Read",
                    json!({"file_path": "src/a.ts"}),
                    json!("hello")
                )],
                None
            ),
            "Tools completed:\n\nTool: Read\nInput: {\"file_path\":\"src/a.ts\"}\nOutput: \"hello\"\n\nLabel:"
        );
    }

    /// Probe cases `two-tools` / `three-tools`: exactly one blank line between
    /// entries, provider order preserved.
    #[test]
    fn prompt_bytes_multi_tool_join_and_order() {
        assert_eq!(
            build_user_prompt(
                &[
                    tool("Bash", json!({"command": "ls"}), json!("a.txt")),
                    tool("Grep", json!({"pattern": "TODO"}), json!("2 hits")),
                ],
                None,
            ),
            "Tools completed:\n\nTool: Bash\nInput: {\"command\":\"ls\"}\nOutput: \"a.txt\"\n\nTool: Grep\nInput: {\"pattern\":\"TODO\"}\nOutput: \"2 hits\"\n\nLabel:"
        );
        let three = build_user_prompt(
            &[
                tool("A", json!({"i": 1}), json!("o1")),
                tool("B", json!({"i": 2}), json!("o2")),
                tool("C", json!({"i": 3}), json!("o3")),
            ],
            None,
        );
        assert_eq!(
            three,
            "Tools completed:\n\nTool: A\nInput: {\"i\":1}\nOutput: \"o1\"\n\nTool: B\nInput: {\"i\":2}\nOutput: \"o2\"\n\nTool: C\nInput: {\"i\":3}\nOutput: \"o3\"\n\nLabel:"
        );
        // No cap on batch size anywhere: 200 tools still produce one prompt.
        let many = build_user_prompt(&vec![tool("A", json!({"i": 1}), json!("o1")); 200], None);
        assert_eq!(many.matches("Tool: A").count(), 200);
        assert!(many.ends_with("\n\nLabel:"));
    }

    /// Probe cases `ascii-input-289..294` — the `<= 300` boundary.
    ///
    /// `{"k":"<n a's>"}` is `n + 9` units, so `n <= 292` passes through whole
    /// and `n >= 293` becomes exactly 291 a's plus three dots (300 units). The
    /// probe reported prompt lengths 351/352/353/354/354/354 for
    /// n = 289/290/291/292/293/294, which is what these asserts encode.
    #[test]
    fn json_preview_straddles_300_units() {
        let whole = |n: usize| -> String { format!("{{\"k\":\"{}\"}}", "a".repeat(n)) };
        let prompt_for = |n: usize| -> String {
            let raw = whole(n);
            build_user_prompt(
                &[ToolInfo {
                    name: "X",
                    input: Serialized::Preformatted(&raw),
                    output: Serialized::Preformatted("null"),
                }],
                None,
            )
        };
        for (n, len) in [(289usize, 351usize), (290, 352), (291, 353), (292, 354)] {
            assert_eq!(utf16_len(&prompt_for(n)), len, "untruncated {n}");
            assert!(prompt_for(n).contains(&whole(n)), "{n} keeps every a");
        }
        // 293 and 294 are the discriminating pair: one a apart in, byte-identical out.
        // slice(0,297) of `{"k":"<n a's>"}` is `{"k":"` + 291 a's -- the closing
        // `"}` is cut away, which is why the probe's line ends in `...` and not `..."`.
        let truncated = format!("{{\"k\":\"{}...", "a".repeat(291));
        assert_eq!(prompt_for(293), prompt_for(294));
        assert_eq!(utf16_len(&prompt_for(293)), 354);
        assert_eq!(
            prompt_for(293),
            format!("Tools completed:\n\nTool: X\nInput: {truncated}\nOutput: null\n\nLabel:")
        );
        // The truncation is `slice(0, 297) + '...'` — always exactly 300 units.
        assert_eq!(utf16_len(&truncate_json_text(&whole(400), 300)), 300);
        assert!(truncate_json_text(&whole(400), 300).ends_with("..."));
        // And `<=` means a 300-unit value keeps its own trailing characters.
        assert_eq!(truncate_json_text(&whole(291), 300), whole(291));
        assert_eq!(
            truncate_json_text(&"a".repeat(301), 300),
            format!("{}...", "a".repeat(297))
        );
    }

    /// Probe cases `cjk-50`, `astral-split-low`, `astral-split-high`:
    /// lengths are UTF-16 units, so 50 `字` are 50 units and one `😀` is two.
    #[test]
    fn preview_length_is_utf16_units_not_codepoints_or_bytes() {
        assert_eq!(utf16_len(&"字".repeat(50)), 50);
        assert_eq!(utf16_len("😀"), 2);
        // 字 is 3 bytes in UTF-8; a byte-based cap would truncate far too early.
        let cjk = format!("{{\"k\":\"{}\"}}", "字".repeat(50));
        assert_eq!(utf16_len(&cjk), 58);
        assert_eq!(cjk.len(), 158);
        assert_eq!(truncate_json_text(&cjk, 300), cjk);
        // 100 CJK = 100 units but 300 bytes — still whole at a 300-unit cap.
        let big_cjk = "字".repeat(100);
        assert_eq!(big_cjk.len(), 300);
        assert_eq!(utf16_len(&big_cjk), 100);
        assert_eq!(truncate_json_text(&big_cjk, 300), big_cjk);
    }

    /// Probe `astral-split-low` (cut lands after both surrogates) and
    /// `astral-split-high` (cut lands between them). Divergence #2 in the
    /// header: the second becomes U+FFFD, which is what those bytes look like
    /// once legacy's string is UTF-8 encoded (as in the probe's own JSON).
    #[test]
    fn astral_cut_becomes_replacement_text() {
        let low = format!("{{\"k\":\"{}😀bbbb\"}}", "a".repeat(289));
        assert_eq!(utf16_len(&low), 303);
        assert_eq!(
            truncate_json_text(&low, 300),
            format!("{{\"k\":\"{}😀...", "a".repeat(289))
        );
        let high = format!("{{\"k\":\"{}😀bbbb\"}}", "a".repeat(290));
        assert_eq!(utf16_len(&high), 304);
        assert_eq!(
            truncate_json_text(&high, 300),
            format!("{{\"k\":\"{}\u{FFFD}...", "a".repeat(290))
        );
        // One unit kept, one unit replaced: still exactly 300 out.
        assert_eq!(utf16_len(&truncate_json_text(&high, 300)), 300);
    }

    /// Probe cases `assistant-1/199/200/201/250` and `assistant-empty`.
    ///
    /// 201 and 250 produce the SAME prompt as 200 (the cap), and the empty
    /// string produces no prefix at all because JS truthiness gates it.
    #[test]
    fn assistant_prefix_caps_at_200_units_and_empty_is_no_prefix() {
        let base = build_user_prompt(&[tool("Read", json!({}), json!("ok"))], None);
        assert_eq!(
            base,
            "Tools completed:\n\nTool: Read\nInput: {}\nOutput: \"ok\"\n\nLabel:"
        );
        let one = build_user_prompt(&[tool("Read", json!({}), json!("ok"))], Some("m"));
        assert_eq!(
            one,
            format!("User's intent (from assistant's last message): m\n\n{base}")
        );
        assert_eq!(utf16_len(&one), 109);
        let at_199 = build_user_prompt(
            &[tool("Read", json!({}), json!("ok"))],
            Some(&"m".repeat(199)),
        );
        assert_eq!(utf16_len(&at_199), 307);
        assert!(at_199.contains(&format!(": {}\n\n", "m".repeat(199))));
        for n in [200usize, 201, 250] {
            let p = build_user_prompt(
                &[tool("Read", json!({}), json!("ok"))],
                Some(&"m".repeat(n)),
            );
            assert_eq!(utf16_len(&p), 308, "cap holds at input {n}");
            assert!(
                p.contains(&format!(": {}\n\n", "m".repeat(200))),
                "exactly 200 kept at {n}"
            );
        }
        // Empty string is falsy in JS -> the prefix vanishes entirely.
        assert_eq!(
            build_user_prompt(&[tool("Read", json!({}), json!("ok"))], Some("")),
            base
        );
        assert_eq!(render_context_prefix(None), "");
        assert_eq!(render_context_prefix(Some("")), "");
        // Probe `assistant-astral-split`: 199 'n' then a split emoji.
        let p = build_user_prompt(
            &[tool("Read", json!({}), json!("ok"))],
            Some(&format!("{}\u{1F600}{}", "n".repeat(199), "q".repeat(30))),
        );
        assert_eq!(utf16_len(&p), 308);
        assert!(p.contains(&format!(": {}\u{FFFD}\n\n", "n".repeat(199))));
    }

    /// Probe cases `undefined-io`, `circular-input`, `bigint-input`: legacy's
    /// `catch` in `truncateJson` returns this exact literal.
    #[test]
    fn unable_to_serialize_literal() {
        assert_eq!(
            build_user_prompt(
                &[ToolInfo {
                    name: "U",
                    input: Serialized::Undefined,
                    output: Serialized::Undefined
                }],
                None,
            ),
            "Tools completed:\n\nTool: U\nInput: [unable to serialize]\nOutput: [unable to serialize]\n\nLabel:"
        );
        // Bracketed, lower-case, and NOT truncated further (21 units < 300).
        assert_eq!(Serialized::Undefined.stringify(), "[unable to serialize]");
    }

    /// Probe cases `scalars`, `empty-input-obj`, `escapes`: raw JSON values.
    #[test]
    fn scalar_and_escape_shapes_match_json_stringify() {
        assert_eq!(
            build_user_prompt(
                &[
                    tool("S", json!("plain string"), json!(42)),
                    tool("S", json!(true), json!(false)),
                    tool("S", json!(0), json!("")),
                ],
                None,
            ),
            "Tools completed:\n\nTool: S\nInput: \"plain string\"\nOutput: 42\n\nTool: S\nInput: true\nOutput: false\n\nTool: S\nInput: 0\nOutput: \"\"\n\nLabel:"
        );
        assert_eq!(
            build_user_prompt(&[tool("N", json!({}), json!({}))], None),
            "Tools completed:\n\nTool: N\nInput: {}\nOutput: {}\n\nLabel:"
        );
        // Probe `escapes`. Legacy's JSON.stringify keeps insertion order (q,
        // nl, u), which `Serialized::Value` cannot (it would sort them) — so
        // the byte-exact pin uses `Preformatted`, and the sort is pinned
        // separately just below.
        assert_eq!(
            build_user_prompt(
                &[ToolInfo {
                    name: "E",
                    input: Serialized::Preformatted(
                        "{\"q\":\"a\\\"b\\\\c\",\"nl\":\"x\\ny\\tz\",\"u\":\"é \"}"
                    ),
                    output: Serialized::Preformatted("\"line1\\nline2\""),
                }],
                None,
            ),
            "Tools completed:\n\nTool: E\nInput: {\"q\":\"a\\\"b\\\\c\",\"nl\":\"x\\ny\\tz\",\"u\":\"é \"}\nOutput: \"line1\\nline2\"\n\nLabel:"
        );
        // The same object through Serialized::Value: insertion order and escapes
        // both match `JSON.stringify` now that `preserve_order` is enabled.
        let escapes_value = json!({"q": "a\"b\\c", "nl": "x\ny\tz", "u": "é "});
        assert_eq!(
            build_user_prompt(&[tool2("E", &escapes_value, &json!("line1\nline2"))], None,),
            "Tools completed:\n\nTool: E\nInput: {\"q\":\"a\\\"b\\\\c\",\"nl\":\"x\\ny\\tz\",\"u\":\"é \"}\nOutput: \"line1\\nline2\"\n\nLabel:"
        );
    }

    /// Probe `key-order`: legacy emits `{"z":1,"a":2,...}`. With
    /// `serde_json/preserve_order` the `Serialized::Value` path now produces
    /// the same bytes, and `Preformatted` remains the escape hatch for inputs
    /// that arrive as text.
    #[test]
    fn serialized_value_matches_json_stringify_key_order() {
        let value = json!({"z": 1, "a": 2, "m": [3, {"deep": true}], "n": null, "s": "x"});
        let via_value = build_user_prompt(
            &[ToolInfo {
                name: "W",
                input: Serialized::Value(&value),
                output: Serialized::Preformatted("[1,\"two\",null]"),
            }],
            None,
        );
        let via_raw = build_user_prompt(
            &[ToolInfo {
                name: "W",
                input: Serialized::Preformatted(
                    "{\"z\":1,\"a\":2,\"m\":[3,{\"deep\":true}],\"n\":null,\"s\":\"x\"}",
                ),
                output: Serialized::Preformatted("[1,\"two\",null]"),
            }],
            None,
        );
        // Legacy's exact probe bytes:
        let legacy = "Tools completed:\n\nTool: W\nInput: {\"z\":1,\"a\":2,\"m\":[3,{\"deep\":true}],\"n\":null,\"s\":\"x\"}\nOutput: [1,\"two\",null]\n\nLabel:";
        assert_eq!(via_raw, legacy);
        assert_eq!(via_value, legacy);
    }

    /// The four conditions at `src/query.ts:1415-1420`, each flipped alone.
    #[test]
    fn caller_gate_is_a_four_way_conjunction() {
        let open = CallerGate {
            emit_tool_use_summaries: true,
            tool_use_block_count: 2,
            aborted: false,
            agent_id: None,
        };
        assert!(open.should_generate());
        assert!(
            !CallerGate {
                emit_tool_use_summaries: false,
                ..open
            }
            .should_generate(),
            "env gate off"
        );
        assert!(
            !CallerGate {
                tool_use_block_count: 0,
                ..open
            }
            .should_generate(),
            "no tool calls"
        );
        assert!(
            !CallerGate {
                aborted: true,
                ..open
            }
            .should_generate(),
            "aborted mid-batch"
        );
        assert!(
            !CallerGate {
                agent_id: Some("a1"),
                ..open
            }
            .should_generate(),
            "subagent"
        );
        // One tool call is enough; an empty-string agent id is still Some.
        assert!(
            CallerGate {
                tool_use_block_count: 1,
                ..open
            }
            .should_generate()
        );
        assert!(
            !CallerGate {
                agent_id: Some(""),
                ..open
            }
            .should_generate()
        );
    }

    /// `:51-53` — the service's own guard, and the only one that runs before
    /// any prompt is built.
    #[test]
    fn service_returns_null_for_an_empty_batch() {
        assert!(service_skips_empty_batch(&[]));
        assert!(!service_skips_empty_batch(&[tool(
            "Read",
            json!({}),
            json!("x")
        )]));
        // Legacy returns null WITHOUT calling queryHaiku (probe `empty-tools`:
        // madeCall=false, returned=null), so no prompt exists to compare.
    }

    /// `src/query.ts:1437-1466` — pairing, order, first-match wins, and the
    /// two ways a block ends up with legacy `null` output.
    #[test]
    fn batch_pairing_is_ordered_first_match_and_defaults_to_null() {
        let a = json!({"c": 1});
        let b = json!({"c": 2});
        let hit = json!({"type": "tool_result", "tool_use_id": "t1", "content": "the output"});
        let dup = json!({"type": "tool_result", "tool_use_id": "t1", "content": "second wins? no"});
        let no_content = json!({"type": "tool_result", "tool_use_id": "t2"});
        let infos = collect_tool_infos(
            &[("t1", "Read", &a), ("t2", "Write", &b), ("t3", "Bash", &b)],
            &[
                ("t3", &no_content),
                ("t2", &no_content),
                ("t1", &dup),
                ("t1", &hit),
            ],
        );
        assert_eq!(infos.len(), 3);
        // Order follows the blocks, not the results.
        assert_eq!(infos[0].name, "Read");
        assert_eq!(infos[2].name, "Bash");
        // First matching result wins for t1: "second wins? no" is what a
        // linear find() over this input reaches first.
        let prompt = build_user_prompt(&infos, None);
        assert!(prompt.contains("Output: \"second wins? no\""), "{prompt}");
        // t2 matched a block with no `content`, t3 matched nothing: both `null`.
        assert_eq!(prompt.matches("Output: null").count(), 2, "{prompt}");
    }

    /// `src/query.ts:1421-1434`.
    #[test]
    fn last_assistant_text_is_the_final_text_block_only() {
        let text = |t: &str| json!({"type": "text", "text": t});
        assert_eq!(extract_last_assistant_text(None), None);
        assert_eq!(extract_last_assistant_text(Some(&[])), None);
        assert_eq!(
            extract_last_assistant_text(Some(&[
                json!({"type": "tool_use", "id": "x"}),
                text("first"),
                text("second")
            ]))
            .unwrap(),
            "second"
        );
        // A non-text tail does not displace the last text block.
        assert_eq!(
            extract_last_assistant_text(Some(&[text("keep"), json!({"type": "tool_use"})]))
                .unwrap(),
            "keep"
        );
        // `'text' in block` passes but a non-string value fails the read.
        assert_eq!(
            extract_last_assistant_text(Some(&[json!({"type": "text", "text": 5})])),
            None
        );
        assert_eq!(
            extract_last_assistant_text(Some(&[json!({"type": "text"})])),
            None
        );
    }

    /// `:83-89`. Probe cases `blank-text`, `empty-text`, `padded`,
    /// `multi-text-with-tool-use-between`, `no-text-blocks`.
    #[test]
    fn reply_shaping_joins_text_blocks_and_maps_blank_to_none() {
        let shape = |blocks: Value| shape_summary_text(blocks.as_array().unwrap());
        assert_eq!(shape(json!([{"type": "text", "text": "   \n "}])), None);
        assert_eq!(shape(json!([{"type": "text", "text": ""}])), None);
        assert_eq!(
            shape(json!([{"type": "text", "text": "\n\tFixed NPE \r\n"}])).unwrap(),
            "Fixed NPE"
        );
        assert_eq!(
            shape(json!([
                {"type": "text", "text": "Fixed "},
                {"type": "tool_use", "id": "x", "name": "y", "input": {}},
                {"type": "text", "text": "NPE"},
            ]))
            .unwrap(),
            "Fixed NPE"
        );
        assert_eq!(
            shape(json!([{"type": "thinking", "thinking": "hmm"}])),
            None
        );
        assert_eq!(shape(json!([])), None);
        // No separator between blocks: "a" + "b" is "ab", not "a b".
        assert_eq!(
            shape(json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}])).unwrap(),
            "ab"
        );
    }

    /// The non-prompt fields legacy hands `queryHaiku` (`:73-80`), as captured
    /// by the probe.
    #[test]
    fn request_options_match_the_legacy_call() {
        let req = build_request(&[tool("Read", json!({}), json!("ok"))], None, false);
        assert_eq!(req.enable_prompt_caching, true);
        assert_eq!(req.is_non_interactive_session, false);
        // The flag is threaded from the caller, not fixed: legacy reads
        // `toolUseContext.options.isNonInteractiveSession` (src/query.ts:1472).
        let interactive = build_request(&[tool("Read", json!({}), json!("ok"))], None, true);
        assert_eq!(interactive.is_non_interactive_session, true);
        assert_eq!(interactive.user_prompt, req.user_prompt);
        assert_eq!(QUERY_SOURCE, "tool_use_summary_generation");
        assert_eq!(E_TOOL_USE_SUMMARY_GENERATION_FAILED, 344);
        assert_eq!(JSON_PREVIEW_MAX_UNITS, 300);
        assert_eq!(ASSISTANT_CONTEXT_MAX_UNITS, 200);
        // Legacy's other four options are fixed values, not inputs:
        // agents: [], mcpTools: [], hasAppendSystemPrompt: false. This port
        // cannot express them because it does not call the model — see the
        // ToolUseSummaryRequest header for the machinery owed.
    }
}
