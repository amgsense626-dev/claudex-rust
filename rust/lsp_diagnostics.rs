//! Rust port of the LSP diagnostic pipeline from `src/services/lsp/`.
//!
//! This module covers the offline-testable, zero-owner `lsp` subsystem slice:
//! the `Diagnostic`/`DiagnosticFile` shape (`src/services/diagnosticTracking.ts`),
//! the whole pending/cross-turn diagnostic registry
//! (`src/services/lsp/LSPDiagnosticRegistry.ts`): the dedup key, batch +
//! cross-turn deduplication, severity-ordered volume limiting (max 10/file, 30
//! total), and the LRU delivered-tracking with insertion-order server-name
//! joining; and all of `src/services/lsp/passiveFeedback.ts` except the
//! transport: `mapLSPSeverity`, `formatDiagnosticsForAttachment`, the handler
//! registration decision ([`register_notification_handlers`]), and the
//! `textDocument/publishDiagnostics` trigger with its consecutive-failure streak
//! ([`PassiveDiagnosticsHandler`] over [`DiagnosticFailureSlot`]).
//!
//! # What is deliberately NOT here
//!
//! - Process/JSON-RPC transport (`LSPClient.ts`, `LSPServerInstance.ts`,
//!   `LSPServerManager.ts`, `manager.ts`, `config.ts`) lives in
//!   `tools/lsp_tool.rs`, not here: the registry below is the consumer of
//!   `publishDiagnostics` pushes that client feeds through
//!   [`format_diagnostics_for_attachment`]. Plugin config discovery is ported in
//!   `plugins.rs`. Keeping the pieces apart is what lets this module stay a
//!   pure, offline-testable state machine.
//! - `fileURLToPath` is not re-derived here. `format_diagnostics_for_attachment`
//!   takes the resolved path as a closure (`resolve_uri`) so this module stays
//!   platform-neutral; the Windows-measured conversion and its fallback are
//!   [`crate::tools::lsp_tool::resolve_diagnostic_uri`].
//!
//! # Parity note: dead branches not ported
//!
//! `LSPDiagnosticRegistry.ts` wraps `createDiagnosticKey` in per-diagnostic
//! `try/catch` because `jsonStringify` *could* throw. The real inputs —
//! `Diagnostic` values built by `formatDiagnosticsForAttachment` — are always
//! acyclic, plain data, so the key is total here and the catch path is
//! unreachable; it is omitted rather than faked. Likewise `PendingLSPDiagnostic`
//! carries a `timestamp` (`Date.now()`) and an `attachmentSent` flag; the
//! timestamp is recorded but no branch reads it (matching legacy), and
//! `attachmentSent` is folded into the "deliver-then-delete" transition below.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value;

/// Maximum diagnostics delivered per file in one batch (`MAX_DIAGNOSTICS_PER_FILE`).
pub const MAX_DIAGNOSTICS_PER_FILE: usize = 10;
/// Maximum diagnostics delivered across all files in one batch (`MAX_TOTAL_DIAGNOSTICS`).
pub const MAX_TOTAL_DIAGNOSTICS: usize = 30;
/// Cap on files tracked for cross-turn deduplication (`MAX_DELIVERED_FILES`).
pub const MAX_DELIVERED_FILES: usize = 500;

/// `MAX_DIAGNOSTICS_SUMMARY_CHARS` (`diagnosticTracking.ts:12`) — the cap on the
/// rendered summary, measured in **JS `String.prototype.length`, i.e. UTF-16
/// code units**, not chars and not bytes.
pub const MAX_DIAGNOSTICS_SUMMARY_CHARS: usize = 4000;

/// `truncationMarker` (`diagnosticTracking.ts:353`), verbatim: one U+2026
/// HORIZONTAL ELLIPSIS followed by `[truncated]`. 12 UTF-16 units.
pub const DIAGNOSTICS_TRUNCATION_MARKER: &str = "\u{2026}[truncated]";

/// Claude diagnostic severity, mirroring the union in `diagnosticTracking.ts`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, serde::Serialize, serde::Deserialize)]
pub enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

impl Severity {
    /// The string the legacy code uses for this severity.
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "Error",
            Severity::Warning => "Warning",
            Severity::Info => "Info",
            Severity::Hint => "Hint",
        }
    }

    /// `mapLSPSeverity` (`passiveFeedback.ts`): 1→Error, 2→Warning, 3→Info,
    /// 4→Hint, anything else (incl. `None`)→Error.
    pub fn from_lsp(lsp_severity: Option<i64>) -> Self {
        match lsp_severity {
            Some(1) => Severity::Error,
            Some(2) => Severity::Warning,
            Some(3) => Severity::Info,
            Some(4) => Severity::Hint,
            _ => Severity::Error,
        }
    }

    /// Sort rank from `severityToNumber` (`LSPDiagnosticRegistry.ts`):
    /// Error=1 < Warning=2 < Info=3 < Hint=4. That helper's `default` (unmapped
    /// string) returns 4, but every `Diagnostic.severity` is one of the four, so
    /// the default branch is unreachable from real data.
    fn sort_rank(self) -> i64 {
        match self {
            Severity::Error => 1,
            Severity::Warning => 2,
            Severity::Info => 3,
            Severity::Hint => 4,
        }
    }
}

/// A zero-based document position, mirroring LSP `Position`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Position {
    pub line: i64,
    pub character: i64,
}

/// A `[start, end)` range, mirroring LSP `Range`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

/// A single diagnostic, mirroring the `Diagnostic` interface. `severity` is
/// required (as in the interface) because `formatDiagnosticsForAttachment`
/// always fills it.
///
/// Serde shape is legacy's `Diagnostic` as `JSON.stringify` writes it: the four
/// required keys plus the two optional ones, which JS drops when they are
/// `undefined` — hence `skip_serializing_if`. `severity` serializes as the
/// capitalised variant name, which is exactly the `'Error' | 'Warning' | 'Info' |
/// 'Hint'` union `getSeveritySymbol` keys on.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Diagnostic {
    pub message: String,
    pub severity: Severity,
    pub range: Range,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// A file plus its diagnostics, mirroring `DiagnosticFile`.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct DiagnosticFile {
    pub uri: String,
    pub diagnostics: Vec<Diagnostic>,
}

// ---------------------------------------------------------------------------
// `DiagnosticTrackingService.formatDiagnosticsSummary` — diagnosticTracking.ts:352-379
// ---------------------------------------------------------------------------

/// `getSeveritySymbol` (`diagnosticTracking.ts:386-396`): the `figures` glyph for
/// a severity.
///
/// **The symbols are unconditional main-variant.** `figures` chooses between
/// `mainSymbols` and `fallbackSymbols` via `is-unicode-supported`, and four of
/// these five are in its *special* block, so on a terminal that predicate rejects
/// legacy renders `×`, `‼`, `i`, `✶` instead (`●` is in `common` and is identical
/// either way). This port does not switch on it, for two reasons:
///
/// 1. `rust/output_styles.rs` is the only place that predicate is ported
///    (`unicode_supported`, `:142-159`) and it is private to that module. This
///    lane's write set does not include it, and a second copy is exactly what the
///    handoff forbids.
/// 2. The convention this port already set is unconditional main glyphs:
///    `rust/commands.rs:7247-7249` spells `SANDBOX_ICON_TICK` as `\u{2714}` — the
///    main `✔`, not the fallback `√` — and cites the same `figures` package.
///
/// The cost is bounded and stated: on a non-Unicode Windows console the model sees
/// the main glyph where legacy would have sent the fallback. The text this feeds
/// is a prompt fragment for the model, not console output, so terminal glyph
/// support is not what it has to satisfy.
pub fn severity_symbol(severity: Severity) -> &'static str {
    match severity {
        // `figures.cross` — U+2718.
        Severity::Error => "\u{2718}",
        // `figures.warning` — U+26A0 (no variation selector; `figures` ships the
        // bare code point and the probe measured exactly one char).
        Severity::Warning => "\u{26a0}",
        // `figures.info` — U+2139.
        Severity::Info => "\u{2139}",
        // `figures.star` — U+2605.
        Severity::Hint => "\u{2605}",
    }
    // `getSeveritySymbol`'s `|| figures.bullet` fallback (`●`, U+25CF) is
    // unreachable here and is deliberately not modelled: legacy keys the lookup
    // on the severity STRING, so an unrecognised string falls through to the
    // bullet. [`Severity`] is a four-variant enum, so no value can miss the
    // table. A `_ => "●"` arm would be dead code pretending to be a port.
}

/// `file.uri.split('/').pop() || file.uri` (`diagnosticTracking.ts:355`).
///
/// JS truthiness of the popped segment is the second half: a URI ending in `/`
/// (or a bare `/`) pops an empty string, which is falsy, so legacy falls back to
/// the WHOLE uri as the display name. Measured, not assumed: the probe rendered
/// `"a/b/:\n  ℹ [Line 1:1] x"` for `uri: 'a/b/'`. `str::rsplit('/').next()`
/// always yields at least one item, matching `split`'s trailing-empty-segment
/// behaviour.
fn diagnostic_display_name(uri: &str) -> &str {
    let last = uri.rsplit('/').next().unwrap_or(uri);
    if last.is_empty() { uri } else { last }
}

/// The longest prefix of `text` that is at most `max_units` UTF-16 code units.
///
/// `String.prototype.slice` counts and cuts UTF-16 code units, so a cut can land
/// between the halves of a surrogate pair and leave JS holding a lone surrogate
/// (the probe confirmed exactly one such case for an emoji message). Rust's
/// `String` cannot represent that, so this walks char boundaries and stops
/// *before* a character that would overshoot. The only divergence is therefore
/// that pathological split, where the port is one char shorter instead of
/// emitting invalid UTF-8.
fn utf16_prefix(text: &str, max_units: usize) -> &str {
    let mut units = 0usize;
    for (offset, character) in text.char_indices() {
        let width = character.len_utf16();
        if units + width > max_units {
            return &text[..offset];
        }
        units += width;
    }
    text
}

