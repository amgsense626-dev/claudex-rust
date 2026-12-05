//! Legacy tool-progress payloads (D7).
//!
//! Legacy carries a `data` object on every in-process `progress` message
//! (`ToolProgress<ToolProgressData>`, `src/Tool.ts:307-310`). The SDK
//! `tool_progress` frame is a lossy projection of it: `queryHelpers.ts:186-203`
//! copies only `elapsedTimeSeconds`/`taskId`, so the shell's `output`,
//! `totalLines` and `totalBytes` (and TaskOutput's waiting metadata) never
//! reach the SDK wire. They do reach the TUI, which renders them
//! (`ShellProgressMessage.tsx:12-20`, `BashModeProgress.tsx:34`). This module
//! is the Rust home for those payloads, with the exact legacy field spelling
//! and insertion order.
//!
//! # Why a thread-local hand-off
//!
//! The only progress channel between the shell poll loop and the executor is
//! the payload-less `&mut dyn FnMut()` callback threaded through
//! `tools::LocalTools` and `main.rs`. Widening that signature would touch the
//! K6-owned `main.rs` at seven call sites. Instead each tick publishes its
//! payload on the *executing thread* — the callback is documented to run
//! there (`LocalTools::execute_with_cancel_progress`) — the callback fires
//! unchanged, and the host drains the value with [`take_thread_payload`]. A
//! tick that no host drains is cleared by [`clear_thread_payload`], so a value
//! can never leak into the next tool call.
//!
//! Anchors: `src/tools/BashTool/BashTool.tsx:663-680`,
//! `src/tools/PowerShellTool/PowerShellTool.tsx:470-480`,
//! `src/tools/TaskOutputTool/TaskOutputTool.tsx:242-250`,
//! `src/tools/WebSearchTool/WebSearchTool.ts:152-160`,
//! `src/tools/SkillTool/SkillTool.ts:239-254`,
//! `src/tools/AgentTool/AgentTool.tsx:193-194`.

use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::VecDeque;

/// `data.type` discriminators (the legacy literal strings).
pub const BASH_PROGRESS: &str = "bash_progress";
pub const POWERSHELL_PROGRESS: &str = "powershell_progress";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const WAITING_FOR_TASK: &str = "waiting_for_task";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SKILL_PROGRESS: &str = "skill_progress";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const AGENT_PROGRESS: &str = "agent_progress";
/// WebSearch adapter progress (`bingAdapter.ts:47`, `:95-99`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const QUERY_UPDATE: &str = "query_update";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SEARCH_RESULTS_RECEIVED: &str = "search_results_received";

/// `#updateProgress` keeps at most this many recent lines
/// (`src/utils/task/TaskOutput.ts:203-205`).
pub const MAX_PROGRESS_LINES: usize = 100;
/// ShellProgressMessage shows the last five lines
/// (`ShellProgressMessage.tsx:51`).
pub const RECENT_OUTPUT_LINES: usize = 5;
/// Upper bound on the unterminated-line preview held by [`LiveShellOutput`].
///
/// A child that emits megabytes with no newline — `base64` of a binary on one
/// line, `head -c …/dev/zero`, a `\r` progress bar — otherwise grows `partial`
/// to the child's entire output. The captured result is already capped at
/// `STREAM_LIMIT`, but `append` is fed every chunk regardless, so the live view
/// needs its own bound. The most recent bytes are kept, which is what a
/// progress tail displays anyway; `total_bytes` still counts every byte.
pub const MAX_LIVE_PARTIAL_BYTES: usize = 64 * 1024;

/// One `bash_progress`/`powershell_progress` payload
/// (`BashTool.tsx:665-677`, `PowerShellTool.tsx:472-484`).
///
/// Field insertion order is legacy's literal order, and differs between the
/// two shells: Bash writes `taskId` before `timeoutMs`, PowerShell writes
/// `timeoutMs` before `taskId`. `serde_json` is built with `preserve_order`,
/// so [`Self::to_json`] reproduces the bytes rather than an alphabetical set.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellProgressData {
    /// [`BASH_PROGRESS`] or [`POWERSHELL_PROGRESS`].
    pub kind: String,
    /// Last [`RECENT_OUTPUT_LINES`] non-empty lines, newline-joined.
    pub output: String,
    /// Last [`MAX_PROGRESS_LINES`] non-empty lines, newline-joined.
    pub full_output: String,
    pub elapsed_time_seconds: f64,
    /// Number of newlines seen so far (`TaskOutput.ts:238`).
    pub total_lines: u64,
    /// Bytes seen so far (`TaskOutput.ts:177`).
    pub total_bytes: u64,
    /// Generated before the child starts, like `shellCommand.taskOutput.taskId`
    /// (`Shell.ts:285-286`).
    pub task_id: Option<String>,
    pub timeout_ms: Option<u64>,
}

