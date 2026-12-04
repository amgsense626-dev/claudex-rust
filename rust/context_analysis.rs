//! Port of `src/utils/contextAnalysis.ts` — the compaction token breakdown.
//!
//! `analyzeContext(messages)` (`:27`) walks the normalized conversation and
//! buckets its estimated tokens into human/assistant text, per-tool request and
//! result totals, local-command output, "other" blocks, attachments and
//! duplicate `Read`s; `tokenStatsToStatsigMetrics` (`:195`) flattens that into
//! the fields legacy spreads into its `tengu_compact` event
//! (`src/services/compact/compact.ts:686-700`). The inventory row for this file
//! recorded zero Rust hits; this module is the owner.
//!
//! Rust has no `tengu_compact` emitter — `telemetry::install()` is deliberately
//! not called (`main.rs:210`) — so the module is a pure, unit-tested surface
//! with no production caller. That matches what the analysis does in an
//! external legacy build: it only feeds an event that is debug-only there.
//!
//! # What is an input
//!
//! Legacy first counts `msg.type === 'attachment'` rows by
//! `attachment.type || 'unknown'` (`:47-52`), then calls
//! `normalizeMessagesForAPI` (`:54`) and walks the result. Normalization
//! (attachment reordering, virtual-message stripping, oversized-media error
//! block stripping) belongs to the message layer, not to this analysis, so
//! [`analyze_context`] takes the attachment type names and the already
//! normalized messages as plain data. Content blocks are
//! [`serde_json::Value`]s because the only thing legacy measures is
//! `JSON.stringify(block).length / 4`.
//!
//! # JS semantics that are load-bearing
//!
//! * `roughTokenCountEstimation` measures UTF-16 code units and rounds with
//!   `Math.round`; [`crate::compact::rough_token_count`] already implements
//!   that (see its tests).
//! * `JSON.stringify` escapes `"`, `\` and control characters and leaves
//!   non-ASCII alone — the same characters `serde_json::to_string` emits. Key
//!   ORDER can differ (serde_json's map is sorted without `preserve_order`),
//!   which permutes characters without changing their count; every value here
//!   is a length, so the estimate is unaffected. Pinned by
//!   `block_estimates_measure_json_bytes_and_utf16_units`.
//! * `Math.round(x * 100)` is `floor(x * 100 + 0.5)` for the non-negative
//!   ratios possible here; [`js_round`] spells that out.
//! * Tool and attachment tallies are listed in first-encounter order, which is
//!   JS `Map` iteration order.

use std::collections::HashMap;

use serde_json::Value;

use crate::compact::{compact_json_stringify, rough_token_count};

/// One normalized message's content: legacy's `typeof content === 'string'`
/// branch (`:59`) or its block array (`:69`).
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum AnalysisContent {
    Text(String),
    Blocks(Vec<Value>),
}

/// The message roles the analysis distinguishes. Attachments are counted before
/// normalization and therefore have no role of their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum AnalysisRole {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct AnalysisMessage {
    pub role: AnalysisRole,
    pub content: AnalysisContent,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl AnalysisMessage {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: AnalysisRole::User,
            content: AnalysisContent::Text(text.into()),
        }
    }

    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self {
            role: AnalysisRole::Assistant,
            content: AnalysisContent::Text(text.into()),
        }
    }

    pub fn user_blocks(blocks: Vec<Value>) -> Self {
        Self {
            role: AnalysisRole::User,
            content: AnalysisContent::Blocks(blocks),
        }
    }

    pub fn assistant_blocks(blocks: Vec<Value>) -> Self {
        Self {
            role: AnalysisRole::Assistant,
            content: AnalysisContent::Blocks(blocks),
        }
    }
}

/// One duplicate-file-read row (`:84-94`): how many times the file was read and
/// the tokens attributable to the repeats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct DuplicateRead {
    pub count: i64,
    pub tokens: i64,
}

/// `TokenStats` (`:15-25`). Maps are ordered vectors so first encounter order
/// is preserved, exactly like the JS `Map`s.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TokenStats {
    pub tool_requests: Vec<(String, i64)>,
    pub tool_results: Vec<(String, i64)>,
    pub human_messages: i64,
    pub assistant_messages: i64,
    pub local_command_outputs: i64,
    pub other: i64,
    pub attachments: Vec<(String, i64)>,
    pub duplicate_file_reads: Vec<(String, DuplicateRead)>,
    pub total: i64,
}

