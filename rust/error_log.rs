//! `src/utils/log.ts`'s in-memory error ring and error-log sink contract.
//!
//! Legacy keeps the last 100 errors in `inMemoryErrorLog` (`log.ts:63-84`),
//! forwards every error to an attached `ErrorLogSink` (`:88-135`) and queues
//! events that arrive before the sink is attached. The Rust CLI emits its
//! final run error through [`log_error`]. [`ErrorLogWatermark`] is the
//! turn-scoped reader `QueryEngine.ts:669`/`:1104-1112` uses for
//! `error_during_execution.errors[]`, and [`BufferedWriter`] is the bounded
//! `utils/bufferedWriter.ts` write sink the debug/error log paths share.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

/// `MAX_IN_MEMORY_ERRORS` (`log.ts:63`).
pub const MAX_IN_MEMORY_ERRORS: usize = 100;

/// Cap on events buffered while no sink is attached. Legacy's queue is
/// unbounded, which lets an early failure storm grow without limit; a bounded
/// ring keeps the events a late-attached sink can still replay while
/// [`dropped_event_count`] reports the evictions.
pub const MAX_QUEUED_ERROR_EVENTS: usize = 1024;

/// Size ceiling for the default file sink. A long-lived process can otherwise
/// grow `error.log` without bound; rotation keeps at most this much live data
/// plus one older generation.
pub const MAX_ERROR_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// The single older generation kept by [`FileErrorLogSink`].
const ERROR_LOG_BACKUP_SUFFIX: &str = ".1";

/// Advisory lock held across rotation + append so two processes writing the
/// same `error.log` cannot each rotate (or append into a file the other is
/// renaming). Kept beside the log, separate from it: Windows cannot rename a
/// file that has an open handle, so locking the log itself would defeat the
/// rotation.
const ERROR_LOG_LOCK_SUFFIX: &str = ".lock";
/// A healthy holder only does a metadata check, a rename and an append; a
/// second of grace is ample. Timing out degrades to the previous best-effort
/// behaviour rather than stalling the error path.
const ROTATION_LOCK_WAIT: Duration = Duration::from_secs(1);
const ROTATION_LOCK_POLL: Duration = Duration::from_millis(10);
/// Windows can refuse the rename while an external handle (indexer, AV) has
/// the file open. Retry briefly before the truncate fallback.
const ROTATION_RENAME_ATTEMPTS: usize = 4;
const ROTATION_RENAME_RETRY_DELAY: Duration = Duration::from_millis(10);

// ---------------------------------------------------------------------------
// credential redaction for on-disk error/MCP logs
// ---------------------------------------------------------------------------

/// Identifier fragment matching a credential-bearing key, optionally prefixed
/// (`CLAUDE_CODE_OAUTH_TOKEN`, `x-api-key`, ...). Kept textual so the same
/// scrubber works for JSON, `key=value` env dumps and header lines.
const SENSITIVE_KEY_FRAGMENT: &str = r"(?:[a-z0-9]+[_-])*(?:access[_-]?key(?:[_-]?id)?|secret[_-]?access[_-]?key|private[_-]?key|signing[_-]?key|encryption[_-]?key|session[_-]?key|access[_-]?token|refresh[_-]?token|id[_-]?token|oauth[_-]?token|auth[_-]?token|api[_-]?token|bearer[_-]?token|token|api[_-]?key|apikey|client[_-]?secret|credentials?|secret|password|passwd|cookie|authorization|signature|sig|set-cookie)";

/// `Authorization: Bearer …` / `Basic …`. Without this the assignment rule
/// below would redact only the scheme word and leave the credential after it.
static AUTH_SCHEME_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:bearer|basic)\s+[A-Za-z0-9._~+/=-]+").expect("auth scheme regex")
});

/// Provider/VCS token shapes that are self-identifying even without a key.
static TOKEN_SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:sk-ant-[a-z0-9_-]{8,}|sk-(?:proj-)?[a-z0-9_-]{16,}|(?:sk|rk)_(?:live|test)_[a-z0-9]{16,}|gh[pousr]_[a-z0-9]{16,}|github_pat_[a-z0-9_]{16,}|xox[abprs]-[a-z0-9-]{8,}|AIza[0-9a-z_-]{35}|AKIA[0-9A-Z]{16})\b",
    )
    .expect("token shape regex")
});

/// Raw JWTs carry an OAuth bearer token even when no key name precedes them.
static JWT_SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b")
        .expect("jwt shape regex")
});

/// PEM private-key blocks are never useful in a log.
static PRIVATE_KEY_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
        .expect("private key regex")
});

/// A whole home-directory path (`C:\Users\alice\secret`, `/home/alice/.ssh`,
/// `/mnt/c/Users/alice/...`). The account name alone is not enough: project and
/// file names below the home directory are still user paths.
static HOME_USER_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(^|[\s"'=(:])(?:[a-z]:[\\/]Users[\\/]|/Users/|/home/|/mnt/[a-z]/Users/)[^\s"'<>|,;]*"#,
    )
    .expect("home path regex")
});

/// Terminal escape sequences (CSI and two-byte forms). OSC is handled first
/// because its payload may contain CSI-looking bytes.
static ANSI_OSC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\x1B\].*?(?:\x07|\x1B\\)").expect("osc regex"));
static ANSI_CSI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1B\[[0-?]*[ -/]*[@-~]").expect("csi regex"));
static ANSI_TWO_BYTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1B[@-_]").expect("two-byte escape regex"));

/// A sensitive key whose value is quoted (`"access_token": "…"`).
static SENSITIVE_QUOTED_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)(["']?\b{}\b["']?\s*[:=]\s*["'])[^"']*(["'])"#,
        SENSITIVE_KEY_FRAGMENT
    ))
    .expect("quoted credential regex")
});

/// A sensitive key whose value is unquoted (`password=hunter2`, `?token=…`).
static SENSITIVE_UNQUOTED_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)(["']?\b{}\b["']?\s*[:=]\s*)([^"'\s,;&}}\)]+)"#,
        SENSITIVE_KEY_FRAGMENT
    ))
    .expect("unquoted credential regex")
});

/// Remove terminal control sequences and dangerous formatting characters
/// without changing ordinary text. This is applied to *displayed* log text,
/// not only disk output: an error string is rendered in the `/logs` pane and
/// may otherwise contain an escape sequence that rewrites the terminal.
pub(crate) fn sanitize_terminal_text(text: &str) -> String {
    let without_osc = ANSI_OSC.replace_all(text, "");
    let without_csi = ANSI_CSI.replace_all(&without_osc, "");
    let without_escape = ANSI_TWO_BYTE.replace_all(&without_csi, "");
    without_escape
        .chars()
        .filter(|character| {
            let code = *character as u32;
            !matches!(code, 0x00..=0x08 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f..=0x9f)
                && !matches!(code, 0x202a..=0x202e | 0x2066..=0x2069)
        })
        .collect()
}