impl ShellProgressData {
    /// The `data` object exactly as legacy builds it. `undefined` fields are
    /// dropped by `JSON.stringify`, so `None` omits the key.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("type".into(), Value::String(self.kind.clone()));
        object.insert("output".into(), Value::String(self.output.clone()));
        object.insert("fullOutput".into(), Value::String(self.full_output.clone()));
        object.insert(
            "elapsedTimeSeconds".into(),
            json_number(self.elapsed_time_seconds),
        );
        object.insert("totalLines".into(), Value::from(self.total_lines));
        object.insert("totalBytes".into(), Value::from(self.total_bytes));
        let task_id = || self.task_id.as_ref().map(|id| Value::String(id.clone()));
        let timeout = || self.timeout_ms.map(Value::from);
        // `PowerShellTool.tsx:476-483` puts timeoutMs before taskId; Bash the
        // other way round (`BashTool.tsx:673-676`).
        if self.kind == POWERSHELL_PROGRESS {
            if let Some(timeout) = timeout() {
                object.insert("timeoutMs".into(), timeout);
            }
            if let Some(task_id) = task_id() {
                object.insert("taskId".into(), task_id);
            }
        } else {
            if let Some(task_id) = task_id() {
                object.insert("taskId".into(), task_id);
            }
            if let Some(timeout) = timeout() {
                object.insert("timeoutMs".into(), timeout);
            }
        }
        Value::Object(object)
    }
}

/// One `waiting_for_task` payload (`TaskOutputTool.tsx:242-250`).
///
/// The probe (`E:/tmp-a6/k3-probe/progress-payloads.json`, 2026-11-24) shows
/// legacy serializes exactly `{type, taskDescription, taskType}` — no task id.
/// The awaited `task_id` is kept as a Rust-only field so the host can pair the
/// wait with a background row ([`Payload::task_id`]); it is deliberately NOT
/// serialized into `data`, which must stay byte-identical to legacy.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WaitingForTask {
    pub task_description: String,
    pub task_type: String,
    pub task_id: String,
}

impl WaitingForTask {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("type".into(), Value::String(WAITING_FOR_TASK.into()));
        object.insert(
            "taskDescription".into(),
            Value::String(self.task_description.clone()),
        );
        object.insert("taskType".into(), Value::String(self.task_type.clone()));
        Value::Object(object)
    }
}

/// A WebSearch adapter progress event (`adapters/types.ts:17-21`).
#[derive(Clone, Debug, PartialEq)]
pub struct SearchProgress {
    pub kind: String,
    pub query: String,
    pub result_count: Option<u64>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SearchProgress {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn query_update(query: impl Into<String>) -> Self {
        Self {
            kind: QUERY_UPDATE.into(),
            query: query.into(),
            result_count: None,
        }
    }

    pub fn results_received(query: impl Into<String>, result_count: u64) -> Self {
        Self {
            kind: SEARCH_RESULTS_RECEIVED.into(),
            query: query.into(),
            result_count: Some(result_count),
        }
    }

    pub fn to_json(&self) -> Value {
        // `bingAdapter.ts:95-99` writes `{type, resultCount, query}`;
        // `:47` writes `{type, query}`.
        let mut object = Map::new();
        object.insert("type".into(), Value::String(self.kind.clone()));
        if let Some(result_count) = self.result_count {
            object.insert("resultCount".into(), Value::from(result_count));
        }
        object.insert("query".into(), Value::String(self.query.clone()));
        Value::Object(object)
    }
}

/// A Skill sub-agent progress payload (`SkillTool.ts:239-254`). `message` is a
/// normalized transcript message, kept verbatim.
#[derive(Clone, Debug, PartialEq)]
pub struct SkillProgress {
    pub message: Value,
    pub prompt: String,
    pub agent_id: Option<String>,
}

impl SkillProgress {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("message".into(), self.message.clone());
        object.insert("type".into(), Value::String(SKILL_PROGRESS.into()));
        object.insert("prompt".into(), Value::String(self.prompt.clone()));
        if let Some(agent_id) = &self.agent_id {
            object.insert("agentId".into(), Value::String(agent_id.clone()));
        }
        Value::Object(object)
    }
}