/// `increment` (`:191-193`): `map.set(key, (map.get(key) || 0) + value)`.
///
/// `index` maps a key to its slot in the ordered vector, so a repeated key is
/// an O(1) hash lookup instead of a linear scan. The vector is still appended
/// in first-encounter order, which is the JS `Map` order the output preserves.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn increment(
    map: &mut Vec<(String, i64)>,
    index: &mut HashMap<String, usize>,
    key: &str,
    value: i64,
) {
    if let Some(&position) = index.get(key) {
        map[position].1 = map[position].1.saturating_add(value);
    } else {
        index.insert(key.to_owned(), map.len());
        map.push((key.to_owned(), value));
    }
}

/// Everything the walk needs beyond [`TokenStats`]. The `HashMap`s replace the
/// linear `Map.get`/`Map.set` scans the ordered-vector form used to need; for a
/// long session that turned each `tool_result` into an O(tool_uses) lookup. The
/// `*_index` maps keep the output vectors in first-encounter order.
#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
struct WalkState {
    tool_ids: HashMap<String, String>,
    read_tool_paths: HashMap<String, String>,
    file_reads: Vec<(String, (i64, i64))>,
    file_reads_index: HashMap<String, usize>,
    tool_requests_index: HashMap<String, usize>,
    tool_results_index: HashMap<String, usize>,
    attachments_index: HashMap<String, usize>,
}

/// `String(value)` for the one place legacy calls it (`:140-142`, the `Read`
/// tool's `file_path`). The Read tool always sends a string, so the other arms
/// only have to avoid panicking; the object form is JS's `[object Object]`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_owned(),
        Value::Bool(boolean) => boolean.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// The block types `processBlock` (`:169-187`) puts in the `other` bucket.
/// Everything NOT in this list and not handled above reaches no bucket in
/// legacy either — only `stats.total` sees it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const OTHER_BLOCK_TYPES: [&str; 16] = [
    "image",
    "server_tool_use",
    "web_search_tool_result",
    "search_result",
    "document",
    "thinking",
    "redacted_thinking",
    "code_execution_tool_result",
    "mcp_tool_use",
    "mcp_tool_result",
    "container_upload",
    "web_fetch_tool_result",
    "bash_code_execution_tool_result",
    "text_editor_code_execution_tool_result",
    "tool_search_tool_result",
    "compaction",
];

/// `processBlock` (`:99-189`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn process_block(block: &Value, role: AnalysisRole, stats: &mut TokenStats, state: &mut WalkState) {
    let tokens = rough_token_count(&compact_json_stringify(block));
    stats.total = stats.total.saturating_add(tokens);

    let block_type = block.get("type").and_then(Value::as_str);
    match block_type {
        Some("text") => {
            let text = block.get("text").and_then(Value::as_str).unwrap_or("");
            if role == AnalysisRole::User && text.contains("local-command-stdout") {
                stats.local_command_outputs = stats.local_command_outputs.saturating_add(tokens);
            } else if role == AnalysisRole::User {
                stats.human_messages = stats.human_messages.saturating_add(tokens);
            } else {
                stats.assistant_messages = stats.assistant_messages.saturating_add(tokens);
            }
        }
        Some("tool_use") => {
            // `'name' in block && 'id' in block` (`:127`), then
            // `block.name || 'unknown'` (`:128`).
            let (Some(name), Some(id)) = (
                block.get("name").and_then(Value::as_str),
                block.get("id").and_then(Value::as_str),
            ) else {
                return;
            };
            let tool_name = if name.is_empty() { "unknown" } else { name };
            increment(
                &mut stats.tool_requests,
                &mut state.tool_requests_index,
                tool_name,
                tokens,
            );
            // `Map.set` semantics: a repeated id keeps its first slot and takes
            // the latest value. Order is not observable for this map.
            state.tool_ids.insert(id.to_owned(), tool_name.to_owned());

            // `:133-144` — remember the Read tool's file path so its result
            // tokens can be attributed to the file.
            if tool_name == "Read" {
                if let Some(path) = block
                    .get("input")
                    .filter(|input| input.is_object())
                    .and_then(|input| input.get("file_path"))
                {
                    state.read_tool_paths.insert(id.to_owned(), js_string(path));
                }
            }
        }
        Some("tool_result") => {
            let Some(tool_use_id) = block.get("tool_use_id").and_then(Value::as_str) else {
                return;
            };
            // `toolIds.get(tool_use_id) || 'unknown'` (`:151`).
            let tool_name = state
                .tool_ids
                .get(tool_use_id)
                .map(String::as_str)
                .unwrap_or("unknown");
            increment(
                &mut stats.tool_results,
                &mut state.tool_results_index,
                tool_name,
                tokens,
            );

            if tool_name == "Read" {
                if let Some(path) = state.read_tool_paths.get(tool_use_id) {
                    if let Some(&position) = state.file_reads_index.get(path) {
                        let summary = &mut state.file_reads[position].1;
                        summary.0 = summary.0.saturating_add(1);
                        summary.1 = summary.1.saturating_add(tokens);
                    } else {
                        state
                            .file_reads_index
                            .insert(path.clone(), state.file_reads.len());
                        state.file_reads.push((path.clone(), (1, tokens)));
                    }
                }
            }
        }
        Some(other) if OTHER_BLOCK_TYPES.contains(&other) => {
            stats.other = stats.other.saturating_add(tokens);
        }
        _ => {}
    }
}