/// Replace credentials with `[REDACTED]` before a line reaches disk.
///
/// The sink receives free-form strings (`error` text, MCP server stderr, debug
/// dumps) that may accidentally carry a bearer header, an OAuth token or a
/// serialized request body. This is deliberately a best-effort textual scrub:
/// false positives cost a little diagnostic detail, while a missed credential
/// is written to a log the user may share. It also strips terminal controls and
/// the account segment of home-directory paths, both of which are unsafe to
/// persist or render.
pub(crate) fn redact_for_log(text: &str) -> String {
    let safe = sanitize_terminal_text(text);
    let private_key = PRIVATE_KEY_BLOCK.replace_all(safe.as_ref(), "[REDACTED_PRIVATE_KEY]");
    let bearer =
        AUTH_SCHEME_VALUE.replace_all(private_key.as_ref(), |captures: &regex::Captures| {
            let matched = captures.get(0).expect("whole match").as_str();
            let scheme = matched.split_whitespace().next().unwrap_or("Bearer");
            format!("{scheme} [REDACTED]")
        });
    let shaped = TOKEN_SHAPE.replace_all(bearer.as_ref(), "[REDACTED]");
    let jwt = JWT_SHAPE.replace_all(shaped.as_ref(), "[REDACTED]");
    let quoted = SENSITIVE_QUOTED_VALUE.replace_all(jwt.as_ref(), |captures: &regex::Captures| {
        format!(
            "{}[REDACTED]{}",
            captures.get(1).expect("prefix").as_str(),
            captures.get(2).expect("closing quote").as_str()
        )
    });
    let unquoted =
        SENSITIVE_UNQUOTED_VALUE.replace_all(quoted.as_ref(), |captures: &regex::Captures| {
            let value = captures.get(2).expect("value").as_str();
            if value == "[REDACTED]" {
                captures.get(0).expect("whole match").as_str().to_owned()
            } else {
                format!("{}[REDACTED]", captures.get(1).expect("prefix").as_str())
            }
        });
    HOME_USER_PATH
        .replace_all(unquoted.as_ref(), |captures: &regex::Captures| {
            format!(
                "{}[REDACTED_PATH]",
                captures.get(1).expect("prefix").as_str()
            )
        })
        .into_owned()
}

/// Backwards-compatible name used by auth, plugin, and OAuth call sites.
pub(crate) fn redact_credentials(text: &str) -> String {
    redact_for_log(text)
}

fn key_is_private_content(key: &str) -> bool {
    let normalized = key.trim_matches('_').replace('-', "_").to_ascii_lowercase();
    let compact: String = normalized
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect();
    matches!(
        normalized.as_str(),
        "content"
            | "contents"
            | "file_content"
            | "file_content_text"
            | "prompt"
            | "user_prompt"
            | "system_prompt"
            | "messages"
            | "message"
            | "text"
            | "body"
            | "code"
            | "source"
            | "stdout"
            | "stderr"
            | "tool_input"
            | "tool_result"
            | "input"
            | "output"
            | "file_data"
            | "image_data"
    ) || matches!(
        compact.as_str(),
        "content"
            | "filecontent"
            | "prompt"
            | "userprompt"
            | "systemprompt"
            | "messages"
            | "message"
            | "text"
            | "body"
            | "code"
            | "stdout"
            | "stderr"
            | "toolinput"
            | "toolresult"
            | "filedata"
            | "imagedata"
    ) || normalized.ends_with("_content")
        || normalized.ends_with("_prompt")
        || normalized.ends_with("_messages")
        || normalized.ends_with("_stdout")
        || normalized.ends_with("_stderr")
        || normalized.ends_with("_file_data")
}

fn key_is_credential(key: &str) -> bool {
    let key = key.replace('-', "_").to_ascii_lowercase();
    let compact: String = key
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect();
    let parts: Vec<&str> = key.split('_').filter(|part| !part.is_empty()).collect();
    if parts.iter().any(|part| {
        matches!(
            *part,
            "token"
                | "secret"
                | "secrets"
                | "password"
                | "passwd"
                | "passphrase"
                | "credential"
                | "credentials"
                | "cookie"
                | "authorization"
                | "signature"
                | "sig"
        )
    }) || parts.windows(2).any(|pair| {
        matches!(
            pair,
            ["api", "key"]
                | ["access", "key"]
                | ["private", "key"]
                | ["secret", "key"]
                | ["signing", "key"]
                | ["encryption", "key"]
                | ["client", "secret"]
                | ["client", "certificate"]
        )
    }) {
        return true;
    }
    [
        "access_token",
        "refresh_token",
        "id_token",
        "oauth_token",
        "auth_token",
        "api_token",
        "bearer_token",
        "token",
        "api_key",
        "apikey",
        "client_secret",
        "secret",
        "password",
        "passwd",
        "cookie",
        "authorization",
        "set_cookie",
        "credential",
        "credentials",
        "signature",
        "sig",
        "private_key",
    ]
    .iter()
    .any(|needle| {
        key == *needle
            || key.starts_with(&format!("{needle}_"))
            || key.ends_with(&format!("_{needle}"))
            || key.ends_with(needle)
            || compact == needle.replace('_', "")
            || compact.ends_with(&needle.replace('_', ""))
    })
}

/// Recursively redact JSON-shaped log metadata. Credential and private-content
/// keys become `[REDACTED]`; every other string still gets the textual scrub
/// for embedded secrets, home paths, and terminal controls.
pub(crate) fn redact_json_for_log(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact_for_log(text)),
        Value::Array(items) => Value::Array(items.iter().map(redact_json_for_log).collect()),
        Value::Object(object) => {
            let mut redacted = serde_json::Map::new();
            for (key, value) in object {
                let value = if key_is_credential(key) || key_is_private_content(key) {
                    Value::String("[REDACTED]".to_owned())
                } else {
                    redact_json_for_log(value)
                };
                redacted.insert(key.clone(), value);
            }
            Value::Object(redacted)
        }
        other => other.clone(),
    }
}

/// Redact a captured API request body before it is retained for a debug dump.
/// Valid JSON gets a structural pass so `messages[].content`, prompts, file
/// bodies, and image data are all replaced even when they are nested; arbitrary
/// text still gets the textual scrub.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) fn redact_api_request_body(request: &str) -> String {
    let scrubbed = redact_for_log(request);
    match serde_json::from_str::<Value>(&scrubbed) {
        Ok(value) => redact_json_for_log(&value).to_string(),
        Err(_) => scrubbed,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorLogEntry {
    pub error: String,
    pub timestamp: String,
    /// Monotonic identity behind [`ErrorLogWatermark`]. `QueryEngine.ts:669`
    /// watermarks by object reference; `lastIndexOf` then finds that exact
    /// entry. The sequence number is the Rust stand-in, and it must not leak
    /// into the JSONL shape `errorLogSink.ts:53-55` writes.
    #[serde(skip)]
    seq: u64,
}

impl ErrorLogEntry {
    /// A detached entry for callers that only need the display shape (the
    /// `/logs` pane's tests). `seq` stays private so watermarks cannot be
    /// forged.
    #[cfg(test)]
    pub(crate) fn for_display(error: impl Into<String>, timestamp: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            timestamp: timestamp.into(),
            seq: 0,
        }
    }
}

/// `ErrorLogSink` (`log.ts:88-96`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait ErrorLogSink: Send + Sync {
    fn log_error(&self, error: &str);
    fn log_mcp_error(&self, server_name: &str, error: &str);
    fn log_mcp_debug(&self, server_name: &str, message: &str);
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn get_errors_path(&self) -> String;
    fn get_mcp_logs_path(&self, server_name: &str) -> String;
}