/// An Agent tool progress payload (`AgentTool.tsx:794-800`, `:1110-1120`).
#[derive(Clone, Debug, PartialEq)]
pub struct AgentProgress {
    pub message: Value,
    pub prompt: String,
    pub agent_id: Option<String>,
}

impl AgentProgress {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("message".into(), self.message.clone());
        object.insert("type".into(), Value::String(AGENT_PROGRESS.into()));
        object.insert("prompt".into(), Value::String(self.prompt.clone()));
        if let Some(agent_id) = &self.agent_id {
            object.insert("agentId".into(), Value::String(agent_id.clone()));
        }
        Value::Object(object)
    }
}

/// Any producer's payload, in the one slot the host drains per tick.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum Payload {
    Shell(Box<ShellProgressData>),
    WaitingForTask(WaitingForTask),
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    Search(SearchProgress),
    Skill(SkillProgress),
    Agent(AgentProgress),
}

impl Payload {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        match self {
            Payload::Shell(data) => data.to_json(),
            Payload::WaitingForTask(data) => data.to_json(),
            Payload::Search(data) => data.to_json(),
            Payload::Skill(data) => data.to_json(),
            Payload::Agent(data) => data.to_json(),
        }
    }

    /// The producer-known task id, which becomes the SDK frame's `task_id`.
    pub fn task_id(&self) -> Option<&str> {
        match self {
            Payload::Shell(data) => data.task_id.as_deref(),
            Payload::WaitingForTask(data) => Some(data.task_id.as_str()),
            _ => None,
        }
    }
}

/// `JSON.stringify` for a number: `2.0` is `2`, not `2.0` (the probe captured
/// `"elapsedTimeSeconds": 2`). `js_number_to_string` is the crate's existing
/// JS-number formatter (`format.rs:46`), so the progress payload and the rest
/// of the wire agree on number spelling.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn json_number(value: f64) -> Value {
    if !value.is_finite() {
        return Value::Null;
    }
    let text = if value == value.trunc() && value.abs() < 9.007_199_254_740_992e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    };
    text.parse::<serde_json::Number>()
        .map_or(Value::Null, Value::Number)
}

thread_local! {
    /// The payload published by the tick currently running on this thread.
    static THREAD_PAYLOAD: RefCell<Option<Payload>> = const { RefCell::new(None) };
}

/// Publish the payload for the callback that is about to run on this thread.
pub fn publish_thread_payload(payload: Payload) {
    THREAD_PAYLOAD.with(|slot| *slot.borrow_mut() = Some(payload));
}

/// Drain the payload published by the current tick.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn take_thread_payload() -> Option<Payload> {
    THREAD_PAYLOAD.with(|slot| slot.borrow_mut().take())
}

/// Drop any payload the host did not drain, so it cannot leak into the next
/// tool call on this thread.
pub fn clear_thread_payload() {
    THREAD_PAYLOAD.with(|slot| *slot.borrow_mut() = None);
}

/// Rolling live view of one shell child's output, fed by both capture threads.
///
/// Legacy's `TaskOutput` counts every byte and newline and keeps the most
/// recent non-empty lines for the progress payload (`TaskOutput.ts:177`,
/// `:203-251`). This is the same accounting over raw bytes; a chunk boundary
/// inside a line never changes the newline count because only `\n` bytes are
/// counted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveShellOutput {
    total_bytes: u64,
    total_lines: u64,
    recent: VecDeque<String>,
    /// Bytes of the line still being received (no trailing newline yet).
    partial: Vec<u8>,
}

impl LiveShellOutput {
    /// Feed one captured chunk (stdout or stderr, in arrival order).
    pub fn append(&mut self, chunk: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(chunk.len() as u64);
        for &byte in chunk {
            if byte == b'\n' {
                self.total_lines = self.total_lines.saturating_add(1);
                self.push_line();
            } else {
                self.push_partial_byte(byte);
            }
        }
    }