/// `analyzeContext` (`:27-97`).
///
/// `attachment_types` is the pre-normalization list of
/// `attachment.type || 'unknown'` values; `messages` is the normalized view
/// legacy builds with `normalizeMessagesForAPI`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn analyze_context(attachment_types: &[&str], messages: &[AnalysisMessage]) -> TokenStats {
    let mut stats = TokenStats::default();
    let mut state = WalkState::default();
    for attachment_type in attachment_types {
        increment(
            &mut stats.attachments,
            &mut state.attachments_index,
            attachment_type,
            1,
        );
    }

    for message in messages {
        match &message.content {
            AnalysisContent::Text(content) => {
                let tokens = rough_token_count(content);
                stats.total = stats.total.saturating_add(tokens);
                // `:63-68` — a plain string only mentions the marker; there
                // are no block-level type checks here.
                if message.role == AnalysisRole::User && content.contains("local-command-stdout") {
                    stats.local_command_outputs =
                        stats.local_command_outputs.saturating_add(tokens);
                } else if message.role == AnalysisRole::User {
                    stats.human_messages = stats.human_messages.saturating_add(tokens);
                } else {
                    stats.assistant_messages = stats.assistant_messages.saturating_add(tokens);
                }
            }
            AnalysisContent::Blocks(blocks) => {
                for block in blocks {
                    process_block(block, message.role, &mut stats, &mut state);
                }
            }
        }
    }

    // `:83-94` — only files read more than once are reported, and the repeat
    // cost is the floored per-read average times the extra reads.
    for (path, (count, total_tokens)) in state.file_reads {
        if count > 1 {
            let average_tokens_per_read = total_tokens / count;
            stats.duplicate_file_reads.push((
                path,
                DuplicateRead {
                    count,
                    tokens: average_tokens_per_read.saturating_mul(count - 1),
                },
            ));
        }
    }

    stats
}

/// ECMAScript `Math.round`, which is `floor(x + 0.5)`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_round(value: f64) -> i64 {
    if value.is_nan() || value.is_infinite() {
        return 0;
    }
    (value + 0.5).floor() as i64
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn percent(part: i64, total: i64) -> i64 {
    if total <= 0 {
        return 0;
    }
    js_round((part as f64 / total as f64) * 100.0)
}