#[derive(Clone, Debug)]
enum QueuedErrorEvent {
    Error(String),
    McpError(String, String),
    McpDebug(String, String),
}

#[derive(Default)]
struct ErrorLogState {
    entries: VecDeque<ErrorLogEntry>,
    next_seq: u64,
    sink: Option<Arc<dyn ErrorLogSink>>,
    queue: VecDeque<QueuedErrorEvent>,
    /// Events evicted from the bounded queue, oldest first. Reported by
    /// [`dropped_event_count`] so an operator can tell "no sink was attached"
    /// from "the sink was attached only after a flood".
    dropped_events: u64,
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    last_api_request: Option<String>,
}

fn state() -> &'static Mutex<ErrorLogState> {
    static STATE: OnceLock<Mutex<ErrorLogState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(ErrorLogState::default()))
}

fn now_iso() -> String {
    OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

/// Append to the pre-sink queue, dropping the oldest event once the cap is
/// reached and counting the eviction.
fn enqueue_event(state: &mut ErrorLogState, event: QueuedErrorEvent) {
    if state.queue.len() >= MAX_QUEUED_ERROR_EVENTS {
        state.queue.pop_front();
        state.dropped_events = state.dropped_events.saturating_add(1);
    }
    state.queue.push_back(event);
}

fn push_entry(state: &mut ErrorLogState, error: &str) {
    if state.entries.len() >= MAX_IN_MEMORY_ERRORS {
        state.entries.pop_front();
    }
    state.next_seq += 1;
    state.entries.push_back(ErrorLogEntry {
        // The `/logs` panel reads this ring and must keep the provider's exact
        // message. Redaction happens only at the queue/sink boundary below.
        error: error.to_owned(),
        timestamp: now_iso(),
        seq: state.next_seq,
    });
}

/// `logError` (`log.ts:175-207`): append to the ring and forward to the sink,
/// or queue while no sink is attached.
pub fn log_error(error: &str) {
    let redacted = redact_for_log(error);
    let mut state = state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    push_entry(&mut state, error);
    // Clone under the lock, invoke after it is dropped: a sink that logs, reads
    // the ring, or attaches a sink must not deadlock against this mutex.
    let sink = state.sink.clone();
    if sink.is_none() {
        enqueue_event(&mut state, QueuedErrorEvent::Error(redacted.clone()));
    }
    drop(state);
    if let Some(sink) = sink {
        sink.log_error(&redacted);
    }
}

/// `logMCPError` (`log.ts:296-311`).
pub fn log_mcp_error(server_name: &str, error: &str) {
    let server_name = redact_for_log(server_name);
    let error = redact_for_log(error);
    let mut state = state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let sink = state.sink.clone();
    if sink.is_none() {
        enqueue_event(
            &mut state,
            QueuedErrorEvent::McpError(server_name.clone(), error.clone()),
        );
    }
    drop(state);
    if let Some(sink) = sink {
        sink.log_mcp_error(&server_name, &error);
    }
}

/// `logMCPDebug` (`log.ts:313-326`).
pub fn log_mcp_debug(server_name: &str, message: &str) {
    let server_name = redact_for_log(server_name);
    let message = redact_for_log(message);
    let mut state = state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let sink = state.sink.clone();
    if sink.is_none() {
        enqueue_event(
            &mut state,
            QueuedErrorEvent::McpDebug(server_name.clone(), message.clone()),
        );
    }
    drop(state);
    if let Some(sink) = sink {
        sink.log_mcp_debug(&server_name, &message);
    }
}

/// `attachErrorLogSink` (`log.ts:105-135`): idempotent; the first sink wins and
/// every queued event is drained into it immediately.
pub fn attach_error_log_sink(sink: Arc<dyn ErrorLogSink>) {
    let mut state = state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.sink.is_some() {
        return;
    }
    state.sink = Some(Arc::clone(&sink));
    // Take the queue and release the lock before replaying: a sink that logs
    // during the drain (or calls back into this module) must not deadlock.
    let queued = std::mem::take(&mut state.queue);
    drop(state);
    for event in queued {
        match event {
            QueuedErrorEvent::Error(error) => sink.log_error(&error),
            QueuedErrorEvent::McpError(server, error) => sink.log_mcp_error(&server, &error),
            QueuedErrorEvent::McpDebug(server, message) => sink.log_mcp_debug(&server, &message),
        }
    }
}

/// Number of events dropped from the pre-sink queue because it was full. Stays
/// monotonic for the process lifetime (the queue is only drained, never reset
/// in production).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn dropped_event_count() -> u64 {
    state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .dropped_events
}

/// Default file sink: append-only JSONL at `path` (normally the config
/// directory's `error.log`).
struct FileErrorLogSink {
    path: PathBuf,
    /// Rotate before an append would push the live file past this size.
    max_bytes: u64,
    /// Serializes appends so concurrent callbacks cannot interleave one JSONL
    /// line with another. This is the sink's own lock, distinct from the module
    /// state mutex (which callbacks no longer hold). Rotation renames, it does
    /// not copy, so the lock is never held across a 5 MiB read/write.
    write_lock: Mutex<()>,
}

/// RAII holder for the cross-process rotation lock. The OS releases the lock
/// when the handle closes, so a crashed writer cannot leave a stale lock.
struct RotationLock {
    file: fs::File,
}

impl Drop for RotationLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

impl FileErrorLogSink {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            max_bytes: MAX_ERROR_LOG_BYTES,
            write_lock: Mutex::new(()),
        }
    }

    #[cfg(test)]
    fn with_max_bytes(path: PathBuf, max_bytes: u64) -> Self {
        Self {
            path,
            max_bytes,
            write_lock: Mutex::new(()),
        }
    }

    fn append(&self, entry: Value) {
        // Serialize and create the parent before taking the write lock: neither
        // touches shared state, and doing it here keeps the locked region to the
        // size check, a possible rename, and the append itself.
        let Ok(mut line) = serde_json::to_string(&entry) else {
            return;
        };
        line.push('\n');
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // The in-process mutex serializes threads; the file lock serializes
        // processes sharing this log. Both are needed: a second process has its
        // own mutex, and the size check → rename → append sequence is not atomic
        // on the filesystem. Acquisition failure degrades to the old
        // best-effort behaviour rather than dropping the log line.
        let _cross_process = Self::acquire_rotation_lock(&self.path, ROTATION_LOCK_WAIT);
        self.rotate_if_needed(line.len() as u64);
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = file.write_all(line.as_bytes());
        }
    }

    /// `<path>.lock`, held by [`RotationLock`] over rotation + append.
    fn rotation_lock_path(path: &Path) -> PathBuf {
        let mut lock = path.to_path_buf().into_os_string();
        lock.push(ERROR_LOG_LOCK_SUFFIX);
        PathBuf::from(lock)
    }

    /// Take the cross-process rotation lock, waiting up to `wait`. `None` means
    /// advisory locking is unavailable or the wait expired; callers proceed
    /// unsynchronized, exactly as before the lock existed.
    fn acquire_rotation_lock(path: &Path, wait: Duration) -> Option<RotationLock> {
        let lock_path = Self::rotation_lock_path(path);
        if let Some(parent) = lock_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .ok()?;
        let deadline = Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Some(RotationLock { file }),
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(ROTATION_LOCK_POLL);
                }
                Err(_) => return None,
            }
        }
    }

    /// Move the live file to `<path>.1` when appending `incoming` bytes would
    /// exceed [`Self::max_bytes`]. Only one older generation is kept: a
    /// previous `.1` is replaced. Rename is O(1), so this does not turn the
    /// write lock into a blocking copy of the log.
    ///
    /// If the rename still fails after a short retry (for example an external
    /// handle keeps the file open on Windows), truncating preserves the size
    /// bound instead of letting the log grow without limit. A crash between
    /// the two steps leaves at most one generation missing, which is the same
    /// loss the size cap implies.
    fn rotate_if_needed(&self, incoming: u64) {
        let Ok(metadata) = fs::metadata(&self.path) else {
            return;
        };
        if metadata.len() == 0 || metadata.len().saturating_add(incoming) <= self.max_bytes {
            return;
        }
        let mut backup = self.path.clone().into_os_string();
        backup.push(ERROR_LOG_BACKUP_SUFFIX);
        let backup = PathBuf::from(backup);
        // Replacing the previous generation can itself fail while another
        // process holds it open; retry both the removal and the rename so a
        // transient sharing violation does not fall straight to truncation.
        let mut renamed = false;
        for attempt in 0..ROTATION_RENAME_ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(ROTATION_RENAME_RETRY_DELAY);
            }
            let _ = fs::remove_file(&backup);
            if fs::rename(&self.path, &backup).is_ok() {
                renamed = true;
                break;
            }
        }
        if !renamed {
            // Still bounded even when the rename cannot happen: truncating
            // trades the older generation for the size cap. The caller holds
            // the cross-process lock (when available), so no peer appends in
            // the middle of this fallback.
            let _ = fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&self.path);
        }
    }

    fn now_seconds() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0)
    }
}