    /// Add one byte to the current line, keeping the buffer bounded.
    ///
    /// When the cap is reached the oldest HALF is dropped in one `drain`, so
    /// each byte is still amortized O(1): without the halving this would shift
    /// the whole buffer on every subsequent byte of a long line.
    fn push_partial_byte(&mut self, byte: u8) {
        if self.partial.len() >= MAX_LIVE_PARTIAL_BYTES {
            let drop = self.partial.len() - MAX_LIVE_PARTIAL_BYTES / 2;
            self.partial.drain(..drop);
        }
        self.partial.push(byte);
    }

    fn push_line(&mut self) {
        let line = String::from_utf8_lossy(&self.partial).into_owned();
        self.partial.clear();
        if line.trim().is_empty() {
            return;
        }
        self.recent.push_back(line);
        while self.recent.len() > MAX_PROGRESS_LINES {
            self.recent.pop_front();
        }
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn total_lines(&self) -> u64 {
        self.total_lines
    }

    /// `(output, fullOutput)` for the current tick. A final line with no
    /// newline is shown but not counted, matching the newline-based
    /// `totalLines`.
    pub fn snapshot(&self) -> (String, String) {
        // The probe captured newline-terminated lines: `"output":
        // "line3\nline4\nline5\nline6\n"`. A line still being received has no
        // terminator yet, which is exactly how the shell's tail looks live.
        let recent_start = self.recent.len().saturating_sub(RECENT_OUTPUT_LINES);
        let mut output = String::new();
        let mut full = String::new();
        for (index, line) in self.recent.iter().enumerate() {
            full.push_str(line);
            full.push('\n');
            if index >= recent_start {
                output.push_str(line);
                output.push('\n');
            }
        }
        let partial = String::from_utf8_lossy(&self.partial);
        if !partial.trim().is_empty() {
            full.push_str(partial.as_ref());
        }
        (output, full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bash_progress_payload_matches_legacy_field_names_and_order() {
        let data = ShellProgressData {
            kind: BASH_PROGRESS.into(),
            output: "a\nb".into(),
            full_output: "x\na\nb".into(),
            elapsed_time_seconds: 1.5,
            total_lines: 3,
            total_bytes: 12,
            task_id: Some("local_bash-1".into()),
            timeout_ms: Some(120_000),
        };
        // Serialized, not just structurally equal: field order is observable
        // to the TUI's progress fixture and `JSON.stringify` preserves it.
        assert_eq!(
            serde_json::to_string(&data.to_json()).unwrap(),
            r#"{"type":"bash_progress","output":"a\nb","fullOutput":"x\na\nb","elapsedTimeSeconds":1.5,"totalLines":3,"totalBytes":12,"taskId":"local_bash-1","timeoutMs":120000}"#
        );
    }

    #[test]
    fn powershell_progress_puts_timeout_before_task_id() {
        let data = ShellProgressData {
            kind: POWERSHELL_PROGRESS.into(),
            output: "hi".into(),
            full_output: "hi".into(),
            elapsed_time_seconds: 0.0,
            total_lines: 0,
            total_bytes: 2,
            task_id: Some("local_ps-1".into()),
            timeout_ms: Some(30_000),
        };
        assert_eq!(
            serde_json::to_string(&data.to_json()).unwrap(),
            r#"{"type":"powershell_progress","output":"hi","fullOutput":"hi","elapsedTimeSeconds":0,"totalLines":0,"totalBytes":2,"timeoutMs":30000,"taskId":"local_ps-1"}"#
        );
    }

    #[test]
    fn undefined_progress_fields_are_omitted_like_json_stringify() {
        let data = ShellProgressData {
            kind: BASH_PROGRESS.into(),
            total_bytes: 2,
            ..ShellProgressData::default()
        };
        let value = data.to_json();
        assert!(value.get("taskId").is_none());
        assert!(value.get("timeoutMs").is_none());
    }

    #[test]
    fn live_output_counts_lines_and_bytes_across_chunk_boundaries() {
        let mut live = LiveShellOutput::default();
        // A line split across two chunks still counts one newline, and the
        // partial fragment appears in the snapshot but is not counted yet.
        live.append(b"hel");
        assert_eq!((live.total_lines(), live.total_bytes()), (0, 3));
        live.append(b"lo\nwor");
        assert_eq!((live.total_lines(), live.total_bytes()), (1, 9));
        // `output` is the last five COMPLETE lines (`TaskOutput.ts:245-250`
        // joins the recent ring); the unfinished fragment only appears in
        // `fullOutput`, which is the all-lines view the TUI uses for verbose.
        assert_eq!(
            live.snapshot(),
            ("hello\n".to_string(), "hello\nwor".to_string())
        );
        live.append(b"ld\n");
        assert_eq!((live.total_lines(), live.total_bytes()), (2, 12));
        assert_eq!(
            live.snapshot(),
            ("hello\nworld\n".to_string(), "hello\nworld\n".to_string())
        );
    }

    #[test]
    fn live_output_keeps_recent_five_and_full_hundred() {
        let mut live = LiveShellOutput::default();
        for index in 0..105 {
            live.append(format!("line{index}\n").as_bytes());
        }
        let (output, full) = live.snapshot();
        assert_eq!(output.lines().count(), RECENT_OUTPUT_LINES);
        assert_eq!(full.lines().count(), MAX_PROGRESS_LINES);
        assert_eq!(output.lines().last(), Some("line104"));
        assert_eq!(full.lines().next(), Some("line5"));
        assert_eq!(live.total_lines(), 105);
    }

    #[test]
    fn an_unterminated_line_cannot_grow_the_live_buffer_without_bound() {
        // `capture` keeps reading after the result cap and feeds every chunk to
        // `append`, so a child that never emits a newline must not be able to
        // grow the live preview to its full output size.
        let mut live = LiveShellOutput::default();
        let chunk = vec![b'x'; 8192];
        let rounds = MAX_LIVE_PARTIAL_BYTES * 8 / chunk.len();
        for _ in 0..rounds {
            live.append(&chunk);
        }
        assert!(
            live.partial.len() <= MAX_LIVE_PARTIAL_BYTES,
            "live partial grew to {}",
            live.partial.len()
        );
        assert_eq!(live.total_lines(), 0, "no newline was written");
        assert_eq!(live.total_bytes(), (rounds * chunk.len()) as u64);
        assert!(live.snapshot().1.len() <= MAX_LIVE_PARTIAL_BYTES);
    }

    #[test]
    fn empty_lines_do_not_fill_the_recent_buffer() {
        let mut live = LiveShellOutput::default();
        live.append(b"\n\n\n");
        live.append(b"real\n");
        assert_eq!(live.total_lines(), 4);
        assert_eq!(live.snapshot().0, "real\n");
    }

    #[test]
    fn waiting_for_task_carries_the_awaited_task_id() {
        let data = WaitingForTask {
            task_description: "build the thing".into(),
            task_type: "local_bash".into(),
            task_id: "local_bash-7".into(),
        };
        // Legacy serializes exactly three keys (probe of
        // `TaskOutputTool.tsx:242-250`); the task id is Rust-only, for row
        // pairing, and must not leak into the payload bytes.
        assert_eq!(
            serde_json::to_string(&data.to_json()).unwrap(),
            r#"{"type":"waiting_for_task","taskDescription":"build the thing","taskType":"local_bash"}"#
        );
        assert_eq!(
            Payload::WaitingForTask(data).task_id(),
            Some("local_bash-7")
        );
    }

    #[test]
    fn search_progress_shapes_match_the_bing_adapter() {
        // Order as captured by the probe: type, resultCount, query.
        assert_eq!(
            serde_json::to_string(&SearchProgress::query_update("rust").to_json()).unwrap(),
            r#"{"type":"query_update","query":"rust"}"#
        );
        assert_eq!(
            serde_json::to_string(&SearchProgress::results_received("rust", 7).to_json()).unwrap(),
            r#"{"type":"search_results_received","resultCount":7,"query":"rust"}"#
        );
        assert_eq!(
            SearchProgress::results_received("rust", 7).to_json(),
            json!({"type": "search_results_received", "query": "rust", "resultCount": 7})
        );
    }

    #[test]
    fn thread_payload_round_trips_and_clears() {
        clear_thread_payload();
        assert!(take_thread_payload().is_none());
        publish_thread_payload(Payload::WaitingForTask(WaitingForTask {
            task_description: "d".into(),
            task_type: "local_agent".into(),
            task_id: "local_agent-1".into(),
        }));
        let taken = take_thread_payload().expect("the published payload is available");
        assert_eq!(taken.task_id(), Some("local_agent-1"));
        assert!(take_thread_payload().is_none(), "take drains the slot");
        publish_thread_payload(Payload::Search(SearchProgress::query_update("q")));
        clear_thread_payload();
        assert!(
            take_thread_payload().is_none(),
            "clear drops an undrained value"
        );
    }
}