/// `DiagnosticTrackingService.formatDiagnosticsSummary`
/// (`src/services/diagnosticTracking.ts:352-379`).
///
/// Per file: `filename:` then one line per diagnostic, the file block joining
/// with `\n`. Per diagnostic:
/// `  {symbol} [Line {start.line+1}:{start.character+1}] {message}[ {code}][ ({source})]`
/// — `code` and `source` are emitted only when **truthy**, so an empty string is
/// omitted while the string `"0"` is not. Files join with `\n\n`.
///
/// Truncation is the part a straightforward port gets wrong. Legacy tests
/// `result.length` — UTF-16 units — against the cap and then returns
/// `result.slice(0, CAP - marker.length) + marker`, so the total is **exactly**
/// 4000 units whenever truncation fires, not 4000 + the marker. Measured at the
/// boundary: a single message of 3979 `m`s renders exactly 4000 units with no
/// marker; 3980 `m`s renders 4000 units ending in `…[truncated]`.
///
/// An empty `files` list renders `""` (legacy's `[].join`).
pub fn format_diagnostics_summary(files: &[DiagnosticFile]) -> String {
    let rendered = files
        .iter()
        .map(|file| {
            let diagnostics = file
                .diagnostics
                .iter()
                .map(|diagnostic| {
                    let symbol = severity_symbol(diagnostic.severity);
                    let line = diagnostic.range.start.line + 1;
                    let character = diagnostic.range.start.character + 1;
                    let mut line_text = format!(
                        "  {symbol} [Line {line}:{character}] {}",
                        diagnostic.message
                    );
                    // `d.code ?` / `d.source ?` — JS truthiness, so `Some("")` is
                    // omitted just like `None`.
                    if let Some(code) = diagnostic.code.as_deref()
                        && !code.is_empty()
                    {
                        line_text.push_str(&format!(" [{code}]"));
                    }
                    if let Some(source) = diagnostic.source.as_deref()
                        && !source.is_empty()
                    {
                        line_text.push_str(&format!(" ({source})"));
                    }
                    line_text
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("{}:\n{diagnostics}", diagnostic_display_name(&file.uri))
        })
        .collect::<Vec<_>>()
        .join("\n\n");

    // JS `String.length` is UTF-16 code units, not bytes and not chars.
    if rendered.encode_utf16().count() > MAX_DIAGNOSTICS_SUMMARY_CHARS {
        let budget =
            MAX_DIAGNOSTICS_SUMMARY_CHARS - DIAGNOSTICS_TRUNCATION_MARKER.encode_utf16().count();
        let mut truncated = utf16_prefix(&rendered, budget).to_owned();
        truncated.push_str(DIAGNOSTICS_TRUNCATION_MARKER);
        return truncated;
    }
    rendered
}

/// Serialize a string exactly as `JSON.stringify` would for this field
/// (delegates to `serde_json`'s `Value::String` escaping).
fn json_str(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

/// `range` → its `JSON.stringify` form, preserving the field order
/// `{start:{line,character},end:{line,character}}`. (Bare `serde_json` map
/// serialization would sort the keys; `JSON.stringify` keeps insertion order, so
/// this builds the string by hand for byte parity.)
fn range_json(r: Range) -> String {
    format!(
        "{{\"start\":{{\"line\":{},\"character\":{}}},\"end\":{{\"line\":{},\"character\":{}}}}}",
        r.start.line, r.start.character, r.end.line, r.end.character
    )
}

/// `createDiagnosticKey` (`LSPDiagnosticRegistry.ts`): the `JSON.stringify` of
/// `{message, severity, range, source: source || null, code: code || null}`. The
/// `|| null` collapses empty-string / missing `source`/`code` to `null`; because
/// `severity` is always present on a `Diagnostic` (see note above), that key is
/// always emitted — the legacy "omit undefined severity" case cannot occur via
/// real callers.
///
/// The result is byte-identical to `jsonStringify(diag)` for the same input, so
/// the same diagnostic always yields the same key and two distinct diagnostics
/// yield distinct keys.
pub fn create_diagnostic_key(diag: &Diagnostic) -> String {
    let source = match diag.source.as_deref() {
        Some(s) if !s.is_empty() => json_str(s),
        _ => "null".to_string(),
    };
    let code = match diag.code.as_deref() {
        Some(s) if !s.is_empty() => json_str(s),
        _ => "null".to_string(),
    };
    format!(
        "{{\"message\":{},\"severity\":\"{}\",\"range\":{},\"source\":{},\"code\":{}}}",
        json_str(&diag.message),
        diag.severity.as_str(),
        range_json(diag.range),
        source,
        code
    )
}

/// A raw `textDocument/publishDiagnostics` diagnostic, before the LSP→Claude
/// severity/code mapping. Field types mirror the JS handler's inline param
/// shape (`severity` and `code` are `unknown`/optional, `code` numeric-or-text).
#[derive(Clone, PartialEq, Debug)]
pub struct RawDiagnostic {
    pub message: String,
    /// Numeric LSP severity (`1..4`), `None` if absent — `mapLSPSeverity` then
    /// defaults to `Error`.
    pub severity: Option<i64>,
    pub range: Range,
    pub source: Option<String>,
    /// LSP `code` is `string | number | undefined`. `None` here means
    /// "undefined or null" — `format_diagnostics_for_attachment` maps that to a
    /// missing code; `Some` is rendered with `String(code)` semantics.
    pub code: Option<RawCode>,
}

/// The LSP `code` value, kept as number-or-string to reproduce `String()` and
/// the `!== undefined && !== null` presence check before it.
#[derive(Clone, Debug, PartialEq)]
pub enum RawCode {
    Num(i64),
    Text(String),
}

impl RawCode {
    /// `String(diag.code)` as the spec applies it after the presence guard.
    fn to_display_string(&self) -> String {
        match self {
            RawCode::Num(n) => n.to_string(),
            RawCode::Text(s) => s.clone(),
        }
    }
}

/// Params of a `textDocument/publishDiagnostics` notification. `uri` is the
/// unresolved LSP URI.
#[derive(Clone, PartialEq, Debug)]
pub struct PublishDiagnosticsParams {
    pub uri: String,
    pub diagnostics: Vec<RawDiagnostic>,
}

/// A single delivered result — mirrors the one-element array legacy returns from
/// `checkForLSPDiagnostics` (or the empty array when nothing is delivered).
#[derive(Clone, PartialEq, Debug)]
pub struct DeliveryResult {
    pub server_name: String,
    pub files: Vec<DiagnosticFile>,
}

/// `formatDiagnosticsForAttachment` (`passiveFeedback.ts`). Maps each raw LSP
/// diagnostic into the Claude shape: severity via [`Severity::from_lsp`], range
/// copied verbatim, `source` passed through, and `code` stringified only when
/// present.
///
/// `resolve_uri` supplies the URI→path step: legacy calls `fileURLToPath` when
/// the URI starts with `file://` and falls back to the raw URI on any throw
/// (graceful, since servers may send malformed URIs). That conversion is
/// platform-specific and not verifiable for every OS here, so it is injected.
/// The `uri` in the result is whatever `resolve_uri` returns for the input URI.
pub fn format_diagnostics_for_attachment<F>(
    params: &PublishDiagnosticsParams,
    resolve_uri: F,
) -> Vec<DiagnosticFile>
where
    F: FnOnce(&str) -> String,
{
    let uri = resolve_uri(&params.uri);
    let diagnostics = params
        .diagnostics
        .iter()
        .map(|diag| Diagnostic {
            message: diag.message.clone(),
            severity: Severity::from_lsp(diag.severity),
            range: diag.range,
            source: diag.source.clone(),
            code: diag.code.as_ref().map(|c| c.to_display_string()),
        })
        .collect();
    vec![DiagnosticFile { uri, diagnostics }]
}

/// One stored pending registration (`PendingLSPDiagnostic`). `attachment_sent`
/// from the spec is folded into the deliver-then-delete transition in
/// [`LspDiagnosticRegistry::check_for_diagnostics`], so it is not kept as a field.
struct Pending {
    server_name: String,
    files: Vec<DiagnosticFile>,
    /// Legacy stores `Date.now()` here and no branch reads it. Kept for
    /// parity/debuggability; the workspace treats warnings as noise, not gates.
    #[allow(dead_code)]
    timestamp_ms: u64,
}

/// Bounded set of "already delivered" diagnostic keys per file URI, refreshed on
/// read/write and evicting the least-recently-used URI once it exceeds `max`
/// files. Mirrors the `LRUCache<string, Set<string>>({ max })` used by the spec.
struct DeliveredLru {
    map: HashMap<String, (u64, HashSet<String>)>,
    clock: u64,
    max: usize,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl DeliveredLru {
    fn new(max: usize) -> Self {
        DeliveredLru {
            map: HashMap::new(),
            clock: 0,
            max,
        }
    }

    fn touch(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Read membership for `key` under `uri`. Mirrors the spec's `get(uri)`
    /// only (never `has`-without-`get`): touching recency on a hit.
    fn contains(&mut self, uri: &str, key: &str) -> bool {
        let stamp = self.touch();
        match self.map.get_mut(uri) {
            Some((entry_stamp, set)) => {
                *entry_stamp = stamp;
                set.contains(key)
            }
            None => false,
        }
    }

    /// Ensure the URI entry exists (`set(uri, new Set())` when absent) and add a
    /// key, evicting the LRU URI if the file count exceeds `max`.
    fn add(&mut self, uri: &str, key: String) {
        if !self.map.contains_key(uri) {
            self.evict_if_full();
            let stamp = self.touch();
            self.map.insert(uri.to_string(), (stamp, HashSet::new()));
        }
        let stamp = self.touch();
        let entry = self.map.get_mut(uri).expect("entry just ensured");
        entry.0 = stamp;
        entry.1.insert(key);
    }

    fn evict_if_full(&mut self) {
        if self.map.len() < self.max {
            return;
        }
        // Evict the single least-recently-used entry. `max` is small (500) and
        // this runs only at capacity, so a linear scan is fine.
        let lru = self
            .map
            .iter()
            .min_by_key(|(_, (stamp, _))| *stamp)
            .map(|(uri, _)| uri.clone());
        if let Some(uri) = lru {
            self.map.remove(&uri);
        }
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn remove(&mut self, uri: &str) -> bool {
        self.map.remove(uri).is_some()
    }

    fn clear(&mut self) {
        self.map.clear();
    }
}

/// The pending/cross-turn diagnostic registry. All methods take `&mut self`,
/// replacing the module-global `Map` + `LRUCache` the spec uses (there is no
/// shared global state in Rust — the owner holds one instance).
pub struct LspDiagnosticRegistry {
    /// Insertion-ordered pending registrations; the `u64` id is an opaque
    /// uniqueness token (legacy uses `randomUUID`; the id's only role here is to
    /// key the map and it never leaks, so a monotonic counter is equivalent).
    pending: Vec<(u64, Pending)>,
    next_id: u64,
    delivered: DeliveredLru,
    clock: fn() -> u64,
}

impl Default for LspDiagnosticRegistry {
    fn default() -> Self {
        LspDiagnosticRegistry::new()
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl LspDiagnosticRegistry {
    /// Registry with the production limits (`MAX_DELIVERED_FILES` LRU cap) and a
    /// real wall-clock timestamp source.
    pub fn new() -> Self {
        LspDiagnosticRegistry {
            pending: Vec::new(),
            next_id: 0,
            delivered: DeliveredLru::new(MAX_DELIVERED_FILES),
            clock: || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0)
            },
        }
    }

    /// Test seam: override the delivered-tracking LRU capacity so eviction is
    /// exercisable without 500 files.
    #[cfg(test)]
    fn with_delivered_cap(max_delivered: usize) -> Self {
        let mut r = Self::new();
        r.delivered = DeliveredLru::new(max_delivered);
        r
    }

    /// `registerPendingLSPDiagnostic({ serverName, files })`.
    pub fn register_pending(&mut self, server_name: &str, files: Vec<DiagnosticFile>) {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.push((
            id,
            Pending {
                server_name: server_name.to_string(),
                files,
                timestamp_ms: (self.clock)(),
            },
        ));
    }

    /// `getPendingLSPDiagnosticCount()`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// `clearAllLSPDiagnostics()` — clears pending only, leaves cross-turn
    /// delivered tracking intact.
    pub fn clear_all_pending(&mut self) {
        self.pending.clear();
    }

    /// `resetAllLSPDiagnosticState()` — clears pending *and* delivered.
    pub fn reset_all_state(&mut self) {
        self.pending.clear();
        self.delivered.clear();
    }

    /// `clearDeliveredDiagnosticsForFile(fileUri)` — so a re-edited file's
    /// diagnostics can be delivered again even if they match earlier ones.
    pub fn clear_delivered_for_file(&mut self, file_uri: &str) -> bool {
        self.delivered.remove(file_uri)
    }

    /// `checkForLSPDiagnostics()`. Collects all unsent pending files (in
    /// insertion order), deduplicates within-batch and against the cross-turn
    /// delivered set, applies severity-ordered volume limiting, records the
    /// survivors as delivered, removes them from pending, and returns a
    /// single-element result joining the distinct server names — or the empty
    /// vector when there is nothing to deliver.
    pub fn check_for_diagnostics(&mut self) -> Vec<DeliveryResult> {
        // Collect every unsent pending entry. In this port all entries in
        // `pending` are, by construction, not yet sent (`attachment_sent` was
        // folded into a deliver-then-delete transition), so a non-empty batch
        // always drains the whole map — matching the spec, which marks every
        // collected entry sent and then deletes all sent entries.
        let mut all_files: Vec<DiagnosticFile> = Vec::new();
        let mut server_names: Vec<String> = Vec::new();
        for (_id, p) in self.pending.iter() {
            all_files.extend(p.files.iter().cloned());
            if !server_names.contains(&p.server_name) {
                server_names.push(p.server_name.clone());
            }
        }

        if all_files.is_empty() {
            // Spec returns [] here WITHOUT deleting pending (entries may exist
            // with zero files). Preserved faithfully.
            return Vec::new();
        }

        let mut deduped = self.dedup_diagnostic_files(&all_files);

        // Drain the delivered entries from pending (all of them, per the note
        // above), so the next call starts fresh.
        self.pending.clear();

        // Volume limiting: sort each file's diagnostics by severity (stable, as
        // V8's Array#sort is), then cap per file and across the batch in order.
        let mut total = 0usize;
        let mut truncated = 0usize;
        for file in deduped.iter_mut() {
            file.diagnostics.sort_by_key(|d| d.severity.sort_rank()); // stable: preserves relative order of equal ranks
            if file.diagnostics.len() > MAX_DIAGNOSTICS_PER_FILE {
                truncated += file.diagnostics.len() - MAX_DIAGNOSTICS_PER_FILE;
                file.diagnostics.truncate(MAX_DIAGNOSTICS_PER_FILE);
            }
            let remaining = MAX_TOTAL_DIAGNOSTICS.saturating_sub(total);
            if file.diagnostics.len() > remaining {
                truncated += file.diagnostics.len() - remaining;
                file.diagnostics.truncate(remaining);
            }
            total += file.diagnostics.len();
        }
        deduped.retain(|f| !f.diagnostics.is_empty());
        let _ = truncated; // legacy only logs this count

        // Record survivors as delivered (cross-turn dedup), over the *limited*
        // set: diagnostics truncated away are not recorded, so they may be
        // offered again next turn.
        for file in deduped.iter() {
            let keys: Vec<String> = file.diagnostics.iter().map(create_diagnostic_key).collect();
            for k in keys {
                self.delivered.add(&file.uri, k);
            }
        }

        let final_count: usize = deduped.iter().map(|f| f.diagnostics.len()).sum();
        if final_count == 0 {
            return Vec::new();
        }

        vec![DeliveryResult {
            server_name: server_names.join(", "),
            files: deduped,
        }]
    }

    /// `deduplicateDiagnosticFiles`. Groups by URI preserving first-seen URI
    /// order; within a URI, drops any diagnostic already seen in this batch OR
    /// already delivered in a previous turn; drops files left empty.
    fn dedup_diagnostic_files(&mut self, all_files: &[DiagnosticFile]) -> Vec<DiagnosticFile> {
        let mut order: Vec<String> = Vec::new();
        let mut result_map: HashMap<String, DiagnosticFile> = HashMap::new();
        let mut seen: HashMap<String, HashSet<String>> = HashMap::new();

        for file in all_files {
            if !result_map.contains_key(&file.uri) {
                order.push(file.uri.clone());
                result_map.insert(
                    file.uri.clone(),
                    DiagnosticFile {
                        uri: file.uri.clone(),
                        diagnostics: Vec::new(),
                    },
                );
                seen.insert(file.uri.clone(), HashSet::new());
            }
            let seen_here = seen.get_mut(&file.uri).expect("seen initialized above");
            let dest = result_map
                .get_mut(&file.uri)
                .expect("result initialized above");
            for diag in &file.diagnostics {
                let key = create_diagnostic_key(diag);
                if seen_here.contains(&key) {
                    continue;
                }
                if self.delivered.contains(&file.uri, &key) {
                    continue;
                }
                seen_here.insert(key);
                dest.diagnostics.push(diag.clone());
            }
        }

        order
            .into_iter()
            .filter_map(|uri| result_map.remove(&uri))
            .filter(|f| !f.diagnostics.is_empty())
            .collect()
    }
}

// ---------------------------------------------------------------------------
// `passiveFeedback.ts` — registration layer and notification trigger
// ---------------------------------------------------------------------------
//
// `format_diagnostics_for_attachment` and `mapLSPSeverity` sit above with the
// registry because they are pure shape mapping. What follows is the other half
// of `passiveFeedback.ts`: which servers get a diagnostics handler at all, and
// what one `textDocument/publishDiagnostics` push does to the registry and to
// that server's consecutive-failure counter.
//
// Deliberately NOT here (external, or owned by another module):
//
// * `manager.getAllServers()` and `serverInstance.onNotification(...)` — the
//   manager's server table and the transport. [`register_notification_handlers`]
//   takes the single fact the legacy loop branches on as a
//   [`NotificationCapability`] descriptor, so the decision, its per-server error
//   strings and its aggregate log line are testable without a live LSP server.
//   The wiring lives in `tools/lsp_tool.rs`: `LspServerPool::new` runs the pass
//   once the server table is final, `LspServerPool::set_diagnostics_sink`
//   reruns it when a registry appears later, and each started client hands
//   pushes to its [`PassiveDiagnosticsHandler`] (`LspClient::accept_diagnostics`).
// * `logError` / `logForDebugging` — the port returns the exact strings legacy
//   writes ([`HandlerRegistration::aggregate_error`],
//   [`HandlerRegistration::summary`], [`NotificationOutcome::Failed`]'s
//   `warning`, [`NotificationOutcome::registered_log_line`]) and leaves
//   emitting them to the caller.

/// Failures in a row before the handler warns (`passiveFeedback.ts:240`,
/// `failures.count >= 3`).
pub const DIAGNOSTIC_FAILURE_WARNING_THRESHOLD: u32 = 3;

/// `'Server instance is null/undefined'` — the `!serverInstance` arm of the
/// error ternary (`passiveFeedback.ts:146-147`).
pub const REGISTRATION_ERROR_MISSING_INSTANCE: &str = "Server instance is null/undefined";

/// `'Server instance has no onNotification method'` — the other arm of the same
/// ternary (`passiveFeedback.ts:146-148`).
pub const REGISTRATION_ERROR_NO_ON_NOTIFICATION: &str =
    "Server instance has no onNotification method";

/// One failed registration, mirroring
/// `HandlerRegistrationResult['registrationErrors'][number]`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RegistrationError {
    pub server_name: String,
    pub error: String,
}

/// `HandlerRegistrationResult` minus `diagnosticFailures`.
///
/// The failure map is not a field here either: each server's streak is one
/// shared [`DiagnosticFailureSlot`] owned by its `LspServerInstance` in
/// `tools/lsp_tool.rs` and injected into every [`PassiveDiagnosticsHandler`] for
/// that server, so the count is already reachable from the instance and does not
/// need to be threaded back out of this result. Legacy's only caller of
/// `registerLSPNotificationHandlers` ignores the return value entirely
/// (`manager.ts:190`) — it exists for monitoring and tests there too.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct HandlerRegistration {
    /// `totalServers` — every configured server, registered or not.
    pub total_servers: usize,
    /// `successCount` — servers that got a handler.
    pub success_count: usize,
    /// `registrationErrors` — in server order, as legacy pushes them.
    pub registration_errors: Vec<RegistrationError>,
}

impl HandlerRegistration {
    /// `registrationErrors.map(e => \`${e.serverName} (${e.error})\`).join(', ')`.
    pub fn failed_servers(&self) -> String {
        self.registration_errors
            .iter()
            .map(|failure| format!("{} ({})", failure.server_name, failure.error))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The `logError` legacy raises for a partial registration
    /// (`passiveFeedback.ts:305-309`) — `None` when every server registered.
    pub fn aggregate_error(&self) -> Option<String> {
        if self.registration_errors.is_empty() {
            return None;
        }
        Some(format!(
            "Failed to register diagnostics for {} LSP server(s): {}",
            self.registration_errors.len(),
            self.failed_servers()
        ))
    }

    /// The `logForDebugging` line for this pass (`passiveFeedback.ts:310-319`).
    /// The two branches are not interchangeable: a partial registration names
    /// the failed servers and says their diagnostics will not be delivered.
    pub fn summary(&self) -> String {
        if self.registration_errors.is_empty() {
            format!(
                "LSP notification handlers registered successfully for all {} server(s)",
                self.total_servers
            )
        } else {
            format!(
                "LSP notification handler registration: {}/{} succeeded. Failed servers: {}. \
                 Diagnostics from failed servers will not be delivered.",
                self.success_count,
                self.total_servers,
                self.failed_servers()
            )
        }
    }
}

/// The one fact `registerLSPNotificationHandlers` branches on per server: what
/// the manager handed it, and whether that object exposes `onNotification`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotificationCapability {
    /// `typeof serverInstance.onNotification === 'function'`.
    OnNotification,
    /// The instance exists but has no `onNotification` method.
    NoOnNotificationMethod,
    /// `!serverInstance` — the JS `null`/`undefined` entry.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    MissingInstance,
}

/// `registerLSPNotificationHandlers` (`passiveFeedback.ts:125-328`) with the
/// transport lifted out. Every server exposing `onNotification` counts as a
/// success; the other two shapes become one `registrationErrors` entry each,
/// with legacy's exact wording. A failure is per-server — the loop never
/// aborts, which is why one broken server cannot take the rest down.
pub fn register_notification_handlers(
    servers: &[(&str, NotificationCapability)],
) -> HandlerRegistration {
    let mut registration_errors = Vec::new();
    let mut success_count = 0;
    for (server_name, capability) in servers {
        match capability {
            NotificationCapability::OnNotification => success_count += 1,
            NotificationCapability::MissingInstance => {
                registration_errors.push(RegistrationError {
                    server_name: (*server_name).to_string(),
                    error: REGISTRATION_ERROR_MISSING_INSTANCE.to_string(),
                })
            }
            NotificationCapability::NoOnNotificationMethod => {
                registration_errors.push(RegistrationError {
                    server_name: (*server_name).to_string(),
                    error: REGISTRATION_ERROR_NO_ON_NOTIFICATION.to_string(),
                })
            }
        }
    }
    HandlerRegistration {
        total_servers: servers.len(),
        success_count,
        registration_errors,
    }
}

/// `diagnosticFailures: Map<string, { count, lastError }>` for ONE server —
/// consecutive failures since the last successful registration.
///
/// Legacy warns on every failure once the count reaches three, not once at the
/// third, so [`DiagnosticFailureTracker::warning_message`] keeps answering while
/// the streak continues.
#[derive(Clone, Debug, Default)]
pub struct DiagnosticFailureTracker {
    count: u32,
    last_error: String,
}

impl DiagnosticFailureTracker {
    /// Failures in the current streak (`failures.count`).
    #[allow(dead_code)] // tests inspect the streak; `is_warning` reads the field
    pub fn count(&self) -> u32 {
        self.count
    }

    /// The most recent message (`failures.lastError`); empty before any failure.
    #[allow(dead_code)] // tests inspect the streak; `warning_message` formats the field
    pub fn last_error(&self) -> &str {
        &self.last_error
    }

    /// Record one failure. The streak only grows; a failure never clears it.
    pub fn record_failure(&mut self, error: impl Into<String>) {
        self.count += 1;
        self.last_error = error.into();
    }

    /// `diagnosticFailures.delete(serverName)` on a successful registration:
    /// the streak is consecutive, so a single success clears it.
    pub fn record_success(&mut self) {
        self.count = 0;
        self.last_error.clear();
    }

    /// Whether the streak is long enough to warn.
    pub fn is_warning(&self) -> bool {
        self.count >= DIAGNOSTIC_FAILURE_WARNING_THRESHOLD
    }

    /// `passiveFeedback.ts:242-246`, verbatim. `Some` from the third
    /// consecutive failure on, and again on every later one: legacy re-runs the
    /// `count >= 3` branch per failure instead of warning once.
    pub fn warning_message(&self, server_name: &str) -> Option<String> {
        self.is_warning().then(|| {
            format!(
                "WARNING: LSP diagnostic handler for {server_name} has failed {count} times \
                 consecutively. Last error: {error}. This may indicate a problem with the LSP \
                 server or diagnostic processing. Check logs for details.",
                count = self.count,
                error = self.last_error
            )
        })
    }
}

/// One server's [`DiagnosticFailureTracker`], shared by the instance that owns
/// the server and every [`PassiveDiagnosticsHandler`] that reads a push for it.
///
/// Legacy creates the map once inside `registerLSPNotificationHandlers`
/// (`passiveFeedback.ts:136-138`) and every handler closure reads and writes
/// that one entry, so a `restart()` resumes the streak instead of starting over.
/// This port keeps the same shape as a single slot per server: `tools/lsp_tool.rs`
/// stores it on `LspServerInstance` and hands it to the client it starts, which
/// gives it to the handler — so one push updates exactly one counter.
pub type DiagnosticFailureSlot = Arc<Mutex<DiagnosticFailureTracker>>;

/// A fresh, empty streak slot: the map entry legacy creates on the first failure
/// (`diagnosticFailures.get(serverName) || { count: 0, lastError: '' }`).
pub fn new_diagnostic_failure_slot() -> DiagnosticFailureSlot {
    Arc::new(Mutex::new(DiagnosticFailureTracker::default()))
}

/// What a `publishDiagnostics` push turns into, decided before any state moves.
#[derive(Clone, PartialEq, Debug)]
pub enum PublishDisposition {
    /// Not an object, or missing `uri`/`diagnostics` — the
    /// `:169-183` guard. Dropped WITHOUT touching the failure counter.
    InvalidParams,
    /// Both keys present but not usable. Legacy throws somewhere in the handler
    /// body here (`params.uri.startsWith` or `params.diagnostics.map`), and the
    /// outer catch counts it as a consecutive failure.
    Malformed(String),
    /// Zero diagnostics — `:194-205` drops it before registration, so the
    /// counter is untouched and nothing is queued.
    Empty,
    /// `:191-213` — formatted and registered.
    Deliverable(PublishDiagnosticsParams),
}

/// Integrally numbered, as JS compares `severity` against `1..4` by value:
/// `1.0` is `1`, and `1.5` matches no case (severity defaults to `Error`).
fn integral_number(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.is_finite()).then_some(number as i64)
}

fn decode_position(side: &Value) -> Option<Position> {
    Some(Position {
        line: integral_number(side.get("line")?)?,
        character: integral_number(side.get("character")?)?,
    })
}

/// The `in`-guard plus the LSP→Claude shape mapping, with legacy's failure
/// points preserved as [`PublishDisposition::Malformed`].
///
/// `'uri' in params` is a KEY test, not a type test: a present-but-null `uri`
/// passes the guard and then fails the field mapping, which is exactly the
/// legacy split between "dropped" and "counted".
fn decode_publish_diagnostics(params: &Value) -> PublishDisposition {
    let Some(object) = params.as_object() else {
        return PublishDisposition::InvalidParams;
    };
    if !object.contains_key("uri") || !object.contains_key("diagnostics") {
        return PublishDisposition::InvalidParams;
    }
    let Some(uri) = object.get("uri").and_then(Value::as_str) else {
        // A non-string uri only survives legacy as a passthrough value; it
        // cannot be a `DiagnosticFile.uri` here, so it is a malformed push.
        return PublishDisposition::Malformed(
            "publishDiagnostics params carry a non-string uri".to_string(),
        );
    };
    let Some(items) = object.get("diagnostics").and_then(Value::as_array) else {
        return PublishDisposition::Malformed(
            "publishDiagnostics params carry a non-array diagnostics field".to_string(),
        );
    };

    let mut diagnostics = Vec::with_capacity(items.len());
    for item in items {
        let Some(range) = item.get("range") else {
            return PublishDisposition::Malformed(
                "publishDiagnostics diagnostic entry has no range".to_string(),
            );
        };
        let start = decode_position(&range["start"]);
        let end = decode_position(&range["end"]);
        let (Some(start), Some(end)) = (start, end) else {
            return PublishDisposition::Malformed(
                "publishDiagnostics diagnostic entry has a non-numeric range position".to_string(),
            );
        };
        let Some(message) = item.get("message").and_then(Value::as_str) else {
            // Legacy carries `undefined` through and renders the text
            // `undefined`; a string is the only value this shape can hold.
            return PublishDisposition::Malformed(
                "publishDiagnostics diagnostic entry has a non-string message".to_string(),
            );
        };
        diagnostics.push(RawDiagnostic {
            message: message.to_string(),
            severity: item.get("severity").and_then(integral_number),
            range: Range { start, end },
            source: item
                .get("source")
                .and_then(Value::as_str)
                .map(str::to_owned),
            code: match item.get("code") {
                Some(Value::String(text)) => Some(RawCode::Text(text.clone())),
                Some(value) => integral_number(value).map(RawCode::Num),
                None => None,
            },
        });
    }

    if diagnostics.is_empty() {
        return PublishDisposition::Empty;
    }
    PublishDisposition::Deliverable(PublishDiagnosticsParams {
        uri: uri.to_string(),
        diagnostics,
    })
}

/// What one `publishDiagnostics` push did — the observable half of the legacy
/// handler, with the log lines it would have written.
#[derive(Clone, PartialEq, Debug)]
pub enum NotificationOutcome {
    /// `:169-183` — dropped, counter untouched.
    InvalidParams,
    /// `:194-205` — dropped, counter untouched.
    SkippedEmpty,
    /// `:210-220` — queued for delivery; the server's streak resets. `files` is
    /// `diagnosticFiles.length`, the count the success line logs; `diagnostics`
    /// is the first file's diagnostic count, the one the "Received" line logs.
    Registered { files: usize, diagnostics: usize },
    /// `:249-273` — counted. `warning` is the three-strike log line, `Some`
    /// once the streak reaches [`DIAGNOSTIC_FAILURE_WARNING_THRESHOLD`].
    Failed {
        error: String,
        warning: Option<String>,
    },
}

impl NotificationOutcome {
    /// The success `logForDebugging` line for a queued batch
    /// (`passiveFeedback.ts:216`).
    ///
    /// Legacy interpolates `diagnosticFiles.length` here, not
    /// `diagnostics.length`: one push formats into one file, so the line counts
    /// FILES (`Registered 1 diagnostic file(s)`). `None` for the outcomes that
    /// log different lines.
    pub fn registered_log_line(&self, server_name: &str) -> Option<String> {
        match self {
            NotificationOutcome::Registered { files, .. } => Some(format!(
                "LSP Diagnostics: Registered {files} diagnostic file(s) from {server_name} \
                 for async delivery"
            )),
            _ => None,
        }
    }
}

/// One server's `textDocument/publishDiagnostics` handler, as a state machine
/// over the registry: `passiveFeedback.ts:161-278` without the JSON-RPC wiring.
///
/// The handler is error-isolated exactly as legacy is: a malformed push is
/// counted and dropped, never propagated, so one bad server cannot break the
/// notification loop or another server's delivery.
///
/// Its failure streak is NOT private: [`PassiveDiagnosticsHandler::new`] makes a
/// fresh [`DiagnosticFailureSlot`], and
/// [`PassiveDiagnosticsHandler::new_with_failures`] takes the slot the owning
/// `LspServerInstance` already holds, which is the production wiring. That keeps
/// legacy's single `diagnosticFailures` entry per server — one push, one counter
/// — and lets the count outlive the client that recorded it.
pub struct PassiveDiagnosticsHandler {
    server_name: String,
    /// `diagnosticFailures.get(serverName)`: the server's one streak entry,
    /// shared with the instance rather than copied per handler invocation.
    failures: DiagnosticFailureSlot,
}

impl PassiveDiagnosticsHandler {
    /// A handler with its own fresh failure streak — the shape a test or a
    /// standalone client needs. Production clients call
    /// [`PassiveDiagnosticsHandler::new_with_failures`] with the instance slot.
    pub fn new(server_name: &str) -> Self {
        Self::new_with_failures(server_name, new_diagnostic_failure_slot())
    }

    /// The handler `registerLSPNotificationHandlers` would install for
    /// `server_name`, recording into `failures`: the slot its
    /// `LspServerInstance` owns, which is what makes the streak survive a
    /// restart.
    pub fn new_with_failures(server_name: &str, failures: DiagnosticFailureSlot) -> Self {
        PassiveDiagnosticsHandler {
            server_name: server_name.to_string(),
            failures,
        }
    }

    /// The server this handler is bound to.
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// Current failure streak (`diagnosticFailures.get(serverName)`), read
    /// through the shared slot so it is the same count the owning instance sees.
    #[allow(dead_code)] // tests read the streak; nothing else needs a snapshot
    pub fn failures(&self) -> DiagnosticFailureTracker {
        self.lock_failures().clone()
    }

    fn lock_failures(&self) -> MutexGuard<'_, DiagnosticFailureTracker> {
        self.failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Handle one push. `resolve_uri` is the same injected URI→path step
    /// [`format_diagnostics_for_attachment`] takes.
    pub fn handle<F>(
        &mut self,
        params: &Value,
        registry: &mut LspDiagnosticRegistry,
        resolve_uri: F,
    ) -> NotificationOutcome
    where
        F: FnOnce(&str) -> String,
    {
        match decode_publish_diagnostics(params) {
            PublishDisposition::InvalidParams => NotificationOutcome::InvalidParams,
            PublishDisposition::Empty => NotificationOutcome::SkippedEmpty,
            PublishDisposition::Malformed(error) => {
                // Counted and read back through the ONE shared entry; the
                // warning names the current streak, as legacy re-runs the
                // `count >= 3` branch on every later failure.
                let mut failures = self.lock_failures();
                failures.record_failure(error.as_str());
                let warning = failures.warning_message(&self.server_name);
                NotificationOutcome::Failed { error, warning }
            }
            PublishDisposition::Deliverable(parsed) => {
                let files = format_diagnostics_for_attachment(&parsed, resolve_uri);
                // Legacy logs `diagnosticFiles.length` on success and the first
                // file's diagnostic count on receipt; both are read before the
                // files move into the registry.
                let file_count = files.len();
                let diagnostics = files.first().map_or(0, |file| file.diagnostics.len());
                registry.register_pending(&self.server_name, files);
                // `diagnosticFailures.delete(serverName)` on the shared slot.
                self.lock_failures().record_success();
                NotificationOutcome::Registered {
                    files: file_count,
                    diagnostics,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pos(line: i64, character: i64) -> Position {
        Position { line, character }
    }
    fn range(sl: i64, sc: i64, el: i64, ec: i64) -> Range {
        Range {
            start: pos(sl, sc),
            end: pos(el, ec),
        }
    }
    fn diag(message: &str, severity: Severity, r: Range) -> Diagnostic {
        Diagnostic {
            message: message.to_string(),
            severity,
            range: r,
            source: None,
            code: None,
        }
    }
    fn file(uri: &str, diagnostics: Vec<Diagnostic>) -> DiagnosticFile {
        DiagnosticFile {
            uri: uri.to_string(),
            diagnostics,
        }
    }
    /// Identity URI resolver — tests exercise behaviour downstream of resolution.
    fn identity_uri(u: &str) -> String {
        u.to_string()
    }

    #[test]
    fn maps_lsp_severity_numbers() {
        assert_eq!(Severity::from_lsp(Some(1)), Severity::Error);
        assert_eq!(Severity::from_lsp(Some(2)), Severity::Warning);
        assert_eq!(Severity::from_lsp(Some(3)), Severity::Info);
        assert_eq!(Severity::from_lsp(Some(4)), Severity::Hint);
        // default → Error, incl. missing, out-of-range
        assert_eq!(Severity::from_lsp(None), Severity::Error);
        assert_eq!(Severity::from_lsp(Some(0)), Severity::Error);
        assert_eq!(Severity::from_lsp(Some(9)), Severity::Error);
    }

    #[test]
    fn key_is_byte_identical_to_json_stringify() {
        // Expected strings captured from live node JSON.stringify on 2026-10-10.
        let d = Diagnostic {
            message: "m".into(),
            severity: Severity::Error,
            range: range(1, 2, 3, 4),
            source: Some("s".into()),
            code: Some("7".into()),
        };
        assert_eq!(
            create_diagnostic_key(&d),
            r#"{"message":"m","severity":"Error","range":{"start":{"line":1,"character":2},"end":{"line":3,"character":4}},"source":"s","code":"7"}"#
        );
    }

    #[test]
    fn key_collapses_empty_and_missing_source_code_to_null() {
        // `source || null` / `code || null`
        let base = Diagnostic {
            message: "m".into(),
            severity: Severity::Error,
            range: range(0, 0, 0, 0),
            source: None,
            code: None,
        };
        let with_nulls = r#"{"message":"m","severity":"Error","range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},"source":null,"code":null}"#;
        assert_eq!(create_diagnostic_key(&base), with_nulls);
        // empty string is falsy → null
        let empty = Diagnostic {
            source: Some(String::new()),
            code: Some(String::new()),
            ..base.clone()
        };
        assert_eq!(create_diagnostic_key(&empty), with_nulls);
        // but "0" is a truthy string → kept (JS String(0) ran before the || guard)
        let zero_code = Diagnostic {
            code: Some("0".into()),
            ..base
        };
        assert!(create_diagnostic_key(&zero_code).contains(r#""code":"0""#));
    }

    #[test]
    fn key_is_injective_and_stable() {
        let a = diag("same", Severity::Error, range(1, 1, 1, 1));
        let b = diag("same", Severity::Error, range(1, 1, 1, 1));
        assert_eq!(create_diagnostic_key(&a), create_diagnostic_key(&b));
        // any distinguishing field changes the key
        let c = diag("same", Severity::Warning, range(1, 1, 1, 1));
        let d = diag("same", Severity::Error, range(1, 1, 1, 2));
        let e = diag("other", Severity::Error, range(1, 1, 1, 1));
        let keys: HashSet<String> = [a, c, d, e].iter().map(create_diagnostic_key).collect();
        assert_eq!(keys.len(), 4);
    }

    #[test]
    fn key_escapes_strings_like_json() {
        let d = Diagnostic {
            message: "quote\" back\\slash \n nl".into(),
            severity: Severity::Info,
            range: range(0, 0, 0, 0),
            source: None,
            code: None,
        };
        let key = create_diagnostic_key(&d);
        assert!(key.contains(r#"quote\"#));
        assert!(key.contains(r#"back\\slash"#));
        assert!(key.contains(r"\n"));
        // sanity: it round-trips as valid JSON
        let parsed: serde_json::Value = serde_json::from_str(&key).unwrap();
        assert_eq!(parsed["message"], "quote\" back\\slash \n nl");
    }

    #[test]
    fn format_maps_severity_range_and_code() {
        let params = PublishDiagnosticsParams {
            uri: "file:///x.ts".into(),
            diagnostics: vec![
                RawDiagnostic {
                    message: "err".into(),
                    severity: Some(1),
                    range: range(1, 2, 3, 4),
                    source: Some("tsc".into()),
                    code: Some(RawCode::Num(2345)),
                },
                RawDiagnostic {
                    message: "no sev/code".into(),
                    severity: None,
                    range: range(0, 0, 0, 0),
                    source: None,
                    code: None,
                },
                RawDiagnostic {
                    message: "text code".into(),
                    severity: Some(4),
                    range: range(0, 0, 0, 0),
                    source: None,
                    code: Some(RawCode::Text("E0".into())),
                },
            ],
        };
        let out = format_diagnostics_for_attachment(&params, identity_uri);
        assert_eq!(out.len(), 1);
        let f = &out[0];
        assert_eq!(f.uri, "file:///x.ts");
        assert_eq!(f.diagnostics.len(), 3);
        assert_eq!(f.diagnostics[0].severity, Severity::Error);
        assert_eq!(f.diagnostics[0].code.as_deref(), Some("2345"));
        assert_eq!(f.diagnostics[0].source.as_deref(), Some("tsc"));
        assert_eq!(f.diagnostics[0].range, range(1, 2, 3, 4));
        // missing severity defaults to Error, missing code stays None
        assert_eq!(f.diagnostics[1].severity, Severity::Error);
        assert_eq!(f.diagnostics[1].code, None);
        // numeric code became a display string; hint preserved
        assert_eq!(f.diagnostics[2].severity, Severity::Hint);
        assert_eq!(f.diagnostics[2].code.as_deref(), Some("E0"));
    }

    #[test]
    fn format_applies_resolved_uri() {
        // The resolver's output becomes the file uri; resolution itself is injected.
        let params = PublishDiagnosticsParams {
            uri: "file:///c:/a.ts".into(),
            diagnostics: vec![RawDiagnostic {
                message: "m".into(),
                severity: Some(1),
                range: range(0, 0, 0, 0),
                source: None,
                code: None,
            }],
        };
        let out = format_diagnostics_for_attachment(&params, |_| "c:\\a.ts".to_string());
        assert_eq!(out[0].uri, "c:\\a.ts");
    }

    #[test]
    fn register_then_deliver_returns_single_joined_result() {
        let mut reg = LspDiagnosticRegistry::new();
        reg.register_pending(
            "eslint",
            vec![file(
                "a.ts",
                vec![diag("x", Severity::Error, range(0, 0, 0, 1))],
            )],
        );
        reg.register_pending(
            "tsserver",
            vec![file(
                "b.ts",
                vec![diag("y", Severity::Warning, range(1, 0, 1, 5))],
            )],
        );
        assert_eq!(reg.pending_count(), 2);

        let results = reg.check_for_diagnostics();
        assert_eq!(results.len(), 1);
        // server names joined, first-seen order
        assert_eq!(results[0].server_name, "eslint, tsserver");
        assert_eq!(results[0].files.len(), 2);
        assert_eq!(results[0].files[0].uri, "a.ts");
        assert_eq!(results[0].files[1].uri, "b.ts");
        // pending drained after delivery
        assert_eq!(reg.pending_count(), 0);
    }

    #[test]
    fn empty_batch_delivers_nothing_and_keeps_pending() {
        let mut reg = LspDiagnosticRegistry::new();
        // a pending entry with an empty files vec: all_files stays empty → [] and
        // pending is NOT cleared (legacy returns early before deletion).
        reg.register_pending("srv", vec![]);
        let results = reg.check_for_diagnostics();
        assert!(results.is_empty());
        assert_eq!(reg.pending_count(), 1);
    }

    #[test]
    fn dedups_within_batch_across_same_uri() {
        let mut reg = LspDiagnosticRegistry::new();
        let dup = diag("same", Severity::Error, range(0, 0, 0, 0));
        reg.register_pending(
            "srv",
            vec![file(
                "a.ts",
                vec![
                    dup.clone(),
                    dup.clone(),
                    diag("other", Severity::Error, range(0, 0, 0, 0)),
                ],
            )],
        );
        let results = reg.check_for_diagnostics();
        assert_eq!(
            results[0].files[0].diagnostics.len(),
            2,
            "one duplicate dropped"
        );
    }

    #[test]
    fn dedups_same_uri_registered_in_separate_batches_into_one_file() {
        let mut reg = LspDiagnosticRegistry::new();
        reg.register_pending(
            "srv",
            vec![file(
                "a.ts",
                vec![diag("x", Severity::Error, range(0, 0, 0, 0))],
            )],
        );
        reg.register_pending(
            "srv",
            vec![file(
                "a.ts",
                vec![diag("y", Severity::Error, range(0, 0, 0, 0))],
            )],
        );
        let results = reg.check_for_diagnostics();
        // both from same turn → same URI merged into one file
        assert_eq!(results[0].files.len(), 1);
        assert_eq!(results[0].files[0].diagnostics.len(), 2);
    }

    #[test]
    fn cross_turn_dedup_suppresses_repeated_diagnostic() {
        let mut reg = LspDiagnosticRegistry::new();
        let d = diag("boom", Severity::Error, range(2, 0, 2, 9));
        reg.register_pending("srv", vec![file("a.ts", vec![d.clone()])]);
        assert_eq!(reg.check_for_diagnostics()[0].files[0].diagnostics.len(), 1);

        // Turn 2: identical diagnostic must be filtered (already delivered).
        reg.register_pending("srv", vec![file("a.ts", vec![d.clone()])]);
        assert!(
            reg.check_for_diagnostics().is_empty(),
            "identical diagnostic across turns is deduplicated"
        );
    }

    #[test]
    fn editing_file_clears_delivered_so_diagnostic_returns() {
        let mut reg = LspDiagnosticRegistry::new();
        let d = diag("boom", Severity::Error, range(0, 0, 0, 1));
        reg.register_pending("srv", vec![file("a.ts", vec![d.clone()])]);
        assert_eq!(reg.check_for_diagnostics().len(), 1);
        reg.register_pending("srv", vec![file("a.ts", vec![d.clone()])]);
        assert!(reg.check_for_diagnostics().is_empty());
        // user edits the file → clear that file's delivered set
        assert!(reg.clear_delivered_for_file("a.ts"));
        reg.register_pending("srv", vec![file("a.ts", vec![d])]);
        assert_eq!(
            reg.check_for_diagnostics().len(),
            1,
            "re-delivered after edit"
        );
    }

    #[test]
    fn volume_limit_caps_per_file_and_sorts_by_severity() {
        let mut reg = LspDiagnosticRegistry::new();
        // 25 diagnostics on one file: 20 Hint + 5 Error, deliberately Errors LAST
        // to prove the stable severity sort promotes them ahead of the cap.
        let mut diags = Vec::new();
        for i in 0..20 {
            diags.push(diag(&format!("hint{i}"), Severity::Hint, range(i, 0, i, 1)));
        }
        for i in 0..5 {
            diags.push(diag(&format!("err{i}"), Severity::Error, range(i, 0, i, 1)));
        }
        reg.register_pending("srv", vec![file("big.ts", diags)]);
        let out = reg.check_for_diagnostics();
        let kept = &out[0].files[0].diagnostics;
        assert_eq!(kept.len(), MAX_DIAGNOSTICS_PER_FILE, "capped at 10/file");
        // the 5 errors sort to the front, then 5 of the hints
        assert_eq!(
            kept[..5].iter().map(|d| d.severity).collect::<Vec<_>>(),
            vec![Severity::Error; 5]
        );
        assert!(kept[5..].iter().all(|d| d.severity == Severity::Hint));
        // stable: hints keep their original order
        assert_eq!(kept[5].message, "hint0");
    }

    #[test]
    fn volume_limit_caps_total_across_files_in_order() {
        let mut reg = LspDiagnosticRegistry::new();
        // 4 files x 10 diagnostics = 40, over the 30 total cap.
        for f in 0..4 {
            let mut diags = Vec::new();
            for i in 0..10 {
                diags.push(diag(
                    &format!("f{f}d{i}"),
                    Severity::Error,
                    range(i, 0, i, 1),
                ));
            }
            reg.register_pending("srv", vec![file(&format!("file{f}.ts"), diags)]);
        }
        let out = reg.check_for_diagnostics();
        let total: usize = out[0].files.iter().map(|f| f.diagnostics.len()).sum();
        assert_eq!(total, MAX_TOTAL_DIAGNOSTICS, "30 total across files");
        // first files fill the budget, the last is dropped entirely
        assert_eq!(out[0].files.len(), 3);
        assert!(out[0].files.iter().all(|f| f.diagnostics.len() == 10));
    }

    /// Turn 2 carrying one already-delivered diagnostic AND one brand-new one for
    /// the same file: only the new one is delivered, and the file is NOT dropped.
    ///
    /// This is the half `cross_turn_dedup_suppresses_repeated_diagnostic` cannot
    /// see. That test's turn 2 is entirely duplicate, so a port that filtered at
    /// the FILE level (drop a file whose first diagnostic is delivered) would pass
    /// it. Here the surviving file must be present with exactly one diagnostic.
    ///
    /// Measured on legacy under bun (`.tmp-r68probe/probe2.ts`): a second turn
    /// carrying a mixture yields the new diagnostic alone.
    #[test]
    fn cross_turn_delivery_suppresses_only_the_already_delivered_diagnostic() {
        let mut reg = LspDiagnosticRegistry::new();
        let old = diag("old", Severity::Error, range(2, 0, 2, 9));
        let fresh = diag("fresh", Severity::Warning, range(7, 0, 7, 4));
        reg.register_pending("srv", vec![file("a.ts", vec![old.clone()])]);
        assert_eq!(reg.check_for_diagnostics()[0].files[0].diagnostics.len(), 1);

        reg.register_pending("srv", vec![file("a.ts", vec![old, fresh])]);
        let second = reg.check_for_diagnostics();
        assert_eq!(second.len(), 1, "the file still has something new to say");
        assert_eq!(second[0].files.len(), 1);
        assert_eq!(
            second[0].files[0]
                .diagnostics
                .iter()
                .map(|d| d.message.as_str())
                .collect::<Vec<_>>(),
            vec!["fresh"],
            "only the undelivered diagnostic survives cross-turn dedup"
        );
    }

    /// `clear_delivered_for_file` takes the **registry key**, which is whatever
    /// `format_diagnostics_for_attachment` resolved the URI to — a filesystem path,
    /// not a `file://` URI.
    ///
    /// Legacy's two production callers (`FileEditTool.ts:497`,
    /// `FileWriteTool.ts:311`) build the argument as `` `file://${absolutePath}` ``,
    /// so on Windows they pass `file://C:\proj\a.ts` while the set is keyed
    /// `C:\proj\a.ts` — the clear removes nothing and the diagnostic stays
    /// suppressed. Measured (`probe7.ts`): `after tool-style clear = 0`,
    /// `after correct-key clear = 1`. This test pins the key space so a future
    /// caller cannot repeat the mistake silently.
    #[test]
    fn clear_delivered_for_file_takes_the_registry_key_not_a_file_uri() {
        let mut reg = LspDiagnosticRegistry::new();
        // The resolved path `passiveFeedback`'s `fileURLToPath` step produces.
        let key = "C:\\proj\\a.ts";
        let d = diag("boom", Severity::Error, range(0, 0, 0, 1));
        reg.register_pending("srv", vec![file(key, vec![d.clone()])]);
        assert_eq!(reg.check_for_diagnostics().len(), 1);
        reg.register_pending("srv", vec![file(key, vec![d.clone()])]);
        assert!(reg.check_for_diagnostics().is_empty(), "cross-turn dedup");

        // The spelling legacy's edit/write tools pass: not the key, so no-op.
        assert!(
            !reg.clear_delivered_for_file("file://C:\\proj\\a.ts"),
            "an entry that does not exist cannot be cleared"
        );
        reg.register_pending("srv", vec![file(key, vec![d.clone()])]);
        assert!(
            reg.check_for_diagnostics().is_empty(),
            "a file://-built argument leaves the delivered set intact"
        );

        // The actual key does clear, and the diagnostic is re-delivered.
        assert!(reg.clear_delivered_for_file(key));
        reg.register_pending("srv", vec![file(key, vec![d])]);
        assert_eq!(reg.check_for_diagnostics().len(), 1);
    }

    /// Exactly 30 across three files: everything is delivered, nothing is dropped,
    /// and no empty fourth file appears. The boundary below 31.
    ///
    /// Measured on legacy (`probe3.ts`, "Q4 30"): `files= 3 total= 30`.
    #[test]
    fn total_cap_boundary_keeps_exactly_thirty_across_three_files() {
        let mut reg = LspDiagnosticRegistry::new();
        for f in 0..3 {
            let diags = (0..10)
                .map(|i| diag(&format!("f{f}d{i}"), Severity::Error, range(i, 0, i, 1)))
                .collect();
            reg.register_pending("srv", vec![file(&format!("file{f}.ts"), diags)]);
        }
        let out = reg.check_for_diagnostics();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].files.len(), 3, "exactly 30 is not truncated");
        let total: usize = out[0].files.iter().map(|f| f.diagnostics.len()).sum();
        assert_eq!(total, 30);
        assert_eq!(total, MAX_TOTAL_DIAGNOSTICS);
    }

    /// 31 across four files (10,10,10,1): the 31st is dropped and the file that
    /// held it disappears entirely, because `retain` removes empty files.
    ///
    /// Measured on legacy (`probe3.ts`, "Q4 31"): `files= 3 total= 30
    /// uris= g0.ts,g1.ts,g2.ts`.
    #[test]
    fn the_thirty_first_diagnostic_is_dropped_from_the_last_file() {
        let mut reg = LspDiagnosticRegistry::new();
        for f in 0..4 {
            let count = if f == 3 { 1 } else { 10 };
            let diags = (0..count)
                .map(|i| diag(&format!("g{f}d{i}"), Severity::Error, range(i, 0, i, 1)))
                .collect();
            reg.register_pending("srv", vec![file(&format!("g{f}.ts"), diags)]);
        }
        let out = reg.check_for_diagnostics();
        assert_eq!(
            out[0]
                .files
                .iter()
                .map(|f| f.uri.as_str())
                .collect::<Vec<_>>(),
            vec!["g0.ts", "g1.ts", "g2.ts"],
            "the truncated-away file is removed, not left empty"
        );
        let total: usize = out[0].files.iter().map(|f| f.diagnostics.len()).sum();
        assert_eq!(total, MAX_TOTAL_DIAGNOSTICS);
    }

    /// **The discriminating case for Q4**: the total cap runs in FILE order, not
    /// in global severity order.
    ///
    /// Each file is sorted by severity before capping, but the cap consumes a
    /// positional budget, so an all-Hint file registered first takes 10 of the 30
    /// slots and an all-Error file registered last is dropped whole. A port that
    /// gathered diagnostics globally and sorted them by severity would deliver the
    /// 10 Errors and drop the Hints instead, and would still pass
    /// `volume_limit_caps_total_across_files_in_order` — that test uses Errors
    /// everywhere and so cannot tell the two orders apart.
    ///
    /// Measured on legacy (`probe3.ts`, "Q4 order"): `uris= hint.ts,mid0.ts,mid1.ts`.
    #[test]
    fn total_cap_runs_in_file_order_not_global_severity_order() {
        let mut reg = LspDiagnosticRegistry::new();
        let block = |prefix: &str, severity: Severity| -> Vec<Diagnostic> {
            (0..10)
                .map(|i| diag(&format!("{prefix}{i}"), severity, range(i, 0, i, 1)))
                .collect()
        };
        // Registered first: the weakest severity in the batch.
        reg.register_pending("srv", vec![file("hint.ts", block("h", Severity::Hint))]);
        for f in 0..2 {
            let uri = format!("mid{f}.ts");
            let prefix = format!("m{f}");
            reg.register_pending("srv", vec![file(&uri, block(&prefix, Severity::Info))]);
        }
        // Registered last: the strongest severity in the batch.
        reg.register_pending("srv", vec![file("err.ts", block("e", Severity::Error))]);

        let out = reg.check_for_diagnostics();
        let uris: Vec<&str> = out[0].files.iter().map(|f| f.uri.as_str()).collect();
        assert_eq!(
            uris,
            vec!["hint.ts", "mid0.ts", "mid1.ts"],
            "the budget follows file order: the later all-Error file loses"
        );
        let kept: Vec<Severity> = out[0]
            .files
            .iter()
            .flat_map(|f| f.diagnostics.iter().map(|d| d.severity))
            .collect();
        assert!(
            kept.iter().all(|severity| *severity != Severity::Error),
            "not one Error survives — a global severity order would keep all ten"
        );
        let total: usize = out[0].files.iter().map(|f| f.diagnostics.len()).sum();
        assert_eq!(total, MAX_TOTAL_DIAGNOSTICS);
    }

    #[test]
    fn truncated_diagnostic_can_be_redelivered_next_turn() {
        let mut reg = LspDiagnosticRegistry::new();
        // 12 errors → 10 delivered, 2 truncated (not recorded as delivered).
        let mut diags = Vec::new();
        for i in 0..12 {
            diags.push(diag(&format!("e{i}"), Severity::Error, range(i, 0, i, 1)));
        }
        reg.register_pending("srv", vec![file("a.ts", diags)]);
        let first = reg.check_for_diagnostics();
        assert_eq!(first[0].files[0].diagnostics.len(), 10);
        // Re-send the SAME 12: the first 10 are deduped away, but e10/e11 were
        // never recorded as delivered, so they reappear (then get capped again).
        let mut again = Vec::new();
        for i in 0..12 {
            again.push(diag(&format!("e{i}"), Severity::Error, range(i, 0, i, 1)));
        }
        reg.register_pending("srv", vec![file("a.ts", again)]);
        let second = reg.check_for_diagnostics();
        assert_eq!(second.len(), 1);
        let msgs: Vec<String> = second[0].files[0]
            .diagnostics
            .iter()
            .map(|d| d.message.clone())
            .collect();
        assert_eq!(msgs, vec!["e10".to_string(), "e11".to_string()]);
    }

    #[test]
    fn clear_all_pending_keeps_delivered_tracking() {
        let mut reg = LspDiagnosticRegistry::new();
        let d = diag("k", Severity::Error, range(0, 0, 0, 0));
        reg.register_pending("srv", vec![file("a.ts", vec![d.clone()])]);
        reg.check_for_diagnostics(); // delivers d, records it as delivered

        // A second copy arrives, then is dropped before delivery.
        reg.register_pending("srv", vec![file("a.ts", vec![d.clone()])]);
        reg.clear_all_pending(); // drops pending only
        assert_eq!(reg.pending_count(), 0);

        // Delivered tracking must have survived: re-offering d is still deduped.
        reg.register_pending("srv", vec![file("a.ts", vec![d.clone()])]);
        assert!(
            reg.check_for_diagnostics().is_empty(),
            "clear_all_pending must not reset cross-turn dedup"
        );
    }

    #[test]
    fn reset_all_state_clears_delivered_too() {
        let mut reg = LspDiagnosticRegistry::new();
        let d = diag("k", Severity::Error, range(0, 0, 0, 0));
        reg.register_pending("srv", vec![file("a.ts", vec![d.clone()])]);
        reg.check_for_diagnostics();
        reg.reset_all_state();
        // delivered tracking gone, so the same diagnostic delivers again
        reg.register_pending("srv", vec![file("a.ts", vec![d])]);
        assert_eq!(reg.check_for_diagnostics().len(), 1);
    }

    #[test]
    fn delivered_lru_evicts_oldest_uri_over_capacity() {
        let mut reg = LspDiagnosticRegistry::with_delivered_cap(2);
        let mk = |m: &str| diag(m, Severity::Error, range(0, 0, 0, 0));
        // Fill 2 tracked URIs.
        reg.register_pending("srv", vec![file("u0.ts", vec![mk("a")])]);
        reg.check_for_diagnostics();
        reg.register_pending("srv", vec![file("u1.ts", vec![mk("b")])]);
        reg.check_for_diagnostics();
        // u1 is more recent; adding a third evicts the LRU (u0).
        reg.register_pending("srv", vec![file("u2.ts", vec![mk("c")])]);
        reg.check_for_diagnostics();
        // u0's tracking was evicted → its diagnostic "a" is delivered again.
        reg.register_pending("srv", vec![file("u0.ts", vec![mk("a")])]);
        assert_eq!(
            reg.check_for_diagnostics().len(),
            1,
            "evicted URI re-delivers"
        );
    }

    #[test]
    fn server_name_dedup_in_join() {
        let mut reg = LspDiagnosticRegistry::new();
        // same server registered twice → name appears once in the join
        reg.register_pending(
            "dup",
            vec![file(
                "a.ts",
                vec![diag("x", Severity::Error, range(0, 0, 0, 0))],
            )],
        );
        reg.register_pending(
            "dup",
            vec![file(
                "b.ts",
                vec![diag("y", Severity::Error, range(0, 0, 0, 0))],
            )],
        );
        let out = reg.check_for_diagnostics();
        assert_eq!(out[0].server_name, "dup");
    }

    #[test]
    fn second_empty_check_after_drain_returns_empty() {
        let mut reg = LspDiagnosticRegistry::new();
        reg.register_pending(
            "srv",
            vec![file(
                "a.ts",
                vec![diag("x", Severity::Error, range(0, 0, 0, 0))],
            )],
        );
        assert_eq!(reg.check_for_diagnostics().len(), 1);
        assert!(reg.check_for_diagnostics().is_empty(), "nothing pending");
    }

    // -----------------------------------------------------------------------
    // formatDiagnosticsSummary — diagnosticTracking.ts:352-379
    //
    // Every expectation below was PRINTED by the real legacy module under bun
    // (`.tmp-probe/` in the lane worktree), not transcribed from the source.
    // -----------------------------------------------------------------------

    /// The full two-file/three-diagnostic render, byte for byte. Covers the
    /// `filename` derivation (`file:///a/b/c.ts` → `c.ts`), the 1-based position
    /// arithmetic, `code` and `source` suffixes, `\n` between diagnostics and
    /// `\n\n` between files, and each of the four severity glyphs.
    #[test]
    fn summary_renders_legacys_bytes_for_a_two_file_batch() {
        let files = vec![
            file(
                "file:///a/b/c.ts",
                vec![
                    Diagnostic {
                        message: "msg one".into(),
                        severity: Severity::Error,
                        range: range(0, 2, 0, 5),
                        source: Some("ts".into()),
                        code: Some("E1".into()),
                    },
                    diag("msg two", Severity::Warning, range(9, 0, 9, 1)),
                ],
            ),
            file(
                "d.ts",
                vec![Diagnostic {
                    message: "m3".into(),
                    severity: Severity::Hint,
                    range: range(1, 1, 1, 2),
                    source: Some("s".into()),
                    code: None,
                }],
            ),
        ];
        assert_eq!(
            format_diagnostics_summary(&files),
            "c.ts:\n  \u{2718} [Line 1:3] msg one [E1] (ts)\n  \u{26a0} [Line 10:1] msg two\n\nd.ts:\n  \u{2605} [Line 2:2] m3 (s)"
        );
    }

    /// The Info glyph on its own, so a swap between two arms of
    /// [`severity_symbol`] cannot hide behind the four-glyph case above.
    #[test]
    fn summary_uses_the_info_glyph_for_info() {
        let files = vec![file(
            "a.ts",
            vec![diag("x", Severity::Info, range(0, 0, 0, 0))],
        )];
        assert_eq!(
            format_diagnostics_summary(&files),
            "a.ts:\n  \u{2139} [Line 1:1] x"
        );
    }

    /// `d.code ? … : ''` is JS truthiness, so an EMPTY code is omitted exactly
    /// like `None`. The same test pins that `"0"` is emitted — a `!code.is_empty()`
    /// written as a Rust `Option` check alone would still pass the first half.
    #[test]
    fn summary_omits_empty_code_and_source_but_keeps_the_string_zero() {
        let files = vec![file(
            "x.ts",
            vec![
                Diagnostic {
                    message: "a".into(),
                    severity: Severity::Error,
                    range: range(0, 0, 0, 0),
                    source: Some(String::new()),
                    code: Some(String::new()),
                },
                Diagnostic {
                    message: "b".into(),
                    severity: Severity::Hint,
                    range: range(0, 0, 0, 0),
                    source: None,
                    code: Some("0".into()),
                },
            ],
        )];
        assert_eq!(
            format_diagnostics_summary(&files),
            "x.ts:\n  \u{2718} [Line 1:1] a\n  \u{2605} [Line 1:1] b [0]"
        );
    }

    /// An empty `files` list is `[]` joined — the empty string, which is what the
    /// renderer arm above then turns into "no message at all".
    #[test]
    fn summary_of_no_files_is_empty() {
        assert_eq!(format_diagnostics_summary(&[]), "");
    }

    /// A file with no diagnostics still renders its header plus a trailing
    /// newline (`"${filename}:\n${''}"`). Pinned because it is the shape a
    /// "skip empty files" tidy-up would silently change — legacy only skips whole
    /// attachments whose FIRST file has no diagnostics, not individual files.
    #[test]
    fn summary_renders_the_header_of_a_file_with_no_diagnostics() {
        let files = vec![file("plain.ts", Vec::new())];
        assert_eq!(format_diagnostics_summary(&files), "plain.ts:\n");
    }

    /// `uri.split('/').pop() || uri`: a URI ending in `/` pops the empty string,
    /// which is falsy, so the WHOLE uri becomes the display name.
    #[test]
    fn summary_falls_back_to_the_whole_uri_when_the_last_segment_is_empty() {
        let files = vec![file(
            "a/b/",
            vec![diag("x", Severity::Info, range(0, 0, 0, 0))],
        )];
        assert_eq!(
            format_diagnostics_summary(&files),
            "a/b/:\n  \u{2139} [Line 1:1] x"
        );
        // A URI with no `/` at all is its own pop.
        let plain = vec![file(
            "plain.ts",
            vec![diag("x", Severity::Info, range(0, 0, 0, 0))],
        )];
        assert_eq!(
            format_diagnostics_summary(&plain),
            "plain.ts:\n  \u{2139} [Line 1:1] x"
        );
    }

    /// The truncation boundary, measured against legacy rather than reasoned
    /// about. The prefix `"x.ts:\n  ✘ [Line 1:1] "` is 21 UTF-16 units, so 3979
    /// `m`s render exactly 4000 units and are NOT truncated; one more `m` tips it
    /// over and the result is 4000 units again — `slice(0, 4000 - 12) + marker`
    /// — ending in the marker. A port that appends the marker to a full 4000-char
    /// slice lands on 4012 and fails both assertions.
    #[test]
    fn summary_truncates_to_exactly_the_cap_including_the_marker() {
        let render = |count: usize| {
            format_diagnostics_summary(&[file(
                "x.ts",
                vec![diag(&"m".repeat(count), Severity::Error, range(0, 0, 0, 1))],
            )])
        };
        let exact = render(3979);
        assert_eq!(exact.encode_utf16().count(), MAX_DIAGNOSTICS_SUMMARY_CHARS);
        assert!(
            !exact.ends_with(DIAGNOSTICS_TRUNCATION_MARKER),
            "3979 m's fit exactly, so nothing is truncated"
        );
        let over = render(3980);
        assert_eq!(over.encode_utf16().count(), MAX_DIAGNOSTICS_SUMMARY_CHARS);
        assert!(
            over.ends_with(DIAGNOSTICS_TRUNCATION_MARKER),
            "3980 m's must be truncated: {over:?}"
        );
        assert_eq!(
            over.strip_suffix(DIAGNOSTICS_TRUNCATION_MARKER),
            Some(&exact[..exact.len() - DIAGNOSTICS_TRUNCATION_MARKER.encode_utf16().count()]),
            "the kept prefix is the same 3988 UTF-16 units legacy slides off"
        );
    }

    /// `String.prototype.slice` counts UTF-16 units, so a message of non-ASCII
    /// text is measured by its unit count, not its char count. A char-counted
    /// port would not truncate this string at all (3000 chars < 4000) and would
    /// emit 6000 units.
    ///
    /// The result is 3999, not 4000: 3000 emoji are 6000 units, the 21-unit
    /// prefix pushes the total to 6021, and the cut lands at unit 3988 — the
    /// middle of an emoji. JS keeps half of it (a lone surrogate); Rust cannot
    /// represent one, so [`utf16_prefix`] drops the straddling char whole. That
    /// 1-unit gap is the port's only divergence from legacy here, and this test
    /// states it rather than papering over it.
    #[test]
    fn summary_measures_the_cap_in_utf16_units_not_chars() {
        let rendered = format_diagnostics_summary(&[file(
            "x.ts",
            vec![diag(
                &"\u{1f600}".repeat(3000),
                Severity::Error,
                range(0, 0, 0, 0),
            )],
        )]);
        assert_eq!(
            rendered.encode_utf16().count(),
            MAX_DIAGNOSTICS_SUMMARY_CHARS - 1,
            "one unit short of the cap: the straddling emoji is dropped whole"
        );
        assert!(rendered.ends_with(DIAGNOSTICS_TRUNCATION_MARKER));
    }

    /// The cut never splits a Rust `char`, and the loss is bounded to one unit.
    /// JS can leave a lone surrogate here; Rust cannot hold one, so the port
    /// stops one char short — the divergence [`utf16_prefix`] documents.
    #[test]
    fn summary_never_splits_a_multibyte_char_at_the_cut() {
        for (label, text) in [
            ("emoji", "\u{1f600}".repeat(2100)),
            ("accent", "\u{e9}".repeat(4000)),
        ] {
            let rendered = format_diagnostics_summary(&[file(
                "x.ts",
                vec![diag(&text, Severity::Error, range(0, 0, 0, 0))],
            )]);
            assert!(rendered.ends_with(DIAGNOSTICS_TRUNCATION_MARKER), "{label}");
            let units = rendered.encode_utf16().count();
            assert!(
                (3999..=4000).contains(&units),
                "{label}: the cut may lose at most one UTF-16 unit, got {units}"
            );
            // Every char is whole, so the string round-trips through UTF-8.
            assert!(
                std::str::from_utf8(rendered.as_bytes()).is_ok(),
                "{label}: the cut produced an invalid string"
            );
        }
    }

    /// `getSeveritySymbol`'s `|| figures.bullet` default is unreachable from a
    /// four-variant enum, so the port has no fake branch for it. This test pins
    /// what IS reachable: the four main glyphs are distinct and match `figures`.
    #[test]
    fn severity_symbols_match_the_figures_main_variant() {
        assert_eq!(
            [
                severity_symbol(Severity::Error),
                severity_symbol(Severity::Warning),
                severity_symbol(Severity::Info),
                severity_symbol(Severity::Hint),
            ],
            ["\u{2718}", "\u{26a0}", "\u{2139}", "\u{2605}"]
        );
    }

    /// A Windows path has no `/`, so `split('/').pop()` returns it whole — the
    /// display name is the full `C:\proj\a.ts`, not `a.ts`.
    #[test]
    fn summary_keeps_a_windows_path_whole_because_only_slashes_split() {
        let files = vec![file(
            "C:\\proj\\a.ts",
            vec![diag("x", Severity::Info, range(0, 0, 0, 0))],
        )];
        assert_eq!(
            format_diagnostics_summary(&files),
            "C:\\proj\\a.ts:\n  \u{2139} [Line 1:1] x"
        );
    }

    /// A pending entry with no files still contributes its server name to the
    /// join: `serverNames.add(diagnostic.serverName)` runs before the files are
    /// examined (`LSPDiagnosticRegistry.ts:206-211`).
    #[test]
    fn an_empty_pending_entry_still_contributes_its_server_name() {
        let mut reg = LspDiagnosticRegistry::new();
        reg.register_pending("eslint", vec![]);
        reg.register_pending(
            "tsserver",
            vec![file(
                "b.ts",
                vec![diag("y", Severity::Warning, range(1, 0, 1, 5))],
            )],
        );
        let out = reg.check_for_diagnostics();
        assert_eq!(out[0].server_name, "eslint, tsserver");
        assert_eq!(out[0].files.len(), 1);
    }

    /// Eviction follows RECENCY, and a dedup read is a use: `deliveredDiagnostics
    /// .get(uri)` (`LSPDiagnosticRegistry.ts:153`) refreshes the entry, so the
    /// uri admitted last is not necessarily the one evicted.
    ///
    /// With a cap of two, u0 and u1 are tracked (u1 written last). A batch that
    /// reads u0 while admitting u2 must evict u1, the written-but-unread uri. A
    /// port whose `contains` did not touch recency would evict u0 instead and
    /// re-deliver the diagnostic this test expects to stay suppressed.
    #[test]
    fn delivered_recency_follows_the_dedup_read_so_the_unread_uri_is_evicted() {
        let mut reg = LspDiagnosticRegistry::with_delivered_cap(2);
        let mk = |uri: &str, message: &str| {
            file(uri, vec![diag(message, Severity::Error, range(0, 0, 0, 1))])
        };
        reg.register_pending("srv", vec![mk("u0.ts", "a")]);
        assert_eq!(reg.check_for_diagnostics().len(), 1);
        reg.register_pending("srv", vec![mk("u1.ts", "b")]);
        assert_eq!(reg.check_for_diagnostics().len(), 1);

        reg.register_pending("srv", vec![mk("u0.ts", "a"), mk("u2.ts", "c")]);
        let delivered = reg.check_for_diagnostics();
        assert_eq!(delivered[0].files.len(), 1);
        assert_eq!(delivered[0].files[0].uri, "u2.ts");

        reg.register_pending("srv", vec![mk("u0.ts", "a")]);
        assert!(
            reg.check_for_diagnostics().is_empty(),
            "u0 was read by the previous batch, so it survived the eviction"
        );
        reg.register_pending("srv", vec![mk("u1.ts", "b")]);
        assert_eq!(
            reg.check_for_diagnostics().len(),
            1,
            "u1 was the least recently used uri, so its diagnostic is new again"
        );
    }

    /// The production cap, exercised at its real size: 500 tracked files, and
    /// the 501st evicts the first. The file that was evicted is offered again
    /// successfully; the next one stays deduplicated.
    #[test]
    fn delivered_tracking_holds_the_production_cap_and_evicts_the_oldest_uri() {
        assert_eq!(MAX_DELIVERED_FILES, 500);
        let mut reg = LspDiagnosticRegistry::new();
        let mk = |i: usize| {
            file(
                &format!("u{i}.ts"),
                vec![diag(&format!("d{i}"), Severity::Error, range(0, 0, 0, 1))],
            )
        };
        for i in 0..MAX_DELIVERED_FILES {
            reg.register_pending("srv", vec![mk(i)]);
            assert_eq!(reg.check_for_diagnostics().len(), 1);
        }
        reg.register_pending("srv", vec![mk(MAX_DELIVERED_FILES)]);
        assert_eq!(reg.check_for_diagnostics().len(), 1);

        reg.register_pending("srv", vec![mk(1)]);
        assert!(
            reg.check_for_diagnostics().is_empty(),
            "u1 is still tracked at the cap"
        );
        reg.register_pending("srv", vec![mk(0)]);
        assert_eq!(
            reg.check_for_diagnostics().len(),
            1,
            "u0 was evicted by the 501st file, so its diagnostic returns"
        );
    }

    // -----------------------------------------------------------------------
    // `passiveFeedback.ts` registration layer
    // -----------------------------------------------------------------------

    /// `registerLSPNotificationHandlers`: both failure shapes become one
    /// `registrationErrors` entry each, with legacy's wording, and the rest of
    /// the servers still register. Order is server order.
    #[test]
    fn registration_names_the_two_failure_shapes_and_keeps_the_other_servers() {
        let registration = register_notification_handlers(&[
            ("eslint", NotificationCapability::OnNotification),
            ("nullish", NotificationCapability::MissingInstance),
            ("legacy", NotificationCapability::NoOnNotificationMethod),
            ("tsserver", NotificationCapability::OnNotification),
        ]);
        assert_eq!(registration.total_servers, 4);
        assert_eq!(registration.success_count, 2);
        assert_eq!(
            registration.registration_errors,
            vec![
                RegistrationError {
                    server_name: "nullish".to_string(),
                    error: REGISTRATION_ERROR_MISSING_INSTANCE.to_string(),
                },
                RegistrationError {
                    server_name: "legacy".to_string(),
                    error: REGISTRATION_ERROR_NO_ON_NOTIFICATION.to_string(),
                },
            ]
        );
        assert_eq!(
            registration.failed_servers(),
            "nullish (Server instance is null/undefined), legacy (Server instance has no onNotification method)"
        );
        assert_eq!(
            registration.aggregate_error().as_deref(),
            Some(
                "Failed to register diagnostics for 2 LSP server(s): nullish (Server instance is null/undefined), legacy (Server instance has no onNotification method)"
            )
        );
        assert_eq!(
            registration.summary(),
            "LSP notification handler registration: 2/4 succeeded. Failed servers: nullish (Server instance is null/undefined), legacy (Server instance has no onNotification method). Diagnostics from failed servers will not be delivered."
        );
    }

    /// A clean pass — including the zero-server pass the manager can reach —
    /// takes the other `logForDebugging` branch and has no aggregate error.
    #[test]
    fn a_clean_registration_has_no_aggregate_error_and_a_different_summary() {
        let clean = register_notification_handlers(&[
            ("a", NotificationCapability::OnNotification),
            ("b", NotificationCapability::OnNotification),
        ]);
        assert!(clean.registration_errors.is_empty());
        assert_eq!(clean.aggregate_error(), None);
        assert_eq!(
            clean.summary(),
            "LSP notification handlers registered successfully for all 2 server(s)"
        );

        let none = register_notification_handlers(&[]);
        assert_eq!(none.total_servers, 0);
        assert_eq!(none.success_count, 0);
        assert_eq!(
            none.summary(),
            "LSP notification handlers registered successfully for all 0 server(s)"
        );
    }

    // -----------------------------------------------------------------------
    // `passiveFeedback.ts` notification trigger
    // -----------------------------------------------------------------------

    fn push_params(uri: &str, diagnostics: Value) -> Value {
        json!({ "uri": uri, "diagnostics": diagnostics })
    }

    fn pushed_diagnostic(message: &str, severity: Value, line: i64) -> Value {
        json!({
            "message": message,
            "severity": severity,
            "range": {
                "start": { "line": line, "character": 0 },
                "end": { "line": line, "character": 4 },
            },
        })
    }

    /// The `:169-183` guard is a KEY test, not a type test: a non-object, an
    /// object missing `uri`, an object missing `diagnostics`, or JSON `null` is
    /// dropped without queueing anything AND without counting a failure.
    #[test]
    fn a_push_without_both_keys_is_dropped_uncounted() {
        let mut handler = PassiveDiagnosticsHandler::new("srv");
        let mut reg = LspDiagnosticRegistry::new();
        for params in [
            Value::Null,
            json!("not an object"),
            json!({}),
            json!({ "uri": "file:///a.ts" }),
            json!({ "diagnostics": [] }),
            json!({ "params": { "uri": "file:///a.ts", "diagnostics": [] } }),
        ] {
            assert_eq!(
                handler.handle(&params, &mut reg, identity_uri),
                NotificationOutcome::InvalidParams,
                "expected an invalid-params drop for {params}"
            );
        }
        assert_eq!(handler.failures().count(), 0);
        assert_eq!(reg.pending_count(), 0);
    }

    /// `:194-205`: zero diagnostics means "do not queue it" — and, because the
    /// return happens before the registration call, the failure streak is left
    /// alone even when it is already at two.
    #[test]
    fn a_push_with_no_diagnostics_is_dropped_before_registration() {
        let mut handler = PassiveDiagnosticsHandler::new("srv");
        let mut reg = LspDiagnosticRegistry::new();
        let malformed = push_params("file:///a.ts", json!("not an array"));
        for _ in 0..2 {
            assert!(matches!(
                handler.handle(&malformed, &mut reg, identity_uri),
                NotificationOutcome::Failed { .. }
            ));
        }
        assert_eq!(handler.failures().count(), 2);

        assert_eq!(
            handler.handle(
                &push_params("file:///a.ts", json!([])),
                &mut reg,
                identity_uri
            ),
            NotificationOutcome::SkippedEmpty
        );
        assert_eq!(reg.pending_count(), 0);
        assert_eq!(
            handler.failures().count(),
            2,
            "an empty push neither fails nor succeeds"
        );
    }

    /// `:210-220`: a usable push formats, queues ONE file for the handler's
    /// server, and deletes the failure streak (`diagnosticFailures.delete`).
    #[test]
    fn a_valid_push_registers_one_file_and_clears_the_failure_streak() {
        let mut handler = PassiveDiagnosticsHandler::new("eslint");
        let mut reg = LspDiagnosticRegistry::new();
        let malformed = push_params("file:///a.ts", json!({}));
        for _ in 0..2 {
            handler.handle(&malformed, &mut reg, identity_uri);
        }
        assert_eq!(handler.failures().count(), 2);

        let params = push_params(
            "file:///a.ts",
            json!([pushed_diagnostic("boom", json!(1), 2)]),
        );
        assert_eq!(
            handler.handle(&params, &mut reg, identity_uri),
            NotificationOutcome::Registered {
                files: 1,
                diagnostics: 1
            }
        );
        assert_eq!(handler.failures().count(), 0);
        assert_eq!(handler.failures().last_error(), "");
        assert_eq!(reg.pending_count(), 1);

        let delivery = reg.check_for_diagnostics();
        assert_eq!(delivery[0].server_name, "eslint");
        assert_eq!(delivery[0].files.len(), 1);
        assert_eq!(delivery[0].files[0].uri, "file:///a.ts");
    }

    /// `passiveFeedback.ts:216` interpolates `diagnosticFiles.length`, not
    /// `diagnostics.length`: the success line counts FILES. A real push formats
    /// into one file, and the synthetic three-file batch proves the count is the
    /// file count and not the diagnostic count (the old port logged the first
    /// file's diagnostic count under the `diagnostic(s)` wording).
    #[test]
    fn the_registration_success_line_counts_files_not_diagnostics() {
        let mut handler = PassiveDiagnosticsHandler::new("tsserver");
        let mut reg = LspDiagnosticRegistry::new();
        let params = push_params(
            "file:///a.ts",
            json!([
                pushed_diagnostic("one", json!(1), 0),
                pushed_diagnostic("two", json!(1), 1)
            ]),
        );
        let registered = handler.handle(&params, &mut reg, identity_uri);
        assert_eq!(
            registered.registered_log_line("tsserver").as_deref(),
            Some(
                "LSP Diagnostics: Registered 1 diagnostic file(s) from tsserver for async delivery"
            )
        );

        let three_files = NotificationOutcome::Registered {
            files: 3,
            diagnostics: 9,
        };
        assert_eq!(
            three_files.registered_log_line("eslint").as_deref(),
            Some("LSP Diagnostics: Registered 3 diagnostic file(s) from eslint for async delivery")
        );

        assert_eq!(
            NotificationOutcome::SkippedEmpty.registered_log_line("eslint"),
            None
        );
    }

    /// The three-strike rule: no warning on failures 1 and 2; from 3 on, EVERY
    /// failure warns, and each warning names the CURRENT streak — failure 3
    /// says "3 times consecutively" and failure 4 says "4". Legacy increments
    /// `failures.count` and then interpolates `${failures.count}` into the
    /// message (`passiveFeedback.ts:236-246`; the outer catch repeats the same
    /// rule at `:262-268`), so the text is rebuilt per failure; it is not a
    /// single message held at the threshold. One successful
    /// push resets the streak, so the next failure starts at 1 and is silent
    /// again. None of the failures reach the registry.
    #[test]
    fn the_third_consecutive_failure_warns_and_a_success_resets_the_streak() {
        let mut handler = PassiveDiagnosticsHandler::new("srv");
        let mut reg = LspDiagnosticRegistry::new();
        let malformed = push_params("file:///a.ts", json!("not an array"));
        let error = "publishDiagnostics params carry a non-array diagnostics field";

        for expected in 1..=2 {
            match handler.handle(&malformed, &mut reg, identity_uri) {
                NotificationOutcome::Failed { error: e, warning } => {
                    assert_eq!(e, error);
                    assert_eq!(warning, None);
                }
                other => panic!("failure {expected} produced {other:?}"),
            }
        }
        let expected_warning = |count: u32| {
            format!(
                "WARNING: LSP diagnostic handler for srv has failed {count} times \
                 consecutively. Last error: {error}. This may indicate a problem with the LSP \
                 server or diagnostic processing. Check logs for details."
            )
        };
        for expected_count in 3..=4u32 {
            match handler.handle(&malformed, &mut reg, identity_uri) {
                NotificationOutcome::Failed {
                    error: e,
                    warning: Some(w),
                } => {
                    assert_eq!(e, error);
                    assert_eq!(
                        w,
                        expected_warning(expected_count),
                        "failure {expected_count} must report a streak of {expected_count}"
                    );
                }
                other => panic!("failure {expected_count} produced {other:?}"),
            }
        }
        assert_eq!(reg.pending_count(), 0, "a failed push queues nothing");

        let good = push_params(
            "file:///a.ts",
            json!([pushed_diagnostic("ok", json!(1), 0)]),
        );
        assert!(matches!(
            handler.handle(&good, &mut reg, identity_uri),
            NotificationOutcome::Registered { .. }
        ));
        assert_eq!(handler.failures().count(), 0);

        match handler.handle(&malformed, &mut reg, identity_uri) {
            NotificationOutcome::Failed { warning, .. } => assert_eq!(
                warning, None,
                "the streak restarted, so one failure cannot warn"
            ),
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    /// End to end through the model-visible formatter: severity, `String(code)`,
    /// `source`, and the 1-based line/column render, all from a raw push.
    #[test]
    fn a_registered_push_renders_through_the_model_visible_summary() {
        let mut handler = PassiveDiagnosticsHandler::new("tsserver");
        let mut reg = LspDiagnosticRegistry::new();
        let params = push_params(
            "file:///proj/a.ts",
            json!([
                pushed_diagnostic("boom", json!(2), 0),
                {
                    "message": "gone",
                    "severity": 3,
                    "range": {
                        "start": { "line": 0, "character": 0 },
                        "end": { "line": 0, "character": 4 },
                    },
                    "code": 7,
                    "source": "ts",
                },
            ]),
        );
        assert_eq!(
            handler.handle(&params, &mut reg, identity_uri),
            NotificationOutcome::Registered {
                files: 1,
                diagnostics: 2
            }
        );
        let delivery = reg.check_for_diagnostics();
        assert_eq!(
            format_diagnostics_summary(&delivery[0].files),
            "a.ts:\n  \u{26a0} [Line 1:1] boom\n  \u{2139} [Line 1:1] gone [7] (ts)"
        );
    }

    /// `mapLSPSeverity`'s switch is JS numeric equality: `3.0` is the number 3
    /// (Info), while `3.5` matches nothing and falls through to `Error`.
    #[test]
    fn severity_matching_is_numeric_equality_like_javascript() {
        let mut handler = PassiveDiagnosticsHandler::new("srv");
        let mut reg = LspDiagnosticRegistry::new();
        let params = push_params(
            "file:///a.ts",
            json!([
                pushed_diagnostic("integral", json!(3.0), 0),
                pushed_diagnostic("fractional", json!(3.5), 1),
                {
                    "message": "absent",
                    "range": {
                        "start": { "line": 2, "character": 0 },
                        "end": { "line": 2, "character": 4 },
                    },
                },
            ]),
        );
        assert!(matches!(
            handler.handle(&params, &mut reg, identity_uri),
            NotificationOutcome::Registered {
                files: 1,
                diagnostics: 3
            }
        ));
        let delivery = reg.check_for_diagnostics();
        assert_eq!(
            delivery[0].files[0]
                .diagnostics
                .iter()
                .map(|d| (d.message.as_str(), d.severity))
                .collect::<Vec<_>>(),
            // The delivery sorts by severity, so the two Errors lead; stability
            // keeps `fractional` before `absent`.
            vec![
                ("fractional", Severity::Error),
                ("absent", Severity::Error),
                ("integral", Severity::Info),
            ]
        );
    }
}