impl ErrorLogSink for FileErrorLogSink {
    fn log_error(&self, error: &str) {
        self.append(json!({
            "timestamp": Self::now_seconds(),
            "type": "error",
            "message": redact_for_log(error),
        }));
    }

    fn log_mcp_error(&self, server_name: &str, error: &str) {
        self.append(json!({
            "timestamp": Self::now_seconds(),
            "type": "mcp_error",
            "server": redact_for_log(server_name),
            "message": redact_for_log(error),
        }));
    }

    fn log_mcp_debug(&self, server_name: &str, message: &str) {
        self.append(json!({
            "timestamp": Self::now_seconds(),
            "type": "mcp_debug",
            "server": redact_for_log(server_name),
            "message": redact_for_log(message),
        }));
    }

    fn get_errors_path(&self) -> String {
        self.path.display().to_string()
    }

    fn get_mcp_logs_path(&self, server_name: &str) -> String {
        let safe: String = server_name
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        self.path
            .with_file_name(format!("mcp-{safe}.log"))
            .display()
            .to_string()
    }
}

/// Install the append-only JSONL sink at `path`, replaying anything queued
/// before this call. Idempotent like [`attach_error_log_sink`].
pub fn attach_default_file_sink(path: PathBuf) {
    attach_error_log_sink(Arc::new(FileErrorLogSink::new(path)));
}

/// `getInMemoryErrors` (`log.ts:160-170`): the ring in chronological order.
pub fn in_memory_errors() -> Vec<ErrorLogEntry> {
    state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entries
        .iter()
        .cloned()
        .collect()
}

/// `captureAPIRequest` (`log.ts:147-152`): keep the last request body for the
/// debug dump. Returns the previous value, like a small store.
///
/// The body is stored redacted: it may carry an authorization header, a
/// refresh token or a provider key, and a later debug dump is a place those
/// must not reappear verbatim. Non-credential content (model, messages) is
/// preserved for diagnosis.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn capture_api_request(request: &str) -> Option<String> {
    state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .last_api_request
        .replace(redact_api_request_body(request))
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn last_api_request() -> Option<String> {
    state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .last_api_request
        .clone()
}

/// `withDiagnosticsTiming` (`src/utils/diagLogs.ts:72-92`): log
/// `{event}_started` before the operation and `{event}_completed` with
/// `duration_ms` after it, or `{event}_failed` at error level when it returns
/// an error.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn with_diagnostics_timing<T, E>(
    event: &str,
    run: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    with_diagnostics_timing_with(event, run, |_| Value::Object(Default::default()))
}

/// [`with_diagnostics_timing`] with legacy's `getData` callback. Its object is
/// spread after `duration_ms`, so an extra `duration_ms` key would overwrite
/// the measured one, exactly like the JS spread.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn with_diagnostics_timing_with<T, E>(
    event: &str,
    run: impl FnOnce() -> Result<T, E>,
    get_data: impl FnOnce(&T) -> Value,
) -> Result<T, E> {
    let started = Instant::now();
    crate::diagnostics::log_for_diagnostics_no_pii("info", &format!("{event}_started"), json!({}));
    match run() {
        Ok(result) => {
            let mut data = json!({"duration_ms": started.elapsed().as_millis() as u64});
            if let Value::Object(extra) = get_data(&result)
                && let Some(object) = data.as_object_mut()
            {
                object.extend(extra);
            }
            crate::diagnostics::log_for_diagnostics_no_pii(
                "info",
                &format!("{event}_completed"),
                data,
            );
            Ok(result)
        }
        Err(error) => {
            crate::diagnostics::log_for_diagnostics_no_pii(
                "error",
                &format!("{event}_failed"),
                json!({"duration_ms": started.elapsed().as_millis() as u64}),
            );
            Err(error)
        }
    }
}

/// `createBufferedWriter` options (`bufferedWriter.ts:9-22`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferedWriterOptions {
    /// Kept for parity with `flushIntervalMs`; Rust has no event loop to run
    /// the `setTimeout`. [`BufferedWriter::flush_if_due`] is the caller-driven
    /// half of `scheduleFlush` (`:59-63`).
    pub flush_interval_ms: u64,
    pub max_buffer_size: usize,
    /// `Infinity` in legacy; `usize::MAX` is the same "never reached" cap.
    pub max_buffer_bytes: usize,
    pub immediate_mode: bool,
}

impl Default for BufferedWriterOptions {
    fn default() -> Self {
        Self {
            flush_interval_ms: 1000,
            max_buffer_size: 100,
            max_buffer_bytes: usize::MAX,
            immediate_mode: false,
        }
    }
}

#[derive(Default)]
struct WriterState {
    chunks: Vec<String>,
    buffer_utf16_len: usize,
    deadline: Option<Instant>,
}