/// `tokenStatsToStatsigMetrics` (`:195-272`).
///
/// The returned pairs are the event fields in legacy's insertion order; the
/// names (including the raw tool names inside the key) are exactly the ones
/// the Statsig event carries.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn token_stats_to_statsig_metrics(stats: &TokenStats) -> Vec<(String, i64)> {
    let mut metrics: Vec<(String, i64)> = vec![
        ("total_tokens".into(), stats.total),
        ("human_message_tokens".into(), stats.human_messages),
        ("assistant_message_tokens".into(), stats.assistant_messages),
        (
            "local_command_output_tokens".into(),
            stats.local_command_outputs,
        ),
        ("other_tokens".into(), stats.other),
    ];

    for (attachment_type, count) in &stats.attachments {
        metrics.push((format!("attachment_{attachment_type}_count"), *count));
    }
    for (tool, tokens) in &stats.tool_requests {
        metrics.push((format!("tool_request_{tool}_tokens"), *tokens));
    }
    for (tool, tokens) in &stats.tool_results {
        metrics.push((format!("tool_result_{tool}_tokens"), *tokens));
    }

    let duplicate_total = stats
        .duplicate_file_reads
        .iter()
        .fold(0i64, |total, (_, duplicate)| {
            total.saturating_add(duplicate.tokens)
        });
    metrics.push(("duplicate_read_tokens".into(), duplicate_total));
    metrics.push((
        "duplicate_read_file_count".into(),
        i64::try_from(stats.duplicate_file_reads.len()).unwrap_or(i64::MAX),
    ));

    if stats.total > 0 {
        metrics.push((
            "human_message_percent".into(),
            percent(stats.human_messages, stats.total),
        ));
        metrics.push((
            "assistant_message_percent".into(),
            percent(stats.assistant_messages, stats.total),
        ));
        metrics.push((
            "local_command_output_percent".into(),
            percent(stats.local_command_outputs, stats.total),
        ));
        metrics.push((
            "duplicate_read_percent".into(),
            percent(duplicate_total, stats.total),
        ));

        let tool_request_total = stats
            .tool_requests
            .iter()
            .fold(0i64, |total, (_, tokens)| total.saturating_add(*tokens));
        let tool_result_total = stats
            .tool_results
            .iter()
            .fold(0i64, |total, (_, tokens)| total.saturating_add(*tokens));
        metrics.push((
            "tool_request_percent".into(),
            percent(tool_request_total, stats.total),
        ));
        metrics.push((
            "tool_result_percent".into(),
            percent(tool_result_total, stats.total),
        ));

        for (tool, tokens) in &stats.tool_requests {
            metrics.push((
                format!("tool_request_{tool}_percent"),
                percent(*tokens, stats.total),
            ));
        }
        for (tool, tokens) in &stats.tool_results {
            metrics.push((
                format!("tool_result_{tool}_percent"),
                percent(*tokens, stats.total),
            ));
        }
    }

    metrics
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn block_tokens(block: &Value) -> i64 {
        rough_token_count(&compact_json_stringify(block))
    }

    fn metric<'a>(metrics: &'a [(String, i64)], key: &str) -> Option<i64> {
        metrics
            .iter()
            .find(|(name, _)| name.as_str() == key)
            .map(|(_, value)| *value)
    }

    /// The plain-string path (`:59-68`), the attachment prepass
    /// (`:47-52`) and the exact metric key names (`:198-224`).
    #[test]
    fn string_content_and_attachments_match_the_legacy_buckets() {
        let human = "hello";
        let assistant = "hi";
        let local = "local-command-stdout: done";
        let stats = analyze_context(
            &["image"],
            &[
                AnalysisMessage::user_text(human),
                AnalysisMessage::assistant_text(assistant),
                AnalysisMessage::user_text(local),
            ],
        );
        assert_eq!(stats.human_messages, rough_token_count(human));
        assert_eq!(stats.assistant_messages, rough_token_count(assistant));
        assert_eq!(stats.local_command_outputs, rough_token_count(local));
        assert_eq!(stats.attachments, vec![("image".to_owned(), 1)]);
        assert_eq!(
            stats.total,
            stats.human_messages + stats.assistant_messages + stats.local_command_outputs
        );

        let metrics = token_stats_to_statsig_metrics(&stats);
        assert_eq!(metric(&metrics, "total_tokens"), Some(stats.total));
        assert_eq!(
            metric(&metrics, "human_message_tokens"),
            Some(stats.human_messages)
        );
        assert_eq!(
            metric(&metrics, "assistant_message_tokens"),
            Some(stats.assistant_messages)
        );
        assert_eq!(
            metric(&metrics, "local_command_output_tokens"),
            Some(stats.local_command_outputs)
        );
        assert_eq!(
            metric(&metrics, "attachment_image_count"),
            Some(1),
            "attachment keys are `attachment_<type>_count`"
        );
        assert_eq!(
            metric(&metrics, "human_message_percent"),
            Some(percent(stats.human_messages, stats.total))
        );
    }

    /// Block accounting: per-tool request/result tallies, the duplicate-Read
    /// calculation, the `other` bucket and the fact that an unlisted block type
    /// contributes to `total` only (`:110-188`).
    #[test]
    fn block_breakdown_tracks_tools_duplicate_reads_and_other() {
        let read_call = |id: &str| {
            json!({
                "type": "tool_use",
                "id": id,
                "name": "Read",
                "input": {"file_path": "/repo/src/main.rs"},
            })
        };
        let read_result =
            |id: &str| json!({"type": "tool_result", "tool_use_id": id, "content": "abcdefgh"});
        let bash_call =
            json!({"type": "tool_use", "id": "b1", "name": "Bash", "input": {"command": "ls"}});
        let bash_result = json!({"type": "tool_result", "tool_use_id": "b1", "content": "ok"});
        let thinking = json!({"type": "thinking", "thinking": "consider this", "signature": "s"});
        let unlisted = json!({"type": "mystery_block", "payload": "not counted anywhere"});

        let messages = [
            AnalysisMessage::assistant_blocks(vec![read_call("r1")]),
            AnalysisMessage::user_blocks(vec![read_result("r1")]),
            AnalysisMessage::assistant_blocks(vec![read_call("r2"), bash_call.clone()]),
            AnalysisMessage::user_blocks(vec![read_result("r2"), bash_result.clone()]),
            AnalysisMessage::assistant_blocks(vec![thinking.clone(), unlisted.clone()]),
        ];
        let stats = analyze_context(&[], &messages);

        let read_requests = block_tokens(&read_call("r1")) + block_tokens(&read_call("r2"));
        assert_eq!(
            stats.tool_requests,
            vec![
                ("Read".to_owned(), read_requests),
                ("Bash".to_owned(), block_tokens(&bash_call)),
            ]
        );
        let read_results = block_tokens(&read_result("r1")) + block_tokens(&read_result("r2"));
        assert_eq!(
            stats.tool_results,
            vec![
                ("Read".to_owned(), read_results),
                ("Bash".to_owned(), block_tokens(&bash_result)),
            ]
        );

        // Two reads of one file: the repeats cost the floored average.
        assert_eq!(stats.duplicate_file_reads.len(), 1);
        let duplicate = stats.duplicate_file_reads[0].1;
        assert_eq!(duplicate.count, 2);
        assert_eq!(duplicate.tokens, read_results / 2);

        assert_eq!(stats.other, block_tokens(&thinking));
        assert_eq!(
            stats.total,
            read_requests
                + block_tokens(&bash_call)
                + read_results
                + block_tokens(&bash_result)
                + block_tokens(&thinking)
                + block_tokens(&unlisted)
        );

        let metrics = token_stats_to_statsig_metrics(&stats);
        assert_eq!(
            metric(&metrics, "tool_request_Read_tokens"),
            Some(read_requests)
        );
        assert_eq!(
            metric(&metrics, "tool_result_Read_tokens"),
            Some(read_results)
        );
        assert_eq!(
            metric(&metrics, "duplicate_read_tokens"),
            Some(duplicate.tokens)
        );
        assert_eq!(metric(&metrics, "duplicate_read_file_count"), Some(1));
        assert_eq!(
            metric(&metrics, "duplicate_read_percent"),
            Some(percent(duplicate.tokens, stats.total))
        );
        assert_eq!(
            metric(&metrics, "tool_request_percent"),
            Some(percent(
                read_requests + block_tokens(&bash_call),
                stats.total
            ))
        );
        assert_eq!(
            metric(&metrics, "tool_result_percent"),
            Some(percent(
                read_results + block_tokens(&bash_result),
                stats.total
            ))
        );
    }

    /// A result whose tool_use was never seen is attributed to `unknown`
    /// (`:151`), and a `tool_use` missing `name` or `id` reaches no bucket
    /// (`:127`), so both only move `total`.
    #[test]
    fn unmatched_results_and_incomplete_tool_uses_contribute_only_to_total() {
        let orphan = json!({"type": "tool_result", "tool_use_id": "missing", "content": "x"});
        let nameless = json!({"type": "tool_use", "id": "u1", "input": {}});
        let stats = analyze_context(
            &[],
            &[
                AnalysisMessage::user_blocks(vec![orphan.clone()]),
                AnalysisMessage::assistant_blocks(vec![nameless.clone()]),
            ],
        );
        assert_eq!(
            stats.tool_results,
            vec![("unknown".to_owned(), block_tokens(&orphan))]
        );
        assert!(stats.tool_requests.is_empty());
        assert_eq!(stats.total, block_tokens(&orphan) + block_tokens(&nameless));
    }

    /// `roughTokenCountEstimation(jsonStringify(block))`: UTF-16 units and the
    /// JSON bytes, not the block's logical text. `{"type":"text","text":"abcd"}`
    /// is 29 characters -> 7 tokens; the non-ASCII/escaped pair is 28 -> 7.
    #[test]
    fn block_estimates_measure_json_bytes_and_utf16_units() {
        assert_eq!(block_tokens(&json!({"type": "text", "text": "abcd"})), 7);
        assert_eq!(block_tokens(&json!({"type": "text", "text": "é\n"})), 7);
        let stats = analyze_context(
            &[],
            &[AnalysisMessage::user_blocks(vec![
                json!({"type": "text", "text": "abcd"}),
            ])],
        );
        assert_eq!(stats.total, 7);
        assert_eq!(stats.human_messages, 7);
    }

    /// Complexity regression guard: a long session used to do a linear scan of
    /// `tool_ids` for every `tool_result` and of `file_reads` for every repeat,
    /// i.e. O(tool_uses x results). The indexed walk must produce exactly the
    /// same ordered tallies over a large input.
    #[test]
    fn long_sessions_preserve_order_and_duplicate_read_totals() {
        const READS: usize = 3_000;
        let read_call = |id: &str| {
            json!({
                "type": "tool_use",
                "id": id,
                "name": "Read",
                "input": {"file_path": "/repo/shared.rs"},
            })
        };
        let read_result =
            |id: &str| json!({"type": "tool_result", "tool_use_id": id, "content": "abcdefgh"});

        let mut messages = Vec::with_capacity(READS * 2 + 4);
        for index in 0..READS {
            let id = format!("r{index}");
            messages.push(AnalysisMessage::assistant_blocks(vec![read_call(&id)]));
            messages.push(AnalysisMessage::user_blocks(vec![read_result(&id)]));
        }
        // A different tool and a second file, both after the bulk, pin the
        // first-encounter order of the tallies.
        let bash_call =
            json!({"type": "tool_use", "id": "b1", "name": "Bash", "input": {"command": "ls"}});
        let bash_result = json!({"type": "tool_result", "tool_use_id": "b1", "content": "ok"});
        messages.push(AnalysisMessage::assistant_blocks(vec![
            bash_call.clone(),
            read_call("r-other"),
        ]));
        messages.push(AnalysisMessage::user_blocks(vec![
            bash_result.clone(),
            read_result("r-other"),
        ]));
        let other_call = json!({
            "type": "tool_use",
            "id": "o1",
            "name": "Read",
            "input": {"file_path": "/repo/other.rs"},
        });
        let other_result =
            json!({"type": "tool_result", "tool_use_id": "o1", "content": "abcdefgh"});
        messages.push(AnalysisMessage::assistant_blocks(vec![other_call.clone()]));
        messages.push(AnalysisMessage::user_blocks(vec![other_result.clone()]));

        let stats = analyze_context(&[], &messages);

        // Each call's id has a different length, so token counts differ; sum
        // the real ids instead of multiplying one representative call.
        let mut read_requests = block_tokens(&other_call) + block_tokens(&read_call("r-other"));
        let mut read_results = block_tokens(&other_result) + block_tokens(&read_result("r-other"));
        for index in 0..READS {
            let id = format!("r{index}");
            read_requests += block_tokens(&read_call(&id));
            read_results += block_tokens(&read_result(&id));
        }
        assert_eq!(
            stats.tool_requests,
            vec![
                ("Read".to_owned(), read_requests),
                ("Bash".to_owned(), block_tokens(&bash_call)),
            ],
            "tool tallies keep first-encounter order"
        );
        assert_eq!(
            stats.tool_results,
            vec![
                ("Read".to_owned(), read_results),
                ("Bash".to_owned(), block_tokens(&bash_result)),
            ]
        );

        assert_eq!(stats.duplicate_file_reads.len(), 1);
        let shared = stats.duplicate_file_reads[0].1;
        assert_eq!(
            shared.count as usize,
            READS + 1,
            "shared.rs read once per id plus r-other"
        );
        let average = block_tokens(&read_result("r0"));
        assert_eq!(shared.tokens, average * (READS as i64));
    }

    /// Percentages round like `Math.round`, and the percentage block vanishes
    /// when `total` is 0 (`:226-268`).
    #[test]
    fn percentages_round_like_js_and_are_absent_for_an_empty_walk() {
        let stats = TokenStats {
            human_messages: 1,
            assistant_messages: 1,
            total: 8,
            duplicate_file_reads: vec![(
                "/a".into(),
                DuplicateRead {
                    count: 2,
                    tokens: 1,
                },
            )],
            ..TokenStats::default()
        };
        let metrics = token_stats_to_statsig_metrics(&stats);
        // 1/8 = 12.5% -> 13, not 12.
        assert_eq!(metric(&metrics, "human_message_percent"), Some(13));
        assert_eq!(metric(&metrics, "duplicate_read_percent"), Some(13));
        assert_eq!(metric(&metrics, "tool_request_percent"), Some(0));

        let empty = token_stats_to_statsig_metrics(&TokenStats::default());
        assert_eq!(metric(&empty, "total_tokens"), Some(0));
        assert_eq!(metric(&empty, "duplicate_read_file_count"), Some(0));
        assert!(
            empty.iter().all(|(name, _)| !name.ends_with("_percent")),
            "no ratios when there is nothing to divide by: {empty:?}"
        );
    }

    #[test]
    fn extreme_metric_totals_saturate_instead_of_wrapping() {
        let stats = TokenStats {
            tool_requests: vec![
                ("A".into(), i64::MAX),
                ("B".into(), i64::MAX),
                ("C".into(), i64::MIN),
            ],
            tool_results: vec![("Read".into(), i64::MAX)],
            duplicate_file_reads: vec![
                (
                    "/a".into(),
                    DuplicateRead {
                        count: 2,
                        tokens: i64::MAX,
                    },
                ),
                (
                    "/b".into(),
                    DuplicateRead {
                        count: 2,
                        tokens: i64::MAX,
                    },
                ),
            ],
            total: i64::MAX,
            ..TokenStats::default()
        };
        let metrics = token_stats_to_statsig_metrics(&stats);
        assert_eq!(metric(&metrics, "duplicate_read_tokens"), Some(i64::MAX));
        assert_eq!(
            metric(&metrics, "tool_request_percent"),
            Some(0),
            "paired positive and negative extremes must not panic and stay bounded"
        );
    }

    #[test]
    fn increment_saturates() {
        let mut map = Vec::new();
        let mut index = HashMap::new();
        increment(&mut map, &mut index, "tool", i64::MAX);
        increment(&mut map, &mut index, "tool", 1);
        assert_eq!(map, vec![("tool".to_owned(), i64::MAX)]);
    }

    /// The `other` bucket is the one accumulator `process_block` used to grow
    /// with a plain `+=`; every sibling bucket and `total` saturate. A wrapped
    /// bucket reports a NEGATIVE token count for blocks that were present,
    /// which is worse than the saturated clamp.
    #[test]
    fn the_other_bucket_saturates_instead_of_wrapping() {
        let mut stats = TokenStats {
            other: i64::MAX - 1,
            ..TokenStats::default()
        };
        let mut state = WalkState::default();
        process_block(
            &json!({"type": "thinking", "thinking": "consider this", "signature": "s"}),
            AnalysisRole::Assistant,
            &mut stats,
            &mut state,
        );
        assert_eq!(stats.other, i64::MAX);
        assert!(
            stats.total > 0,
            "the block still contributes to the total: {stats:?}"
        );
    }
}