/// `createBufferedWriter` (`bufferedWriter.ts:9-100`): chunk coalescing with a
/// count cap and a byte cap.
///
/// Legacy detaches the buffer synchronously on overflow and defers only the
/// `writeFn` call to `setImmediate`. That deferral is a Node latency device
/// with no Rust analogue; ordering and content are the same, so overflow
/// writes synchronously here. A failed write keeps the batch (legacy throws
/// before `buffer = []`), which makes [`BufferedWriter::flush`] a retry.
pub struct BufferedWriter {
    write_fn: Box<dyn Fn(&str) -> io::Result<()> + Send + Sync>,
    options: BufferedWriterOptions,
    state: Mutex<WriterState>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl BufferedWriter {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(write_fn: impl Fn(&str) -> io::Result<()> + Send + Sync + 'static) -> Self {
        Self::with_options(write_fn, BufferedWriterOptions::default())
    }

    pub fn with_options(
        write_fn: impl Fn(&str) -> io::Result<()> + Send + Sync + 'static,
        options: BufferedWriterOptions,
    ) -> Self {
        Self {
            write_fn: Box::new(write_fn),
            options,
            state: Mutex::new(WriterState::default()),
        }
    }

    /// `write` (`bufferedWriter.ts:85-96`).
    pub fn write(&self, content: &str) -> io::Result<()> {
        if self.options.immediate_mode {
            return (self.write_fn)(content);
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.chunks.push(content.to_owned());
        // JS `content.length` counts UTF-16 code units, not chars.
        state.buffer_utf16_len += content.encode_utf16().count();
        if state.deadline.is_none() {
            state.deadline =
                Instant::now().checked_add(Duration::from_millis(self.options.flush_interval_ms));
        }
        let overflow = state.chunks.len() >= self.options.max_buffer_size
            || state.buffer_utf16_len >= self.options.max_buffer_bytes;
        if overflow {
            return Self::flush_locked(&self.write_fn, &mut state);
        }
        Ok(())
    }

    /// The timer half of `scheduleFlush` (`bufferedWriter.ts:59-63`): flushes
    /// once `flush_interval_ms` has elapsed since the first buffered chunk.
    pub fn flush_if_due(&self) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Self::flush_locked(&self.write_fn, &mut state);
        }
        Ok(())
    }

    /// `flush` (`bufferedWriter.ts:44-53`): one write for everything buffered.
    /// An empty buffer never calls `writeFn`.
    pub fn flush(&self) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::flush_locked(&self.write_fn, &mut state)
    }

    /// `dispose` (`bufferedWriter.ts:97-99`).
    pub fn dispose(&self) -> io::Result<()> {
        self.flush()
    }

    pub fn pending_len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .chunks
            .len()
    }

    fn flush_locked(
        write_fn: &(dyn Fn(&str) -> io::Result<()> + Send + Sync),
        state: &mut WriterState,
    ) -> io::Result<()> {
        if state.chunks.is_empty() {
            return Ok(());
        }
        write_fn(&state.chunks.join(""))?;
        state.chunks.clear();
        state.buffer_utf16_len = 0;
        state.deadline = None;
        Ok(())
    }
}

/// `getInMemoryErrors().at(-1)` (`QueryEngine.ts:669`), collapsed to the
/// entry's identity. `None` means the ring was empty when captured, which
/// legacy treats like a missing entry (`start = 0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ErrorLogWatermark(Option<u64>);

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn error_log_watermark() -> ErrorLogWatermark {
    let state = state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    ErrorLogWatermark(state.entries.back().map(|entry| entry.seq))
}

/// `errors[]` slicing (`QueryEngine.ts:1104-1112`): entries logged after the
/// watermark, or every entry when the watermark's entry has rotated out of the
/// 100-slot ring (`lastIndexOf` returns -1, and `-1 + 1` is the fallback 0).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn errors_since(watermark: ErrorLogWatermark) -> Vec<String> {
    let state = state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let start = match watermark.0 {
        Some(seq) => state
            .entries
            .iter()
            .position(|entry| entry.seq == seq)
            .map_or(0, |index| index + 1),
        None => 0,
    };
    state
        .entries
        .iter()
        .skip(start)
        .map(|entry| entry.error.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// Serialises the ring tests and gives each one a clean global state.
    ///
    /// `ErrorLogState` is process-global: the ring, the pre-sink queue and the
    /// attached sink all leak between tests. `--test-threads=1` fixes the
    /// interleaving but not the leakage (the queued events from one test
    /// drain into the next test's sink), so every test holds this lock and
    /// resets the state before it runs.
    fn fresh_state() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *state()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = ErrorLogState::default();
        guard
    }

    #[derive(Default)]
    struct RecordingSink {
        errors: Mutex<Vec<String>>,
        mcp: Mutex<Vec<String>>,
        count: AtomicUsize,
    }

    impl ErrorLogSink for RecordingSink {
        fn log_error(&self, error: &str) {
            self.count.fetch_add(1, Ordering::SeqCst);
            self.errors.lock().unwrap().push(error.to_owned());
        }
        fn log_mcp_error(&self, server: &str, error: &str) {
            self.mcp.lock().unwrap().push(format!("{server}:{error}"));
        }
        fn log_mcp_debug(&self, server: &str, message: &str) {
            self.mcp.lock().unwrap().push(format!("{server}:{message}"));
        }
        fn get_errors_path(&self) -> String {
            "errors".into()
        }
        fn get_mcp_logs_path(&self, server: &str) -> String {
            format!("mcp-{server}")
        }
    }

    #[test]
    fn the_ring_is_capped_and_chronological() {
        let _guard = fresh_state();
        for index in 0..(MAX_IN_MEMORY_ERRORS + 5) {
            log_error(&format!("e{index}"));
        }
        let ring = in_memory_errors();
        assert_eq!(ring.len(), MAX_IN_MEMORY_ERRORS);
        assert_eq!(ring.first().unwrap().error, "e5");
        assert_eq!(
            ring.last().unwrap().error,
            format!("e{}", MAX_IN_MEMORY_ERRORS + 4)
        );
    }

    #[test]
    fn attaching_a_sink_drains_the_queue_and_is_idempotent() {
        let _guard = fresh_state();
        log_error("before-sink");
        let first = Arc::new(RecordingSink::default());
        attach_error_log_sink(first.clone());
        let second = Arc::new(RecordingSink::default());
        attach_error_log_sink(second.clone());
        assert_eq!(first.errors.lock().unwrap().as_slice(), ["before-sink"]);
        assert!(second.errors.lock().unwrap().is_empty());
        log_error("after-sink");
        assert_eq!(first.errors.lock().unwrap().len(), 2);
    }

    /// With no sink attached the queue keeps the newest
    /// [`MAX_QUEUED_ERROR_EVENTS`] events, evicting the oldest and counting
    /// every eviction instead of growing without bound.
    #[test]
    fn the_pre_sink_queue_is_bounded_and_counts_evictions() {
        let _guard = fresh_state();
        let total = MAX_QUEUED_ERROR_EVENTS + 7;
        for index in 0..total {
            log_mcp_debug("server", &format!("m{index}"));
        }
        assert_eq!(
            dropped_event_count(),
            7,
            "only the overflow past the cap is reported as dropped"
        );

        let sink = Arc::new(RecordingSink::default());
        attach_error_log_sink(sink.clone());
        let mcp = sink.mcp.lock().unwrap();
        assert_eq!(mcp.len(), MAX_QUEUED_ERROR_EVENTS);
        assert_eq!(
            mcp.first().map(String::as_str),
            Some("server:m7"),
            "the oldest events are the ones evicted"
        );
        let last = format!("server:m{}", total - 1);
        assert_eq!(mcp.last().map(String::as_str), Some(last.as_str()));
    }

    /// A sink may call back into this module from inside its callback. Both the
    /// normal path and the attach drain must have released the state mutex before
    /// invoking it, or this test deadlocks.
    #[derive(Default)]
    struct ReentrantSink {
        calls: AtomicUsize,
        reentered: AtomicBool,
    }

    impl ErrorLogSink for ReentrantSink {
        fn log_error(&self, _error: &str) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            // Taking the module's lock from inside the callback is the
            // deadlock probe: this returns only if the callback runs unlocked.
            let _ = in_memory_errors();
            if !self.reentered.swap(true, Ordering::SeqCst) {
                log_error("reentrant");
            }
        }
        fn log_mcp_error(&self, _server_name: &str, _error: &str) {}
        fn log_mcp_debug(&self, _server_name: &str, _message: &str) {}
        fn get_errors_path(&self) -> String {
            String::new()
        }
        fn get_mcp_logs_path(&self, _server_name: &str) -> String {
            String::new()
        }
    }

    #[test]
    fn a_sink_can_reenter_the_module_without_deadlocking() {
        let _guard = fresh_state();
        // A queued event makes `attach` exercise the drain path, which used to
        // hold the lock while calling the sink.
        log_error("queued-before-attach");
        let sink = Arc::new(ReentrantSink::default());
        attach_error_log_sink(sink.clone());
        // The normal path used to hold the lock across the callback.
        log_error("after-attach");
        assert_eq!(
            sink.calls.load(Ordering::SeqCst),
            3,
            "queued event, its reentrant echo, and the post-attach event"
        );
    }

    fn backup_path(path: &std::path::Path) -> PathBuf {
        let mut backup = path.to_path_buf().into_os_string();
        backup.push(ERROR_LOG_BACKUP_SUFFIX);
        PathBuf::from(backup)
    }

    #[test]
    fn the_file_sink_rotates_at_the_size_cap_and_keeps_one_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("error.log");
        let backup = backup_path(&path);
        // Small cap so the test does not write megabytes: each JSONL line is
        // roughly 180 bytes, so the second append crosses the bound.
        let sink = FileErrorLogSink::with_max_bytes(path.clone(), 256);
        let first = "a".repeat(120);
        let second = "b".repeat(120);
        let third = "c".repeat(120);

        sink.log_error(&first);
        assert!(path.is_file());
        assert!(!backup.exists(), "a single line fits under the cap");

        sink.log_error(&second);
        assert!(backup.is_file(), "the over-cap append rotates first");
        let live = std::fs::read_to_string(&path).unwrap();
        let older = std::fs::read_to_string(&backup).unwrap();
        assert!(live.contains(&second), "{live}");
        assert!(!live.contains(&first), "{live}");
        assert!(older.contains(&first), "{older}");
        assert!(
            std::fs::metadata(&path).unwrap().len() <= 256,
            "the live generation stays under the cap when one line fits"
        );

        // A third rotation replaces `.1`; only one older generation survives.
        sink.log_error(&third);
        let older = std::fs::read_to_string(&backup).unwrap();
        assert!(!older.contains(&first), "{older}");
        assert!(older.contains(&second), "{older}");
        assert!(std::fs::read_to_string(&path).unwrap().contains(&third));
    }

    /// The rotation lock is advisory and file-backed, so two independent
    /// handles (the in-process stand-in for two processes) cannot both hold it.
    #[test]
    fn the_rotation_lock_is_exclusive_across_handles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("error.log");
        let first = FileErrorLogSink::acquire_rotation_lock(&path, Duration::ZERO)
            .expect("the first handle takes the lock");
        assert!(
            FileErrorLogSink::acquire_rotation_lock(&path, Duration::ZERO).is_none(),
            "a second handle must not acquire the held lock"
        );
        drop(first);
        let third = FileErrorLogSink::acquire_rotation_lock(&path, Duration::ZERO)
            .expect("dropping the holder releases the lock");
        drop(third);
    }

    /// Two sinks over the same path race rotation and append from separate
    /// threads. The cross-process file lock (plus the sink's own mutex) must
    /// keep every JSONL record whole: interleaved or half-rotated lines would
    /// fail to parse. The live generation also stays under the cap and only one
    /// older generation exists.
    #[test]
    fn concurrent_file_sinks_serialize_rotation_and_write_whole_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("error.log");
        let cap = 512u64;
        let handles: Vec<_> = (0..2)
            .map(|sink_index| {
                let sink = FileErrorLogSink::with_max_bytes(path.clone(), cap);
                std::thread::spawn(move || {
                    for line in 0..80 {
                        sink.log_error(&format!("sink{sink_index}-line{line}-{}", "x".repeat(20)));
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("writer thread");
        }

        let mut records = 0;
        for file in [path.clone(), backup_path(&path)] {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            for line in text.lines() {
                let value: Value =
                    serde_json::from_str(line).expect("every line must be a whole JSON record");
                assert_eq!(value["type"], "error");
                assert!(
                    value["message"]
                        .as_str()
                        .is_some_and(|message| message.starts_with("sink")),
                    "{value}"
                );
                records += 1;
            }
        }
        assert!(records > 0, "the writers produced records");
        assert!(
            backup_path(&path).is_file(),
            "the volume of writes crossed the cap and rotated"
        );
        assert!(
            std::fs::metadata(&path).unwrap().len() <= cap,
            "the live generation stays under the cap"
        );
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names.iter().any(|name| name.ends_with(".2")),
            "rotation keeps a single older generation: {names:?}"
        );
    }

    /// A credential can arrive in prose, a header, an env-style assignment or a
    /// serialized body. Each form is scrubbed while non-secret content stays.
    #[test]
    fn credential_redaction_scrubs_headers_keys_and_token_shapes() {
        let input = r#"{"authorization":"Bearer sk-ant-abcdefghijklmnop","access_token":"opaque-secret","password":"hunter2","refresh_token":"r3fr3sh","safe":"keep"} authorization: Basic dXNlcjpwYXNz CLAUDE_CODE_OAUTH_TOKEN=env-secret"#;
        let redacted = redact_credentials(input);
        for secret in [
            "abcdefghijklmnop",
            "opaque-secret",
            "hunter2",
            "r3fr3sh",
            "dXNlcjpwYXNz",
            "env-secret",
        ] {
            assert!(!redacted.contains(secret), "{secret} leaked in {redacted}");
        }
        assert!(redacted.contains("[REDACTED]"), "{redacted}");
        assert!(redacted.contains("keep"), "{redacted}");
    }

    #[test]
    fn credential_redaction_scrubs_cloud_access_keys_and_signed_url_fields() {
        let input = "AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE \
                     AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY \
                     X-Amz-Signature=deadbeefcafebabe sig=query-signature";
        let redacted = redact_for_log(input);
        for secret in [
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "deadbeefcafebabe",
            "query-signature",
        ] {
            assert!(!redacted.contains(secret), "{secret} leaked in {redacted}");
        }
        assert!(redacted.contains("[REDACTED]"), "{redacted}");
    }

    #[test]
    fn structured_json_redaction_covers_cloud_and_signature_keys() {
        let redacted = redact_json_for_log(&json!({
            "aws_access_key_id": "AKIAIOSFODNN7EXAMPLE",
            "aws_secret_access_key": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "x-amz-signature": "deadbeefcafebabe",
            "signature": "signature-value",
            "credential": "credential-value",
            "safe": "keep",
        }));
        for key in [
            "aws_access_key_id",
            "aws_secret_access_key",
            "x-amz-signature",
            "signature",
            "credential",
        ] {
            assert_eq!(redacted[key], "[REDACTED]", "{key}: {redacted}");
        }
        assert_eq!(redacted["safe"], "keep");
    }

    #[test]
    fn credential_redaction_scrubs_jwts_and_private_key_blocks() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhbGljZSJ9.c2lnbmF0dXJlLXNlY3JldA";
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEsecret\n-----END RSA PRIVATE KEY-----";
        let redacted = redact_for_log(&format!("token {jwt}\n{pem}"));
        assert!(!redacted.contains(jwt), "{redacted}");
        assert!(!redacted.contains("MIIEsecret"), "{redacted}");
        assert!(redacted.contains("[REDACTED]"), "{redacted}");
        assert!(redacted.contains("[REDACTED_PRIVATE_KEY]"), "{redacted}");
    }

    /// The file sink scrubs direct writes too, so calling it without going
    /// through `log_error` cannot bypass the sink-boundary redaction.
    #[test]
    fn the_file_sink_redacts_credentials_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("error.log");
        let sink = FileErrorLogSink::with_max_bytes(path.clone(), 4096);
        sink.log_error("request failed with Authorization: Bearer super-secret-token");
        sink.log_mcp_debug("server", "CLAUDE_CODE_OAUTH_TOKEN=another-secret; retrying");
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(!written.contains("super-secret-token"), "{written}");
        assert!(!written.contains("another-secret"), "{written}");
        assert!(written.contains("[REDACTED]"), "{written}");
        assert!(written.contains("retrying"), "{written}");
    }

    #[test]
    fn sinks_and_the_pre_sink_queue_receive_only_redacted_errors() {
        let _guard = fresh_state();
        // Queued before a sink exists: the attach replay must not carry raw
        // credentials either.
        let queued =
            "queued password=hunter2 AWS_SECRET_ACCESS_KEY=cloud-secret at C:\\Users\\alice\\repo";
        log_error(queued);
        let sink = Arc::new(RecordingSink::default());
        attach_error_log_sink(sink.clone());
        log_error("live Authorization: Bearer super-secret-token");
        log_mcp_error("server?token=server-secret", "refresh_token=another-secret");
        log_mcp_debug("server", "api_key=debug-secret");

        assert_eq!(
            in_memory_errors().first().map(|entry| entry.error.as_str()),
            Some(queued),
            "the /logs panel keeps the provider's exact text"
        );
        let delivered = {
            let mut all = sink.errors.lock().unwrap().clone();
            all.extend(sink.mcp.lock().unwrap().iter().cloned());
            all.join("\n")
        };
        for secret in [
            "hunter2",
            "cloud-secret",
            "alice",
            "super-secret-token",
            "server-secret",
            "another-secret",
            "debug-secret",
        ] {
            assert!(
                !delivered.contains(secret),
                "sink saw {secret:?}: {delivered}"
            );
        }
        assert!(delivered.contains("[REDACTED]"), "{delivered}");
        assert!(delivered.contains("[REDACTED_PATH]"), "{delivered}");
    }

    #[test]
    fn api_request_capture_redacts_credentials_prompts_and_file_contents() {
        let _guard = fresh_state();
        let _ = capture_api_request(
            r#"{"access_token":"token-value","messages":[{"role":"user","content":"private prompt"}],"system":[{"type":"text","text":"system prompt"}],"tools":[{"name":"Read","input":{"file_content":"file body"}}],"model":"m"}"#,
        );
        let captured = capture_api_request("{}").expect("the previous capture");
        assert!(!captured.contains("token-value"), "{captured}");
        assert!(captured.contains("[REDACTED]"), "{captured}");
        assert!(
            captured.contains("\"messages\":\"[REDACTED]\""),
            "{captured}"
        );
        assert!(!captured.contains("private prompt"), "{captured}");
        assert!(!captured.contains("system prompt"), "{captured}");
        assert!(!captured.contains("file body"), "{captured}");
        assert!(captured.contains("\"model\":\"m\""), "{captured}");
    }

    /// Logs render in terminals, so control bytes and home-directory account
    /// names must not survive even when no credential is present.
    #[test]
    fn log_text_strips_ansi_and_user_path_segments() {
        let input = "open \x1b]8;;https://evil.invalid\x07here\x1b]8;;\x07 C:\\Users\\alice\\repo /home/bob/project";
        let redacted = redact_for_log(input);
        assert!(!redacted.contains('\x1b'), "{redacted:?}");
        assert!(!redacted.contains("alice"), "{redacted}");
        assert!(!redacted.contains("bob"), "{redacted}");
        assert!(redacted.contains("[REDACTED_PATH]"), "{redacted}");
        assert!(redacted.contains("open here"), "{redacted}");
    }

    #[test]
    fn the_in_memory_ring_keeps_the_provider_message_raw_for_the_logs_panel() {
        let _guard = fresh_state();
        let raw =
            "failed in C:\\Users\\alice\\repo with Authorization: Bearer sk-ant-abcdefghijklmnop";
        log_error(raw);
        let entry = in_memory_errors().pop().unwrap();
        assert_eq!(
            entry.error, raw,
            "the UI must see the provider's exact text"
        );
    }

    #[test]
    fn api_request_capture_returns_the_previous_value() {
        let _guard = fresh_state();
        let _ = capture_api_request("one");
        assert_eq!(capture_api_request("two").as_deref(), Some("one"));
        assert_eq!(last_api_request().as_deref(), Some("two"));
    }

    fn recording_writes() -> (
        Arc<Mutex<Vec<String>>>,
        impl Fn(&str) -> io::Result<()> + Send + Sync + 'static,
    ) {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&writes);
        (writes, move |content: &str| {
            sink.lock().unwrap().push(content.to_owned());
            Ok(())
        })
    }

    #[test]
    fn buffered_writes_coalesce_into_one_flush() {
        let _guard = fresh_state();
        let (writes, write_fn) = recording_writes();
        let writer = BufferedWriter::new(write_fn);
        writer.write("one").unwrap();
        writer.write("two").unwrap();
        assert!(writes.lock().unwrap().is_empty());
        writer.flush().unwrap();
        assert_eq!(writes.lock().unwrap().as_slice(), ["onetwo"]);
        assert_eq!(writer.pending_len(), 0);

        writer.flush().unwrap();
        assert_eq!(writes.lock().unwrap().len(), 1, "an empty flush is a no-op");
    }

    #[test]
    fn immediate_mode_writes_each_chunk_without_buffering() {
        let _guard = fresh_state();
        let (writes, write_fn) = recording_writes();
        let writer = BufferedWriter::with_options(
            write_fn,
            BufferedWriterOptions {
                immediate_mode: true,
                ..Default::default()
            },
        );
        writer.write("one").unwrap();
        writer.write("two").unwrap();
        assert_eq!(writes.lock().unwrap().as_slice(), ["one", "two"]);
        writer.dispose().unwrap();
        assert_eq!(writes.lock().unwrap().len(), 2);
    }

    #[test]
    fn the_count_cap_flushes_a_batch_and_preserves_order() {
        let _guard = fresh_state();
        let (writes, write_fn) = recording_writes();
        let writer = BufferedWriter::with_options(
            write_fn,
            BufferedWriterOptions {
                max_buffer_size: 2,
                ..Default::default()
            },
        );
        writer.write("one").unwrap();
        assert!(writes.lock().unwrap().is_empty());
        writer.write("two").unwrap();
        assert_eq!(writes.lock().unwrap().as_slice(), ["onetwo"]);

        writer.write("three").unwrap();
        writer.flush().unwrap();
        assert_eq!(writes.lock().unwrap().as_slice(), ["onetwo", "three"]);
    }

    #[test]
    fn the_byte_cap_counts_utf16_code_units_like_js_string_length() {
        let _guard = fresh_state();
        let (writes, write_fn) = recording_writes();
        let writer = BufferedWriter::with_options(
            write_fn,
            BufferedWriterOptions {
                max_buffer_bytes: 2,
                ..Default::default()
            },
        );
        // "😀" is one `char` but two UTF-16 code units, so it trips the cap.
        writer.write("😀").unwrap();
        assert_eq!(writes.lock().unwrap().as_slice(), ["😀"]);
    }

    #[test]
    fn a_failed_flush_keeps_the_batch_for_a_retry() {
        let _guard = fresh_state();
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let writer = BufferedWriter::with_options(
            {
                let calls = Arc::clone(&calls);
                move |content: &str| {
                    calls.lock().unwrap().push(content.to_owned());
                    Err(io::Error::new(io::ErrorKind::Other, "disk full"))
                }
            },
            BufferedWriterOptions {
                max_buffer_size: 2,
                ..Default::default()
            },
        );
        writer.write("one").unwrap();
        let error = writer
            .write("two")
            .expect_err("the overflow flush must surface the sink error");
        assert_eq!(error.kind(), io::ErrorKind::Other);
        writer
            .flush()
            .expect_err("the retained batch is retried and fails again");
        assert_eq!(calls.lock().unwrap().as_slice(), ["onetwo", "onetwo"]);
    }

    #[test]
    fn dispose_flushes_the_last_batch() {
        let _guard = fresh_state();
        let (writes, write_fn) = recording_writes();
        let writer = BufferedWriter::new(write_fn);
        writer.write("tail").unwrap();
        writer.dispose().unwrap();
        assert_eq!(writes.lock().unwrap().as_slice(), ["tail"]);
    }

    #[test]
    fn flush_if_due_runs_the_legacy_timer_half() {
        let _guard = fresh_state();
        let (writes, write_fn) = recording_writes();
        let writer = BufferedWriter::with_options(
            write_fn,
            BufferedWriterOptions {
                flush_interval_ms: 0,
                ..Default::default()
            },
        );
        writer.write("due").unwrap();
        writer.flush_if_due().unwrap();
        assert_eq!(writes.lock().unwrap().as_slice(), ["due"]);
    }

    #[test]
    fn the_watermark_scopes_errors_to_the_current_turn() {
        let _guard = fresh_state();
        log_error("old");
        let watermark = error_log_watermark();
        log_error("new-1");
        log_error("new-2");
        assert_eq!(errors_since(watermark), ["new-1", "new-2"]);

        let second = error_log_watermark();
        log_error("new-3");
        assert_eq!(errors_since(second), ["new-3"]);
    }

    #[test]
    fn an_absent_watermark_yields_every_ring_entry() {
        let _guard = fresh_state();
        log_error("kept");
        let all: Vec<String> = in_memory_errors()
            .into_iter()
            .map(|entry| entry.error)
            .collect();
        assert_eq!(errors_since(ErrorLogWatermark::default()), all);
    }

    #[test]
    fn a_rotated_watermark_falls_back_to_every_ring_entry() {
        let _guard = fresh_state();
        for index in 0..MAX_IN_MEMORY_ERRORS {
            log_error(&format!("fill-{index}"));
        }
        let watermark = error_log_watermark();
        log_error("next");
        assert_eq!(
            errors_since(watermark),
            ["next"],
            "a watermark whose entry is still in the ring slices after it"
        );

        for index in 0..(MAX_IN_MEMORY_ERRORS + 4) {
            log_error(&format!("extra-{index}"));
        }
        let all = errors_since(watermark);
        assert_eq!(all.len(), MAX_IN_MEMORY_ERRORS);
        assert_eq!(all.first().unwrap(), "extra-4");
        assert_eq!(
            all.last().unwrap(),
            &format!("extra-{}", MAX_IN_MEMORY_ERRORS + 3)
        );
    }

    #[test]
    fn the_watermark_sequence_stays_out_of_the_serialized_entry() {
        let _guard = fresh_state();
        log_error("shape");
        let entry = in_memory_errors().pop().unwrap();
        let value = serde_json::to_value(&entry).unwrap();
        assert_eq!(
            value.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["error", "timestamp"]
        );
    }

    #[test]
    fn in_memory_error_timestamps_are_rfc3339() {
        let timestamp = now_iso();
        assert!(
            OffsetDateTime::parse(&timestamp, &time::format_description::well_known::Rfc3339)
                .is_ok(),
            "{timestamp}"
        );
    }

    fn with_diagnostics_file(run: impl FnOnce(&std::path::Path)) {
        let _serial = crate::diagnostics::diagnostics_env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("events.jsonl");
        let previous = std::env::var_os(crate::diagnostics::DIAGNOSTICS_FILE_ENV);
        // SAFETY: process-global mutation serialized by `diagnostics_env_lock`,
        // restored before this helper returns.
        unsafe { std::env::set_var(crate::diagnostics::DIAGNOSTICS_FILE_ENV, &path) };
        run(&path);
        match previous {
            Some(value) => unsafe {
                std::env::set_var(crate::diagnostics::DIAGNOSTICS_FILE_ENV, value)
            },
            None => unsafe { std::env::remove_var(crate::diagnostics::DIAGNOSTICS_FILE_ENV) },
        }
    }

    fn diagnostics_entries(path: &std::path::Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .expect("log file")
            .lines()
            .map(|line| serde_json::from_str(line).expect("one JSON object per line"))
            .collect()
    }

    #[test]
    fn diagnostics_timing_logs_started_completed_and_the_data_callback() {
        with_diagnostics_file(|path| {
            let result = with_diagnostics_timing_with(
                "load_plugin_hooks",
                || Ok::<_, &'static str>(7),
                |value| json!({"count": value}),
            );
            assert_eq!(result, Ok(7));

            let entries = diagnostics_entries(path);
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0]["level"], "info");
            assert_eq!(entries[0]["event"], "load_plugin_hooks_started");
            assert_eq!(entries[0]["data"], json!({}));
            assert_eq!(entries[1]["level"], "info");
            assert_eq!(entries[1]["event"], "load_plugin_hooks_completed");
            assert!(entries[1]["data"]["duration_ms"].is_u64());
            assert_eq!(entries[1]["data"]["count"], 7);
        });
    }

    #[test]
    fn diagnostics_timing_logs_failed_and_rethrows_the_error() {
        with_diagnostics_file(|path| {
            let result: Result<(), &str> = with_diagnostics_timing("git_status", || Err("boom"));
            assert_eq!(result, Err("boom"));

            let entries = diagnostics_entries(path);
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0]["event"], "git_status_started");
            assert_eq!(entries[1]["level"], "error");
            assert_eq!(entries[1]["event"], "git_status_failed");
            assert!(entries[1]["data"]["duration_ms"].is_u64());
            assert_eq!(
                entries[1]["data"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .collect::<Vec<_>>(),
                ["duration_ms"],
                "a failed run carries only the duration"
            );
        });
    }
}
