//! Telemetry — local capture, enablement gates, and the OTLP export seam.
//!
//! Port of the dependency-free parts of `src/utils/telemetry/`:
//! `instrumentation.ts` (env parsing + bootstrap + shutdown timeout),
//! `logger.ts` (`ClaudeCodeDiagLogger`), `events.ts` (`redactIfDisabled`),
//! `pluginTelemetry.ts` (the twin-column privacy builders),
//! `skillLoadedEvent.ts` (the event field list), `betaSessionTracing.ts`
//! (the beta gate + content truncation + hash/dedup logic),
//! `sessionTracing.ts` (the enhanced-telemetry gate and span attribute
//! assembly), and `perfettoTracing.ts` (the whole Chrome Trace Event
//! writer — this one is pure local file output, so it is ported for real).
//!
//! ## What is *not* network here
//!
//! `src/utils/telemetry/instrumentation.ts` is gated twice over in this
//! restored tree: `initializeTelemetry` opens with a bare `return`
//! (`instrumentation.ts:403`) and `isTelemetryEnabled()` is hardcoded
//! `false` (`instrumentation.ts:314-316`), so the OTLP/Prometheus/BigQuery
//! exporter construction below those early-returns is unreachable in the
//! legacy fork. `logOTelEvent` is likewise gutted
//! (`events.ts:25-27`: `void eventName; void metadata; return`).
//!
//! Those bodies are still ported — they are the original product's
//! behaviour — but every byte that would leave the machine goes through the
//! [`OtlpTransport`] seam. Nothing in this module opens a socket, and no test
//! in it can upload anything. `analytics.rs` owns the Datadog/1P record
//! shapes and the privacy-level gate; this module does not duplicate them
//! (see the `Overlap with analytics.rs` note at the bottom of the file).
//!
//! ## Legacy state, pinned
//!
//! Two layers, and only the second one is the real guard:
//!
//! - [`legacy_instrumentation_is_gutted`] and
//!   [`export_gate_never_opens_in_this_fork`] assert this module's own
//!   constants — that the Rust gate is a constant `false` and stays shut for
//!   every environment. Necessary, but they cannot see the TypeScript.
//! - [`legacy_telemetry_dispatch_is_gutted`] (run by test
//!   `legacy_fork_state_is_pinned`) reads the five severs from `src/` on every
//!   `cargo test` — `isTelemetryEnabled`/`initializeTelemetry`/
//!   `isBigQueryMetricsEnabled`/`flushTelemetry` in `instrumentation.ts`,
//!   `logOTelEvent` in `events.ts`, and the `feature('PERFETTO_TRACING')`
//!   eraser plus default-false `isEnabled` in `perfettoTracing.ts`. This is
//!   what makes the "a future re-read of the TypeScript cannot quietly change
//!   what parity means here without a test disagreeing" claim true: restoring
//!   any one sever reddens that test instead of silently making the parked
//!   emitter live-by-accident. (Until this lane, the claim above was backed
//!   only by the Rust-side assertions — the sibling `analytics.rs` had the
//!   disk-side pin, this module did not.)
//!
//! ## Wiring verdict: this module stays unreachable ON PURPOSE (2026-10-13)
//!
//! The question this module owed an answer to was whether an orphaned 5.4k-line
//! telemetry port is an unfinished migration or a correct one. It is correct,
//! and the evidence is in the TypeScript, not in the Rust:
//!
//! - The customer OTLP path cannot run. `isTelemetryEnabled` is `return false`
//!   (`instrumentation.ts:314-316`), `initializeTelemetry` opens with a bare
//!   `return` (`:402-403`), `isBigQueryMetricsEnabled` is `return false`
//!   (`:326-328`) with its only consumer below the early return (`:447`), and
//!   `logOTelEvent` is `void eventName; void metadata; return`
//!   (`events.ts:21-27`).
//! - The internal analytics path cannot run either, and that is the part
//!   `analytics.rs` mirrors: `logEvent`/`logEventAsync`/`attachAnalyticsSink`
//!   all return before doing anything (`src/services/analytics/index.ts:95-97`,
//!   `:141-143`, `:159-161`), `initializeAnalyticsSink()` attaches a
//!   deliberately-empty sink (`sink.ts:108-113`), `initializeAnalyticsGates()`
//!   hardcodes the Datadog gate to `false` (`sink.ts:96-98`), and the 1P
//!   exporter's `export()` acknowledges the batch without ever calling
//!   `doExport` — which has zero call sites, so the `axios.post(this.endpoint)`
//!   at `firstPartyEventLoggingExporter.ts:579` is unreachable.
//! - Confirmed by execution, not by reading: importing the real
//!   `src/services/analytics/index.ts` under bun, attaching a recording sink,
//!   and calling `logEvent` + `logEventAsync` yields zero sink invocations.
//!   The same holds for the `src/utils/telemetry/` surface: its importers are
//!   real (`init.ts:311` calls `initializeTelemetry`, nine files call
//!   `logOTelEvent`, six import `sessionTracing`, `runAgent.ts:76-79` imports
//!   the Perfetto registry) but every one of them lands on a body that returns
//!   early or a gate that is false unless the user opts in by name.
//!
//! So legacy's *default* for telemetry in this restored tree is OFF, and off
//! independently at each layer — the no-op public API, the never-attached sink,
//! the false gate, and an exporter that acknowledges without sending. A Rust
//! module that reached the network "for parity" would make this fork phone home
//! on occasions the spec does not. That is the harder failure, so it is
//! forbidden structurally rather than by convention: [`export_pending`] is the
//! only route from a queued batch to an [`OtlpTransport`], it refuses on
//! [`export_gate`] before touching the transport, and
//! `network_nothing_in_this_module_reaches_a_network` fails the build if any
//! HTTP or socket client is ever named in non-test code here.
//!
//! One correction worth having on the record rather than in a comment: the
//! Perfetto trace writer (`perfettoTracing.ts`, ported as [`PerfettoTracer`])
//! looks like the exception — it is gated on its own env var
//! (`CLAUDE_CODE_PERFETTO_TRACE`, read at `perfettoTracing.ts:254`) and never
//! consults `isTelemetryEnabled`, so the OTLP hardcodes do not shut it down.
//! And its only initializer call is `instrumentation.ts:433`, *below* the bare
//! `return` at `:403`. But the initializer call site is the *weaker* of the two
//! reasons it is inert here, and this module said otherwise until lane
//! r55b-tel: the enabling block at `:260` is wrapped in
//! `feature('PERFETTO_TRACING')`, which measures **falsy** in this restore
//! (`.tmp-vim-probe/telemetry-inert-oracle.ts` under bun; output saved to
//! `.lane/telemetry-inert-oracle.json`). The probe called
//! `initializePerfettoTracing()` DIRECTLY, with `CLAUDE_CODE_PERFETTO_TRACE=1`
//! set by hand, bypassing the missing call site entirely, and still got
//! `enabled_after_init: false`, `startToolPerfettoSpan() -> ""`, and
//! `getPerfettoEvents().length === 0`. So `isEnabled` stays `false`
//! (`perfettoTracing.ts:94`) and `isPerfettoTracingEnabled()` (`:384`) is false
//! because the code that would set it never runs — for the shipped external
//! build the source says so outright (`:259` "entire block removed from external
//! builds"), and in this restore it measures falsy — not merely because nothing
//! calls the initializer. That distinction matters for the seam below: passing
//! `true` for `feature_perfetto_tracing` would arm the writer with no legacy
//! counterpart, so a startup call site must pass `false`. Nothing here runs by
//! default at all — which is why the fourth fact is the strongest form
//! of the conclusion: [`PerfettoTracer`] does file I/O only, and only after a
//! caller explicitly invokes [`PerfettoTracer::enable`], so the local-trace
//! capability is preserved as reachable-if-wired without any of it being wired.

use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};

// ---------------------------------------------------------------------------
// Small shared primitives
// ---------------------------------------------------------------------------

/// `isEnvTruthy` (`src/utils/envUtils.ts:32-37`). Re-exported here rather
/// than re-derived: `analytics::is_env_truthy` already carries the
/// JS-trim/Unicode parity tests.
pub use crate::analytics::is_env_truthy;

/// `isEnvDefinedFalsy` (`src/utils/envUtils.ts:39-47`).
///
/// Three separate early-returns worth keeping distinct: `undefined` is false,
/// `''`/`'0'`-falsy strings are false (the `if (!envVar) return false` arm at
/// `:44`), and only the four literal spellings are "defined falsy". So
/// `DISABLE_TELEMETRY-style` presence semantics do NOT apply here —
/// `isEnvDefinedFalsy("maybe")` is false.
pub fn is_env_defined_falsy(raw: Option<&str>) -> bool {
    let Some(value) = raw else { return false };
    if value.is_empty() {
        return false;
    }
    let normalized = value.trim().to_lowercase();
    matches!(normalized.as_str(), "0" | "false" | "no" | "off")
}

/// `djb2Hash` (`src/utils/hash.ts:7-13`).
///
/// The JS loop iterates **UTF-16 code units** (`charCodeAt`), and every step
/// is truncated to a signed 32-bit int by `| 0`. Rust's `chars()` yields
/// scalar values, which differ from code units for anything outside the BMP —
/// hence the explicit UTF-16 encoding here. Getting this wrong changes the
/// Perfetto thread ids, so the non-BMP case is asserted in the tests.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn djb2_hash(s: &str) -> i32 {
    let mut hash: i32 = 0;
    for unit in s.encode_utf16() {
        let code = unit as i32;
        // `<<` in JS is ToInt32-then-shift-then-ToInt32, i.e. the low 32 bits
        // of a left shift - exactly `wrapping_shl`, whose shift amount is taken
        // mod 32 (5 < 32, so no rotation). `-` and `+` wrap the same way.
        hash = hash.wrapping_shl(5).wrapping_sub(hash).wrapping_add(code);
    }
    hash
}

/// `stringToNumericHash` (`perfettoTracing.ts:128-130`):
/// `Math.abs(djb2Hash(str)) || 1`.
///
/// `Math.abs` operates on doubles, so `Math.abs(-2147483648)` is the positive
/// `2147483648` — an i32 cannot hold that, which is why the widening to i64
/// happens before the absolute value.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn string_to_numeric_hash(s: &str) -> i64 {
    let wide = i64::from(djb2_hash(s));
    let abs = wide.abs();
    if abs == 0 { 1 } else { abs }
}

/// SHA-256 hex of `content`, lowercase.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn sha256_hex(content: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Reads an environment variable as a lossy string, matching the JS
/// `process.env.X` shape (present-or-undefined, never an error).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn process_env() -> impl Fn(&str) -> Option<String> {
    |name: &str| std::env::var(name).ok()
}

/// `parseInt(x, 10)` — the explicit-radix form, used by
/// `CLAUDE_CODE_PERFETTO_WRITE_INTERVAL_S` (`perfettoTracing.ts:285-288`).
///
/// Measured against Node: `"12abc"` -> 12, `"  30 "` -> 30, `"-5"` -> -5,
/// `"+7"` -> 7, and `"0x10"` -> **0** (radix 10 stops after the leading `0`; it
/// is not read as hex). A sign is only accepted when a digit follows it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn parse_int_radix10(input: &str) -> Option<i64> {
    let trimmed = input.trim_start();
    let (sign, digits) = match trimmed.as_bytes().first() {
        Some(b'+') => (1, &trimmed[1..]),
        Some(b'-') => (-1, &trimmed[1..]),
        _ => (1, trimmed),
    };
    let mut end = 0;
    for (i, c) in digits.char_indices() {
        if c.is_ascii_digit() {
            end = i + c.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        return None;
    }
    digits[..end].parse::<i64>().ok().map(|v| sign * v)
}

/// `parseInt(x)` — the **no-radix** form, which is what every OTEL interval
/// knob uses (`instrumentation.ts:122-125`, `:508-510`, `:569-572`,
/// `:615-618`, `:635-637`). The difference from radix-10 is observable on one
/// input class: a `0x`/`0X` prefix is read as hexadecimal.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn parse_int_auto(input: &str) -> Option<i64> {
    let trimmed = input.trim_start();
    let (sign, rest) = match trimmed.as_bytes().first() {
        Some(b'+') => (1, &trimmed[1..]),
        Some(b'-') => (-1, &trimmed[1..]),
        _ => (1, trimmed),
    };
    if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        let mut end = 0;
        for (i, c) in hex.char_indices() {
            if c.is_ascii_hexdigit() {
                end = i + c.len_utf8();
            } else {
                break;
            }
        }
        if end > 0 {
            return i64::from_str_radix(&hex[..end], 16).ok().map(|v| sign * v);
        }
        // "0x" with no digits after it parses as NaN in JS.
        return None;
    }
    parse_int_radix10(input)
}

// ---------------------------------------------------------------------------
// instrumentation.ts — exporter selection and OTLP header parsing
// ---------------------------------------------------------------------------

/// `parseExporterTypes` (`instrumentation.ts:111-118`).
///
/// Order matters and is exactly the JS chain: trim the whole value, split on
/// `,`, drop empty segments, trim each, drop `none`. Note the first
/// `.filter(Boolean)` runs on the *untrimmed* segment, so `" none "` survives
/// the emptiness filter and is dropped only by the later `!== 'none'` compare
/// after trimming — which is why `"none"` and `" none , x "` both resolve the
/// same way.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn parse_exporter_types(value: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    for segment in value.unwrap_or("").trim().split(',') {
        if segment.is_empty() {
            continue;
        }
        let trimmed = segment.trim();
        if trimmed != "none" {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// The exporter-selection env vars, in the order `initializeTelemetry`
/// consults them (`instrumentation.ts:121`, `:208`, `:264`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const EXPORTER_SELECTION_VARS: [&str; 3] = [
    "OTEL_METRICS_EXPORTER",
    "OTEL_LOGS_EXPORTER",
    "OTEL_TRACES_EXPORTER",
];

/// `bootstrapTelemetry` (`instrumentation.ts:87-107`) expressed as the diff it
/// applies to an env map, rather than as mutation of the process.
///
/// Legacy deletes the `ANT_OTEL_*` variants, forces the three exporter vars to
/// `none`, deletes the protocol/endpoint/headers trio plus the beta and
/// CLAUDE_CODE_ENABLE_TELEMETRY switches. Returning the operations keeps this
/// testable and lets `main.rs` decide whether to apply them to the real
/// process (legacy does, and only for ant users on startup).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn bootstrap_telemetry_ops(user_type: Option<&str>) -> Vec<EnvOp> {
    let mut ops = Vec::new();
    if user_type == Some("ant") {
        for name in [
            "ANT_OTEL_METRICS_EXPORTER",
            "ANT_OTEL_LOGS_EXPORTER",
            "ANT_OTEL_TRACES_EXPORTER",
            "ANT_OTEL_EXPORTER_OTLP_PROTOCOL",
            "ANT_OTEL_EXPORTER_OTLP_ENDPOINT",
            "ANT_OTEL_EXPORTER_OTLP_HEADERS",
        ] {
            ops.push(EnvOp::Unset(name.to_string()));
        }
    }
    for name in EXPORTER_SELECTION_VARS {
        ops.push(EnvOp::Set(name.to_string(), "none".to_string()));
    }
    for name in [
        "OTEL_EXPORTER_OTLP_PROTOCOL",
        "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL",
        "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL",
        "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL",
        "OTEL_EXPORTER_OTLP_ENDPOINT",
        "OTEL_EXPORTER_OTLP_HEADERS",
        "BETA_TRACING_ENDPOINT",
        "ENABLE_BETA_TRACING_DETAILED",
        "CLAUDE_CODE_ENABLE_TELEMETRY",
    ] {
        ops.push(EnvOp::Unset(name.to_string()));
    }
    ops
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum EnvOp {
    Set(String, String),
    Unset(String),
}

/// `parseOtelHeadersEnvVar` (`instrumentation.ts:691-703`).
///
/// `k=v,k2=v2` with a `String::split('=')` that keeps everything after the
/// first `=` in the value (`valueParts.join('=')`), and entries with no `=`
/// (or an empty key) skipped. Insertion order is not preserved — legacy
/// returns a JS object, and the only consumer merges it as headers.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn parse_otel_headers_env_var(value: Option<&str>) -> HashMap<String, String> {
    let mut headers = HashMap::new();
    let Some(raw) = value else { return headers };
    for pair in raw.split(',') {
        let mut parts = pair.split('=');
        let key = parts.next().unwrap_or("");
        let value_parts: Vec<&str> = parts.collect();
        if !key.is_empty() && !value_parts.is_empty() {
            headers.insert(
                key.trim().to_string(),
                value_parts.join("=").trim().to_string(),
            );
        }
    }
    headers
}

/// `DEFAULT_*_EXPORT_INTERVAL_MS` (`instrumentation.ts:69-71`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEFAULT_METRICS_EXPORT_INTERVAL_MS: i64 = 60_000;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEFAULT_LOGS_EXPORT_INTERVAL_MS: i64 = 5_000;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEFAULT_TRACES_EXPORT_INTERVAL_MS: i64 = 5_000;

/// `parseInt(process.env.X || DEFAULT)` for the three interval knobs.
///
/// The JS `||` falls through on the empty string, so `OTEL_METRIC_EXPORT_INTERVAL=''`
/// yields the default while `='abc'` yields `NaN` — which the SDK treats as a
/// broken timer. That NaN is surfaced as `Err` here so the caller can decide,
/// and the default is only used when the var is unset **or** empty. No-radix
/// `parseInt`, matching every call site in `instrumentation.ts`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn parse_export_interval(
    value: Option<&str>,
    default_ms: i64,
) -> Result<i64, IntervalParseError> {
    // The `||` in `process.env.X || DEFAULT` tests the RAW value, so only a
    // genuinely empty (or absent) string reaches the default. `"   "` is
    // truthy in JS and therefore goes on to produce NaN — a whitespace-only
    // setting is an error, not a default.
    let raw = value.unwrap_or("");
    if raw.is_empty() {
        return Ok(default_ms);
    }
    match parse_int_auto(raw) {
        Some(parsed) => Ok(parsed),
        None => Err(IntervalParseError::NotANumber(raw.to_string())),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum IntervalParseError {
    /// `parseInt('abc')` -> `NaN`; legacy hands that to the SDK reader options.
    NotANumber(String),
}

/// `CLAUDE_CODE_OTEL_SHUTDOWN_TIMEOUT_MS` (`instrumentation.ts:508-510`,
/// `:635-637`): `parseInt(x || '2000')`.
///
/// Note what this is **not**: a NaN input does *not* fall back to 2000. The
/// `||` guards only the empty/absent case, so
/// `CLAUDE_CODE_OTEL_SHUTDOWN_TIMEOUT_MS=nonsense` leaves legacy holding `NaN`
/// and passing it to `setTimeout` (which treats it as 1ms). `None` models that
/// NaN so the caller can reproduce the behaviour rather than silently
/// defaulting it away.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn otel_shutdown_timeout_ms(value: Option<&str>) -> Option<i64> {
    let raw = value.unwrap_or("");
    if raw.is_empty() {
        return Some(2000);
    }
    parse_int_auto(raw)
}

/// The `Unknown protocol ...` / `Unknown exporter type ...` throws from the
/// three exporter factories (`instrumentation.ts:179-192`, `:248-256`,
/// `:299-307`). The four message shapes differ in which env var they name and
/// whether they report the protocol or the type, so each string is carried
/// verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ExporterConfigError {
    pub message: String,
}

impl std::fmt::Display for ExporterConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExporterConfigError {}

/// `process.env.SIGNAL?.trim() || process.env.GENERIC?.trim()`
/// (`instrumentation.ts:149-151`, `:210-212`, `:271-273`).
///
/// This is NOT `Option::or`. `||` tests the **trimmed** left operand, so a
/// signal-specific var set to `""` (or `"  "`) is falsy and the generic var
/// still wins — and if both are empty/absent the result is `undefined`, which
/// the throw site prints as the empty string.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn protocol_chain(signal: Option<&str>, generic: Option<&str>) -> Option<String> {
    if let Some(value) = signal {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    generic.map(|value| value.trim().to_string())
}

/// `getOtlpReaders`' protocol switch (`instrumentation.ts:148-183`), reduced
/// to the validation it performs. `console` and `prometheus` resolve locally
/// (the console variants just format to a sink); only `otlp` needs a
/// transport, which the caller supplies through [`OtlpTransport`].
///
/// Metrics is the only signal that accepts `prometheus` (`:184-188`), and the
/// only one whose unknown-TYPE message blames the PROTOCOL variables
/// (`:190-192`). Both quirks are in the source and are reproduced here.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn resolve_metrics_exporters(
    exporter_value: Option<&str>,
    generic_protocol: Option<&str>,
    signal_protocol: Option<&str>,
) -> Result<Vec<ResolvedExporter>, ExporterConfigError> {
    resolve_exporters(
        exporter_value,
        protocol_chain(signal_protocol, generic_protocol).as_deref(),
        "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL or OTEL_EXPORTER_OTLP_PROTOCOL",
        "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL or OTEL_EXPORTER_OTLP_PROTOCOL",
        true,
    )
}

/// `getOtlpLogExporters` (`instrumentation.ts:207-261`). Prometheus is not a
/// logs exporter, so `prometheus` is an unknown *type* here, and that message
/// correctly names `OTEL_LOGS_EXPORTER` (`:254-256`). The protocol is read
/// once, outside the loop, at `:210-212`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn resolve_log_exporters(
    exporter_value: Option<&str>,
    generic_protocol: Option<&str>,
    signal_protocol: Option<&str>,
) -> Result<Vec<ResolvedExporter>, ExporterConfigError> {
    resolve_exporters(
        exporter_value,
        protocol_chain(signal_protocol, generic_protocol).as_deref(),
        "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL or OTEL_EXPORTER_OTLP_PROTOCOL",
        "OTEL_LOGS_EXPORTER",
        false,
    )
}

/// `getOtlpTraceExporters` (`instrumentation.ts:263-312`). Unlike logs, traces
/// read the protocol *inside* the loop at `:271-273`, which is invisible
/// through this pure signature but explains why upstream the two differ in
/// shape.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn resolve_trace_exporters(
    exporter_value: Option<&str>,
    generic_protocol: Option<&str>,
    signal_protocol: Option<&str>,
) -> Result<Vec<ResolvedExporter>, ExporterConfigError> {
    resolve_exporters(
        exporter_value,
        protocol_chain(signal_protocol, generic_protocol).as_deref(),
        "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL or OTEL_EXPORTER_OTLP_PROTOCOL",
        "OTEL_TRACES_EXPORTER",
        false,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum ResolvedExporter {
    Console,
    Otlp(OtlpProtocol),
    Prometheus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum OtlpProtocol {
    Grpc,
    HttpJson,
    HttpProtobuf,
}

/// Shared body of the three exporter factories. All six throw sites in
/// `instrumentation.ts` share the template `Unknown {protocol|exporter type}
/// set in {LIST} env var: {value}`, so only the variable LIST and whether
/// `prometheus` is legal differ per signal.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn resolve_exporters(
    exporter_value: Option<&str>,
    protocol: Option<&str>,
    protocol_var_list: &str,
    unknown_type_var_list: &str,
    allow_prometheus: bool,
) -> Result<Vec<ResolvedExporter>, ExporterConfigError> {
    let mut out = Vec::new();
    for kind in parse_exporter_types(exporter_value) {
        match kind.as_str() {
            "console" => out.push(ResolvedExporter::Console),
            "prometheus" if allow_prometheus => out.push(ResolvedExporter::Prometheus),
            "otlp" => {
                // Already trimmed by `protocol_chain`; `None` is the legacy
                // `undefined`, which the switch has no arm for and the
                // template literal prints as "".
                let protocol = protocol.unwrap_or_default();
                out.push(match protocol {
                    "grpc" => ResolvedExporter::Otlp(OtlpProtocol::Grpc),
                    "http/json" => ResolvedExporter::Otlp(OtlpProtocol::HttpJson),
                    "http/protobuf" => ResolvedExporter::Otlp(OtlpProtocol::HttpProtobuf),
                    other => {
                        return Err(ExporterConfigError {
                            message: format!(
                                "Unknown protocol set in {protocol_var_list} env var: {other}"
                            ),
                        });
                    }
                });
            }
            other => {
                return Err(ExporterConfigError {
                    message: format!(
                        "Unknown exporter type set in {unknown_type_var_list} env var: {other}"
                    ),
                });
            }
        }
    }
    Ok(out)
}

/// The OTLP wire endpoints legacy builds for the beta path
/// (`instrumentation.ts:347-353`): `{endpoint}/v1/traces` and
/// `{endpoint}/v1/logs`. Kept here so the seam and the tests agree on the
/// path suffixes instead of each inventing one.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn beta_traces_url(endpoint: &str) -> String {
    format!("{endpoint}/v1/traces")
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn beta_logs_url(endpoint: &str) -> String {
    format!("{endpoint}/v1/logs")
}

/// The `MeterProvider`/`LoggerProvider` identity strings legacy registers
/// (`instrumentation.ts:385`, `:543`, `:582-586`, `sessionTracing.ts:153`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const METER_NAME: &str = "com.anthropic.claude_code";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const EVENT_LOGGER_NAME: &str = "com.anthropic.claude_code.events";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TRACER_NAME: &str = "com.anthropic.claude_code.tracing";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TRACER_VERSION: &str = "1.0.0";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SERVICE_NAME: &str = "claude-code";

// ---------------------------------------------------------------------------
// The network seam
// ---------------------------------------------------------------------------

/// One batch of telemetry records, already serialised to the OTLP-ish JSON
/// legacy would POST. Held as `Value` so this module needs no protobuf.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TelemetryBatch {
    pub signal: TelemetrySignal,
    pub payload: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TelemetrySignal {
    Metrics,
    Logs,
    Traces,
}

impl TelemetrySignal {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metrics => "metrics",
            Self::Logs => "logs",
            Self::Traces => "traces",
        }
    }
}

/// The only exit from this module to a network. Every implementation the tests
/// use records in memory; the production implementation lives with the
/// transport lane, not here, so a telemetry change can never add an upload by
/// accident.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait OtlpTransport: Send + Sync {
    fn export(&self, batch: TelemetryBatch) -> Result<(), String>;
    fn flush(&self) -> Result<(), String> {
        Ok(())
    }
    fn shutdown(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Test/demo transport: keeps every batch it is handed.
#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RecordingTransport {
    batches: std::sync::Mutex<Vec<TelemetryBatch>>,
    fail_with: Option<String>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl RecordingTransport {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self::default()
    }

    pub fn failing(error: impl Into<String>) -> Self {
        Self {
            fail_with: Some(error.into()),
            ..Default::default()
        }
    }

    pub fn batches(&self) -> Vec<TelemetryBatch> {
        self.batches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn batch_count(&self) -> usize {
        self.batches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

impl OtlpTransport for RecordingTransport {
    fn export(&self, batch: TelemetryBatch) -> Result<(), String> {
        if let Some(error) = &self.fail_with {
            return Err(error.clone());
        }
        self.batches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(batch);
        Ok(())
    }
}

/// The OTLP queue keeps the newest batches when a caller outruns the exit
/// flush. Bound it so a disabled or temporarily unavailable transport cannot
/// turn a long-lived process into an unbounded buffer.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_PENDING_TELEMETRY_BATCHES: usize = 256;

/// Batches a caller may want to hand to a transport at shutdown. Drains in
/// insertion order and evicts the oldest batch at the cap, counting the loss.
#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PendingExport {
    batches: VecDeque<TelemetryBatch>,
    dropped: usize,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl PendingExport {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn push(&mut self, batch: TelemetryBatch) {
        self.batches.push_back(batch);
        if self.batches.len() > MAX_PENDING_TELEMETRY_BATCHES {
            self.batches.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    pub fn len(&self) -> usize {
        self.batches.len()
    }

    pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    pub fn drain(&mut self) -> Vec<TelemetryBatch> {
        self.batches.drain(..).collect()
    }

    /// Batches evicted because [`MAX_PENDING_TELEMETRY_BATCHES`] was reached.
    pub fn dropped_count(&self) -> usize {
        self.dropped
    }

    /// Flush every batch, returning the first transport error but never
    /// re-queuing: legacy's exporters drop on failure after logging the
    /// diagnosis through `ClaudeCodeDiagLogger`.
    pub fn flush_with(&mut self, transport: &dyn OtlpTransport) -> Result<usize, String> {
        let mut sent = 0;
        for batch in self.drain() {
            transport.export(batch)?;
            sent += 1;
        }
        Ok(sent)
    }
}

// ---------------------------------------------------------------------------
// The inertness gate — why nothing is ever handed to `flush_with`
// ---------------------------------------------------------------------------

/// The reason the telemetry export path is closed. One variant per independent
/// layer that legacy closes, so a caller can tell *which* protection fired
/// instead of getting a bare `false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum InertReason {
    /// `isTelemetryEnabled()` is a literal `return false`
    /// (`instrumentation.ts:314-316`) and `initializeTelemetry()` opens with a
    /// bare `return` (`:402-403`), so no customer exporter is ever constructed
    /// and the emitter never reaches a transport. This is the parity answer:
    /// it does not depend on the environment, which is exactly why it comes
    /// first.
    LegacyEmitterIsGutted,
    /// `DISABLE_TELEMETRY` or `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` is
    /// set (`privacyLevel.ts:20-28`). Ownership note: the level itself lives in
    /// `analytics::get_privacy_level`, so this is the *user's* opt-out, layered
    /// under the product's, and it would still bind if
    /// [`InertReason::LegacyEmitterIsGutted`] were ever removed.
    PrivacyLevelOptOut,
    /// Every signal resolved to no exporter (`OTEL_*_EXPORTER=none` or unset
    /// with the `resolve_*_exporters` rules above), so there is nothing to
    /// export to even in principle.
    NoExporterConfigured,
}

/// The outcome of asking the export path to drain a queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ExportReport {
    /// Batches handed to a transport. `export_gate` is closed in every
    /// reachable configuration of this fork, so this is always `0` — and
    /// `network_nothing_in_this_module_reaches_a_network` plus
    /// `export_gate_is_closed_with_the_disable_envs_unset` fail the build if it
    /// ever stops being zero by accident.
    pub attempted: usize,
    /// Batches that were pending when the request came in. They are dropped,
    /// matching legacy, whose exporters acknowledge the batch and move on
    /// (`firstPartyEventLoggingExporter.ts:277-296`).
    pub dropped: usize,
    pub reason: Option<InertReason>,
}

/// The three env vars `initializeTelemetry` reads to decide whether to build
/// any exporter at all (`instrumentation.ts:121`, `:208`, `:264` — the same
/// names as [`EXPORTER_SELECTION_VARS`]).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn any_exporter_requested(env: &dyn Fn(&str) -> Option<String>) -> bool {
    EXPORTER_SELECTION_VARS
        .iter()
        .any(|name| !parse_exporter_types(env(name).as_deref()).is_empty())
}

/// The two environment-dependent layers of [`export_gate`], split out because
/// the first layer of the real gate is a constant and would otherwise make them
/// untestable. A lane that un-guts the emitter must not also re-derive the
/// opt-out: it gets both checks by calling [`export_gate`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) fn privacy_and_exporter_gate(
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(), InertReason> {
    if crate::analytics::is_telemetry_disabled(env) {
        return Err(InertReason::PrivacyLevelOptOut);
    }
    if !any_exporter_requested(env) {
        return Err(InertReason::NoExporterConfigured);
    }
    Ok(())
}

/// The single decision point of this module's export path, evaluated in legacy's
/// precedence order: what the product hardcodes, then what the user opted out
/// of, then what the environment actually asks for.
///
/// `Ok(())` requires the emitter to be *not* gutted. Because
/// [`is_telemetry_enabled`] is a constant `false` in this fork, `export_gate`
/// returns `Err(LegacyEmitterIsGutted)` for **every** input, including a fully
/// configured `OTEL_*` environment — which is the parity behaviour, not a
/// placeholder. The two later checks exist so that flipping
/// [`is_telemetry_enabled`] to a real implementation cannot silently ship a
/// telemetry sender that ignores `DISABLE_TELEMETRY`; they are pinned directly
/// by [`privacy_and_exporter_gate`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn export_gate(env: &dyn Fn(&str) -> Option<String>) -> Result<(), InertReason> {
    if !is_telemetry_enabled(env("CLAUDE_CODE_ENABLE_TELEMETRY").as_deref()) {
        return Err(InertReason::LegacyEmitterIsGutted);
    }
    privacy_and_exporter_gate(env)
}

/// The drain itself, given an already-resolved gate decision.
///
/// Split out of [`export_pending`] so that a handle which resolved the gate
/// once at install time ([`InstalledTelemetry::flush`]) and a caller that
/// re-reads the environment share one implementation of "attempt everything or
/// drop everything, never re-queue". The two must not diverge, because the
/// safety property belongs to this body, not to whichever entry point reached
/// it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn drain_pending(
    pending: &mut PendingExport,
    transport: &dyn OtlpTransport,
    gate: Result<(), InertReason>,
) -> ExportReport {
    let dropped = pending.len();
    match gate {
        Ok(()) => match pending.flush_with(transport) {
            Ok(attempted) => ExportReport {
                attempted,
                dropped: dropped - attempted,
                reason: None,
            },
            Err(_error) => ExportReport {
                // `flush_with` drains before it fails, so every batch was
                // still attempted; legacy's `ClaudeCodeDiagLogger` would be
                // told, and this module has no console of its own.
                attempted: dropped,
                dropped: 0,
                reason: None,
            },
        },
        Err(reason) => {
            // Dropped, not re-queued — legacy's exporters acknowledge and
            // discard rather than growing the queue on a closed path.
            let _ = pending.drain();
            ExportReport {
                attempted: 0,
                dropped,
                reason: Some(reason),
            }
        }
    }
}

/// Drain `self` through `transport` **if and only if** [`export_gate`] opens.
///
/// This is the only function in the module that takes a queue and a transport
/// together, which is what makes the seam the enforcement point rather than a
/// suggestion: `PendingExport::flush_with` stays available for the seam's own
/// tests, but production code reaching for a telemetry send has to come through
/// here, where the gate is checked. `pub(crate)` so the orchestrator's insert
/// into `main.rs` (if any lane ever gets one) is one line.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) fn export_pending(
    pending: &mut PendingExport,
    transport: &dyn OtlpTransport,
    env: &dyn Fn(&str) -> Option<String>,
) -> ExportReport {
    drain_pending(pending, transport, export_gate(env))
}

// ---------------------------------------------------------------------------
// The install seam — one call site's worth of arming
// ---------------------------------------------------------------------------

/// What a startup call site does with this module.
///
/// Legacy's startup entry is `initializeTelemetryAfterTrust()`
/// (`src/entrypoints/init.ts:247`), reached from `interactiveHelpers.tsx:190`
/// and `main.tsx:2603` after the trust dialog, which funnels through
/// `doInitializeTelemetry` (`:288`) to `initializeTelemetry()`
/// (`instrumentation.ts:402`). This type is the Rust equivalent of that one
/// call: it evaluates the gates once, at the moment legacy would, and hands
/// back the state the rest of the program needs plus the exit path that
/// drains it.
///
/// Three deliberate non-inventions:
///
/// * It does **not** open the OTLP path. [`export_gate`] is called verbatim,
///   so [`InstalledTelemetry::gate`] is
///   `Err(InertReason::LegacyEmitterIsGutted)` in every configuration of this
///   fork — matching `isTelemetryEnabled` being `return false`
///   (`instrumentation.ts:314-316`) and the bare `return` at `:403`. There is
///   no flag here that flips it, and a caller cannot pass one.
/// * It does **not** call [`bootstrap_telemetry_ops`]. Legacy's
///   `bootstrapTelemetry` (`instrumentation.ts:87-107`) has zero call sites in
///   `src/` (the only other mention is a comment at `:410`), so applying its
///   env writes at startup would be behaviour the spec does not have.
/// * It does **not** enforce [`otel_shutdown_timeout_ms`]. Legacy races its
///   provider shutdowns against that value (`:653-656`); the race bounds a
///   network await this seam cannot perform, because no `OtlpTransport`
///   implementation lives in this module. The value is read and reported so
///   the lane that owns the transport can apply it.
///
/// What it *would* arm, if its caller passed the flag on, is the local Perfetto
/// trace writer. Legacy gates that writer on `CLAUDE_CODE_PERFETTO_TRACE`
/// (`perfettoTracing.ts:254`) and never consults `isTelemetryEnabled`, so the
/// OTLP hardcodes are not what closes it — but it is closed here anyway, by the
/// `feature('PERFETTO_TRACING')` eraser at `:260`, which measures falsy in this
/// restore. The initializer's position below `initializeTelemetry`'s early
/// return (`instrumentation.ts:433`) is the *second* reason, not the only one:
/// measured (`.lane/telemetry-inert-oracle.json`), calling
/// `initializePerfettoTracing()` directly with the env var set still leaves the
/// tracer disabled and its event list empty. So the honest call at a startup
/// site passes `feature_perfetto_tracing = false`, which arms nothing and makes
/// this seam a report rather than an action — see the module-level wiring
/// verdict and the note above `mod telemetry;` in `main.rs` for why no call site
/// is being added.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct InstalledTelemetry {
    /// The install-time gate decision, kept so `queue` and the exit path can
    /// report *why* they refused without re-reading the environment.
    gate: Result<(), InertReason>,
    /// `Some` only if the caller injected a transport. Nothing in this crate
    /// supplies one: `OtlpTransport` has exactly one implementor
    /// (`RecordingTransport`), so with `None` the OTLP path is closed twice
    /// over — by the gate and by the absence of anything to send through.
    transport: Option<std::sync::Arc<dyn OtlpTransport>>,
    pending: PendingExport,
    /// Batches `queue` refused. Counted rather than silently discarded,
    /// because a caller that arms telemetry wants to know it lost data even
    /// when the loss is the correct behaviour.
    refused: usize,
    perfetto: PerfettoEnable,
    shutdown_timeout_ms: Option<i64>,
}

/// The full return of [`install`]: the handle plus the tracer.
///
/// The tracer is handed out rather than kept, because the module's documented
/// ownership is `Mutex<PerfettoTracer>` owned by `main.rs` (see
/// [`PerfettoTracer`]). The caller moves this into that mutex and gives it
/// back at exit; the enable decision is already made, so it happens once.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct Installation {
    pub telemetry: InstalledTelemetry,
    /// `initializePerfettoTracing`'s effect (`perfettoTracing.ts:253-283`):
    /// `enabled`, `start_time_ms`, `trace_path`, `session_id` and the
    /// main-agent metadata event — or a disabled tracer that no-ops forever.
    pub tracer: PerfettoTracer,
    /// `true` when the local trace writer is live, i.e.
    /// `!matches!(tracer.enabled, false)`. Kept as a field so the startup
    /// report can print the decision without reaching into the tracer.
    pub perfetto_enabled: bool,
}

/// Ask this module to start. Exactly the shape of work
/// `initializeTelemetryAfterTrust` does that survives the fork's early returns.
///
/// * `env` — the same environment legacy reads. In production that is
///   [`process_env`]; tests pass a lookup table.
/// * `feature_perfetto_tracing` — the build-time `feature('PERFETTO_TRACING')`
///   macro (`perfettoTracing.ts:260`). This crate has no such macro, so the
///   flag is a parameter, exactly as it is for
///   [`perfetto_enable_decision`] and [`is_enhanced_telemetry_enabled`].
/// * `transport` — the OTLP exit, injected rather than constructed here
///   ([`OtlpTransport`]'s contract: "the production implementation lives with
///   the transport lane, not here").
/// * `config_home` / `session_id` / `now_ms` — the same three inputs
///   [`PerfettoTracer::initialize`] takes, for the same reasons (no ambient
///   process state in this module).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn install(
    env: &dyn Fn(&str) -> Option<String>,
    feature_perfetto_tracing: bool,
    transport: Option<std::sync::Arc<dyn OtlpTransport>>,
    config_home: &std::path::Path,
    session_id: &str,
    now_ms: i64,
) -> Installation {
    let gate = export_gate(env);
    let shutdown_timeout_ms =
        otel_shutdown_timeout_ms(env("CLAUDE_CODE_OTEL_SHUTDOWN_TIMEOUT_MS").as_deref());

    let perfetto_env = env("CLAUDE_CODE_PERFETTO_TRACE");
    let decision = perfetto_enable_decision(perfetto_env.as_deref(), feature_perfetto_tracing);
    let mut tracer = PerfettoTracer::new(now_ms);
    let armed = tracer.initialize(
        perfetto_env.as_deref(),
        feature_perfetto_tracing,
        config_home,
        session_id,
        now_ms,
    );
    // `PerfettoTracer::initialize` and `perfetto_enable_decision` consume the
    // same two inputs, so a disagreement would mean the report and the tracer
    // no longer describe one decision. Asserted rather than assumed because
    // this function returns both.
    debug_assert_eq!(
        armed,
        !matches!(decision, PerfettoEnable::Disabled),
        "install's reported decision and the tracer's own state must agree"
    );

    Installation {
        telemetry: InstalledTelemetry {
            gate,
            transport,
            pending: PendingExport::default(),
            refused: 0,
            perfetto: decision,
            shutdown_timeout_ms,
        },
        tracer,
        perfetto_enabled: armed,
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl InstalledTelemetry {
    /// A session whose export gate is open. Test-only on purpose: the only
    /// production route to a gate decision is [`install`] -> [`export_gate`],
    /// and this fork's gate is a constant. Keeping the armed state behind
    /// `#[cfg(test)]` means the queue/flush machinery can be exercised without
    /// anywhere in the shipping binary being able to open the path.
    #[cfg(test)]
    pub(crate) fn armed_for_tests(transport: Option<std::sync::Arc<dyn OtlpTransport>>) -> Self {
        InstalledTelemetry {
            gate: Ok(()),
            transport,
            pending: PendingExport::default(),
            refused: 0,
            perfetto: PerfettoEnable::Disabled,
            shutdown_timeout_ms: Some(2000),
        }
    }

    /// The install-time gate decision.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn gate(&self) -> Result<(), InertReason> {
        self.gate
    }

    /// Why the export path is inert, or `None` when it is open.
    pub fn inert_reason(&self) -> Option<InertReason> {
        self.gate.err()
    }

    /// The Perfetto decision, for a startup report.
    pub fn perfetto_decision(&self) -> &PerfettoEnable {
        &self.perfetto
    }

    /// `CLAUDE_CODE_OTEL_SHUTDOWN_TIMEOUT_MS` as legacy parses it — `None`
    /// models the `NaN` a non-numeric value leaves behind
    /// ([`otel_shutdown_timeout_ms`]).
    pub fn shutdown_timeout_ms(&self) -> Option<i64> {
        self.shutdown_timeout_ms
    }

    /// Whether a transport was injected at all.
    pub fn transport_attached(&self) -> bool {
        self.transport.is_some()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Batches evicted from the bounded OTLP queue. Distinct from
    /// [`Self::refused_count`], which counts batches rejected before queuing.
    pub fn pending_dropped_count(&self) -> usize {
        self.pending.dropped_count()
    }

    /// Batches refused since install.
    pub fn refused_count(&self) -> usize {
        self.refused
    }

    /// Offer one batch to the export path.
    ///
    /// `true` means it was queued for a later [`flush`] / [`flush_on_exit`];
    /// `false` means it was dropped now, for the reason in
    /// [`Self::inert_reason`] or because no transport exists. The decision uses
    /// the **install-time** gate rather than re-reading the environment,
    /// because that is what legacy's shape implies: whether a batch can ever be
    /// handed to an exporter is settled when the providers are constructed
    /// (`instrumentation.ts:546-631`), not when an event is recorded.
    ///
    /// [`flush`]: Self::flush
    /// [`flush_on_exit`]: Self::flush_on_exit
    pub fn queue(&mut self, batch: TelemetryBatch) -> bool {
        if self.gate.is_err() || self.transport.is_none() {
            self.refused = self.refused.saturating_add(1);
            return false;
        }
        self.pending.push(batch);
        true
    }

    /// Drain the queue now — the `flushTelemetry` equivalent (`instrumentation.ts:687`,
    /// itself an empty `return`), which legacy calls before logout
    /// (`src/commands/logout/logout.tsx:24`).
    ///
    /// Uses the install-time gate, the same decision [`Self::queue`] applied,
    /// so a batch cannot be queued under one answer and drained under another.
    /// The drain body is [`drain_pending`] — shared with [`export_pending`] so
    /// the two entry points cannot diverge.
    pub fn flush(&mut self) -> ExportReport {
        match self.transport.clone() {
            Some(transport) => drain_pending(&mut self.pending, transport.as_ref(), self.gate),
            None => {
                // No transport to hand the queue to. Same accounting as a
                // closed gate: counted, drained, nothing sent.
                let dropped = self.pending.len();
                let report = ExportReport {
                    attempted: 0,
                    dropped,
                    reason: self.gate.err(),
                };
                let _ = self.pending.drain();
                report
            }
        }
    }

    /// The exit path: drain the OTLP queue and take the final local trace.
    ///
    /// Legacy registers exactly these two cleanups from inside the code it
    /// never reaches: `registerCleanup(shutdownTelemetry)`
    /// (`instrumentation.ts:678`, whose closure ends the interaction span and
    /// shuts the providers down at `:641-651`) and `registerCleanup(async () =>
    /// writePerfettoTrace())` (`perfettoTracing.ts:308-311`). Passing the
    /// caller's tracer here is what makes the second one real: an open span is
    /// force-ended with `incomplete: true`
    /// ([`PerfettoTracer::write_trace_final`] -> [`PerfettoTracer::close_open_spans`])
    /// so the file on disk is a complete document rather than a truncated one.
    ///
    /// A failed trace write is reported and swallowed. Legacy does the same
    /// (`perfettoTracing.ts:1042-1071` logs and continues), and a telemetry
    /// exit path that fails the process is worse than one that loses a trace.
    ///
    /// Takes no `env`: every decision here was made at install, and re-reading
    /// the environment on the way out of a process is how a shutdown ends up
    /// with a different answer than the run that produced the data.
    pub fn flush_on_exit(
        &mut self,
        tracer: &mut PerfettoTracer,
        now_ms: i64,
    ) -> TelemetryExitReport {
        let export = self.flush();
        let (perfetto_written, perfetto_error) = match tracer.write_trace_final(now_ms) {
            Ok(wrote) => (wrote, None),
            Err(error) => (false, Some(error.to_string())),
        };
        TelemetryExitReport {
            export,
            perfetto_written,
            perfetto_error,
            refused: self.refused,
        }
    }
}

/// What the exit path did. The field set exists so a caller can log
/// "pending events were not silently dropped" as a checked statement.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TelemetryExitReport {
    /// Batches attempted/sent and dropped by the gate.
    pub export: ExportReport,
    /// Whether the final Perfetto trace file was written by this call. `false`
    /// for a disabled tracer, and for one whose trace was already written —
    /// `traceWritten` makes it idempotent (`perfettoTracing.ts:1012-1017`).
    pub perfetto_written: bool,
    /// `Some` when the write failed; the trace is then lost and nothing else
    /// about the exit changed.
    pub perfetto_error: Option<String>,
    /// Total batches refused since install. Non-zero with the gate closed is
    /// the expected state of this fork, not a failure.
    pub refused: usize,
}

// ---------------------------------------------------------------------------
// logger.ts — ClaudeCodeDiagLogger
// ---------------------------------------------------------------------------

/// The five `DiagLogger` levels. `info`/`debug`/`verbose` are no-ops in legacy
/// (`logger.ts:17-25`); only error and warn produce output, and each produces
/// two lines (one to the error log, one to the debug log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum DiagLevel {
    Error,
    Warn,
    Info,
    Debug,
    Verbose,
}

/// The debug-line text `ClaudeCodeDiagLogger` emits (`logger.ts:7`, `:13`),
/// or `None` for the three levels legacy swallows.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn diag_logger_debug_line(level: DiagLevel, message: &str) -> Option<String> {
    match level {
        DiagLevel::Error => Some(format!("[3P telemetry] OTEL diag error: {message}")),
        DiagLevel::Warn => Some(format!("[3P telemetry] OTEL diag warn: {message}")),
        DiagLevel::Info | DiagLevel::Debug | DiagLevel::Verbose => None,
    }
}

/// The error-log line: legacy calls `logError(new Error(message))` for error
/// and warn only, so the message is the `Error`'s own message.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn diag_logger_error_line(level: DiagLevel, message: &str) -> Option<String> {
    match level {
        DiagLevel::Error | DiagLevel::Warn => Some(message.to_string()),
        DiagLevel::Info | DiagLevel::Debug | DiagLevel::Verbose => None,
    }
}

// ---------------------------------------------------------------------------
// events.ts — redaction and the (gutted) OTel event log
// ---------------------------------------------------------------------------

/// `redactIfDisabled` (`events.ts:17-19`): the content itself when
/// `OTEL_LOG_USER_PROMPTS` is truthy, else the literal `<REDACTED>`.
///
/// Same rule `startInteractionSpan` applies to `user_prompt`
/// (`sessionTracing.ts:203-206`), so the two agree by sharing this function.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn redact_if_disabled(content: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    if is_env_truthy(env("OTEL_LOG_USER_PROMPTS").as_deref()) {
        content.to_string()
    } else {
        "<REDACTED>".to_string()
    }
}

/// `logOTelEvent` (`events.ts:21-28`).
///
/// In this tree the body is literally `void eventName; void metadata; return`,
/// so the faithful port does nothing. It is exposed as a function returning the
/// record it *would* have emitted, rather than deleted, because
/// `betaSessionTracing.ts:275`/`:319` and seven survey/hook call sites route
/// through it and the shape of `metadata` (all-string values) is part of the
/// contract the seam tests pin.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_otel_event(
    event_name: &str,
    metadata: &Map<String, Value>,
    env: &dyn Fn(&str) -> Option<String>,
) -> OtelEvent {
    let mut attributes = Map::new();
    for (key, value) in metadata {
        // Legacy declares metadata as `{ [key: string]: string | undefined }`
        // and the OTel log record turns each value into a string attribute.
        // `undefined` is skipped by the SDK's attribute setter.
        if value.is_null() {
            continue;
        }
        let sanitized = redact_trace_field(key, value);
        attributes.insert(key.clone(), Value::String(value_to_js_string(&sanitized)));
    }
    OtelEvent {
        event_name: event_name.to_string(),
        attributes,
        user_prompt_redacted: !is_env_truthy(env("OTEL_LOG_USER_PROMPTS").as_deref()),
        sequence: 0,
    }
}

pub fn log_otel_event(event_name: &str, metadata: &Map<String, Value>) {
    // Gutted in the fork; kept for call-site parity. `void` equivalents:
    let _ = (event_name, metadata);
}

#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct OtelEvent {
    pub event_name: String,
    pub attributes: Map<String, Value>,
    pub user_prompt_redacted: bool,
    /// Monotonic counter within the process (`events.ts:8`). Not meaningful
    /// while the emitter is dead; the field exists so the record shape matches
    /// what the SDK would attach.
    pub sequence: u64,
}

/// JSON scalar -> JS `String(...)` for the few types an attribute can hold.
///
/// Deliberately the same rule as `analytics::value_to_js_string` (that one is
/// private, so it cannot be shared): integers print bare, `2.0` prints `2`
/// rather than Rust's `2`, and beyond 1e15 the float's own formatting is used.
/// Measured with the probe: `String(7)`="7", `String(1.5)`="1.5",
/// `String(2.0)`="2", `String(-0)`="0". Known shared limitation: JS renders
/// 1e21 as `"1e+21"` where both modules render the digits out — unreachable for
/// OTLP attributes, which carry token counts and durations.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn value_to_js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return i.to_string();
            }
            if let Some(u) = n.as_u64() {
                return u.to_string();
            }
            let f = n.as_f64().unwrap_or(0.0);
            if f == f.trunc() && f.abs() < 1e15 {
                format!("{}", f as i64)
            } else {
                format!("{f}")
            }
        }
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

/// Scrub one telemetry field using its key (so private-content keys become a
/// marker) and the shared textual scrub (so embedded credentials, home paths,
/// and terminal controls do not survive a frame).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn redact_trace_field(key: &str, value: &Value) -> Value {
    let mut one = Map::new();
    one.insert(key.to_owned(), value.clone());
    crate::error_log::redact_json_for_log(&Value::Object(one))
        .as_object()
        .and_then(|object| object.get(key))
        .cloned()
        .unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
// Gates that telemetry shares with the rest of the CLI
// ---------------------------------------------------------------------------

/// `isTelemetryEnabled` (`instrumentation.ts:314-316`).
///
/// Legacy hardcodes `false` — the 3P OTLP path is closed in this fork
/// regardless of `CLAUDE_CODE_ENABLE_TELEMETRY`. Ported as a constant function
/// taking the env value so the gate's *input* is still visible to callers and
/// tests.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_telemetry_enabled(_env_value: Option<&str>) -> bool {
    false
}

/// `isBigQueryMetricsEnabled` (`instrumentation.ts:326-328`) — also hardcoded
/// false, and its only consumer (`:447`) is below the `initializeTelemetry`
/// early return.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_bigquery_metrics_enabled() -> bool {
    false
}

/// `isEnhancedTelemetryEnabled` (`sessionTracing.ts:126-143`).
///
/// Four-layer gate, in this exact precedence:
/// 1. `feature('ENHANCED_TELEMETRY_BETA')` — a build-time flag; false in
///    external builds, which short-circuits everything (`:127`, `:142`).
/// 2. `CLAUDE_CODE_ENHANCED_TELEMETRY_BETA` ?? `ENABLE_ENHANCED_TELEMETRY_BETA`
///    — truthy wins, defined-falsy loses, otherwise fall through (`:128-136`).
/// 3. `USER_TYPE === 'ant'` (`:138`).
/// 4. the `enhanced_telemetry_beta` GrowthBook gate, read from the stale-tolerant
///    disk cache (`:139`).
///
/// The GrowthBook value is a parameter rather than a call: this module must not
/// reach into the transport lane's cache.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_enhanced_telemetry_enabled(
    feature_enhanced_telemetry_beta: bool,
    env: &dyn Fn(&str) -> Option<String>,
    growthbook_enhanced_telemetry_beta: bool,
) -> bool {
    if !feature_enhanced_telemetry_beta {
        return false;
    }
    let env_value = env("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA")
        .or_else(|| env("ENABLE_ENHANCED_TELEMETRY_BETA"))
        .or_else(|| {
            // `??` in JS distinguishes undefined from ''; env vars that are set
            // to the empty string read as '' in Node, so both are handled by
            // the Option plumbing above.
            None
        });
    if is_env_truthy(env_value.as_deref()) {
        return true;
    }
    if is_env_defined_falsy(env_value.as_deref()) {
        return false;
    }
    env("USER_TYPE").as_deref() == Some("ant") || growthbook_enhanced_telemetry_beta
}

/// `isBetaTracingEnabled` (`betaSessionTracing.ts:78-98`).
///
/// Needs *both* `ENABLE_BETA_TRACING_DETAILED` truthy **and** a non-empty
/// `BETA_TRACING_ENDPOINT` (`Boolean('')` is false, so an empty endpoint does
/// not count). External users additionally need a non-interactive session OR
/// the `tengu_trace_lantern` gate; ant users skip that second check.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_beta_tracing_enabled(
    env: &dyn Fn(&str) -> Option<String>,
    is_non_interactive_session: bool,
    growthbook_tengu_trace_lantern: bool,
) -> bool {
    let base_enabled = is_env_truthy(env("ENABLE_BETA_TRACING_DETAILED").as_deref())
        && env("BETA_TRACING_ENDPOINT")
            .map(|v| !v.is_empty())
            .unwrap_or(false);
    if !base_enabled {
        return false;
    }
    if env("USER_TYPE").as_deref() != Some("ant") {
        return is_non_interactive_session || growthbook_tengu_trace_lantern;
    }
    true
}

/// `isAnyTracingEnabled` (`sessionTracing.ts:148-150`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_any_tracing_enabled(enhanced: bool, beta: bool) -> bool {
    enhanced || beta
}

// ---------------------------------------------------------------------------
// pluginTelemetry.ts — twin-column privacy builders
// ---------------------------------------------------------------------------

/// `PLUGIN_ID_HASH_SALT` (`pluginTelemetry.ts:39`). Fixed, not per-org, never
/// rotated — a rotation would break historical trend lines, and a per-org salt
/// would break cross-org distinct counts.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const PLUGIN_ID_HASH_SALT: &str = "claude-plugin-telemetry-v1";

/// `BUILTIN_MARKETPLACE_NAME` (`pluginTelemetry.ts:33`, mirroring
/// `builtinPlugins.ts:BUILTIN_MARKETPLACE_NAME`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const BUILTIN_MARKETPLACE_NAME: &str = "builtin";

/// `hashPluginId` (`pluginTelemetry.ts:48-54`).
///
/// `sha256(name + "@" + marketplace.toLowercase() + SALT)` hex, first 16 chars.
/// Three behaviours are load-bearing and each is pinned by a test:
/// the **marketplace** half is lowercased, the **name** half is not ("the
/// enabledPlugins keys are case-sensitive" per the docstring at `:41-47`);
/// the salt is *appended*, not interleaved; and the ternary tests the
/// marketplace for JS **truthiness**, so `Some("")` takes the no-marketplace
/// branch and hashes the bare name — measured, `hashPluginId("demo","")`
/// equals `hashPluginId("demo", undefined)` equals `a28192c8ab0ea75e`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn hash_plugin_id(name: &str, marketplace: Option<&str>) -> String {
    let key = match marketplace {
        Some(marketplace) if !marketplace.is_empty() => {
            format!("{}@{}", name, marketplace.to_lowercase())
        }
        _ => name.to_string(),
    };
    sha256_hex(&(key + PLUGIN_ID_HASH_SALT))[..16].to_string()
}

/// The 4-value origin enum (`pluginTelemetry.ts:66-71`). Distinct from the
/// install-target `PluginScope` (managed/user/project/local) — this is
/// marketplace-origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TelemetryPluginScope {
    Official,
    Org,
    UserLocal,
    DefaultBundle,
}

impl TelemetryPluginScope {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Official => "official",
            Self::Org => "org",
            Self::UserLocal => "user-local",
            Self::DefaultBundle => "default-bundle",
        }
    }
}

/// `getTelemetryPluginScope` (`pluginTelemetry.ts:72-81`). The three checks are
/// ordered: builtin beats official beats managed beats default.
///
/// `isOfficialMarketplaceName` lives in the plugin lane
/// (`src/utils/plugins/pluginIdentifier.ts`); it is taken as a predicate here
/// so this module does not reach into another lane's registry.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_telemetry_plugin_scope(
    name: &str,
    marketplace: Option<&str>,
    managed_names: Option<&HashSet<String>>,
    is_official_marketplace: impl Fn(Option<&str>) -> bool,
) -> TelemetryPluginScope {
    if marketplace == Some(BUILTIN_MARKETPLACE_NAME) {
        return TelemetryPluginScope::DefaultBundle;
    }
    if is_official_marketplace(marketplace) {
        return TelemetryPluginScope::Official;
    }
    if managed_names.is_some_and(|names| names.contains(name)) {
        return TelemetryPluginScope::Org;
    }
    TelemetryPluginScope::UserLocal
}

/// `buildPluginTelemetryFields` (`pluginTelemetry.ts:133-164`) — the
/// twin-column pattern: a raw value for the PII-tagged `_PROTO_*` BigQuery
/// columns (added by the *caller*, since those need the marker type) and a
/// redacted twin that only carries the real name for Anthropic-controlled
/// plugins.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PluginTelemetryFields {
    pub plugin_id_hash: String,
    pub plugin_scope: TelemetryPluginScope,
    pub plugin_name_redacted: String,
    pub marketplace_name_redacted: String,
    pub is_official_plugin: bool,
}

/// `managedNames` is `Set<string> | null` upstream; the official-marketplace
/// predicate is injected for the same reason as in
/// [`get_telemetry_plugin_scope`].
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_plugin_telemetry_fields(
    name: &str,
    marketplace: Option<&str>,
    managed_names: Option<&HashSet<String>>,
    is_official_marketplace: impl Fn(Option<&str>) -> bool,
) -> PluginTelemetryFields {
    let scope =
        get_telemetry_plugin_scope(name, marketplace, managed_names, is_official_marketplace);
    // Both official marketplaces and builtin plugins are Anthropic-controlled,
    // so the real names are safe in the redacted columns (`:147-148`).
    let anthropic_controlled = matches!(
        scope,
        TelemetryPluginScope::Official | TelemetryPluginScope::DefaultBundle
    );
    PluginTelemetryFields {
        plugin_id_hash: hash_plugin_id(name, marketplace),
        plugin_scope: scope,
        plugin_name_redacted: if anthropic_controlled {
            name.to_string()
        } else {
            "third-party".to_string()
        },
        // Note the extra `&& marketplace`: the JS is
        // `isAnthropicControlled && marketplace ? marketplace : 'third-party'`,
        // so an official scope whose marketplace is `undefined` *or* the empty
        // string still redacts (`:159-161`).
        marketplace_name_redacted: match marketplace {
            Some(marketplace) if anthropic_controlled && !marketplace.is_empty() => {
                marketplace.to_string()
            }
            _ => "third-party".to_string(),
        },
        is_official_plugin: anthropic_controlled,
    }
}

/// How a plugin arrived in the session (`pluginTelemetry.ts:88-93`), splitting
// self-selected from org-pushed — which `plugin_scope` alone cannot do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum EnabledVia {
    UserInstall,
    OrgPolicy,
    DefaultEnable,
    SeedMount,
}

impl EnabledVia {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserInstall => "user-install",
            Self::OrgPolicy => "org-policy",
            Self::DefaultEnable => "default-enable",
            Self::SeedMount => "seed-mount",
        }
    }
}

/// `getEnabledVia` (`pluginTelemetry.ts:110-126`).
///
/// The seed-dir match is a **prefix match on a path with a trailing separator
/// appended if missing** (`dir.endsWith(sep) ? dir : dir + sep`), because
/// `/opt/plugins` must not match `/opt/plugins-extra`. `path` and `is_builtin`
/// are taken as arguments rather than a `LoadedPlugin` because that type lives
/// in the plugin lane.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_enabled_via(
    plugin_path: &str,
    is_builtin: bool,
    name: &str,
    managed_names: Option<&HashSet<String>>,
    seed_dirs: &[String],
    separator: char,
) -> EnabledVia {
    if is_builtin {
        return EnabledVia::DefaultEnable;
    }
    if managed_names.is_some_and(|names| names.contains(name)) {
        return EnabledVia::OrgPolicy;
    }
    let matched = seed_dirs.iter().any(|dir| {
        let normalized = if dir.ends_with(separator) {
            dir.clone()
        } else {
            format!("{dir}{separator}")
        };
        plugin_path.starts_with(&normalized)
    });
    if matched {
        return EnabledVia::SeedMount;
    }
    EnabledVia::UserInstall
}

/// `classifyPluginCommandError` (`pluginTelemetry.ts:238-259`). Five stable
/// buckets for free-form error text, tested against the exact regex order —
/// network is checked FIRST, so a message saying "connection refused: invalid
/// URL" is a `network`, not a `validation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum PluginCommandErrorCategory {
    Network,
    NotFound,
    Permission,
    Validation,
    Unknown,
}

impl PluginCommandErrorCategory {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::NotFound => "not-found",
            Self::Permission => "permission",
            Self::Validation => "validation",
            Self::Unknown => "unknown",
        }
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
static NETWORK_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(?i)ENOTFOUND|ECONNREFUSED|EAI_AGAIN|ETIMEDOUT|ECONNRESET|network|Could not resolve|Connection refused|timed out").unwrap()
});
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
static NOT_FOUND_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(?i)\b404\b|not found|does not exist|no such plugin").unwrap()
});
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
static PERMISSION_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(?i)\b40[13]\b|EACCES|EPERM|permission denied|unauthorized").unwrap()
});
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
static VALIDATION_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(?i)invalid|malformed|schema|validation|parse error").unwrap()
});

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn classify_plugin_command_error(message: &str) -> PluginCommandErrorCategory {
    if NETWORK_RE.is_match(message) {
        return PluginCommandErrorCategory::Network;
    }
    if NOT_FOUND_RE.is_match(message) {
        return PluginCommandErrorCategory::NotFound;
    }
    if PERMISSION_RE.is_match(message) {
        return PluginCommandErrorCategory::Permission;
    }
    if VALIDATION_RE.is_match(message) {
        return PluginCommandErrorCategory::Validation;
    }
    PluginCommandErrorCategory::Unknown
}

/// `logPluginsEnabledForSession` (`pluginTelemetry.ts:191-224`): the field list
/// for `tengu_plugin_enabled_for_session`, minus the `_PROTO_*` pair the caller
/// adds with the PII marker type. Built as a map so the analytics sink in
/// `analytics.rs` can route it unchanged.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plugin_enabled_for_session_fields(
    name: &str,
    marketplace: Option<&str>,
    fields: &PluginTelemetryFields,
    enabled_via: EnabledVia,
    skills_path: bool,
    skills_paths: usize,
    commands_path: bool,
    commands_paths: usize,
    has_mcp: bool,
    has_hooks: bool,
    version: Option<&str>,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert(
        "plugin_id_hash".into(),
        Value::String(fields.plugin_id_hash.clone()),
    );
    out.insert(
        "plugin_scope".into(),
        Value::String(fields.plugin_scope.as_str().into()),
    );
    out.insert(
        "plugin_name_redacted".into(),
        Value::String(fields.plugin_name_redacted.clone()),
    );
    out.insert(
        "marketplace_name_redacted".into(),
        Value::String(fields.marketplace_name_redacted.clone()),
    );
    out.insert(
        "is_official_plugin".into(),
        Value::Bool(fields.is_official_plugin),
    );
    out.insert(
        "enabled_via".into(),
        Value::String(enabled_via.as_str().into()),
    );
    out.insert(
        "skill_path_count".into(),
        Value::from(i64::from(u8::from(skills_path)) + skills_paths as i64),
    );
    out.insert(
        "command_path_count".into(),
        Value::from(i64::from(u8::from(commands_path)) + commands_paths as i64),
    );
    out.insert("has_mcp".into(), Value::Bool(has_mcp));
    out.insert("has_hooks".into(), Value::Bool(has_hooks));
    if let Some(version) = version {
        out.insert("version".into(), Value::String(version.to_string()));
    }
    let _ = (name, marketplace);
    out
}

/// `logPluginLoadErrors` (`pluginTelemetry.ts:267-289`): `PluginError.type` is
/// already a bounded enum, so it is used *directly* as `error_category` — this
/// is NOT the `classify_plugin_command_error` bucketing, which is only for free
/// CLI error text. Conflating them would collapse seven types into five.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plugin_load_failed_fields(
    error_type: &str,
    fields: &PluginTelemetryFields,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert(
        "error_category".into(),
        Value::String(error_type.to_string()),
    );
    for (key, value) in plugin_enabled_for_session_fields(
        "",
        None,
        fields,
        EnabledVia::UserInstall,
        false,
        0,
        false,
        0,
        false,
        false,
        None,
    ) {
        // Only the five twin columns carry over; enabled_via and the path
        // counts are session-enablement fields the legacy event does not emit.
        if matches!(
            key.as_str(),
            "plugin_id_hash"
                | "plugin_scope"
                | "plugin_name_redacted"
                | "marketplace_name_redacted"
                | "is_official_plugin"
        ) {
            out.insert(key, value);
        }
    }
    out
}

/// `logSkillsLoaded` (`skillLoadedEvent.ts:13-38`): one `tengu_skill_loaded`
/// per skill, `prompt`-type only, with the char budget computed by the caller.
///
/// The `_PROTO_skill_name` column is added by the caller for the same
/// marker-type reason as the plugin twin columns.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn skill_loaded_fields(
    skill_source: &str,
    skill_loaded_from: &str,
    skill_budget: i64,
    skill_kind: Option<&str>,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert(
        "skill_source".into(),
        Value::String(skill_source.to_string()),
    );
    out.insert(
        "skill_loaded_from".into(),
        Value::String(skill_loaded_from.to_string()),
    );
    out.insert("skill_budget".into(), Value::from(skill_budget));
    if let Some(kind) = skill_kind {
        out.insert("skill_kind".into(), Value::String(kind.to_string()));
    }
    out
}

// ---------------------------------------------------------------------------
// betaSessionTracing.ts — truncation, hashes, and the dedup ledger
// ---------------------------------------------------------------------------

/// `MAX_CONTENT_SIZE` (`betaSessionTracing.ts:70`): 60 KiB, under Honeycomb's
/// 64 KiB attribute ceiling.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_CONTENT_SIZE: usize = 60 * 1024;

/// The truncation marker, verbatim from `betaSessionTracing.ts:112-115`. The
/// message says "60KB" unconditionally — it does NOT interpolate `maxSize`, so
/// a caller that passes a smaller limit still sees the 60KB text. That is
/// legacy behaviour and is kept.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TRUNCATION_MARKER: &str = "\n\n[TRUNCATED - Content exceeds 60KB limit]";

/// `truncateContent` (`betaSessionTracing.ts:103-117`).
///
/// JS compares and slices by **UTF-16 code units** (`.length`, `.slice`), not
/// bytes and not scalar chars. For BMP text all three agree; for astral content
/// the code-unit count is what legacy's limit is actually on, so that is what
/// this uses. Measured with the probe: 61440 units passes through untouched,
/// 61441 yields 61440 units plus the 42-unit marker (61482 total).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct Truncated {
    pub content: String,
    pub truncated: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn truncate_content(content: &str, max_size: usize) -> Truncated {
    let units: Vec<u16> = content.encode_utf16().collect();
    if units.len() <= max_size {
        return Truncated {
            content: content.to_string(),
            truncated: false,
        };
    }
    let kept = String::from_utf16_lossy(&units[..max_size]);
    Truncated {
        content: kept + TRUNCATION_MARKER,
        truncated: true,
    }
}

/// JS `.length` — the UTF-16 code-unit count the truncation gate uses.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn js_length(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `shortHash` (`betaSessionTracing.ts:122-124`): first 12 hex chars of SHA-256.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn short_hash(content: &str) -> String {
    sha256_hex(content)[..12].to_string()
}

/// `hashSystemPrompt` (`betaSessionTracing.ts:129-131`): `sp_` + short hash.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn hash_system_prompt(system_prompt: &str) -> String {
    format!("sp_{}", short_hash(system_prompt))
}

/// The `seenHashes` / `lastReportedMessageHash` ledger
/// (`betaSessionTracing.ts:48`, `:59`, `:65-68`).
///
/// Legacy keeps two module-level collections: a `Set` of hashes already logged
/// in full (system prompts, tool schemas) and a per-`querySource` `Map` of the
/// last reported message hash, which is what makes `new_context` incremental
/// rather than a full transcript every turn. `clear_beta_tracing_state` is what
/// compaction calls, because old messages stop existing at that point.
#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct BetaTracingState {
    seen_hashes: HashSet<String>,
    seen_order: VecDeque<String>,
    last_reported_message_hash: HashMap<String, String>,
    dropped_hashes: usize,
}

/// The dedup ledger only needs to cover a session's distinct prompts/schemas.
/// Bound it so a long-lived process cannot accumulate hashes forever.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_BETA_TRACING_HASHES: usize = 4096;

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl BetaTracingState {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self::default()
    }

    /// Claim a hash: `true` when this is the first sighting, i.e. the caller
    /// should emit the full-content event. Mirrors
    /// `if (!seenHashes.has(h)) { seenHashes.add(h); ... }` at `:267-269`.
    pub fn claim_hash(&mut self, hash: &str) -> bool {
        if self.seen_hashes.contains(hash) {
            return false;
        }
        if self.seen_hashes.len() >= MAX_BETA_TRACING_HASHES
            && let Some(oldest) = self.seen_order.pop_front()
        {
            self.seen_hashes.remove(&oldest);
            self.dropped_hashes = self.dropped_hashes.saturating_add(1);
        }
        self.seen_hashes.insert(hash.to_string());
        self.seen_order.push_back(hash.to_string());
        true
    }

    pub fn has_seen(&self, hash: &str) -> bool {
        self.seen_hashes.contains(hash)
    }

    pub fn seen_count(&self) -> usize {
        self.seen_hashes.len()
    }

    pub fn dropped_hash_count(&self) -> usize {
        self.dropped_hashes
    }

    pub fn last_reported(&self, query_source: &str) -> Option<&str> {
        self.last_reported_message_hash
            .get(query_source)
            .map(String::as_str)
    }

    pub fn set_last_reported(&mut self, query_source: &str, hash: &str) {
        self.last_reported_message_hash
            .insert(query_source.to_string(), hash.to_string());
    }

    /// `clearBetaTracingState` (`:65-68`) — both collections, no arguments.
    pub fn clear(&mut self) {
        self.seen_hashes.clear();
        self.seen_order.clear();
        self.last_reported_message_hash.clear();
        self.dropped_hashes = 0;
    }
}

/// The system-prompt attribute block of `addBetaLLMRequestAttributes`
/// (`betaSessionTracing.ts:257-282`): hash, 500-char preview and length always;
/// the full content is emitted once per unique hash.
///
/// The preview uses JS `.slice(0, 500)` — code units again.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn beta_system_prompt_attributes(
    state: &mut BetaTracingState,
    system_prompt: &str,
) -> (Map<String, Value>, Option<Map<String, Value>>) {
    let prompt_hash = hash_system_prompt(system_prompt);
    let units: Vec<u16> = system_prompt.encode_utf16().take(500).collect();
    let mut span_attributes = Map::new();
    span_attributes.insert(
        "system_prompt_hash".into(),
        Value::String(prompt_hash.clone()),
    );
    span_attributes.insert(
        "system_prompt_preview".into(),
        Value::String(String::from_utf16_lossy(&units)),
    );
    span_attributes.insert(
        "system_prompt_length".into(),
        Value::from(js_length(system_prompt) as i64),
    );

    let mut event = None;
    if state.claim_hash(&prompt_hash) {
        let Truncated { content, truncated } = truncate_content(system_prompt, MAX_CONTENT_SIZE);
        let mut attributes = Map::new();
        attributes.insert("system_prompt_hash".into(), Value::String(prompt_hash));
        attributes.insert("system_prompt".into(), Value::String(content));
        attributes.insert(
            "system_prompt_length".into(),
            Value::String(js_length(system_prompt).to_string()),
            // Note: String(...) here, a *number* on the span above. Legacy
            // mixes them (`:278` vs `:264`) because logOTelEvent's metadata is
            // typed `string | undefined`.
        );
        if truncated {
            attributes.insert(
                "system_prompt_truncated".into(),
                Value::String("true".into()),
            );
        }
        event = Some(attributes);
    }
    (span_attributes, event)
}

/// The tool-schema block of `addBetaLLMRequestAttributes`
/// (`betaSessionTracing.ts:285-330`): a `[{name, hash}]` JSON attribute always,
/// plus one `tool` event per never-before-seen tool hash.
///
/// `tools_json` is the serialized `tools` array legacy parses with `jsonParse`;
/// a parse failure yields `tools_parse_error: true` and nothing else, matching
/// the `catch` at `:327-330`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn beta_tools_attributes(
    state: &mut BetaTracingState,
    tools_json: &str,
    sanitize_tool_name: impl Fn(&str) -> String,
) -> (Map<String, Value>, Vec<Map<String, Value>>) {
    let mut span_attributes = Map::new();
    let mut events = Vec::new();
    let parsed: Vec<Value> = match serde_json::from_str(tools_json) {
        Ok(Value::Array(items)) => items,
        _ => {
            span_attributes.insert("tools_parse_error".into(), Value::Bool(true));
            return (span_attributes, events);
        }
    };
    let mut pairs = Vec::new();
    for tool in &parsed {
        let tool_json = serde_json::to_string(tool).unwrap_or_default();
        let tool_hash = short_hash(&tool_json);
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        pairs.push(serde_json::json!({ "name": name.clone(), "hash": tool_hash.clone() }));
        if state.claim_hash(&format!("tool_{tool_hash}")) {
            let Truncated { content, truncated } = truncate_content(&tool_json, MAX_CONTENT_SIZE);
            let mut attributes = Map::new();
            attributes.insert("tool_name".into(), Value::String(sanitize_tool_name(&name)));
            attributes.insert("tool_hash".into(), Value::String(tool_hash));
            attributes.insert("tool".into(), Value::String(content));
            if truncated {
                attributes.insert("tool_truncated".into(), Value::String("true".into()));
            }
            events.push(attributes);
        }
    }
    span_attributes.insert(
        "tools".into(),
        Value::String(serde_json::to_string(&pairs).unwrap_or_default()),
    );
    span_attributes.insert("tools_count".into(), Value::from(parsed.len() as i64));
    (span_attributes, events)
}

/// The response half of beta tracing (`betaSessionTracing.ts:406-443`).
///
/// `model_output` is visible to everyone; `thinking_output` is **ant-only**,
/// gated on `USER_TYPE === 'ant'` at `:431`. Both add the `_truncated` /
/// `_original_length` pair only when truncation actually happened.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn beta_llm_response_attributes(
    is_ant: bool,
    model_output: Option<&str>,
    thinking_output: Option<&str>,
) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(model_output) = model_output {
        let Truncated { content, truncated } = truncate_content(model_output, MAX_CONTENT_SIZE);
        out.insert("response.model_output".into(), Value::String(content));
        if truncated {
            out.insert("response.model_output_truncated".into(), Value::Bool(true));
            out.insert(
                "response.model_output_original_length".into(),
                Value::from(js_length(model_output) as i64),
            );
        }
    }
    if is_ant && let Some(thinking_output) = thinking_output {
        let Truncated { content, truncated } = truncate_content(thinking_output, MAX_CONTENT_SIZE);
        out.insert("response.thinking_output".into(), Value::String(content));
        if truncated {
            out.insert(
                "response.thinking_output_truncated".into(),
                Value::Bool(true),
            );
            out.insert(
                "response.thinking_output_original_length".into(),
                Value::from(js_length(thinking_output) as i64),
            );
        }
    }
    out
}

/// `addBetaInteractionAttributes` (`betaSessionTracing.ts:223-241`) — the whole
/// function is a truncated `[USER PROMPT]` block.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn beta_interaction_attributes(user_prompt: &str) -> Map<String, Value> {
    let prefixed = format!("[USER PROMPT]\n{user_prompt}");
    let Truncated { content, truncated } = truncate_content(&prefixed, MAX_CONTENT_SIZE);
    let mut out = Map::new();
    out.insert("new_context".into(), Value::String(content));
    if truncated {
        out.insert("new_context_truncated".into(), Value::Bool(true));
        out.insert(
            "new_context_original_length".into(),
            // `userPrompt.length`, NOT the prefixed length (`:238`).
            Value::from(js_length(user_prompt) as i64),
        );
    }
    out
}

/// `addBetaToolInputAttributes` (`betaSessionTracing.ts:449-468`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn beta_tool_input_attributes(tool_name: &str, tool_input: &str) -> Map<String, Value> {
    let prefixed = format!("[TOOL INPUT: {tool_name}]\n{tool_input}");
    let Truncated { content, truncated } = truncate_content(&prefixed, MAX_CONTENT_SIZE);
    let mut out = Map::new();
    out.insert("tool_input".into(), Value::String(content));
    if truncated {
        out.insert("tool_input_truncated".into(), Value::Bool(true));
        out.insert(
            "tool_input_original_length".into(),
            // Again the *unprefixed* input's length (`:465`).
            Value::from(js_length(tool_input) as i64),
        );
    }
    out
}

/// `addBetaToolResultAttributes` (`betaSessionTracing.ts:474-491`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn beta_tool_result_attributes(tool_name: &str, tool_result: &str) -> Map<String, Value> {
    let prefixed = format!("[TOOL RESULT: {tool_name}]\n{tool_result}");
    let Truncated { content, truncated } = truncate_content(&prefixed, MAX_CONTENT_SIZE);
    let mut out = Map::new();
    out.insert("new_context".into(), Value::String(content));
    if truncated {
        out.insert("new_context_truncated".into(), Value::Bool(true));
        out.insert(
            "new_context_original_length".into(),
            Value::from(js_length(tool_result) as i64),
        );
    }
    out
}

/// The `<system-reminder>` detector (`betaSessionTracing.ts:142-152`).
///
/// `/^<system-reminder>\n?([\s\S]*?)\n?<\/system-reminder>$/` applied to
/// `text.trim()`. Anchored on **both** ends, so anything outside the tags
/// disqualifies the string — and the lazy capture is NOT "up to the first
/// closing tag": measured, a two-block input
/// `<system-reminder>a</system-reminder>\n<system-reminder>b</system-reminder>`
/// captures `"a</system-reminder>\n<system-reminder>b"`, because the `$` anchor
/// forces the match to run to the end. The mechanics are therefore: strip the
/// opening tag and one optional newline, strip one optional newline and the
/// closing tag, then trim what is left.
///
/// The legacy return is `match && match[1] ? match[1].trim() : null`, which
/// tests the capture for JS **truthiness before trimming**. Two different
/// outcomes follow, both measured: a capture of `""` yields `None`, while a
/// capture of `"   \n  "` yields `Some("")`. Collapsing those would silently
/// drop whitespace-only reminders instead of counting them.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn extract_system_reminder_content(text: &str) -> Option<String> {
    let trimmed = js_trim(text);
    let body = trimmed
        .strip_prefix("<system-reminder>")?
        .strip_suffix("</system-reminder>")?;
    // Each `\n?` absorbs at most one newline at the inner edge. A CRLF opening
    // is NOT absorbed (the next char is `\r`), so its `\r` survives into the
    // capture and is removed by the trim below — which is why the crlf probe
    // case still yields "body".
    let body = body.strip_prefix('\n').unwrap_or(body);
    let body = body.strip_suffix('\n').unwrap_or(body);
    if body.is_empty() {
        return None;
    }
    Some(js_trim(body).to_string())
}

/// JS `String.prototype.trim` over the same whitespace set `analytics.rs` uses.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// `formatMessagesForContext` (`betaSessionTracing.ts:166-208`), over the
/// already-user-filtered message slice.
///
/// Takes a simplified message shape (role content blocks) rather than the
/// legacy `UserMessage` type, which lives in the session lane. Returns the
/// regular parts and the system reminders separately — that split is the whole
/// point of the function, since the two become different span attributes.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum ContextBlock {
    Text(String),
    ToolResult {
        tool_use_id: String,
        content: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ContextMessage {
    pub blocks: Vec<ContextBlock>,
}

#[derive(Debug, Clone, PartialEq, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct FormattedMessages {
    pub context_parts: Vec<String>,
    pub system_reminders: Vec<String>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn format_messages_for_context(messages: &[ContextMessage]) -> FormattedMessages {
    let mut context_parts = Vec::new();
    let mut system_reminders = Vec::new();
    for message in messages {
        for block in &message.blocks {
            match block {
                ContextBlock::Text(text) => match extract_system_reminder_content(text) {
                    Some(reminder) => system_reminders.push(reminder),
                    None => context_parts.push(format!("[USER]\n{text}")),
                },
                ContextBlock::ToolResult {
                    tool_use_id,
                    content,
                } => {
                    match extract_system_reminder_content(content) {
                        // Tool results can carry system reminders too - the
                        // malware warning is the real-world case (`:193`).
                        Some(reminder) => system_reminders.push(reminder),
                        None => {
                            context_parts.push(format!("[TOOL RESULT: {tool_use_id}]\n{content}"))
                        }
                    }
                }
            }
        }
    }
    FormattedMessages {
        context_parts,
        system_reminders,
    }
}

/// The `new_context` computation (`betaSessionTracing.ts:334-399`).
///
/// Incremental by design: find the last reported message for this
/// `querySource`, start AFTER it, keep only user messages, format, and store
/// the hash of the LAST message in the array (not the last *reported* one —
/// `:394` reads `messagesForAPI[messagesForAPI.length - 1]`, which is why an
/// assistant-only tail still advances the cursor). When the stored hash is not
/// found in the array, `startIndex` stays 0 and everything is resent.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn beta_new_context(
    state: &mut BetaTracingState,
    query_source: &str,
    messages: &[ContextMessage],
    message_hashes: &[String],
) -> Map<String, Value> {
    let mut out = Map::new();
    if messages.is_empty() {
        return out;
    }
    let last_hash = state.last_reported(query_source).map(str::to_string);
    let mut start_index = 0usize;
    if let Some(last_hash) = last_hash {
        for (i, hash) in message_hashes.iter().enumerate() {
            if *hash == last_hash {
                start_index = i + 1;
                break;
            }
        }
    }
    let new_messages: Vec<ContextMessage> = messages[start_index..].to_vec();
    if new_messages.is_empty() {
        return out;
    }
    let FormattedMessages {
        context_parts,
        system_reminders,
    } = format_messages_for_context(&new_messages);

    if !context_parts.is_empty() {
        let full_context = context_parts.join("\n\n---\n\n");
        let Truncated { content, truncated } = truncate_content(&full_context, MAX_CONTENT_SIZE);
        out.insert("new_context".into(), Value::String(content));
        out.insert(
            "new_context_message_count".into(),
            Value::from(new_messages.len() as i64),
        );
        if truncated {
            out.insert("new_context_truncated".into(), Value::Bool(true));
            out.insert(
                "new_context_original_length".into(),
                Value::from(js_length(&full_context) as i64),
            );
        }
    }
    if !system_reminders.is_empty() {
        let reminder_count = system_reminders.len();
        let full_reminders = system_reminders.join("\n\n---\n\n");
        let Truncated { content, truncated } = truncate_content(&full_reminders, MAX_CONTENT_SIZE);
        out.insert("system_reminders".into(), Value::String(content));
        // `systemReminders.length` (`:385`) - the item count, not a count
        // recovered by splitting the joined string, which would double-count a
        // reminder whose own text contains the separator.
        out.insert(
            "system_reminders_count".into(),
            Value::from(reminder_count as i64),
        );
        if truncated {
            out.insert("system_reminders_truncated".into(), Value::Bool(true));
            out.insert(
                "system_reminders_original_length".into(),
                Value::from(js_length(&full_reminders) as i64),
            );
        }
    }
    if let Some(last) = message_hashes.last() {
        state.set_last_reported(query_source, last);
    }
    out
}

/// `span.type` values (`sessionTracing.ts:49-55`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum SpanType {
    Interaction,
    LlmRequest,
    Tool,
    ToolBlockedOnUser,
    ToolExecution,
    Hook,
}

impl SpanType {
    /// The literal attribute value, verbatim from the union.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interaction => "interaction",
            Self::LlmRequest => "llm_request",
            Self::Tool => "tool",
            Self::ToolBlockedOnUser => "tool.blocked_on_user",
            Self::ToolExecution => "tool.execution",
            Self::Hook => "hook",
        }
    }
}

/// `createSpanAttributes` (`sessionTracing.ts:156-169`): base telemetry
/// attributes, then `span.type`, then the caller's custom attributes — so a
/// custom `span.type` overrides the positional one, and custom keys override
/// base keys. `base_attributes` is passed in rather than computed because
/// `getTelemetryAttributes()` reads config/auth/session state owned by other
/// lanes.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn create_span_attributes(
    base_attributes: Map<String, Value>,
    span_type: SpanType,
    custom_attributes: Map<String, Value>,
) -> Map<String, Value> {
    let mut attributes = base_attributes;
    attributes.insert(
        "span.type".into(),
        Value::String(span_type.as_str().to_string()),
    );
    for (key, value) in custom_attributes {
        attributes.insert(key, value);
    }
    attributes
}

/// `startInteractionSpan`'s attribute set (`sessionTracing.ts:210-214`), with
/// the redaction decision applied by the caller's env gate.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn interaction_span_attributes(
    base_attributes: Map<String, Value>,
    user_prompt: &str,
    redact: bool,
    interaction_sequence: u64,
) -> Map<String, Value> {
    let mut custom = Map::new();
    custom.insert(
        "user_prompt".into(),
        Value::String(if redact {
            "<REDACTED>".to_string()
        } else {
            user_prompt.to_string()
        }),
    );
    custom.insert(
        "user_prompt_length".into(),
        Value::from(js_length(user_prompt) as i64),
    );
    custom.insert(
        "interaction.sequence".into(),
        Value::from(interaction_sequence as i64),
    );
    // `user_prompt_length` is the UNREDACTED length even when the prompt text
    // is redacted (`:212` reads `userPrompt.length`, not `promptToLog.length`).
    create_span_attributes(base_attributes, SpanType::Interaction, custom)
}

/// `startLLMRequestSpan`'s attribute set (`sessionTracing.ts:310-314`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn llm_request_span_attributes(
    base_attributes: Map<String, Value>,
    model: &str,
    inside_interaction: bool,
    fast_mode: bool,
) -> Map<String, Value> {
    let mut custom = Map::new();
    custom.insert("model".into(), Value::String(model.to_string()));
    custom.insert(
        "llm_request.context".into(),
        Value::String(if inside_interaction {
            "interaction".to_string()
        } else {
            "standalone".to_string()
        }),
    );
    custom.insert(
        "speed".into(),
        Value::String(if fast_mode { "fast" } else { "normal" }.to_string()),
    );
    create_span_attributes(base_attributes, SpanType::LlmRequest, custom)
}

/// `endLLMRequestSpan`'s end attributes (`sessionTracing.ts:429-456`). Every
/// field is optional and only written when `!== undefined`, which is why the
/// input is `Option`s rather than a defaulted struct.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn llm_request_end_attributes(metadata: &LLMRequestEnd) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("duration_ms".into(), Value::from(metadata.duration_ms));
    if let Some(v) = metadata.input_tokens {
        out.insert("input_tokens".into(), Value::from(v));
    }
    if let Some(v) = metadata.output_tokens {
        out.insert("output_tokens".into(), Value::from(v));
    }
    if let Some(v) = metadata.cache_read_tokens {
        out.insert("cache_read_tokens".into(), Value::from(v));
    }
    if let Some(v) = metadata.cache_creation_tokens {
        out.insert("cache_creation_tokens".into(), Value::from(v));
    }
    if let Some(v) = metadata.success {
        out.insert("success".into(), Value::Bool(v));
    }
    if let Some(v) = metadata.status_code {
        out.insert("status_code".into(), Value::from(v));
    }
    if let Some(v) = &metadata.error {
        out.insert("error".into(), Value::String(v.clone()));
    }
    if let Some(v) = metadata.attempt {
        out.insert("attempt".into(), Value::from(v));
    }
    if let Some(v) = metadata.has_tool_call {
        out.insert("response.has_tool_call".into(), Value::Bool(v));
    }
    if let Some(v) = metadata.ttft_ms {
        out.insert("ttft_ms".into(), Value::from(v));
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct LLMRequestEnd {
    pub duration_ms: i64,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_creation_tokens: Option<i64>,
    pub success: Option<bool>,
    pub status_code: Option<i64>,
    pub error: Option<String>,
    pub attempt: Option<i64>,
    pub has_tool_call: Option<bool>,
    pub ttft_ms: Option<i64>,
}

/// `endToolBlockedOnUserSpan`'s attributes (`sessionTracing.ts:606-613`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn tool_blocked_on_user_end_attributes(
    duration_ms: i64,
    decision: Option<&str>,
    source: Option<&str>,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("duration_ms".into(), Value::from(duration_ms));
    if let Some(v) = decision {
        out.insert("decision".into(), Value::String(v.to_string()));
    }
    if let Some(v) = source {
        out.insert("source".into(), Value::String(v.to_string()));
    }
    out
}

/// `startHookSpan`'s attributes (`sessionTracing.ts:857-862`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn hook_span_attributes(
    base_attributes: Map<String, Value>,
    hook_event: &str,
    hook_name: &str,
    num_hooks: i64,
    hook_definitions: &str,
) -> Map<String, Value> {
    let mut custom = Map::new();
    custom.insert("hook_event".into(), Value::String(hook_event.to_string()));
    custom.insert("hook_name".into(), Value::String(hook_name.to_string()));
    custom.insert("num_hooks".into(), Value::from(num_hooks));
    custom.insert(
        "hook_definitions".into(),
        Value::String(hook_definitions.to_string()),
    );
    create_span_attributes(base_attributes, SpanType::Hook, custom)
}

/// `endHookSpan`'s attributes (`sessionTracing.ts:908-921`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn hook_end_attributes(
    duration_ms: i64,
    num_success: Option<i64>,
    num_blocking: Option<i64>,
    num_non_blocking_error: Option<i64>,
    num_cancelled: Option<i64>,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("duration_ms".into(), Value::from(duration_ms));
    if let Some(v) = num_success {
        out.insert("num_success".into(), Value::from(v));
    }
    if let Some(v) = num_blocking {
        out.insert("num_blocking".into(), Value::from(v));
    }
    if let Some(v) = num_non_blocking_error {
        out.insert("num_non_blocking_error".into(), Value::from(v));
    }
    if let Some(v) = num_cancelled {
        out.insert("num_cancelled".into(), Value::from(v));
    }
    out
}

/// `endToolSpan`'s attributes (`sessionTracing.ts:715-728`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn tool_end_attributes(duration_ms: i64, result_tokens: Option<i64>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("duration_ms".into(), Value::from(duration_ms));
    if let Some(v) = result_tokens {
        out.insert("result_tokens".into(), Value::from(v));
    }
    out
}

/// The span names legacy passes to `tracer.startSpan`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SPAN_INTERACTION: &str = "claude_code.interaction";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SPAN_LLM_REQUEST: &str = "claude_code.llm_request";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SPAN_TOOL: &str = "claude_code.tool";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SPAN_TOOL_BLOCKED_ON_USER: &str = "claude_code.tool.blocked_on_user";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SPAN_TOOL_EXECUTION: &str = "claude_code.tool.execution";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SPAN_HOOK: &str = "claude_code.hook";

/// `SPAN_TTL_MS` / the 60s sweep interval (`sessionTracing.ts:79`, `:103-116`)
/// and the matching pair in `perfettoTracing.ts:121-122`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SPAN_TTL_MS: i64 = 30 * 60 * 1000;
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SPAN_CLEANUP_INTERVAL_MS: i64 = 60_000;

/// The orphan-span sweep (`sessionTracing.ts:103-116`). Legacy walks
/// `activeSpans`, drops entries whose `WeakRef` already went stale, and ends
/// (then drops) entries older than the TTL that were never ended.
///
/// Rust has no `WeakRef` here, so a span is either tracked or already gone; the
/// `stale_dropped` counter exists because the legacy loop deletes those entries
/// too and the observable effect (a smaller map) is the same.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SweepReport {
    pub ended: Vec<String>,
    pub stale_dropped: usize,
    pub kept: usize,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn sweep_orphan_spans(active: &mut HashMap<String, (i64, bool)>, now_ms: i64) -> SweepReport {
    let cutoff = now_ms - SPAN_TTL_MS;
    let mut report = SweepReport::default();
    let mut expired = Vec::new();
    for (id, (start_time, ended)) in active.iter() {
        if *start_time < cutoff {
            expired.push(id.clone());
            if !*ended {
                report.ended.push(id.clone());
            }
        }
    }
    for id in expired {
        active.remove(&id);
    }
    report.kept = active.len();
    report
}

// ---------------------------------------------------------------------------
// perfettoTracing.ts — the local Chrome Trace Event writer
// ---------------------------------------------------------------------------

/// The Chrome Trace Event phases (`perfettoTracing.ts:47-56`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TraceEventPhase {
    /// Begin duration event
    Begin,
    /// End duration event
    End,
    /// Complete event (with duration)
    Complete,
    /// Instant event
    Instant,
    /// Counter event
    Counter,
    /// Async begin
    AsyncBegin,
    /// Async instant
    AsyncInstant,
    /// Async end
    AsyncEnd,
    /// Metadata event
    Metadata,
}

impl TraceEventPhase {
    /// The single-character wire value. Perfetto's parser keys on these exact
    /// bytes, so a wrong letter silently produces an empty trace.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Begin => "B",
            Self::End => "E",
            Self::Complete => "X",
            Self::Instant => "i",
            Self::Counter => "C",
            Self::AsyncBegin => "b",
            Self::AsyncInstant => "n",
            Self::AsyncEnd => "e",
            Self::Metadata => "M",
        }
    }
}

/// One entry in `traceEvents` (`perfettoTracing.ts:58-69`).
///
/// Optional fields are `Option` and serialized with `skip_serializing_if`
/// semantics applied manually below, because `JSON.stringify` **drops**
/// `undefined` object properties (verified: `{"a":1,"c":2}` for
/// `{a:1,b:undefined,c:2}`) — a trace file full of `"dur":null` would not be
/// parity, and Perfetto renders `null` duration as a real value.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TraceEvent {
    pub name: String,
    pub cat: String,
    pub ph: TraceEventPhase,
    /// Microseconds relative to trace start.
    pub ts: i64,
    pub pid: i64,
    pub tid: i64,
    pub dur: Option<i64>,
    pub args: Option<Args>,
    pub id: Option<String>,
    pub scope: Option<String>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl TraceEvent {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn new(name: &str, cat: &str, ph: TraceEventPhase, ts: i64, pid: i64, tid: i64) -> Self {
        TraceEvent {
            name: name.to_string(),
            cat: cat.to_string(),
            ph,
            ts,
            pid,
            tid,
            dur: None,
            args: None,
            id: None,
            scope: None,
        }
    }

    fn with_args(mut self, args: Args) -> Self {
        self.args = Some(args);
        self
    }

    /// Serialize to the JSON object legacy writes, omitting unset optionals.
    /// Key order is the literal order of the object at `perfettoTracing.ts:59`.
    fn write_to(&self, out: &mut String) {
        use std::fmt::Write as _;

        out.push('{');
        out.push_str(&json_string("name"));
        out.push(':');
        out.push_str(&json_string(&self.name));
        // Write straight into the destination: `format!` allocated a fresh
        // String for every scalar on every event, and a 100k-event snapshot
        // serialises five of them per event.
        let _ = write!(
            out,
            ",\"cat\":{},\"ph\":\"{}\",\"ts\":{},\"pid\":{},\"tid\":{}",
            json_string(&self.cat),
            self.ph.as_str(),
            self.ts,
            self.pid,
            self.tid
        );
        if let Some(dur) = self.dur {
            let _ = write!(out, ",\"dur\":{dur}");
        }
        if let Some(args) = &self.args {
            out.push_str(",\"args\":");
            args.write_to(out);
        }
        if let Some(id) = &self.id {
            let _ = write!(out, ",\"id\":{}", json_string(id));
        }
        if let Some(scope) = &self.scope {
            let _ = write!(out, ",\"scope\":{}", json_string(scope));
        }
        out.push('}');
    }

    /// The same content as a `Value`, for assertions that do not care about key
    /// order. [`TraceDocument::to_string`] is the byte-faithful path.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("name".into(), Value::String(self.name.clone()));
        out.insert("cat".into(), Value::String(self.cat.clone()));
        out.insert("ph".into(), Value::String(self.ph.as_str().to_string()));
        out.insert("ts".into(), Value::from(self.ts));
        out.insert("pid".into(), Value::from(self.pid));
        out.insert("tid".into(), Value::from(self.tid));
        if let Some(dur) = self.dur {
            out.insert("dur".into(), Value::from(dur));
        }
        if let Some(args) = &self.args {
            let mut map = Map::new();
            for (key, value) in args.iter() {
                map.insert(key.to_string(), value.clone());
            }
            out.insert("args".into(), Value::Object(map));
        }
        if let Some(id) = &self.id {
            out.insert("id".into(), Value::String(id.clone()));
        }
        if let Some(scope) = &self.scope {
            out.insert("scope".into(), Value::String(scope.clone()));
        }
        Value::Object(out)
    }
}

/// Build the args map from `(key, Option<Value>)` pairs, dropping the `None`s —
/// the Rust expression of JS object spread with `undefined` values. Insertion
/// order is preserved, which is what `JSON.stringify` serializes.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn trace_args(pairs: Vec<(&str, Option<Value>)>) -> Args {
    let mut out = Args::new();
    for (key, value) in pairs {
        if let Some(value) = value {
            out.insert(key, value);
        }
    }
    out
}

/// `MAX_EVENTS` (`perfettoTracing.ts:106`): 100k events, ~30MB at ~300B/event.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_EVENTS: usize = 100_000;

/// The default trace filename shape (`:273-274`):
/// `{config_home}/traces/trace-{session_id}.json`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TRACES_SUBDIR: &str = "traces";

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn default_trace_path(config_home: &std::path::Path, session_id: &str) -> std::path::PathBuf {
    config_home
        .join(TRACES_SUBDIR)
        .join(format!("trace-{session_id}.json"))
}

/// `initializePerfettoTracing`'s enable decision (`:253-278`).
///
/// Enabled when `CLAUDE_CODE_PERFETTO_TRACE` is set and is NOT defined-falsy;
/// a truthy value means "default path under the config home", anything else is
/// taken as a literal file path. Note the third case: `=0` disables, `=no`
/// disables, but `=disabled` ENABLES tracing and writes to a file literally
/// named `disabled`. That asymmetry is `isEnvDefinedFalsy`'s allowlist, and it
/// is preserved.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum PerfettoEnable {
    Disabled,
    /// Value was truthy (`1`/`true`/`yes`/`on`) -> default traces directory.
    DefaultPath,
    /// Value was a non-empty, non-falsy, non-truthy string -> a path.
    Path(String),
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn perfetto_enable_decision(
    env_value: Option<&str>,
    feature_perfetto_tracing: bool,
) -> PerfettoEnable {
    // `feature('PERFETTO_TRACING')` is a build-time dead-code gate (`:260`);
    // in external builds the entire block is erased.
    if !feature_perfetto_tracing {
        return PerfettoEnable::Disabled;
    }
    let Some(env_value) = env_value else {
        return PerfettoEnable::Disabled;
    };
    if env_value.is_empty() || is_env_defined_falsy(Some(env_value)) {
        return PerfettoEnable::Disabled;
    }
    if is_env_truthy(Some(env_value)) {
        return PerfettoEnable::DefaultPath;
    }
    PerfettoEnable::Path(env_value.to_string())
}

/// `parseInt(process.env.CLAUDE_CODE_PERFETTO_WRITE_INTERVAL_S ?? '', 10)`
/// gated on `> 0` (`:285-298`). The `??` (not `||`) means an empty var reaches
/// `parseInt` and yields NaN, which fails `> 0` — so periodic writes stay off.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn perfetto_write_interval_seconds(env_value: Option<&str>) -> Option<i64> {
    let parsed = parse_int_radix10(env_value.unwrap_or(""))?;
    (parsed > 0).then_some(parsed)
}

/// The pending begin/end pair (`perfettoTracing.ts:85-91`).
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PendingSpan {
    pub name: String,
    pub category: String,
    pub start_time: i64,
    pub process_id: i64,
    pub thread_id: i64,
    pub args: Args,
}

/// An agent's identity within the trace (`:74-80`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct AgentInfo {
    pub agent_id: String,
    pub agent_name: String,
    pub parent_agent_id: Option<String>,
    pub process_id: i64,
    pub thread_id: i64,
}

/// The whole tracer. Legacy keeps this in module-level mutable globals; here it
/// is a struct so tests can build isolated instances, and the production
/// singleton is a `Mutex<PerfettoTracer>` owned by `main.rs`.
///
/// `now_ms` is injected (legacy: `Date.now()`) and `session_id` is a field
/// (legacy: `getSessionId()`), because both are process state owned elsewhere.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct PerfettoTracer {
    pub enabled: bool,
    pub trace_path: Option<std::path::PathBuf>,
    /// Legacy reads `getSessionId()` at document-build time; storing it makes
    /// the tracer hermetic (no ambient session state) and the trace file's
    /// `metadata.session_id` testable.
    pub session_id: String,
    /// `metadataEvents` — kept separate from `events` so eviction cannot remove
    /// the process/thread labels Perfetto UI needs (`:96-99`).
    pub metadata_events: Vec<TraceEvent>,
    pub events: Vec<TraceEvent>,
    pub pending_spans: IdMap<PendingSpan>,
    pub agent_registry: HashMap<String, AgentInfo>,
    pub agent_id_to_process_id: HashMap<String, i64>,
    pub total_agent_count: i64,
    pub start_time_ms: i64,
    pub span_id_counter: i64,
    pub process_id_counter: i64,
    pub trace_written: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl PerfettoTracer {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(start_time_ms: i64) -> Self {
        PerfettoTracer {
            enabled: false,
            trace_path: None,
            session_id: String::new(),
            metadata_events: Vec::new(),
            events: Vec::new(),
            pending_spans: IdMap::new(),
            agent_registry: HashMap::new(),
            agent_id_to_process_id: HashMap::new(),
            total_agent_count: 0,
            start_time_ms,
            span_id_counter: 0,
            // `processIdCounter = 1` at module scope (`:115`), and
            // `getProcessIdForAgent` increments BEFORE storing (`:139-141`),
            // so the first non-main agent gets pid 2.
            process_id_counter: 1,
            trace_written: false,
        }
    }

    /// The enable decision plus path resolution of
    /// `initializePerfettoTracing` (`:253-278`), applied to this tracer.
    ///
    /// `config_home` is the caller's `getClaudeConfigHomeDir()` equivalent —
    /// `$CODENESS_CONFIG_DIR` / `~/.codeness` in this CLI, `~/.doge` in legacy.
    /// Returns `false` when tracing stays disabled, mirroring the early return
    /// at `:261-266`.
    pub fn initialize(
        &mut self,
        env_value: Option<&str>,
        feature_perfetto_tracing: bool,
        config_home: &std::path::Path,
        session_id: &str,
        now_ms: i64,
    ) -> bool {
        match perfetto_enable_decision(env_value, feature_perfetto_tracing) {
            PerfettoEnable::Disabled => false,
            PerfettoEnable::DefaultPath => {
                self.enable(
                    default_trace_path(config_home, session_id),
                    session_id,
                    now_ms,
                );
                true
            }
            PerfettoEnable::Path(path) => {
                self.enable(std::path::PathBuf::from(path), session_id, now_ms);
                true
            }
        }
    }

    /// The state `initializePerfettoTracing` sets once enabled (`:268-269`),
    /// plus the main-agent metadata emission at `:332-333`.
    pub fn enable(&mut self, trace_path: std::path::PathBuf, session_id: &str, now_ms: i64) {
        self.enabled = true;
        self.start_time_ms = now_ms;
        self.trace_path = Some(trace_path);
        self.session_id = session_id.to_string();
        let info = self.current_agent_info(session_id, "main", None, session_id);
        self.emit_process_metadata(&info);
    }

    /// `getTimestamp` (`:172-174`): `(Date.now() - startTimeMs) * 1000`.
    ///
    /// Multiplied after a millisecond subtraction, so the microsecond field is
    /// always a whole number of ms scaled by 1000 — sub-millisecond resolution
    /// does not exist in these traces.
    pub fn timestamp(&self, now_ms: i64) -> i64 {
        (now_ms - self.start_time_ms) * 1000
    }

    /// `generateSpanId` (`:179-181`): `span_${++counter}`, so ids start at
    /// `span_1`.
    pub fn generate_span_id(&mut self) -> String {
        self.span_id_counter += 1;
        format!("span_{}", self.span_id_counter)
    }

    /// `getProcessIdForAgent` (`:135-142`).
    pub fn process_id_for_agent(&mut self, agent_id: &str) -> i64 {
        if let Some(existing) = self.agent_id_to_process_id.get(agent_id) {
            return *existing;
        }
        self.process_id_counter += 1;
        self.agent_id_to_process_id
            .insert(agent_id.to_string(), self.process_id_counter);
        self.process_id_counter
    }

    /// `getCurrentAgentInfo` (`:147-167`).
    ///
    /// The main agent — the one whose `agentId` equals the session id — always
    /// gets pid 1, never a counter value (`:160`). Registration also bumps
    /// `totalAgentCount`, so re-fetching a known agent does NOT double count
    /// (the `if (existing) return existing` early path).
    pub fn current_agent_info(
        &mut self,
        agent_id: &str,
        agent_name: &str,
        parent_agent_id: Option<&str>,
        session_id: &str,
    ) -> AgentInfo {
        if let Some(existing) = self.agent_registry.get(agent_id) {
            return existing.clone();
        }
        let process_id = if agent_id == session_id {
            1
        } else {
            self.process_id_for_agent(agent_id)
        };
        let info = AgentInfo {
            agent_id: agent_id.to_string(),
            agent_name: agent_name.to_string(),
            parent_agent_id: parent_agent_id.map(str::to_string),
            process_id,
            thread_id: string_to_numeric_hash(agent_name),
        };
        self.agent_registry
            .insert(agent_id.to_string(), info.clone());
        self.total_agent_count += 1;
        info
    }

    /// `emitProcessMetadata` (`:340-379`): process_name, thread_name, and
    /// optionally parent_agent — all with `ts: 0`, `cat: '__metadata'`,
    /// `ph: 'M'`. A no-op when disabled, exactly like the guard at `:341`.
    pub fn emit_process_metadata(&mut self, info: &AgentInfo) {
        if !self.enabled {
            return;
        }
        let name_args = trace_args(vec![("name", Some(Value::String(info.agent_name.clone())))]);
        self.metadata_events.push(
            TraceEvent::new(
                "process_name",
                "__metadata",
                TraceEventPhase::Metadata,
                0,
                info.process_id,
                0,
            )
            .with_args(name_args.clone()),
        );
        self.metadata_events.push(
            TraceEvent::new(
                "thread_name",
                "__metadata",
                TraceEventPhase::Metadata,
                0,
                info.process_id,
                info.thread_id,
            )
            .with_args(name_args),
        );
        if let Some(parent) = &info.parent_agent_id {
            self.metadata_events.push(
                TraceEvent::new(
                    "parent_agent",
                    "__metadata",
                    TraceEventPhase::Metadata,
                    0,
                    info.process_id,
                    0,
                )
                .with_args(trace_args(vec![(
                    "parent_agent_id",
                    Some(Value::String(parent.clone())),
                )])),
            );
        }
    }

    /// `registerAgent` (`:392-410`). Note this BYPASSES `current_agent_info`:
    /// it builds the `AgentInfo` inline with `getProcessIdForAgent` unconditionally,
    /// so a subagent registered with an id that happens to equal the session id
    /// still gets a counter pid, not 1. It also does not read the parent from
    /// anywhere — `parentAgentId` is the argument.
    pub fn register_agent(
        &mut self,
        agent_id: &str,
        agent_name: &str,
        parent_agent_id: Option<&str>,
    ) {
        if !self.enabled {
            return;
        }
        let info = AgentInfo {
            agent_id: agent_id.to_string(),
            agent_name: agent_name.to_string(),
            parent_agent_id: parent_agent_id.map(str::to_string),
            process_id: self.process_id_for_agent(agent_id),
            thread_id: string_to_numeric_hash(agent_name),
        };
        self.agent_registry
            .insert(agent_id.to_string(), info.clone());
        self.total_agent_count += 1;
        self.emit_process_metadata(&info);
    }

    /// `unregisterAgent` (`:416-420`) — deletes from BOTH maps, so a later
    /// re-registration of the same id gets a NEW pid. The counter never reuses
    /// numbers, and `total_agent_count` never goes down; it is a lifetime count.
    pub fn unregister_agent(&mut self, agent_id: &str) {
        if !self.enabled {
            return;
        }
        self.agent_registry.remove(agent_id);
        self.agent_id_to_process_id.remove(agent_id);
    }

    fn push_event(&mut self, event: TraceEvent) {
        self.events.push(event);
    }

    /// `startLLMRequestPerfettoSpan` (`:425-463`).
    pub fn start_llm_request_span(
        &mut self,
        args: &LLMRequestStart,
        agent: &AgentInfo,
        now_ms: i64,
    ) -> String {
        if !self.enabled {
            return String::new();
        }
        let span_id = self.generate_span_id();
        let start_time = self.timestamp(now_ms);
        let pending_args = trace_args(vec![
            ("model", Some(Value::String(args.model.clone()))),
            (
                "prompt_tokens",
                args.prompt_tokens.map(|v| Value::from(v as i64)),
            ),
            (
                "message_id",
                args.message_id.as_ref().map(|v| Value::String(v.clone())),
            ),
            (
                "is_speculative",
                Some(Value::Bool(args.is_speculative.unwrap_or(false))),
            ),
            (
                "query_source",
                args.query_source.as_ref().map(|v| Value::String(v.clone())),
            ),
        ]);
        self.pending_spans.insert(
            span_id.clone(),
            PendingSpan {
                name: "API Call".into(),
                category: "api".into(),
                start_time,
                process_id: agent.process_id,
                thread_id: agent.thread_id,
                args: pending_args.clone(),
            },
        );
        self.push_event(
            TraceEvent::new(
                "API Call",
                "api",
                TraceEventPhase::Begin,
                start_time,
                agent.process_id,
                agent.thread_id,
            )
            .with_args(pending_args),
        );
        span_id
    }

    /// `endLLMRequestPerfettoSpan` (`:468-685`) — the largest function in the
    /// lane: derived metrics (ITPS/OTPS/cache-hit), a Request Setup sub-span,
    /// retry attempt sub-spans, First Token + Sampling sub-spans, then the API
    /// Call end event. Returns `false` when disabled or the span is unknown,
    /// matching the two silent early returns at `:486-489`.
    pub fn end_llm_request_span(
        &mut self,
        span_id: &str,
        metadata: &LLMRequestEndTrace,
        now_ms: i64,
    ) -> bool {
        if !self.enabled || span_id.is_empty() {
            return false;
        }
        let Some(pending) = self.pending_spans.get(span_id).cloned() else {
            return false;
        };
        let end_time = self.timestamp(now_ms);
        let duration = end_time - pending.start_time;

        let prompt_tokens = metadata
            .prompt_tokens
            .or_else(|| pending.args.get("prompt_tokens").and_then(Value::as_i64));
        let ttft_ms = metadata.ttft_ms;
        let ttlt_ms = metadata.ttlt_ms;
        let output_tokens = metadata.output_tokens;
        let cache_read_tokens = metadata.cache_read_tokens;

        // ITPS: input tokens per second (`:503-506`), Math.round(x*100)/100.
        let itps = match (ttft_ms, prompt_tokens) {
            (Some(ttft), Some(tokens)) if ttft > 0 => {
                Some(round2(tokens as f64 / (ttft as f64 / 1000.0)))
            }
            _ => None,
        };
        // OTPS over `samplingMs = ttlt - ttft` (`:509-514`) — note this is the
        // RAW difference, which still contains setup time. The Sampling SUB-SPAN
        // below uses a different duration (it subtracts setup too), and the
        // source flags exactly that at `:643-645`.
        let sampling_ms = match (ttlt_ms, ttft_ms) {
            (Some(ttlt), Some(ttft)) => Some(ttlt as f64 - ttft as f64),
            _ => None,
        };
        let otps = match (sampling_ms, output_tokens) {
            (Some(sampling), Some(tokens)) if sampling > 0.0 => {
                Some(round2(tokens as f64 / (sampling / 1000.0)))
            }
            _ => None,
        };
        // cache hit rate in percent, scaled by 10000 then /100 (`:517-522`).
        let cache_hit_rate_pct = match (cache_read_tokens, prompt_tokens) {
            (Some(read), Some(tokens)) if tokens > 0 => {
                Some(round2((read as f64 / tokens as f64) * 100.0))
            }
            _ => None,
        };

        let setup_us = metadata
            .request_setup_ms
            .filter(|v| *v > 0)
            .map(|v| v * 1000)
            .unwrap_or(0);

        // `{...pending.args, ttft_ms, ...}` (`:528-545`): the begin-time keys
        // keep their original positions and are overwritten in place, and the
        // not-yet-present ones append in literal order. `message_id` and
        // `success` read `?? fallback` inside the merge, so their value is the
        // metadata field or the pending one / true.
        let mut end_args = pending.args.clone();
        end_args.extend_spread(&trace_args(vec![
            ("ttft_ms", ttft_ms.map(|v| Value::from(v))),
            ("ttlt_ms", ttlt_ms.map(|v| Value::from(v))),
            ("prompt_tokens", prompt_tokens.map(|v| Value::from(v))),
            (
                "output_tokens",
                output_tokens.map(|v| Value::from(v as i64)),
            ),
            (
                "cache_read_tokens",
                cache_read_tokens.map(|v| Value::from(v as i64)),
            ),
            (
                "cache_creation_tokens",
                metadata
                    .cache_creation_tokens
                    .map(|v| Value::from(v as i64)),
            ),
            (
                "message_id",
                metadata
                    .message_id
                    .as_ref()
                    .map(|v| Value::String(v.clone()))
                    .or_else(|| pending.args.get("message_id").cloned()),
            ),
            (
                "success",
                Some(Value::Bool(metadata.success.unwrap_or(true))),
            ),
            (
                "error",
                metadata.error.as_ref().map(|v| Value::String(v.clone())),
            ),
            // duration/1000 - microseconds to milliseconds, as a fraction.
            ("duration_ms", Some(ms_from_micros(duration))),
            (
                "request_setup_ms",
                metadata.request_setup_ms.map(|v| Value::from(v)),
            ),
            ("itps", itps.map(js_number)),
            ("otps", otps.map(js_number)),
            ("cache_hit_rate_pct", cache_hit_rate_pct.map(js_number)),
        ]));

        // Request Setup sub-span + retry attempts (`:549-609`).
        if setup_us > 0 {
            let setup_end_ts = pending.start_time + setup_us;
            self.push_event(
                TraceEvent::new(
                    "Request Setup",
                    "api,setup",
                    TraceEventPhase::Begin,
                    pending.start_time,
                    pending.process_id,
                    pending.thread_id,
                )
                .with_args(trace_args(vec![
                    (
                        "request_setup_ms",
                        metadata.request_setup_ms.map(|v| Value::from(v as i64)),
                    ),
                    (
                        "attempt_count",
                        Some(Value::from(
                            metadata
                                .attempt_start_times
                                .as_ref()
                                .map_or(1, |v| v.len() as i64),
                        )),
                    ),
                ])),
            );

            if let Some(attempts) = &metadata.attempt_start_times {
                if attempts.len() > 1 {
                    let base_wall_ms = attempts[0];
                    for i in 0..attempts.len() - 1 {
                        let attempt_start =
                            pending.start_time + (attempts[i] - base_wall_ms) * 1000;
                        let attempt_end =
                            pending.start_time + (attempts[i + 1] - base_wall_ms) * 1000;
                        let name = format!("Attempt {} (retry)", i + 1);
                        self.push_event(
                            TraceEvent::new(
                                &name,
                                "api,retry",
                                TraceEventPhase::Begin,
                                attempt_start,
                                pending.process_id,
                                pending.thread_id,
                            )
                            .with_args(trace_args(vec![(
                                "attempt",
                                Some(Value::from((i + 1) as i64)),
                            )])),
                        );
                        self.push_event(TraceEvent::new(
                            &name,
                            "api,retry",
                            TraceEventPhase::End,
                            attempt_end,
                            pending.process_id,
                            pending.thread_id,
                        ));
                    }
                }
            }

            self.push_event(TraceEvent::new(
                "Request Setup",
                "api,setup",
                TraceEventPhase::End,
                setup_end_ts,
                pending.process_id,
                pending.thread_id,
            ));
        }

        // First Token + Sampling (`:613-671`).
        if let Some(ttft) = ttft_ms {
            let first_token_start = pending.start_time + setup_us;
            let first_token_end = first_token_start + ttft * 1000;
            self.push_event(
                TraceEvent::new(
                    "First Token",
                    "api,ttft",
                    TraceEventPhase::Begin,
                    first_token_start,
                    pending.process_id,
                    pending.thread_id,
                )
                .with_args(trace_args(vec![
                    ("ttft_ms", Some(Value::from(ttft))),
                    ("prompt_tokens", prompt_tokens.map(|v| Value::from(v))),
                    ("itps", itps.map(js_number)),
                    ("cache_hit_rate_pct", cache_hit_rate_pct.map(js_number)),
                ])),
            );
            self.push_event(TraceEvent::new(
                "First Token",
                "api,ttft",
                TraceEventPhase::End,
                first_token_end,
                pending.process_id,
                pending.thread_id,
            ));

            let actual_sampling_ms =
                ttlt_ms.map(|ttlt| (ttlt - ttft) as f64 - setup_us as f64 / 1000.0);
            if let Some(sampling) = actual_sampling_ms
                && sampling > 0.0
            {
                self.push_event(
                    TraceEvent::new(
                        "Sampling",
                        "api,sampling",
                        TraceEventPhase::Begin,
                        first_token_end,
                        pending.process_id,
                        pending.thread_id,
                    )
                    .with_args(trace_args(vec![
                        ("sampling_ms", Some(js_number(sampling))),
                        (
                            "output_tokens",
                            output_tokens.map(|v| Value::from(v as i64)),
                        ),
                        ("otps", otps.map(js_number)),
                    ])),
                );
                self.push_event(TraceEvent::new(
                    "Sampling",
                    "api,sampling",
                    TraceEventPhase::End,
                    first_token_end + (sampling * 1000.0) as i64,
                    pending.process_id,
                    pending.thread_id,
                ));
            }
        }

        self.push_event(
            TraceEvent::new(
                &pending.name.clone(),
                &pending.category,
                TraceEventPhase::End,
                end_time,
                pending.process_id,
                pending.thread_id,
            )
            .with_args(end_args),
        );
        self.pending_spans.remove(span_id);
        true
    }

    /// `startToolPerfettoSpan` (`:690-722`): name `Tool: {toolName}`, category
    /// `tool`, args spread with `tool_name` FIRST so a caller-supplied
    /// `tool_name` in `args` overwrites it (JS spread order, `:703-707`).
    pub fn start_tool_span(
        &mut self,
        tool_name: &str,
        args: Option<&Args>,
        agent: &AgentInfo,
        now_ms: i64,
    ) -> String {
        if !self.enabled {
            return String::new();
        }
        let span_id = self.generate_span_id();
        let start_time = self.timestamp(now_ms);
        let mut pending_args = Args::new();
        pending_args.insert("tool_name", Value::String(tool_name.to_string()));
        if let Some(args) = args {
            pending_args.extend_spread(args);
        }
        self.pending_spans.insert(
            span_id.clone(),
            PendingSpan {
                name: format!("Tool: {tool_name}"),
                category: "tool".into(),
                start_time,
                process_id: agent.process_id,
                thread_id: agent.thread_id,
                args: pending_args.clone(),
            },
        );
        self.push_event(
            TraceEvent::new(
                &format!("Tool: {tool_name}"),
                "tool",
                TraceEventPhase::Begin,
                start_time,
                agent.process_id,
                agent.thread_id,
            )
            .with_args(pending_args),
        );
        span_id
    }

    /// `endToolPerfettoSpan` (`:727-763`).
    pub fn end_tool_span(
        &mut self,
        span_id: &str,
        metadata: Option<&ToolEnd>,
        now_ms: i64,
    ) -> bool {
        if !self.enabled || span_id.is_empty() {
            return false;
        }
        let Some(pending) = self.pending_spans.get(span_id).cloned() else {
            return false;
        };
        let end_time = self.timestamp(now_ms);
        let duration = end_time - pending.start_time;
        let mut args = pending.args.clone();
        args.insert(
            "success",
            Value::Bool(metadata.and_then(|m| m.success).unwrap_or(true)),
        );
        match metadata.and_then(|m| m.error.clone()) {
            Some(error) => {
                args.insert("error", Value::String(error));
            }
            None => {
                args.remove("error");
            }
        }
        match metadata.and_then(|m| m.result_tokens) {
            Some(v) => {
                args.insert("result_tokens", Value::from(v));
            }
            None => {
                args.remove("result_tokens");
            }
        }
        args.insert("duration_ms", ms_from_micros(duration));
        self.push_event(
            TraceEvent::new(
                &pending.name,
                &pending.category,
                TraceEventPhase::End,
                end_time,
                pending.process_id,
                pending.thread_id,
            )
            .with_args(args),
        );
        self.pending_spans.remove(span_id);
        true
    }

    /// `startUserInputPerfettoSpan` (`:768-796`).
    pub fn start_user_input_span(
        &mut self,
        context: Option<&str>,
        agent: &AgentInfo,
        now_ms: i64,
    ) -> String {
        if !self.enabled {
            return String::new();
        }
        let span_id = self.generate_span_id();
        let start_time = self.timestamp(now_ms);
        let args = trace_args(vec![(
            "context",
            context.map(|v| Value::String(v.to_string())),
        )]);
        self.pending_spans.insert(
            span_id.clone(),
            PendingSpan {
                name: "Waiting for User Input".into(),
                category: "user_input".into(),
                start_time,
                process_id: agent.process_id,
                thread_id: agent.thread_id,
                args: args.clone(),
            },
        );
        self.push_event(
            TraceEvent::new(
                "Waiting for User Input",
                "user_input",
                TraceEventPhase::Begin,
                start_time,
                agent.process_id,
                agent.thread_id,
            )
            .with_args(args),
        );
        span_id
    }

    /// `endUserInputPerfettoSpan` (`:801-835`).
    pub fn end_user_input_span(
        &mut self,
        span_id: &str,
        metadata: Option<&UserInputEnd>,
        now_ms: i64,
    ) -> bool {
        if !self.enabled || span_id.is_empty() {
            return false;
        }
        let Some(pending) = self.pending_spans.get(span_id).cloned() else {
            return false;
        };
        let end_time = self.timestamp(now_ms);
        let duration = end_time - pending.start_time;
        let mut args = pending.args.clone();
        for key in ["decision", "source"] {
            args.remove(key);
        }
        if let Some(v) = metadata.and_then(|m| m.decision.as_deref()) {
            args.insert("decision", Value::String(v.to_string()));
        }
        if let Some(v) = metadata.and_then(|m| m.source.as_deref()) {
            args.insert("source", Value::String(v.to_string()));
        }
        args.insert("duration_ms", ms_from_micros(duration));
        self.push_event(
            TraceEvent::new(
                &pending.name,
                &pending.category,
                TraceEventPhase::End,
                end_time,
                pending.process_id,
                pending.thread_id,
            )
            .with_args(args),
        );
        self.pending_spans.remove(span_id);
        true
    }

    /// `startInteractionPerfettoSpan` (`:885-913`).
    pub fn start_interaction_span(
        &mut self,
        user_prompt: Option<&str>,
        agent: &AgentInfo,
        now_ms: i64,
    ) -> String {
        if !self.enabled {
            return String::new();
        }
        let span_id = self.generate_span_id();
        let start_time = self.timestamp(now_ms);
        let args = trace_args(vec![(
            "user_prompt_length",
            user_prompt.map(|p| Value::from(js_length(p) as i64)),
        )]);
        self.pending_spans.insert(
            span_id.clone(),
            PendingSpan {
                name: "Interaction".into(),
                category: "interaction".into(),
                start_time,
                process_id: agent.process_id,
                thread_id: agent.thread_id,
                args: args.clone(),
            },
        );
        self.push_event(
            TraceEvent::new(
                "Interaction",
                "interaction",
                TraceEventPhase::Begin,
                start_time,
                agent.process_id,
                agent.thread_id,
            )
            .with_args(args),
        );
        span_id
    }

    /// `endInteractionPerfettoSpan` (`:918-942`).
    pub fn end_interaction_span(&mut self, span_id: &str, now_ms: i64) -> bool {
        if !self.enabled || span_id.is_empty() {
            return false;
        }
        let Some(pending) = self.pending_spans.get(span_id).cloned() else {
            return false;
        };
        let end_time = self.timestamp(now_ms);
        let duration = end_time - pending.start_time;
        let mut args = pending.args.clone();
        args.insert("duration_ms", ms_from_micros(duration));
        self.push_event(
            TraceEvent::new(
                &pending.name,
                &pending.category,
                TraceEventPhase::End,
                end_time,
                pending.process_id,
                pending.thread_id,
            )
            .with_args(args),
        );
        self.pending_spans.remove(span_id);
        true
    }

    /// `emitPerfettoInstant` (`:840-858`).
    pub fn emit_instant(
        &mut self,
        name: &str,
        category: &str,
        args: Option<Args>,
        agent: &AgentInfo,
        now_ms: i64,
    ) {
        if !self.enabled {
            return;
        }
        let ts = self.timestamp(now_ms);
        let mut event = TraceEvent::new(
            name,
            category,
            TraceEventPhase::Instant,
            ts,
            agent.process_id,
            agent.thread_id,
        );
        // `args` is passed straight through, so `undefined` stays absent.
        event.args = args;
        self.push_event(event);
    }

    /// `emitPerfettoCounter` (`:863-880`): category is always `counter`, and the
    /// args object is the values map itself.
    pub fn emit_counter(&mut self, name: &str, values: &Args, agent: &AgentInfo, now_ms: i64) {
        if !self.enabled {
            return;
        }
        let ts = self.timestamp(now_ms);
        self.push_event(
            TraceEvent::new(
                name,
                "counter",
                TraceEventPhase::Counter,
                ts,
                agent.process_id,
                agent.thread_id,
            )
            .with_args(values.clone()),
        );
    }

    /// `evictStaleSpans` (`:187-209`).
    ///
    /// Compares against `getTimestamp()` in MICROSECONDS and converts the 30-min
    /// TTL to microseconds before the subtraction, so a caller that passes a
    /// millisecond `now` silently evicts nothing (or everything). Emits an `E`
    /// event marked `evicted: true` so the truncated span is visible in the UI.
    pub fn evict_stale_spans(&mut self, now_ms: i64) {
        let now = self.timestamp(now_ms);
        let ttl_us = SPAN_TTL_MS * 1000;
        let stale: Vec<String> = self
            .pending_spans
            .iter()
            .filter(|(_, span)| now - span.start_time > ttl_us)
            .map(|(id, _)| id.to_string())
            .collect();
        for span_id in stale {
            let Some(span) = self.pending_spans.remove(&span_id) else {
                continue;
            };
            let mut args = span.args.clone();
            args.insert("evicted", Value::Bool(true));
            args.insert("duration_ms", ms_from_micros(now - span.start_time));
            self.push_event(
                TraceEvent::new(
                    &span.name,
                    &span.category,
                    TraceEventPhase::End,
                    now,
                    span.process_id,
                    span.thread_id,
                )
                .with_args(args),
            );
        }
    }

    /// `evictOldestEvents` (`:232-247`): at the cap, splice out the oldest half
    /// and unshift a `trace_truncated` marker so the gap is visible. The marker's
    /// `ts` is the LAST dropped event's timestamp (`dropped[dropped.length-1]`),
    /// falling back to 0 when nothing was dropped.
    pub fn evict_oldest_events(&mut self) -> usize {
        if self.events.len() < MAX_EVENTS {
            return 0;
        }
        let dropped: Vec<TraceEvent> = self.events.drain(..MAX_EVENTS / 2).collect();
        let dropped_len = dropped.len();
        let marker_ts = dropped.last().map(|e| e.ts).unwrap_or(0);
        self.events.insert(
            0,
            TraceEvent::new(
                "trace_truncated",
                "__metadata",
                TraceEventPhase::Instant,
                marker_ts,
                1,
                0,
            )
            .with_args(trace_args(vec![(
                "dropped_events",
                Some(Value::from(dropped_len as i64)),
            )])),
        );
        dropped_len
    }

    /// `closeOpenSpans` (`:965-983`): force-end everything still open with
    /// `incomplete: true`, at the current timestamp. Called from the final
    /// write path only.
    pub fn close_open_spans(&mut self, now_ms: i64) {
        let end_time = self.timestamp(now_ms);
        let ids: Vec<String> = self.pending_spans.keys().map(str::to_string).collect();
        for span_id in ids {
            let Some(span) = self.pending_spans.remove(&span_id) else {
                continue;
            };
            let mut args = span.args.clone();
            args.insert("incomplete", Value::Bool(true));
            args.insert("duration_ms", ms_from_micros(end_time - span.start_time));
            self.push_event(
                TraceEvent::new(
                    &span.name,
                    &span.category,
                    TraceEventPhase::End,
                    end_time,
                    span.process_id,
                    span.thread_id,
                )
                .with_args(args),
            );
        }
    }

    /// `buildTraceDocument` (`:214-224`): `{traceEvents: [...metadata, ...events],
    /// metadata: {session_id, trace_start_time, agent_count, total_event_count}}`.
    ///
    /// Metadata events come FIRST in the array, and `total_event_count` is the
    /// combined length — both after any eviction, so a truncated trace reports
    /// the truncated count, not the lifetime count. Key order follows the two
    /// object literals exactly, because this text is the on-disk contract.
    pub fn build_trace_document(&self, session_id: &str) -> TraceDocument {
        let trace_events: Vec<TraceEvent> = self
            .metadata_events
            .iter()
            .chain(self.events.iter())
            .cloned()
            .collect();
        TraceDocument {
            trace_events,
            metadata: self.trace_metadata(session_id),
        }
    }

    /// The `metadata` object of the trace document. Split out so the
    /// no-clone renderer below emits the same values in the same order.
    fn trace_metadata(&self, session_id: &str) -> Args {
        let mut metadata = Args::new();
        metadata.insert("session_id", Value::String(session_id.to_string()));
        metadata.insert(
            "trace_start_time",
            Value::String(to_iso8601(self.start_time_ms)),
        );
        metadata.insert("agent_count", Value::from(self.total_agent_count));
        metadata.insert(
            "total_event_count",
            Value::from((self.metadata_events.len() + self.events.len()) as i64),
        );
        metadata
    }

    /// Render the document directly from `self`, without the `Vec<TraceEvent>`
    /// clone [`Self::build_trace_document`] needs. A full snapshot can hold
    /// [`MAX_EVENTS`] events (~30 MB), so cloning every one of them on each
    /// periodic tick doubles the serialization cost for no benefit: the bytes
    /// written are identical to `build_trace_document(session_id).render()`.
    fn render_trace(&self, session_id: &str) -> String {
        let mut out = String::from("{\"traceEvents\":[");
        for (index, event) in self
            .metadata_events
            .iter()
            .chain(self.events.iter())
            .enumerate()
        {
            if index > 0 {
                out.push(',');
            }
            event.write_to(&mut out);
        }
        out.push_str("],\"metadata\":");
        self.trace_metadata(session_id).write_to(&mut out);
        out.push('}');
        out
    }

    /// `periodicWrite` (`:990-1005`) — writes the FULL snapshot, does not
    /// truncate, and is skipped once `traceWritten` is set. Errors are swallowed
    /// so one transient I/O failure does not kill the session; the next tick
    /// retries with a complete snapshot.
    pub fn periodic_write(&mut self) -> std::io::Result<bool> {
        if !self.enabled || self.trace_written {
            return Ok(false);
        }
        let Some(path) = self.trace_path.clone() else {
            return Ok(false);
        };
        match write_trace_text(&path, &self.render_trace(&self.session_id)) {
            Ok(()) => Ok(true),
            // Legacy logs and continues.
            Err(error) => {
                let _ = error;
                Ok(false)
            }
        }
    }

    /// `writePerfettoTraceSync` (`:1042-1071`) — the `process.on('exit')`
    /// fallback. Closes open spans first, writes, and flips `traceWritten` only
    /// on success (a failed write leaves the flag false so another path can
    /// still try).
    pub fn write_trace_final(&mut self, now_ms: i64) -> std::io::Result<bool> {
        if !self.enabled || self.trace_written {
            return Ok(false);
        }
        let Some(path) = self.trace_path.clone() else {
            return Ok(false);
        };
        self.close_open_spans(now_ms);
        let text = self.render_trace(&self.session_id);
        match write_trace_text(&path, &text) {
            Ok(()) => {
                self.trace_written = true;
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }
}

/// Create the parent directory and write the file, mirroring
/// `mkdir(dirname, {recursive:true})` + `writeFile(path, json)` at `:994-995`
/// and `:1058-1062`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn write_trace_file(path: &std::path::Path, document: &TraceDocument) -> std::io::Result<()> {
    write_trace_text(path, &document.render())
}

/// Create the parent directory and write an already-rendered trace document.
/// Shared by [`write_trace_file`] and the tracer's no-clone snapshot path.
fn write_trace_text(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

pub(crate) use crate::timestamps::iso_millis as to_iso8601;

/// Microseconds -> milliseconds as JS computes and serializes it
/// (`duration / 1000` through `JSON.stringify`). Measured: 1500us -> `1.5`,
/// 1us -> `0.001`, 0us -> `0` (NOT `0.0`). Because `getTimestamp()` scales a
/// whole-millisecond difference by 1000, every duration in a real trace is an
/// exact multiple of 1000us and therefore renders as an integer — but the
/// eviction and close paths divide a *computed* difference, so the fractional
/// form is kept for correctness.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn ms_from_micros(micros: i64) -> Value {
    js_number(micros as f64 / 1000.0)
}

/// `Math.round(x * 100) / 100` — the 2-decimal rounding used for ITPS/OTPS and
/// (scaled by 10000) the cache-hit percentage.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn round2(x: f64) -> f64 {
    js_round(x * 100.0) / 100.0
}

/// JS `Math.round`: halves round TOWARD +Infinity, unlike Rust's
/// `f64::round`. Only the `.5` cases differ, and `itps`/`otps` land on `.5`
/// often enough to matter.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_round(x: f64) -> f64 {
    x.floor() + if x - x.floor() >= 0.5 { 1.0 } else { 0.0 }
}

/// Serialize a computed float the way `JSON.stringify` does. JS emits the
/// shortest round-trip form and NEVER a trailing `.0`, so `2.0` becomes `2`
/// (measured: `JSON.stringify({c: 0/1000})` is `{"c":0}`). serde_json keeps the
/// `.0`, hence the integral fast path. The 2^53 bound is where an f64 stops
/// being an exact integer; above it the float formatting is used, matching
/// JS's switch to exponent notation.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_number(x: f64) -> Value {
    const EXACT_INT_MAX: f64 = 9_007_199_254_740_992.0; // 2^53
    if x.is_finite() && x == x.trunc() && x.abs() <= EXACT_INT_MAX {
        Value::from(x as i64)
    } else {
        serde_json::Number::from_f64(x)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

/// Inputs of `startLLMRequestPerfettoSpan` (`:425-431`).
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct LLMRequestStart {
    pub model: String,
    pub prompt_tokens: Option<u64>,
    pub message_id: Option<String>,
    pub is_speculative: Option<bool>,
    pub query_source: Option<String>,
}

/// Inputs of `endLLMRequestPerfettoSpan`'s metadata (`:469-484`).
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct LLMRequestEndTrace {
    pub ttft_ms: Option<i64>,
    pub ttlt_ms: Option<i64>,
    pub prompt_tokens: Option<i64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub message_id: Option<String>,
    pub success: Option<bool>,
    pub error: Option<String>,
    pub request_setup_ms: Option<i64>,
    pub attempt_start_times: Option<Vec<i64>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ToolEnd {
    pub success: Option<bool>,
    pub error: Option<String>,
    pub result_tokens: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct UserInputEnd {
    pub decision: Option<String>,
    pub source: Option<String>,
}

// Overlap with `analytics.rs`, stated once so the next reader does not
// re-litigate it:
//
// | Concern | Owner |
// | --- | --- |
// | `isEnvTruthy` | `analytics::is_env_truthy`, re-exported here |
// | privacy level, `DISABLE_TELEMETRY`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` | `analytics` |
// | `tengu_*` event names, sampling, sink killswitches, Datadog record shape | `analytics` |
// | OTLP env parsing, telemetry/beta/enhanced gates, trace files, plugin & skill event fields, redaction | THIS MODULE |
//
// Nothing in `analytics.rs` touches `OTEL_*`, Perfetto, or the plugin
// twin-column builders; nothing here builds a Datadog record or consults the
// sink killswitch. `pluginTelemetry`'s `logEvent` calls route to
// `analytics::route_event` at the call site, not through a copy.

/// A JSON object that keeps **insertion** order.
///
/// This exists because `serde_json::Map` is a `BTreeMap` unless the
/// `preserve_order` feature is on, and the root `Cargo.toml` does not enable it
/// (`serde_json = "1"`). So `Map` would serialize a trace event's keys as
/// `cat, name, ph, pid, tid, ts` — alphabetical — while legacy `JSON.stringify`
/// emits them in literal order (`perfettoTracing.ts:59-68`). The trace file is
/// an on-disk contract compared byte-for-byte, so the order is preserved here
/// rather than by changing a dependency shared with ten other modules.
///
/// `insert` replaces a key **in place**, which is also what JS does
/// (`{...a, x: 1}` keeps `x`'s original position if `a` had one) — the
/// `Object.assign`-style merge in the end-span args relies on it.
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct Args(Vec<(String, Value)>);

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl Args {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn insert(&mut self, key: &str, value: Value) {
        if let Some(slot) = self.0.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value;
            return;
        }
        self.0.push((key.to_string(), value));
    }

    pub fn remove(&mut self, key: &str) {
        self.0.retain(|(k, _)| k != key);
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The entries in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Append every entry of `other`, replacing existing keys in place — the JS
    /// spread `{...self, ...other}`.
    pub fn extend_spread(&mut self, other: &Args) {
        for (key, value) in other.0.iter() {
            self.insert(key.as_str(), value.clone());
        }
    }

    /// The compact JSON object form of these arguments, keys in insertion order.
    pub fn render(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    fn write_to(&self, out: &mut String) {
        out.push('{');
        for (i, (key, value)) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&json_string(key));
            out.push(':');
            let sanitized = redact_trace_field(key, value);
            write_scalar(out, &sanitized);
        }
        out.push('}');
    }
}

/// `JSON.stringify` for a string: `"` and `\` escaped, plus the control
/// characters JS escapes by name. serde_json escapes `/` never and uses `\u00XX`
/// for the rest, which is the same output for every value these fields hold.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Write one JSON scalar. `Value::Number` is serialized by serde_json, whose
/// float form differs from JS for integral values — those are normalized by
/// [`js_number`] at the point of construction, so no reformatting happens here.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn write_scalar(out: &mut String, value: &Value) {
    use std::fmt::Write as _;

    match value {
        Value::String(s) => out.push_str(&json_string(s)),
        // serde_json's `Display` is its compact form, so writing it directly
        // avoids a temporary `String` per number/boolean.
        Value::Bool(_) | Value::Number(_) => {
            let _ = write!(out, "{value}");
        }
        // `null` is a real JSON value here: `JSON.stringify([undefined])` is
        // `[null]`, and the trace format has no optional array element.
        Value::Null => out.push_str("null"),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_scalar(out, item);
            }
            out.push(']');
        }
        other => {
            // Only `Value::Object` reaches here. serde_json's compact form is
            // alphabetical because `Map` is a BTreeMap unless `preserve_order`
            // is on; no trace field this module emits carries a nested
            // `Value::Object` (every args object is an ordered [`Args`]), so
            // the ordering difference is unreachable in practice.
            out.push_str(&other.to_string());
        }
    }
}

/// A `String`-keyed map that preserves **insertion order**.
///
/// Legacy uses JS `Map` for `pendingSpans` and `activeSpans`, whose iteration
/// order is insertion order — and `closeOpenSpans` / `evictStaleSpans` iterate
/// them while *appending events*, so the order lands in the trace file. A Rust
/// `HashMap` would make those bytes nondeterministic run to run, which is
/// exactly the class of bug the parity gate cannot catch by re-running.
///
/// Replacing an existing key keeps its original position, matching `Map.set`.
#[derive(Debug, Clone)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct IdMap<V> {
    entries: Vec<(String, V)>,
}

impl<V: Clone> Default for IdMap<V> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl<V: Clone> IdMap<V> {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn insert(&mut self, key: impl Into<String>, value: V) -> Option<V> {
        let key: String = key.into();
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            return Some(std::mem::replace(&mut slot.1, value));
        }
        self.entries.push((key, value));
        None
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        let index = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(index).1)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(k, _)| k.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// The trace document, assembled as ordered key/value pairs so the byte output
/// matches `jsonStringify` of the legacy object literal.
#[derive(Debug, Clone)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TraceDocument {
    pub trace_events: Vec<TraceEvent>,
    pub metadata: Args,
}

impl TraceDocument {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn render(&self) -> String {
        let mut out = String::from("{\"traceEvents\":[");
        for (i, event) in self.trace_events.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            event.write_to(&mut out);
        }
        out.push_str("],\"metadata\":");
        self.metadata.write_to(&mut out);
        out.push('}');
        out
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Clone)]
    struct Env {
        pairs: Vec<(String, String)>,
    }

    impl Env {
        fn new() -> Self {
            Self { pairs: Vec::new() }
        }

        fn with(mut self, key: &str, value: &str) -> Self {
            self.pairs.push((key.to_string(), value.to_string()));
            self
        }

        fn has(mut self, key: &str) -> Self {
            self.pairs.push((key.to_string(), String::new()));
            self
        }
    }

    fn env_fn(env: &Env) -> impl Fn(&str) -> Option<String> + '_ {
        move |key: &str| {
            env.pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        }
    }

    // --- primitives -------------------------------------------------------

    #[test]
    fn djb2_matches_the_utf16_signed_int_loop() {
        // Values captured by executing `djb2Hash` from src/utils/hash.ts:7-13
        // under bun (`.scratch-tel/probe.ts`), not hand-computed:
        // 'ab' = (97<<5)-97+98 = 3105, 'abc' = (3105<<5)-3105+99 = 96354.
        assert_eq!(djb2_hash(""), 0);
        assert_eq!(djb2_hash("a"), 97);
        assert_eq!(djb2_hash("ab"), 3105);
        assert_eq!(djb2_hash("abc"), 96354, "33x growth per code unit");
        assert_eq!(djb2_hash("main"), 3_343_801);
        assert_eq!(
            djb2_hash("claude-in-chrome"),
            -644_412_237,
            "negative is normal"
        );
    }

    #[test]
    fn djb2_hashes_utf16_code_units_not_scalars() {
        // '𝄞' (U+1D11E) is TWO UTF-16 units: 0xD834, 0xDD1E. Bun reports
        // djb2Hash('𝄞') === 1772394, which a chars()-based loop cannot produce.
        assert_eq!(djb2_hash("\u{1D11E}"), 1_772_394);
        let manual = {
            let mut h = 0i32;
            for unit in [0xD834u16, 0xDD1E] {
                h = (h << 5) - h + unit as i32;
            }
            h
        };
        assert_eq!(djb2_hash("\u{1D11E}"), manual);
    }

    #[test]
    fn numeric_hash_absorbs_i32_min_and_zero() {
        // Math.abs(-2147483648) === 2147483648 in JS doubles (measured); an i32
        // abs would panic, hence the widening before the negation.
        assert_eq!(string_to_numeric_hash(""), 1, "|| 1 fallback for hash 0");
        assert_eq!(string_to_numeric_hash("main"), 3_343_801);
        assert_eq!(string_to_numeric_hash("claude-in-chrome"), 644_412_237);
        assert!(string_to_numeric_hash("x") > 0);
    }

    #[test]
    fn falsy_gate_keeps_its_three_arms_distinct() {
        let empty = Env::new();
        assert!(!is_env_defined_falsy(None));
        assert!(!is_env_defined_falsy(Some("")));
        assert!(is_env_defined_falsy(Some("0")));
        assert!(is_env_defined_falsy(Some(" OFF ")));
        assert!(!is_env_defined_falsy(Some("maybe")));
        // ...and it is NOT presence semantics, unlike getPrivacyLevel.
        assert!(!is_env_defined_falsy(Some("disabled")));
        let _ = &empty;
    }

    #[test]
    fn truthy_is_reused_from_analytics() {
        assert!(is_env_truthy(Some("YES")));
        assert!(!is_env_truthy(Some("y")));
    }

    // --- exporter selection ----------------------------------------------

    #[test]
    fn parse_exporter_types_follows_the_js_chain() {
        // Every expectation below is the value bun printed for the same input.
        assert_eq!(parse_exporter_types(None), Vec::<String>::new());
        assert_eq!(parse_exporter_types(Some("")), Vec::<String>::new());
        assert_eq!(parse_exporter_types(Some("none")), Vec::<String>::new());
        assert_eq!(
            parse_exporter_types(Some(" otlp , none ,console ")),
            vec!["otlp".to_string(), "console".to_string()]
        );
        // The one that looks wrong and is not: " " is truthy, so filter(Boolean)
        // keeps it, trim turns it into "", and "" !== 'none' lets it through.
        // An all-commas setting therefore yields ONE EMPTY type, not none.
        assert_eq!(
            parse_exporter_types(Some(",, ,")),
            vec![String::new()],
            "a whitespace-only segment survives as an empty exporter type"
        );
        assert_eq!(
            parse_exporter_types(Some("   ")),
            Vec::<String>::new(),
            "trim of the whole value first"
        );
        // " none " survives filter(Boolean) and is dropped by the trimmed compare.
        assert_eq!(parse_exporter_types(Some(" none ")), Vec::<String>::new());
    }

    #[test]
    fn metrics_logs_and_traces_resolve_independently() {
        let m =
            resolve_metrics_exporters(Some("console,prometheus,otlp"), Some("http/protobuf"), None)
                .unwrap();
        assert_eq!(
            m,
            vec![
                ResolvedExporter::Console,
                ResolvedExporter::Prometheus,
                ResolvedExporter::Otlp(OtlpProtocol::HttpProtobuf)
            ]
        );
        // prometheus is not a logs exporter, and its message names the right var.
        let err = resolve_log_exporters(Some("prometheus"), None, None).unwrap_err();
        assert_eq!(
            err.message,
            "Unknown exporter type set in OTEL_LOGS_EXPORTER env var: prometheus"
        );
        // Metrics blames the PROTOCOL vars even when the bad word is a type
        // (instrumentation.ts:190-192) - a quirk, not a typo.
        let err = resolve_metrics_exporters(Some("bogus"), None, None).unwrap_err();
        assert_eq!(
            err.message,
            "Unknown exporter type set in OTEL_EXPORTER_OTLP_METRICS_PROTOCOL or OTEL_EXPORTER_OTLP_PROTOCOL env var: bogus"
        );
    }

    #[test]
    fn protocol_precedence_is_signal_then_generic_then_missing_is_empty() {
        // Signal-specific wins, exactly the `?.trim() || ?.trim()` chain.
        let both = resolve_trace_exporters(Some("otlp"), Some("grpc"), Some("http/json")).unwrap();
        assert_eq!(both, vec![ResolvedExporter::Otlp(OtlpProtocol::HttpJson)]);
        let generic = resolve_log_exporters(Some("otlp"), Some("http/protobuf"), Some("")).unwrap();
        assert_eq!(
            generic,
            vec![ResolvedExporter::Otlp(OtlpProtocol::HttpProtobuf)]
        );
        // Neither set -> protocol undefined -> the throw, with the empty value printed.
        let none = resolve_trace_exporters(Some("otlp"), None, None).unwrap_err();
        assert_eq!(
            none.message,
            "Unknown protocol set in OTEL_EXPORTER_OTLP_TRACES_PROTOCOL or OTEL_EXPORTER_OTLP_PROTOCOL env var: "
        );
        // The `||` here is the JS one: it tests the TRIMMED left operand, so an
        // empty signal var falls through to the generic var (an `or()` on
        // Option would wrongly stop at Some("")).
        let empty_signal = resolve_log_exporters(Some("otlp"), Some("grpc"), Some("")).unwrap();
        assert_eq!(
            empty_signal,
            vec![ResolvedExporter::Otlp(OtlpProtocol::Grpc)]
        );
        let blank_signal = resolve_log_exporters(Some("otlp"), Some("grpc"), Some("   ")).unwrap();
        assert_eq!(
            blank_signal,
            vec![ResolvedExporter::Otlp(OtlpProtocol::Grpc)],
            "\"   \".trim() is '' which is falsy, so the generic var still applies"
        );
        // Both empty -> undefined-ish -> throw with the empty rendering.
        let both_empty = resolve_log_exporters(Some("otlp"), Some(""), Some("")).unwrap_err();
        assert!(both_empty.message.ends_with("env var: "));
    }

    #[test]
    fn unknown_protocol_text_is_verbatim_per_signal() {
        for (result, expected) in [
            (
                resolve_metrics_exporters(Some("otlp"), Some("grpc2"), None).map(|_| String::new()),
                "Unknown protocol set in OTEL_EXPORTER_OTLP_METRICS_PROTOCOL or OTEL_EXPORTER_OTLP_PROTOCOL env var: grpc2",
            ),
            (
                resolve_log_exporters(Some("otlp"), Some("x"), None).map(|_| String::new()),
                "Unknown protocol set in OTEL_EXPORTER_OTLP_LOGS_PROTOCOL or OTEL_EXPORTER_OTLP_PROTOCOL env var: x",
            ),
        ] {
            assert_eq!(result.unwrap_err().message, expected);
        }
    }

    #[test]
    fn bootstrap_ops_match_the_legacy_env_writes() {
        let ant = bootstrap_telemetry_ops(Some("ant"));
        let unset: Vec<&str> = ant
            .iter()
            .filter_map(|op| match op {
                EnvOp::Unset(k) => Some(k.as_str()),
                EnvOp::Set(..) => None,
            })
            .collect();
        assert!(unset.contains(&"ANT_OTEL_METRICS_EXPORTER"));
        assert!(unset.contains(&"CLAUDE_CODE_ENABLE_TELEMETRY"));
        let set: Vec<(&str, &str)> = ant
            .iter()
            .filter_map(|op| match op {
                EnvOp::Set(k, v) => Some((k.as_str(), v.as_str())),
                EnvOp::Unset(_) => None,
            })
            .collect();
        assert_eq!(
            set,
            vec![
                ("OTEL_METRICS_EXPORTER", "none"),
                ("OTEL_LOGS_EXPORTER", "none"),
                ("OTEL_TRACES_EXPORTER", "none"),
            ]
        );
        // Non-ant users never have their ANT_OTEL_* vars touched.
        let external = bootstrap_telemetry_ops(Some("external"));
        assert!(
            !external
                .iter()
                .any(|op| matches!(op, EnvOp::Unset(k) if k.starts_with("ANT_")))
        );
        assert_eq!(external.len(), 12, "3 sets + 9 unsets");
    }

    #[test]
    fn otel_headers_parse_keeps_equals_in_the_value() {
        let headers =
            parse_otel_headers_env_var(Some("authorization=Bearer x=y, x-api-key=abc, broken"));
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer x=y")
        );
        assert_eq!(headers.get("x-api-key").map(String::as_str), Some("abc"));
        assert!(!headers.contains_key("broken"));
        assert!(parse_otel_headers_env_var(None).is_empty());
    }

    #[test]
    fn interval_parsing_preserves_the_empty_string_fallthrough() {
        assert_eq!(
            parse_export_interval(Some(""), DEFAULT_LOGS_EXPORT_INTERVAL_MS).unwrap(),
            5000
        );
        assert_eq!(parse_export_interval(Some("2500"), 5000).unwrap(), 2500);
        assert_eq!(
            parse_export_interval(Some("12abc"), 5000).unwrap(),
            12,
            "parseInt stops at the first non-digit"
        );
        assert_eq!(
            parse_export_interval(Some("abc"), 5000),
            Err(IntervalParseError::NotANumber("abc".into())),
            "NaN is not silently defaulted - legacy hands it to the SDK"
        );
        // Whitespace-only is truthy in JS, so it never reaches the default.
        assert_eq!(
            parse_export_interval(Some("   "), 5000),
            Err(IntervalParseError::NotANumber("   ".into()))
        );
    }

    #[test]
    fn parseInt_radix_modes_differ_only_on_a_hex_prefix() {
        // Both measured against Node. This is the one input class where the
        // no-radix calls in instrumentation.ts and the radix-10 call in
        // perfettoTracing.ts disagree.
        assert_eq!(parse_int_auto("0x10"), Some(16));
        assert_eq!(parse_int_radix10("0x10"), Some(0));
        assert_eq!(parse_int_auto("+7"), Some(7));
        assert_eq!(parse_int_auto("-5"), Some(-5));
        assert_eq!(parse_int_auto("  30 "), Some(30));
        assert_eq!(parse_int_auto("0x"), None, "\"0x\" alone is NaN");
        assert_eq!(parse_int_auto("-0x1f"), Some(-31));
        assert_eq!(parse_int_radix10(""), None);
    }

    #[test]
    fn shutdown_timeout_defaults_only_the_absent_case() {
        assert_eq!(otel_shutdown_timeout_ms(None), Some(2000));
        assert_eq!(otel_shutdown_timeout_ms(Some("")), Some(2000));
        assert_eq!(otel_shutdown_timeout_ms(Some("5000")), Some(5000));
        // NaN, NOT a silent 2000 - legacy passes it straight to setTimeout.
        assert_eq!(otel_shutdown_timeout_ms(Some("nonsense")), None);
    }

    #[test]
    fn beta_urls_append_the_two_otlp_paths() {
        assert_eq!(
            beta_traces_url("https://x.invalid"),
            "https://x.invalid/v1/traces"
        );
        assert_eq!(
            beta_logs_url("https://x.invalid"),
            "https://x.invalid/v1/logs"
        );
    }

    // --- diag logger ------------------------------------------------------

    #[test]
    fn diag_logger_only_talks_on_error_and_warn() {
        assert_eq!(
            diag_logger_debug_line(DiagLevel::Error, "boom").as_deref(),
            Some("[3P telemetry] OTEL diag error: boom")
        );
        assert_eq!(
            diag_logger_debug_line(DiagLevel::Warn, "hm").as_deref(),
            Some("[3P telemetry] OTEL diag warn: hm")
        );
        for quiet in [DiagLevel::Info, DiagLevel::Debug, DiagLevel::Verbose] {
            assert_eq!(diag_logger_debug_line(quiet, "x"), None);
            assert_eq!(diag_logger_error_line(quiet, "x"), None);
        }
        assert_eq!(
            diag_logger_error_line(DiagLevel::Warn, "hm").as_deref(),
            Some("hm")
        );
    }

    // --- events -----------------------------------------------------------

    #[test]
    fn redaction_is_opt_in_per_event() {
        let off = Env::new();
        assert_eq!(redact_if_disabled("secret", &env_fn(&off)), "<REDACTED>");
        let on = Env::new().with("OTEL_LOG_USER_PROMPTS", "1");
        assert_eq!(redact_if_disabled("secret", &env_fn(&on)), "secret");
    }

    #[test]
    fn otel_event_metadata_is_scrubbed_even_when_prompt_logging_is_off() {
        let mut metadata = Map::new();
        metadata.insert("api_key".into(), json!("sk-ant-abcdefghijklmnop"));
        metadata.insert("user_prompt".into(), json!("private prompt"));
        metadata.insert("path".into(), json!(r"C:\Users\alice\repo"));
        metadata.insert("model".into(), json!("claude-opus-4-1"));
        let event = build_otel_event("user_prompt", &metadata, &env_fn(&Env::new()));
        assert_eq!(event.attributes["api_key"], "[REDACTED]");
        assert_eq!(event.attributes["user_prompt"], "[REDACTED]");
        assert_eq!(event.attributes["path"], "[REDACTED_PATH]");
        assert_eq!(event.attributes["model"], "claude-opus-4-1");
    }

    #[test]
    fn built_event_stringifies_scalars_and_drops_nulls() {
        let mut metadata = Map::new();
        metadata.insert("a".into(), json!("text"));
        metadata.insert("b".into(), json!(7));
        metadata.insert("c".into(), json!(true));
        metadata.insert("d".into(), Value::Null);
        let off = Env::new();
        let event = build_otel_event("user_prompt", &metadata, &env_fn(&off));
        assert_eq!(event.event_name, "user_prompt");
        assert!(event.user_prompt_redacted);
        assert_eq!(event.attributes.get("a"), Some(&json!("text")));
        assert_eq!(event.attributes.get("b"), Some(&json!("7")));
        assert_eq!(event.attributes.get("c"), Some(&json!("true")));
        assert_eq!(event.attributes.get("d"), None);
        assert_eq!(event.attributes.len(), 3);
    }

    #[test]
    fn legacy_instrumentation_is_gutted() {
        // Three independent dead-code facts, each from a file:line in src/.
        // 1. isTelemetryEnabled is a constant false (instrumentation.ts:314-316)
        //    so no customer exporter is ever constructed, whatever env says.
        assert!(!is_telemetry_enabled(Some("1")));
        assert!(!is_telemetry_enabled(Some("true")));
        // 2. isBigQueryMetricsEnabled is a constant false (:326-328).
        assert!(!is_bigquery_metrics_enabled());
        // 3. logOTelEvent returns before touching the logger (events.ts:25-27),
        //    so the emitter is inert even when a transport is attached.
        let metadata = Map::new();
        log_otel_event("user_prompt", &metadata);
    }

    // --- the inertness decision (lane 6, 2026-10-13) -----------------------

    #[test]
    fn export_gate_never_opens_in_this_fork() {
        // The parity claim, in both directions: a bare environment is closed,
        // and so is a *fully configured* OTLP environment — because the emitter
        // gate is a constant, not a default. If someone re-enables
        // `initializeTelemetry` in the TypeScript and flips
        // `is_telemetry_enabled` to match, this test is the lane that has to
        // change, and it should only change together with that decision.
        let bare = Env::new();
        assert_eq!(
            export_gate(&env_fn(&bare)),
            Err(InertReason::LegacyEmitterIsGutted)
        );

        let configured = Env::new()
            .with("CLAUDE_CODE_ENABLE_TELEMETRY", "1")
            .with("OTEL_METRICS_EXPORTER", "prometheus")
            .with("OTEL_LOGS_EXPORTER", "console")
            .with("OTEL_TRACES_EXPORTER", "otlp")
            .with("OTEL_EXPORTER_OTLP_ENDPOINT", "https://x.invalid");
        assert_eq!(
            export_gate(&env_fn(&configured)),
            Err(InertReason::LegacyEmitterIsGutted)
        );
    }

    #[test]
    fn legacy_fork_state_is_pinned() {
        legacy_telemetry_dispatch_is_gutted();
    }

    // --- the parity decision, pinned against the SPEC rather than ourselves --

    /// The tests above assert this module's own constants, which cannot notice
    /// the TypeScript changing underneath them — `assert!(!is_telemetry_enabled(
    /// ..))` is a tautology about Rust. This is the disk-side pin that
    /// module-level "Legacy state, pinned" has always claimed to have, and the
    /// reason the wiring verdict above is safe to rely on: every gate it cites
    /// is re-read from `src/` on every `cargo test`, so restoring a sever in
    /// the fork reddens this test instead of quietly making the parked emitter
    /// live-by-accident.
    ///
    /// Five independent severs, mirroring `analytics::legacy_dispatch_is_gutted`
    /// (same shape, same CRLF normalisation, same skip-when-not-a-checkout
    /// policy). Asserting on literals rather than line numbers keeps this
    /// readable and survives unrelated edits elsewhere in the file; the
    /// numbers stay in the prose above and in the module doc.
    ///
    /// Skipped when `src/utils/telemetry/` is not reachable from the cwd (an
    /// install dir, or a tree without the restored fork).
    #[cfg(test)]
    fn legacy_telemetry_dispatch_is_gutted() {
        let Some(root) = legacy_telemetry_root() else {
            eprintln!("legacy telemetry sources not reachable from cwd — fork-pin skipped");
            return;
        };

        // (1) instrumentation.ts — the customer OTLP path, three ways.
        let instr = read_legacy_telemetry(&root, "instrumentation.ts");
        assert!(
            instr.contains("export function isTelemetryEnabled() {\n  return false\n}"),
            "instrumentation.ts::isTelemetryEnabled is no longer a literal \
             `return false` (:314-316). The customer OTLP path may be live in \
             the fork — re-run .tmp-vim-probe/telemetry-inert-oracle.ts before \
             trusting `InertReason::LegacyEmitterIsGutted` or this module's \
             parked status."
        );
        assert!(
            instr.contains("export async function initializeTelemetry() {\n  return\n"),
            "instrumentation.ts::initializeTelemetry no longer opens with a \
             bare `return` (:402-403). Everything below it — exporters, the \
             Perfetto initializer at :433, the shutdown cleanup registration — \
             becomes reachable, which is exactly what keeps this Rust emitter \
             parked."
        );
        assert!(
            instr.contains("function isBigQueryMetricsEnabled() {\n  return false\n}"),
            "instrumentation.ts::isBigQueryMetricsEnabled is no longer a \
             literal `return false` (:326-328) — `is_bigquery_metrics_enabled` \
             would then be a stale constant rather than a faithful port."
        );
        // (2) flushTelemetry's body is a bare `return` (:687-689), so even the
        // flush legacy exposes to logout emits nothing.
        assert!(
            instr.contains("export async function flushTelemetry(): Promise<void> {\n  return\n}"),
            "instrumentation.ts::flushTelemetry is no longer empty (:687-689) — \
             `InstalledTelemetry::flush` models a call that would then do real \
             work."
        );

        // (3) events.ts — the emitter has live call sites but a gutted body.
        let events = read_legacy_telemetry(&root, "events.ts");
        assert!(
            events
                .matches("  void eventName\n  void metadata\n  return\n}")
                .count()
                >= 1,
            "events.ts::logOTelEvent no longer opens by voiding its \
             arguments and returning (:25-27). It has ~16 real call sites in \
             src/ (surveys, tool decisions, api request/error, hooks), so \
             restoring this body would make every one of them emit."
        );
        assert!(
            events.contains("export function redactIfDisabled(content: string): string {\n  return isUserPromptLoggingEnabled()"),
            "events.ts::redactIfDisabled is the ONE function here that is live \
             and env-driven (`OTEL_LOG_USER_PROMPTS`); the fork-pin above \
             covers the gutted paths, so `redact_if_disabled` must be checked \
             against a changed shape rather than assumed correct."
        );

        // (4) perfettoTracing.ts — the local trace writer looks independent of
        // the OTLP hardcodes, and is killed one step earlier instead: its
        // default state is false, and the block that would set it sits inside
        // `feature('PERFETTO_TRACING')`, which measures falsy in this restore
        // (`.lane/telemetry-inert-oracle.json`: with
        // CLAUDE_CODE_PERFETTO_TRACE=1 set by hand, enabled_after_init is still
        // false and getPerfettoEvents() stays 0).
        let perfetto = read_legacy_telemetry(&root, "perfettoTracing.ts");
        assert!(
            perfetto.contains("// Global state for the Perfetto tracer\nlet isEnabled = false"),
            "perfettoTracing.ts no longer declares `isEnabled` default-false — \
             `PerfettoTracer`'s inert-by-construction state would need \
             re-deriving."
        );
        assert!(
            perfetto.contains("if (feature('PERFETTO_TRACING')) {"),
            "perfettoTracing.ts::initializePerfettoTracing no longer wraps its \
             enable block in `feature('PERFETTO_TRACING')` (:260). That build-\
             time eraser is why install()'s `feature_perfetto_tracing` argument \
             is false here; without it the env var alone would arm the writer."
        );
        assert!(
            perfetto.contains(
                "export function isPerfettoTracingEnabled(): boolean {\n  return isEnabled\n}"
            ),
            "perfettoTracing.ts::isPerfettoTracingEnabled no longer returns the \
             module flag verbatim (:384-386)."
        );

        // (5) The gate ordering this module depends on: because
        // initializeTelemetry returns first, the two constant-false gates and
        // the Perfetto initializer are all unreachable *from it* — so nothing
        // constructs an exporter even in principle. Pin the two consumers that
        // would otherwise look live.
        assert!(
            instr.contains("if (telemetryEnabled) {")
                && instr.contains("readers.push(...(await getOtlpReaders()))"),
            "instrumentation.ts no longer gates exporter construction on \
             telemetryEnabled below the early return — re-read the file before \
             claiming nothing can reach a transport."
        );
    }

    /// Locate the restored TypeScript tree from the test process cwd. `None`
    /// when this binary runs outside a checkout (install dir, packaged build).
    #[cfg(test)]
    fn legacy_telemetry_root() -> Option<std::path::PathBuf> {
        let mut dir = Some(std::env::current_dir().expect("cwd is readable"));
        while let Some(cwd) = dir {
            if cwd.join("src").join("utils").join("telemetry").is_dir() {
                return Some(cwd);
            }
            dir = cwd.parent().map(|p| p.to_path_buf());
        }
        None
    }

    /// R1206–R1212: every entry point in this cluster HAS live call sites; the
    /// question the rows ask is whether those call sites can emit anything. They
    /// cannot, and this pins the four sink structures the
    /// [`legacy_telemetry_dispatch_is_gutted`] pin does not already read:
    ///
    /// * `skillLoadedEvent.ts` and `pluginTelemetry.ts` route through
    ///   `logEvent`, whose body is a bare `return` (`services/analytics/index.ts`,
    ///   pinned separately by `analytics::legacy_dispatch_is_gutted`). The
    ///   `main.tsx::logSessionTelemetry` call sites are real and unconditional,
    ///   so the port keeps the field builders (they are the constructed
    ///   payload) while the emitter stays inert.
    /// * `logger.ts` (`ClaudeCodeDiagLogger`) is installed ONLY at
    ///   `instrumentation.ts:429`, which is below the `initializeTelemetry`
    ///   early return (`:403`), so `diag.setLogger` never runs.
    /// * `betaSessionTracing.ts` emits through `logOTelEvent` (gutted) and each
    ///   `addBeta*` function early-returns unless `isBetaTracingEnabled()`. Its
    ///   spans come from a tracer provider that `initializeTelemetry` would
    ///   install — unreachable for the same reason.
    #[test]
    fn legacy_telemetry_cluster_call_sites_are_gated() {
        let Some(root) = legacy_telemetry_root() else {
            eprintln!("legacy telemetry sources not reachable from cwd — cluster pin skipped");
            return;
        };

        // (R1210) skillLoadedEvent.ts + its one caller in main.tsx.
        let skills = read_legacy_telemetry(&root, "skillLoadedEvent.ts");
        assert!(
            skills.contains("export async function logSkillsLoaded(")
                && skills.contains("logEvent('tengu_skill_loaded'"),
            "skillLoadedEvent.ts no longer builds tengu_skill_loaded with logEvent \
             — the Rust `skill_loaded_fields` shape would need re-deriving."
        );
        let main = std::fs::read_to_string(root.join("src").join("main.tsx"))
            .expect("src/main.tsx is readable")
            .replace("\r\n", "\n");
        assert!(
            main.contains("void logSkillsLoaded(getCwd()")
                && main.contains(
                    "logPluginsEnabledForSession(enabled, managedNames, getPluginSeedDirs());"
                ),
            "main.tsx::logSessionTelemetry no longer calls logSkillsLoaded / \
             logPluginsEnabledForSession. A live emitter was restored upstream; \
             the \"inert by parity\" verdict for this cluster must be re-measured."
        );

        // (R1208) pluginTelemetry.ts — both session events go through logEvent.
        let plugins = read_legacy_telemetry(&root, "pluginTelemetry.ts");
        assert!(
            plugins.contains("logEvent('tengu_plugin_enabled_for_session'")
                && plugins.contains("logEvent('tengu_plugin_load_failed'"),
            "pluginTelemetry.ts no longer routes both session events through \
             `logEvent`; re-measure before assuming the builders are inert."
        );

        // (R1211) logger.ts — the DiagLogger install is below the early return.
        let logger = read_legacy_telemetry(&root, "logger.ts");
        assert!(
            logger.contains("export class ClaudeCodeDiagLogger implements DiagLogger"),
            "logger.ts no longer defines ClaudeCodeDiagLogger — the Rust \
             DiagLevel split has no spec left."
        );
        let instr = read_legacy_telemetry(&root, "instrumentation.ts");
        let return_at = instr
            .find("export async function initializeTelemetry() {\n  return\n")
            .expect("initializeTelemetry still opens with the early return");
        let set_logger_at = instr
            .find("diag.setLogger(new ClaudeCodeDiagLogger(), DiagLogLevel.ERROR)")
            .expect("instrumentation.ts still installs ClaudeCodeDiagLogger");
        assert!(
            set_logger_at > return_at,
            "instrumentation.ts::diag.setLogger moved ABOVE the initializeTelemetry \
             early return — ClaudeCodeDiagLogger became reachable at runtime."
        );

        // (R1207) betaSessionTracing.ts — five early-return gates and two
        // gutted logOTelEvent emitters.
        let beta = read_legacy_telemetry(&root, "betaSessionTracing.ts");
        assert!(
            beta.matches("if (!isBetaTracingEnabled()").count() >= 5,
            "betaSessionTracing.ts lost its per-function isBetaTracingEnabled \
             gates — the Rust addBeta* helpers would no longer be gated by parity."
        );
        assert!(
            beta.matches("void logOTelEvent(").count() >= 2
                && beta.contains("export function clearBetaTracingState"),
            "betaSessionTracing.ts no longer emits through logOTelEvent or lost \
             clearBetaTracingState; re-read the beta-tracing port."
        );
    }

    /// Read a legacy telemetry source, normalising the CRLF line endings this
    /// tree is checked out with on Windows so the literals above can be written
    /// with `\n`. Same contract as `analytics::read_legacy`, different subtree.
    #[cfg(test)]
    fn read_legacy_telemetry(root: &std::path::Path, file: &str) -> String {
        let path = root.join("src").join("utils").join("telemetry").join(file);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} is readable: {e}", path.display()));
        text.replace("\r\n", "\n")
    }

    #[test]
    fn privacy_gate_honours_both_disable_env_names() {
        // The second layer, checked on its own terms: with an exporter actually
        // requested, the two documented opt-outs must be what closes the path.
        // `analytics::is_telemetry_disabled` owns the presence semantics, so
        // this also pins that `DISABLE_TELEMETRY=""` does NOT count as a
        // disable (privacyLevel.ts:24 tests the string, and `""` is falsy).
        let with_exporter = |extra: Env| extra.with("OTEL_TRACES_EXPORTER", "otlp");

        let open = with_exporter(Env::new());
        assert_eq!(privacy_and_exporter_gate(&env_fn(&open)), Ok(()));

        let one = with_exporter(Env::new().with("DISABLE_TELEMETRY", "1"));
        assert_eq!(
            privacy_and_exporter_gate(&env_fn(&one)),
            Err(InertReason::PrivacyLevelOptOut)
        );

        let other =
            with_exporter(Env::new().with("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "yes"));
        assert_eq!(
            privacy_and_exporter_gate(&env_fn(&other)),
            Err(InertReason::PrivacyLevelOptOut)
        );

        // Both at once still names the opt-out, not the missing exporter.
        let both = with_exporter(
            Env::new()
                .with("DISABLE_TELEMETRY", "1")
                .with("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        );
        assert_eq!(
            privacy_and_exporter_gate(&env_fn(&both)),
            Err(InertReason::PrivacyLevelOptOut)
        );

        // No exporter requested (only `none`, which is what
        // `bootstrap_telemetry_ops` forces) → the third reason, and it is
        // checked *after* the opt-out so a user's DISABLE_TELEMETRY always
        // reports itself.
        let only_none = Env::new().with("DISABLE_TELEMETRY", "1");
        assert_eq!(
            privacy_and_exporter_gate(&env_fn(&only_none)),
            Err(InertReason::PrivacyLevelOptOut)
        );
        let empty = Env::new().with("OTEL_TRACES_EXPORTER", "none");
        assert_eq!(
            privacy_and_exporter_gate(&env_fn(&empty)),
            Err(InertReason::NoExporterConfigured)
        );
    }

    #[test]
    fn export_pending_attempts_zero_requests_with_the_disable_envs_unset() {
        // The headline requirement: default environment (no
        // DISABLE_TELEMETRY, no NONESSENTIAL_TRAFFIC, no OTEL_* at all) and a
        // live queue with an attached transport still produces zero sends.
        let transport = RecordingTransport::new();
        let mut pending = PendingExport::default();
        pending.push(batch());
        pending.push(batch());
        let env = Env::new();

        let report = export_pending(&mut pending, &transport, &env_fn(&env));

        assert_eq!(report.attempted, 0);
        assert_eq!(report.dropped, 2);
        assert_eq!(report.reason, Some(InertReason::LegacyEmitterIsGutted));
        assert_eq!(transport.batch_count(), 0);
        assert!(transport.batches().is_empty());
        assert!(pending.is_empty(), "refused batches are not re-queued");
    }

    #[test]
    fn export_pending_does_not_touch_a_failing_transport_when_closed() {
        // A poisoned transport would be the loudest possible proof of a send:
        // an error here means something reached it.
        let transport = RecordingTransport::failing("socket opened — should never happen");
        let mut pending = PendingExport::default();
        pending.push(batch());
        let env = Env::new().with("DISABLE_TELEMETRY", "1");
        let report = export_pending(&mut pending, &transport, &env_fn(&env));
        assert_eq!(report.attempted, 0);
        assert_eq!(report.reason, Some(InertReason::LegacyEmitterIsGutted));
        assert_eq!(transport.batch_count(), 0);
    }

    #[test]
    fn network_nothing_in_this_module_reaches_a_network() {
        // Structural half of the promise. `OtlpTransport` has exactly one
        // implementor in the whole crate (`RecordingTransport`, in this file),
        // and this asserts that this file's own non-test code names no HTTP or
        // socket client, so the seam cannot be quietly wired to one later
        // without editing this list.
        const SRC: &str = include_str!("telemetry.rs");
        let head = SRC
            .split("#[cfg(test)]")
            .next()
            .expect("the test module marker");

        // Strip `//` comments (including this module's `//!` prose, which is
        // where the endpoint URLs live as documentation).
        let mut code = String::with_capacity(head.len());
        for line in head.lines() {
            match line.find("//") {
                Some(start) => code.push_str(&line[..start]),
                None => code.push_str(line),
            }
            code.push('\n');
        }

        for forbidden in [
            "reqwest",
            "hyper",
            "ureq",
            "TcpStream",
            "UdpSocket",
            "UnixStream",
            "std::net",
            "tokio::net",
            "tungstenite",
            "https://",
            "http://",
        ] {
            assert!(
                !code.contains(forbidden),
                "telemetry.rs non-test code must not name {forbidden}"
            );
        }
    }

    fn batch() -> TelemetryBatch {
        TelemetryBatch {
            signal: TelemetrySignal::Logs,
            payload: json!({"resourceLogs": []}),
        }
    }

    // --- gates ------------------------------------------------------------

    #[test]
    fn enhanced_telemetry_build_flag_short_circuits_everything() {
        let env = Env::new()
            .with("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1")
            .with("USER_TYPE", "ant");
        assert!(!is_enhanced_telemetry_enabled(false, &env_fn(&env), true));
    }

    #[test]
    fn enhanced_telemetry_env_override_beats_ant_and_gate() {
        let truthy = Env::new().with("ENABLE_ENHANCED_TELEMETRY_BETA", "yes");
        assert!(is_enhanced_telemetry_enabled(true, &env_fn(&truthy), false));
        // Explicit falsy wins over USER_TYPE=ant - that is the early return.
        let falsy = Env::new()
            .with("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "0")
            .with("USER_TYPE", "ant");
        assert!(!is_enhanced_telemetry_enabled(true, &env_fn(&falsy), true));
        // First var is preferred over the second, exactly the `??` chain.
        let both = Env::new()
            .with("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "0")
            .with("ENABLE_ENHANCED_TELEMETRY_BETA", "1");
        assert!(!is_enhanced_telemetry_enabled(true, &env_fn(&both), true));
    }

    #[test]
    fn enhanced_telemetry_falls_back_to_ant_then_growthbook() {
        let ant = Env::new().with("USER_TYPE", "ant");
        assert!(is_enhanced_telemetry_enabled(true, &env_fn(&ant), false));
        let external = Env::new();
        assert!(!is_enhanced_telemetry_enabled(
            true,
            &env_fn(&external),
            false
        ));
        assert!(is_enhanced_telemetry_enabled(
            true,
            &env_fn(&external),
            true
        ));
    }

    #[test]
    fn beta_tracing_needs_both_vars_and_a_second_gate_for_external() {
        let detail_only = Env::new().with("ENABLE_BETA_TRACING_DETAILED", "1");
        assert!(!is_beta_tracing_enabled(&env_fn(&detail_only), true, true));
        let endpoint_only = Env::new().with("BETA_TRACING_ENDPOINT", "https://x.invalid");
        assert!(!is_beta_tracing_enabled(
            &env_fn(&endpoint_only),
            true,
            true
        ));
        // Empty endpoint is Boolean('') === false.
        let empty_endpoint = Env::new()
            .with("ENABLE_BETA_TRACING_DETAILED", "1")
            .with("BETA_TRACING_ENDPOINT", "");
        assert!(!is_beta_tracing_enabled(
            &env_fn(&empty_endpoint),
            true,
            true
        ));
        let full = Env::new()
            .with("ENABLE_BETA_TRACING_DETAILED", "1")
            .with("BETA_TRACING_ENDPOINT", "https://x.invalid");
        // External + interactive + no gate -> off; headless -> on.
        assert!(!is_beta_tracing_enabled(&env_fn(&full), false, false));
        assert!(is_beta_tracing_enabled(&env_fn(&full), true, false));
        assert!(is_beta_tracing_enabled(&env_fn(&full), false, true));
        // Ant skips the second gate entirely.
        let ant_full = full.clone().with("USER_TYPE", "ant");
        assert!(is_beta_tracing_enabled(&env_fn(&ant_full), false, false));
    }

    #[test]
    fn any_tracing_is_the_or_of_the_two_paths() {
        assert!(!is_any_tracing_enabled(false, false));
        assert!(is_any_tracing_enabled(true, false));
        assert!(is_any_tracing_enabled(false, true));
    }

    // --- transport seam ---------------------------------------------------

    #[test]
    fn recording_transport_captures_batches_and_surfaces_failure() {
        let transport = RecordingTransport::new();
        let mut pending = PendingExport::default();
        pending.push(TelemetryBatch {
            signal: TelemetrySignal::Logs,
            payload: json!({"a": 1}),
        });
        pending.push(TelemetryBatch {
            signal: TelemetrySignal::Traces,
            payload: json!({"b": 2}),
        });
        assert_eq!(pending.len(), 2);
        assert_eq!(pending.flush_with(&transport).unwrap(), 2);
        assert!(pending.is_empty(), "drain empties even on success");
        let batches = transport.batches();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].signal, TelemetrySignal::Logs);
        assert_eq!(batches[1].payload, json!({"b": 2}));

        let broken = RecordingTransport::failing("dial tcp: refused");
        let mut again = PendingExport::default();
        again.push(TelemetryBatch {
            signal: TelemetrySignal::Metrics,
            payload: json!([]),
        });
        assert_eq!(again.flush_with(&broken).unwrap_err(), "dial tcp: refused");
        assert_eq!(broken.batch_count(), 0, "a failed export records nothing");
    }

    #[test]
    fn signal_names_are_the_otlp_path_words() {
        assert_eq!(TelemetrySignal::Metrics.as_str(), "metrics");
        assert_eq!(TelemetrySignal::Logs.as_str(), "logs");
        assert_eq!(TelemetrySignal::Traces.as_str(), "traces");
    }

    #[test]
    fn identity_strings_match_the_legacy_provider_names() {
        // instrumentation.ts:385/543/582, sessionTracing.ts:153, :454.
        assert_eq!(EVENT_LOGGER_NAME, "com.anthropic.claude_code.events");
        assert_eq!(METER_NAME, "com.anthropic.claude_code");
        assert_eq!(TRACER_NAME, "com.anthropic.claude_code.tracing");
        assert_eq!(TRACER_VERSION, "1.0.0");
        assert_eq!(SERVICE_NAME, "claude-code");
    }

    #[test]
    fn hash_helpers_are_stable_across_calls() {
        let mut seen = HashSet::new();
        seen.insert(sha256_hex("x"));
        assert!(seen.contains(sha256_hex("x").as_str()));
        assert_eq!(sha256_hex("x").len(), 64);
    }

    // --- pluginTelemetry.ts ----------------------------------------------

    #[test]
    fn plugin_id_hash_lowercases_only_the_marketplace_half() {
        // Every value below was printed by running pluginTelemetry.ts's own
        // algorithm under bun (.scratch-tel/probe2.ts).
        assert_eq!(hash_plugin_id("demo", Some("tools")), "2b2a8f961a547a02");
        assert_eq!(
            hash_plugin_id("demo", Some("TOOLS")),
            "2b2a8f961a547a02",
            "marketplace is lowercased before hashing"
        );
        assert_eq!(
            hash_plugin_id("Demo", Some("tools")),
            "40439c37076a69c7",
            "name case is preserved, so Demo != demo"
        );
        assert_eq!(hash_plugin_id("demo", None), "a28192c8ab0ea75e");
    }

    #[test]
    fn plugin_id_hash_treats_an_empty_marketplace_as_absent() {
        // `marketplace ? ... : name` is a JS truthiness test, so '' takes the
        // bare-name branch. An Option-matching port would have hashed "demo@".
        assert_eq!(
            hash_plugin_id("demo", Some("")),
            hash_plugin_id("demo", None),
            "empty string is falsy in the ternary"
        );
        assert_eq!(hash_plugin_id("demo", Some("")), "a28192c8ab0ea75e");
    }

    fn official_marketplace(name: Option<&str>) -> bool {
        matches!(name, Some("claude-plugins-official") | Some("anthropic"))
    }

    #[test]
    fn plugin_scope_precedence_is_builtin_then_official_then_org() {
        let managed: HashSet<String> = ["internal".to_string()].into_iter().collect();
        assert_eq!(
            get_telemetry_plugin_scope(
                "anything",
                Some(BUILTIN_MARKETPLACE_NAME),
                Some(&managed),
                official_marketplace
            ),
            TelemetryPluginScope::DefaultBundle,
            "builtin beats everything, even a managed name"
        );
        assert_eq!(
            get_telemetry_plugin_scope(
                "x",
                Some("claude-plugins-official"),
                Some(&managed),
                official_marketplace
            ),
            TelemetryPluginScope::Official
        );
        assert_eq!(
            get_telemetry_plugin_scope(
                "internal",
                Some("other"),
                Some(&managed),
                official_marketplace
            ),
            TelemetryPluginScope::Org
        );
        assert_eq!(
            get_telemetry_plugin_scope("internal", Some("other"), None, official_marketplace),
            TelemetryPluginScope::UserLocal,
            "null managedNames (the per-invocation callers) never yields org"
        );
        assert_eq!(TelemetryPluginScope::UserLocal.as_str(), "user-local");
        assert_eq!(
            TelemetryPluginScope::DefaultBundle.as_str(),
            "default-bundle"
        );
    }

    #[test]
    fn redacted_twins_keep_real_names_only_for_anthropic_controlled() {
        let official = build_plugin_telemetry_fields(
            "review-bot",
            Some("claude-plugins-official"),
            None,
            official_marketplace,
        );
        assert_eq!(official.plugin_name_redacted, "review-bot");
        assert_eq!(
            official.marketplace_name_redacted,
            "claude-plugins-official"
        );
        assert!(official.is_official_plugin);

        let third_party =
            build_plugin_telemetry_fields("secret", Some("acme"), None, official_marketplace);
        assert_eq!(third_party.plugin_name_redacted, "third-party");
        assert_eq!(third_party.marketplace_name_redacted, "third-party");
        assert!(!third_party.is_official_plugin);
        assert_eq!(third_party.plugin_scope, TelemetryPluginScope::UserLocal);
        // The redaction is lossy for names but the aggregation key is not: the
        // hash still separates two third-party plugins, which is the whole
        // reason the column exists (`:8-12` of the module docstring).
        assert_eq!(
            third_party.plugin_id_hash,
            hash_plugin_id("secret", Some("acme"))
        );
        assert_ne!(
            third_party.plugin_id_hash,
            hash_plugin_id("other", Some("acme"))
        );
    }

    #[test]
    fn official_scope_without_a_marketplace_still_redacts_the_marketplace_column() {
        // `isAnthropicControlled && marketplace ? marketplace : 'third-party'`
        // - an official scope with marketplace undefined is not enough.
        let fields = build_plugin_telemetry_fields("p", None, None, |name| name == Some("x"));
        assert_eq!(fields.marketplace_name_redacted, "third-party");
        assert_eq!(fields.plugin_scope, TelemetryPluginScope::UserLocal);

        let builtin = build_plugin_telemetry_fields(
            "bundled",
            Some(BUILTIN_MARKETPLACE_NAME),
            None,
            official_marketplace,
        );
        assert!(builtin.is_official_plugin);
        assert_eq!(builtin.plugin_name_redacted, "bundled");
        assert_eq!(builtin.marketplace_name_redacted, BUILTIN_MARKETPLACE_NAME);
    }

    #[test]
    fn enabled_via_seed_match_needs_the_trailing_separator() {
        let managed: HashSet<String> = ["org-one".to_string()].into_iter().collect();
        let seeds = ["/opt/plugins".to_string()];
        assert_eq!(
            get_enabled_via("/opt/plugins/main", false, "x", None, &seeds, '/'),
            EnabledVia::SeedMount
        );
        assert_eq!(
            get_enabled_via("/opt/plugins-extra/main", false, "x", None, &seeds, '/'),
            EnabledVia::UserInstall,
            "the docstring's stated reason for the separator: no prefix bleed"
        );
        assert_eq!(
            get_enabled_via("/anything", true, "x", Some(&managed), &seeds, '/'),
            EnabledVia::DefaultEnable,
            "isBuiltin is checked first"
        );
        assert_eq!(
            get_enabled_via("/anything", false, "org-one", Some(&managed), &seeds, '/'),
            EnabledVia::OrgPolicy
        );
        // A seed already ending in the separator is not double-appended.
        let seeds2 = ["/opt/plugins/".to_string()];
        assert_eq!(
            get_enabled_via("/opt/plugins/main", false, "x", None, &seeds2, '/'),
            EnabledVia::SeedMount
        );
        assert_eq!(EnabledVia::UserInstall.as_str(), "user-install");
        assert_eq!(EnabledVia::OrgPolicy.as_str(), "org-policy");
    }

    #[test]
    fn error_buckets_are_ordered_network_first() {
        assert_eq!(
            classify_plugin_command_error("getaddrinfo ENOTFOUND api.anthropic.com"),
            PluginCommandErrorCategory::Network
        );
        assert_eq!(
            classify_plugin_command_error("Connection refused"),
            PluginCommandErrorCategory::Network
        );
        assert_eq!(
            classify_plugin_command_error("HTTP 404 Not Found"),
            PluginCommandErrorCategory::NotFound
        );
        assert_eq!(
            classify_plugin_command_error("no such plugin demo"),
            PluginCommandErrorCategory::NotFound
        );
        assert_eq!(
            classify_plugin_command_error("EACCES: permission denied"),
            PluginCommandErrorCategory::Permission
        );
        assert_eq!(
            classify_plugin_command_error("got 403 forbidden"),
            PluginCommandErrorCategory::Permission,
            "\\b40[13]\\b matches 401 and 403"
        );
        assert_eq!(
            classify_plugin_command_error("invalid manifest schema"),
            PluginCommandErrorCategory::Validation
        );
        assert_eq!(
            classify_plugin_command_error("something odd happened"),
            PluginCommandErrorCategory::Unknown
        );
        // The ordering claim: network wins over validation in a mixed message.
        assert_eq!(
            classify_plugin_command_error("invalid URL, connection timed out"),
            PluginCommandErrorCategory::Network
        );
        // Case-insensitive, per the /i flag.
        assert_eq!(
            classify_plugin_command_error("ETIMEDOUT"),
            PluginCommandErrorCategory::Network
        );
        assert_eq!(
            classify_plugin_command_error("etimedout"),
            PluginCommandErrorCategory::Network
        );
    }

    #[test]
    fn session_enabled_event_fields_carry_the_counts_legacy_computes() {
        let fields = build_plugin_telemetry_fields(
            "p",
            Some("claude-plugins-official"),
            None,
            official_marketplace,
        );
        let map = plugin_enabled_for_session_fields(
            "p",
            Some("claude-plugins-official"),
            &fields,
            EnabledVia::UserInstall,
            true,  // skillsPath
            2,     // skillsPaths.length
            false, // commandsPath
            0,     // commandsPaths.length
            true,
            false,
            Some("1.2.3"),
        );
        // `(plugin.skillsPath ? 1 : 0) + (plugin.skillsPaths?.length ?? 0)`
        assert_eq!(map.get("skill_path_count"), Some(&serde_json::json!(3)));
        assert_eq!(map.get("command_path_count"), Some(&serde_json::json!(0)));
        assert_eq!(map.get("has_mcp"), Some(&serde_json::json!(true)));
        assert_eq!(map.get("has_hooks"), Some(&serde_json::json!(false)));
        assert_eq!(map.get("version"), Some(&serde_json::json!("1.2.3")));
        assert_eq!(
            map.get("enabled_via"),
            Some(&serde_json::json!("user-install"))
        );
        // `...(plugin.manifest.version && {...})` - an empty version means the
        // key is absent, not empty.
        let no_version = plugin_enabled_for_session_fields(
            "p",
            None,
            &fields,
            EnabledVia::DefaultEnable,
            false,
            0,
            false,
            0,
            false,
            false,
            None,
        );
        assert!(!no_version.contains_key("version"));
        assert_eq!(
            no_version.get("skill_path_count"),
            Some(&serde_json::json!(0))
        );
    }

    #[test]
    fn load_failed_event_uses_the_error_type_verbatim_not_a_bucket() {
        let fields = build_plugin_telemetry_fields("p", Some("acme"), None, official_marketplace);
        let map = plugin_load_failed_fields("manifest_parse_error", &fields);
        assert_eq!(
            map.get("error_category"),
            Some(&serde_json::json!("manifest_parse_error")),
            "PluginError.type is already bounded; used directly (:279)"
        );
        // Only the five twin columns carry over - no enabled_via, no counts.
        assert!(!map.contains_key("enabled_via"));
        assert!(!map.contains_key("skill_path_count"));
        assert_eq!(map.len(), 6, "five twin columns plus error_category");
    }

    #[test]
    fn skill_loaded_omits_kind_when_absent() {
        let full = skill_loaded_fields("user", "skills-dir", 8000, Some("model"))
            .into_iter()
            .collect::<Vec<_>>();
        assert!(full.iter().any(|(k, _)| k == "skill_kind"));
        let bare = skill_loaded_fields("project", "plugin", 4096, None);
        assert!(!bare.contains_key("skill_kind"));
        assert_eq!(bare.get("skill_budget"), Some(&serde_json::json!(4096)));
    }

    // --- betaSessionTracing.ts -------------------------------------------

    #[test]
    fn truncation_boundary_is_the_utf16_length() {
        // Measured: 61440 units pass through, 61441 becomes 61440 + marker.
        let at = truncate_content(&"x".repeat(MAX_CONTENT_SIZE), MAX_CONTENT_SIZE);
        assert!(!at.truncated);
        assert_eq!(at.content.chars().count(), MAX_CONTENT_SIZE);
        let over = truncate_content(&"y".repeat(MAX_CONTENT_SIZE + 1), MAX_CONTENT_SIZE);
        assert!(over.truncated);
        assert_eq!(
            over.content.chars().count(),
            MAX_CONTENT_SIZE + TRUNCATION_MARKER.chars().count()
        );
        assert!(over.content.ends_with(TRUNCATION_MARKER));
        assert_eq!(
            TRUNCATION_MARKER,
            "\n\n[TRUNCATED - Content exceeds 60KB limit]"
        );
    }

    #[test]
    fn truncation_counts_code_units_for_astral_text() {
        // One astral char is 2 UTF-16 units. The 61440-unit limit is exactly
        // 30720 pairs, so a whole-limit astral string is NOT truncated. A
        // byte-based port would truncate at 20480 chars, and a char-based one
        // would truncate one char earlier than JS does.
        let exactly_limit = "\u{1D11E}".repeat(MAX_CONTENT_SIZE / 2);
        assert_eq!(js_length(&exactly_limit), MAX_CONTENT_SIZE);
        assert!(!truncate_content(&exactly_limit, MAX_CONTENT_SIZE).truncated);
        let one_over = exactly_limit.clone() + "\u{1D11E}";
        assert_eq!(js_length(&one_over), MAX_CONTENT_SIZE + 2);
        let truncated = truncate_content(&one_over, MAX_CONTENT_SIZE);
        assert!(truncated.truncated);
        assert_eq!(
            truncated.content,
            format!("{exactly_limit}{TRUNCATION_MARKER}"),
            "the kept prefix is whole characters when the cut lands on a pair boundary"
        );
    }

    #[test]
    fn truncation_on_an_odd_cut_replaces_the_lone_high_surrogate() {
        // Slicing at an ODD unit count splits a surrogate pair. JS leaves a lone
        // high surrogate in the string, which JSON.stringify then emits as the
        // unpaired \ud834 escape; from_utf16_lossy emits U+FFFD instead. This is
        // a documented, deliberate divergence and the test pins which one we get.
        let small = "\u{1D11E}".repeat(3); // 6 units
        let truncated = truncate_content(&small, 3);
        assert!(truncated.truncated);
        assert_eq!(
            truncated.content,
            format!("\u{1D11E}\u{FFFD}{TRUNCATION_MARKER}"),
            "2 whole units kept, then a lone high surrogate -> U+FFFD"
        );
        // The byte-based port would truncate at a different place entirely.
        assert_eq!(
            small.len(),
            12,
            "12 bytes, 6 code units, 3 scalars - all differ"
        );
    }

    #[test]
    fn marker_text_does_not_track_the_size_argument() {
        // The template hardcodes "60KB" (`:112-115`), so a 10-unit limit still
        // reports 60KB. Ugly, but it is the string legacy emits.
        let small = truncate_content("abcdefghij", 5);
        assert!(small.content.ends_with("exceeds 60KB limit]"));
        assert_eq!(small.content, format!("abcde{TRUNCATION_MARKER}"));
    }

    #[test]
    fn short_hashes_are_twelve_hex_chars_with_the_known_vectors() {
        assert_eq!(short_hash(""), "e3b0c44298fc");
        assert_eq!(short_hash("hello world"), "b94d27b9934d");
        assert_eq!(
            hash_system_prompt("hello world"),
            "sp_b94d27b9934d",
            "the sp_ prefix is part of the dedup key"
        );
    }

    #[test]
    fn dedup_ledger_claims_a_hash_once_and_clear_empties_both_collections() {
        let mut state = BetaTracingState::new();
        assert!(state.claim_hash("sp_abc"));
        assert!(
            !state.claim_hash("sp_abc"),
            "second sighting is a duplicate"
        );
        assert_eq!(state.seen_count(), 1);
        assert!(state.has_seen("sp_abc"));
        state.set_last_reported("repl_main_thread", "msg_1");
        assert_eq!(state.last_reported("repl_main_thread"), Some("msg_1"));
        assert_eq!(
            state.last_reported("agent:builtin"),
            None,
            "per-source cursors"
        );
        state.clear();
        assert_eq!(state.seen_count(), 0);
        assert_eq!(state.last_reported("repl_main_thread"), None);
        assert!(state.claim_hash("sp_abc"), "after compaction it logs again");
    }

    #[test]
    fn beta_tracing_hash_ledger_is_bounded_and_counts_evictions() {
        let mut state = BetaTracingState::new();
        for index in 0..(MAX_BETA_TRACING_HASHES + 2) {
            assert!(state.claim_hash(&format!("h{index}")));
        }
        assert_eq!(state.seen_count(), MAX_BETA_TRACING_HASHES);
        assert_eq!(state.dropped_hash_count(), 2);
        assert!(!state.has_seen("h0"), "oldest hashes are evicted");
        assert!(state.has_seen(&format!("h{}", MAX_BETA_TRACING_HASHES + 1)));
    }

    #[test]
    fn system_prompt_block_emits_the_full_text_once() {
        let mut state = BetaTracingState::new();
        let (attrs, event) = beta_system_prompt_attributes(&mut state, "You are Seagull.");
        assert_eq!(
            attrs.get("system_prompt_hash"),
            Some(&serde_json::json!("sp_5d0ef623c7ec")),
            "sha256('You are Seagull.')[..12] with the sp_ prefix, per probe3"
        );
        assert_eq!(
            attrs.get("system_prompt_preview"),
            Some(&serde_json::json!("You are Seagull."))
        );
        assert_eq!(
            attrs.get("system_prompt_length"),
            Some(&serde_json::json!(16))
        );
        let event = event.expect("first sighting must log");
        // The event's length is a STRING, the span's is a number (`:278` vs `:264`).
        assert_eq!(
            event.get("system_prompt_length"),
            Some(&serde_json::json!("16"))
        );
        assert_eq!(
            event.get("system_prompt"),
            Some(&serde_json::json!("You are Seagull."))
        );
        assert!(!event.contains_key("system_prompt_truncated"));
        let (_, second) = beta_system_prompt_attributes(&mut state, "You are Seagull.");
        assert!(second.is_none(), "same hash, no second full log");
    }

    #[test]
    fn system_prompt_preview_is_five_hundred_code_units() {
        let long = "a".repeat(600);
        let mut state = BetaTracingState::new();
        let (attrs, _) = beta_system_prompt_attributes(&mut state, &long);
        let preview = attrs
            .get("system_prompt_preview")
            .unwrap()
            .as_str()
            .unwrap();
        assert_eq!(preview.chars().count(), 500);
        assert_eq!(
            attrs.get("system_prompt_length"),
            Some(&serde_json::json!(600))
        );
    }

    #[test]
    fn tools_block_hashes_each_tool_and_logs_new_ones() {
        let mut state = BetaTracingState::new();
        let tools = r#"[{"name":"Read","description":"read a file"},{"description":"no name"}]"#;
        let (attrs, events) = beta_tools_attributes(&mut state, tools, |n| n.to_string());
        assert_eq!(attrs.get("tools_count"), Some(&serde_json::json!(2)));
        let listed: Vec<Value> =
            serde_json::from_str(attrs.get("tools").unwrap().as_str().unwrap()).unwrap();
        assert_eq!(listed[0]["name"], serde_json::json!("Read"));
        assert_eq!(
            listed[1]["name"],
            serde_json::json!("unknown"),
            "a tool with no name still appears, as 'unknown' (`:297`)"
        );
        assert_eq!(events.len(), 2, "both tools are new");
        // Missing name is 'unknown' for the span list AND for the event's
        // sanitized name, since both read the same variable.
        assert_eq!(
            events[1].get("tool_name"),
            Some(&serde_json::json!("unknown"))
        );
        let (_, again) = beta_tools_attributes(&mut state, tools, |n| n.to_string());
        assert!(again.is_empty(), "same hashes, nothing re-logged");
    }

    #[test]
    fn tools_parse_error_is_the_only_attribute_on_bad_json() {
        let mut state = BetaTracingState::new();
        let (attrs, events) = beta_tools_attributes(&mut state, "not json", |n| n.to_string());
        assert_eq!(
            attrs.get("tools_parse_error"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(attrs.len(), 1);
        assert!(events.is_empty());
    }

    #[test]
    fn thinking_output_is_ant_only_and_model_output_is_not() {
        let external = beta_llm_response_attributes(false, Some("answer"), Some("reasoning"));
        assert_eq!(
            external.get("response.model_output"),
            Some(&serde_json::json!("answer"))
        );
        assert!(!external.contains_key("response.thinking_output"));
        let ant = beta_llm_response_attributes(true, Some("answer"), Some("reasoning"));
        assert_eq!(
            ant.get("response.thinking_output"),
            Some(&serde_json::json!("reasoning"))
        );
        // Absent inputs add nothing at all (`undefined` guards).
        let nothing = beta_llm_response_attributes(true, None, None);
        assert!(nothing.is_empty());
    }

    #[test]
    fn truncation_flags_use_the_unprefixed_length() {
        // `new_context_original_length: userPrompt.length` (`:238`) - NOT the
        // length of the "[USER PROMPT]\n" + prompt string it truncated.
        let prompt = "p".repeat(MAX_CONTENT_SIZE + 10);
        let attrs = beta_interaction_attributes(&prompt);
        assert_eq!(
            attrs.get("new_context_original_length"),
            Some(&serde_json::json!((MAX_CONTENT_SIZE + 10) as i64))
        );
        assert_eq!(
            attrs.get("new_context_truncated"),
            Some(&serde_json::json!(true))
        );
        let short = beta_interaction_attributes("hi");
        assert_eq!(
            short.get("new_context"),
            Some(&serde_json::json!("[USER PROMPT]\nhi"))
        );
        assert!(!short.contains_key("new_context_truncated"));

        let input = "i".repeat(MAX_CONTENT_SIZE + 1);
        let tool_attrs = beta_tool_input_attributes("Bash", &input);
        assert_eq!(
            tool_attrs.get("tool_input_original_length"),
            Some(&serde_json::json!((MAX_CONTENT_SIZE + 1) as i64)),
            "again the raw input, not the decorated string"
        );
        assert!(
            tool_attrs
                .get("tool_input")
                .unwrap()
                .as_str()
                .unwrap()
                .starts_with("[TOOL INPUT: Bash]\n")
        );
        let result = beta_tool_result_attributes("Read", "contents");
        assert_eq!(
            result.get("new_context"),
            Some(&serde_json::json!("[TOOL RESULT: Read]\ncontents"))
        );
    }

    #[test]
    fn reminder_detector_is_anchored_on_both_ends() {
        assert_eq!(
            extract_system_reminder_content("<system-reminder>\nbody\n</system-reminder>"),
            Some("body".into())
        );
        assert_eq!(
            extract_system_reminder_content("<system-reminder>body</system-reminder>"),
            Some("body".into())
        );
        assert_eq!(
            extract_system_reminder_content("<system-reminder>body</system-reminder>extra"),
            None,
            "trailing text breaks the $ anchor"
        );
        assert_eq!(
            extract_system_reminder_content("prefix <system-reminder>body</system-reminder>"),
            None
        );
        assert_eq!(extract_system_reminder_content("plain"), None);
    }

    #[test]
    fn two_reminder_blocks_merge_into_one_capture() {
        // Measured: the lazy capture is forced to reach the end anchor, so the
        // middle closing tag ends up INSIDE the capture. A "lazy means first
        // closing tag" port would wrongly return "a".
        assert_eq!(
            extract_system_reminder_content(
                "<system-reminder>a</system-reminder>\n<system-reminder>b</system-reminder>"
            ),
            Some("a</system-reminder>\n<system-reminder>b".into())
        );
        assert_eq!(
            extract_system_reminder_content(
                "<system-reminder>a</system-reminder>x</system-reminder>"
            ),
            Some("a</system-reminder>x".into())
        );
    }

    #[test]
    fn empty_capture_is_dropped_but_a_whitespace_capture_is_not() {
        // `match[1] ? match[1].trim() : null` tests BEFORE trimming.
        assert_eq!(
            extract_system_reminder_content("<system-reminder></system-reminder>"),
            None
        );
        assert_eq!(
            extract_system_reminder_content("<system-reminder>\n\n</system-reminder>"),
            None,
            "both newlines are absorbed, leaving \"\""
        );
        assert_eq!(
            extract_system_reminder_content("<system-reminder>   \n  \n</system-reminder>"),
            Some(String::new()),
            "the capture is truthy, its trim is empty"
        );
        assert_eq!(
            extract_system_reminder_content("   <system-reminder> inner </system-reminder>  "),
            Some("inner".into()),
            "outer trim happens first, inner trim after the match"
        );
        assert_eq!(
            extract_system_reminder_content("<system-reminder>\r\nbody\r\n</system-reminder>"),
            Some("body".into()),
            "\\r is not absorbed by \\n? but is removed by the trim"
        );
    }

    #[test]
    fn context_formatting_separates_reminders_from_user_text() {
        let messages = vec![
            ContextMessage {
                blocks: vec![ContextBlock::Text("hello".into())],
            },
            ContextMessage {
                blocks: vec![ContextBlock::Text(
                    "<system-reminder>note</system-reminder>".into(),
                )],
            },
            ContextMessage {
                blocks: vec![ContextBlock::ToolResult {
                    tool_use_id: "tu_1".into(),
                    content: "output".into(),
                }],
            },
            ContextMessage {
                blocks: vec![ContextBlock::ToolResult {
                    tool_use_id: "tu_2".into(),
                    content: "<system-reminder>malware</system-reminder>".into(),
                }],
            },
        ];
        let formatted = format_messages_for_context(&messages);
        assert_eq!(
            formatted.context_parts,
            vec![
                "[USER]\nhello".to_string(),
                "[TOOL RESULT: tu_1]\noutput".to_string()
            ]
        );
        assert_eq!(
            formatted.system_reminders,
            vec!["note".to_string(), "malware".to_string()],
            "a tool result can carry a reminder too (`:193`)"
        );
        assert!(format_messages_for_context(&[]).context_parts.is_empty());
    }

    #[test]
    fn new_context_is_incremental_per_query_source() {
        let mut state = BetaTracingState::new();
        let m = |text: &str| ContextMessage {
            blocks: vec![ContextBlock::Text(text.into())],
        };
        let first = vec![m("one"), m("two")];
        let hashes = vec!["msg_1".to_string(), "msg_2".to_string()];
        let attrs = beta_new_context(&mut state, "main", &first, &hashes);
        assert_eq!(
            attrs.get("new_context"),
            Some(&serde_json::json!("[USER]\none\n\n---\n\n[USER]\ntwo"))
        );
        assert_eq!(
            attrs.get("new_context_message_count"),
            Some(&serde_json::json!(2))
        );
        // The cursor is the LAST hash, regardless of type (`:394`).
        assert_eq!(state.last_reported("main"), Some("msg_2"));

        // Second turn: only what came after the cursor is reported.
        let second = vec![m("one"), m("two"), m("three")];
        let aligned = vec![
            "msg_0".to_string(),
            "msg_2".to_string(),
            "msg_9".to_string(),
        ];
        let attrs = beta_new_context(&mut state, "main", &second, &aligned);
        assert_eq!(
            attrs.get("new_context"),
            Some(&serde_json::json!("[USER]\nthree"))
        );
        assert_eq!(
            attrs.get("new_context_message_count"),
            Some(&serde_json::json!(1))
        );
        assert_eq!(state.last_reported("main"), Some("msg_9"));

        // A different agent has its own cursor.
        let attrs = beta_new_context(&mut state, "agent:builtin", &first, &hashes);
        assert_eq!(
            attrs.get("new_context"),
            Some(&serde_json::json!("[USER]\none\n\n---\n\n[USER]\ntwo")),
            "untracked querySource resends everything"
        );
    }

    #[test]
    fn an_unknown_cursor_hash_resends_everything() {
        let mut state = BetaTracingState::new();
        state.set_last_reported("main", "msg_gone");
        let messages = vec![ContextMessage {
            blocks: vec![ContextBlock::Text("a".into())],
        }];
        let attrs = beta_new_context(&mut state, "main", &messages, &["msg_1".into()]);
        assert_eq!(
            attrs.get("new_context"),
            Some(&serde_json::json!("[USER]\na")),
            "startIndex stays 0 (`:348`), so the whole array is resent"
        );
        // The cursor still advances to the last message.
        assert_eq!(state.last_reported("main"), Some("msg_1"));
    }

    #[test]
    fn empty_message_array_produces_no_attributes() {
        let mut state = BetaTracingState::new();
        assert!(beta_new_context(&mut state, "main", &[], &[]).is_empty());
        // And the cursor is untouched, so a later real turn still diffs.
        assert_eq!(state.last_reported("main"), None);
    }

    #[test]
    fn reminder_count_is_the_item_count_not_a_split_of_the_join() {
        let mut state = BetaTracingState::new();
        let messages = vec![
            ContextMessage {
                blocks: vec![ContextBlock::Text(
                    "<system-reminder>a</system-reminder>".into(),
                )],
            },
            ContextMessage {
                blocks: vec![ContextBlock::Text(
                    "<system-reminder>b</system-reminder>".into(),
                )],
            },
        ];
        let attrs = beta_new_context(&mut state, "main", &messages, &["h1".into(), "h2".into()]);
        assert_eq!(
            attrs.get("system_reminders_count"),
            Some(&serde_json::json!(2))
        );
        assert_eq!(
            attrs.get("system_reminders"),
            Some(&serde_json::json!("a\n\n---\n\nb"))
        );
        // No regular context at all, so no new_context key (`:362`).
        assert!(!attrs.contains_key("new_context"));
        assert!(!attrs.contains_key("new_context_message_count"));
    }

    // --- sessionTracing.ts attribute assembly -----------------------------

    #[test]
    fn span_attributes_merge_in_the_documented_order() {
        let mut base = Map::new();
        base.insert("session.id".into(), Value::String("s1".into()));
        base.insert("span.type".into(), Value::String("WRONG".into()));
        let mut custom = Map::new();
        custom.insert("session.id".into(), Value::String("override".into()));
        let merged = create_span_attributes(base, SpanType::Tool, custom);
        assert_eq!(
            merged.get("session.id"),
            Some(&serde_json::json!("override"))
        );
        // custom wins over the positional span.type, exactly the spread order.
        assert_eq!(merged.get("span.type"), Some(&serde_json::json!("tool")));
    }

    #[test]
    fn span_type_strings_are_the_wire_values() {
        assert_eq!(SpanType::Interaction.as_str(), "interaction");
        assert_eq!(SpanType::LlmRequest.as_str(), "llm_request");
        assert_eq!(SpanType::Tool.as_str(), "tool");
        assert_eq!(SpanType::ToolBlockedOnUser.as_str(), "tool.blocked_on_user");
        assert_eq!(SpanType::ToolExecution.as_str(), "tool.execution");
        assert_eq!(SpanType::Hook.as_str(), "hook");
    }

    #[test]
    fn interaction_length_is_unredacted_even_when_the_prompt_is_not() {
        let attrs = interaction_span_attributes(Map::new(), "hello", true, 3);
        assert_eq!(
            attrs.get("user_prompt"),
            Some(&serde_json::json!("<REDACTED>"))
        );
        assert_eq!(attrs.get("user_prompt_length"), Some(&serde_json::json!(5)));
        assert_eq!(
            attrs.get("interaction.sequence"),
            Some(&serde_json::json!(3))
        );
        assert_eq!(
            attrs.get("span.type"),
            Some(&serde_json::json!("interaction"))
        );
        let shown = interaction_span_attributes(Map::new(), "hello", false, 1);
        assert_eq!(shown.get("user_prompt"), Some(&serde_json::json!("hello")));
        // Length counts code units, matching `userPrompt.length`.
        let astral = interaction_span_attributes(Map::new(), "\u{1D11E}", false, 1);
        assert_eq!(
            astral.get("user_prompt_length"),
            Some(&serde_json::json!(2))
        );
    }

    #[test]
    fn llm_request_attributes_encode_context_and_speed() {
        let inner = llm_request_span_attributes(Map::new(), "model-x", true, false);
        assert_eq!(inner.get("model"), Some(&serde_json::json!("model-x")));
        assert_eq!(
            inner.get("llm_request.context"),
            Some(&serde_json::json!("interaction"))
        );
        assert_eq!(inner.get("speed"), Some(&serde_json::json!("normal")));
        let standalone = llm_request_span_attributes(Map::new(), "m", false, true);
        assert_eq!(
            standalone.get("llm_request.context"),
            Some(&serde_json::json!("standalone"))
        );
        assert_eq!(standalone.get("speed"), Some(&serde_json::json!("fast")));
    }

    #[test]
    fn llm_end_attributes_skip_every_absent_field() {
        let bare = llm_request_end_attributes(&LLMRequestEnd {
            duration_ms: 42,
            ..Default::default()
        });
        assert_eq!(bare.len(), 1, "only duration_ms is unconditional");
        assert_eq!(bare.get("duration_ms"), Some(&serde_json::json!(42)));
        let full = llm_request_end_attributes(&LLMRequestEnd {
            duration_ms: 10,
            input_tokens: Some(5),
            output_tokens: Some(7),
            cache_read_tokens: Some(1),
            cache_creation_tokens: Some(2),
            success: Some(false),
            status_code: Some(500),
            error: Some("boom".into()),
            attempt: Some(3),
            has_tool_call: Some(true),
            ttft_ms: Some(120),
        });
        assert_eq!(full.get("input_tokens"), Some(&serde_json::json!(5)));
        assert_eq!(
            full.get("response.has_tool_call"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            full.get("response.has_tool_call"),
            Some(&serde_json::json!(true))
        );
        // `success: false` must still be written - the guard is `!== undefined`.
        assert_eq!(full.get("success"), Some(&serde_json::json!(false)));
        assert_eq!(full.len(), 11);
    }

    #[test]
    fn blocked_and_hook_and_tool_end_attributes_are_sparse() {
        let blocked = tool_blocked_on_user_end_attributes(5, Some("accept"), None);
        assert_eq!(blocked.get("decision"), Some(&serde_json::json!("accept")));
        assert!(!blocked.contains_key("source"));
        assert_eq!(
            tool_blocked_on_user_end_attributes(5, None, None).len(),
            1,
            "both guards are truthiness, so '' is dropped too"
        );
        let hook = hook_end_attributes(9, Some(2), Some(0), None, Some(1));
        assert_eq!(hook.get("num_success"), Some(&serde_json::json!(2)));
        // 0 is a NUMBER, so `!== undefined` keeps it (unlike the string guards).
        assert_eq!(hook.get("num_blocking"), Some(&serde_json::json!(0)));
        assert!(!hook.contains_key("num_non_blocking_error"));
        let tool = tool_end_attributes(7, Some(0));
        assert_eq!(tool.get("result_tokens"), Some(&serde_json::json!(0)));
        assert!(!tool_end_attributes(7, None).contains_key("result_tokens"));
        let hook_attrs =
            hook_span_attributes(Map::new(), "PreToolUse", "PreToolUse:Write", 2, "[]");
        assert_eq!(
            hook_attrs.get("hook_event"),
            Some(&serde_json::json!("PreToolUse"))
        );
        assert_eq!(hook_attrs.get("num_hooks"), Some(&serde_json::json!(2)));
        assert_eq!(
            hook_attrs.get("span.type"),
            Some(&serde_json::json!("hook"))
        );
    }

    #[test]
    fn orphan_sweep_only_ends_spans_past_the_ttl() {
        let mut active: HashMap<String, (i64, bool)> = HashMap::new();
        let now = 1_000_000_000i64;
        active.insert("fresh".into(), (now - 1000, false));
        active.insert("old_unended".into(), (now - SPAN_TTL_MS - 1, false));
        active.insert("old_ended".into(), (now - SPAN_TTL_MS - 1, true));
        let report = sweep_orphan_spans(&mut active, now);
        assert_eq!(report.ended, vec!["old_unended".to_string()]);
        assert_eq!(active.len(), 1);
        assert!(active.contains_key("fresh"));
        assert_eq!(report.kept, 1);
        // The boundary itself: `startTime < cutoff` is strict.
        let mut at_cutoff = HashMap::new();
        at_cutoff.insert("edge".to_string(), (now - SPAN_TTL_MS, false));
        assert!(sweep_orphan_spans(&mut at_cutoff, now).ended.is_empty());
        assert!(at_cutoff.contains_key("edge"));
    }

    // --- perfettoTracing.ts ----------------------------------------------

    fn agent() -> AgentInfo {
        AgentInfo {
            agent_id: "session-1".into(),
            agent_name: "main".into(),
            parent_agent_id: None,
            process_id: 1,
            thread_id: 3_343_801,
        }
    }

    fn enabled_tracer(tmp: &std::path::Path) -> PerfettoTracer {
        let mut tracer = PerfettoTracer::new(0);
        tracer.trace_path = Some(tmp.join("trace.json"));
        tracer.enabled = true;
        tracer.session_id = "session-1".into();
        tracer
    }

    #[test]
    fn enable_decision_covers_all_four_env_shapes() {
        assert_eq!(
            perfetto_enable_decision(None, true),
            PerfettoEnable::Disabled
        );
        assert_eq!(
            perfetto_enable_decision(Some(""), true),
            PerfettoEnable::Disabled,
            "an empty var is `!envValue` at :261"
        );
        assert_eq!(
            perfetto_enable_decision(Some("1"), true),
            PerfettoEnable::DefaultPath
        );
        assert_eq!(
            perfetto_enable_decision(Some("yes"), true),
            PerfettoEnable::DefaultPath
        );
        for falsy in ["0", "false", "no", "off"] {
            assert_eq!(
                perfetto_enable_decision(Some(falsy), true),
                PerfettoEnable::Disabled
            );
        }
        // The asymmetry the source actually has: a non-spelling is a PATH.
        assert_eq!(
            perfetto_enable_decision(Some("disabled"), true),
            PerfettoEnable::Path("disabled".into()),
            "CLAUDE_CODE_PERFETTO_TRACE=disabled turns tracing ON, to a file named 'disabled'"
        );
        assert_eq!(
            perfetto_enable_decision(Some("/tmp/x.json"), true),
            PerfettoEnable::Path("/tmp/x.json".into())
        );
        // The build-time gate erases the whole block (`feature('PERFETTO_TRACING')`).
        assert_eq!(
            perfetto_enable_decision(Some("1"), false),
            PerfettoEnable::Disabled
        );
    }

    #[test]
    fn periodic_write_interval_requires_a_positive_integer() {
        assert_eq!(perfetto_write_interval_seconds(None), None);
        assert_eq!(perfetto_write_interval_seconds(Some("")), None);
        assert_eq!(perfetto_write_interval_seconds(Some("0")), None);
        assert_eq!(perfetto_write_interval_seconds(Some("-3")), None);
        assert_eq!(perfetto_write_interval_seconds(Some("5")), Some(5));
        assert_eq!(perfetto_write_interval_seconds(Some("abc")), None);
    }

    #[test]
    fn default_trace_path_matches_the_legacy_filename() {
        let path = default_trace_path(std::path::Path::new("/home/u/.codeness"), "abc-123");
        assert!(path.ends_with(std::path::Path::new("traces/trace-abc-123.json")));
    }

    #[test]
    fn trace_phase_letters_are_the_perfetto_wire_values() {
        let cases = [
            (TraceEventPhase::Begin, "B"),
            (TraceEventPhase::End, "E"),
            (TraceEventPhase::Complete, "X"),
            (TraceEventPhase::Instant, "i"),
            (TraceEventPhase::Counter, "C"),
            (TraceEventPhase::AsyncBegin, "b"),
            (TraceEventPhase::AsyncInstant, "n"),
            (TraceEventPhase::AsyncEnd, "e"),
            (TraceEventPhase::Metadata, "M"),
        ];
        for (phase, letter) in cases {
            assert_eq!(phase.as_str(), letter);
        }
    }

    #[test]
    fn trace_event_json_omits_unset_optionals_like_undefined() {
        // JSON.stringify drops undefined properties (measured:
        // `{"model":"m","x":1}` for a literal undefined in the middle), so a
        // null in the trace file would be a parity break.
        let event = TraceEvent::new("n", "c", TraceEventPhase::Instant, 1, 1, 1);
        let json = event.to_json();
        assert_eq!(json.get("name"), Some(&serde_json::json!("n")));
        assert_eq!(json.get("ph"), Some(&serde_json::json!("i")));
        assert_eq!(json.as_object().unwrap().len(), 6);
        for key in ["dur", "args", "id", "scope"] {
            assert!(!json.get(key).is_some_and(|v| !v.is_null()), "{key} absent");
            assert!(!json.as_object().unwrap().contains_key(key));
        }
        let with_all = TraceEvent {
            dur: Some(5),
            args: Some(trace_args(vec![("k", Some(serde_json::json!(1)))])),
            id: Some("i1".into()),
            scope: Some("s".into()),
            ..TraceEvent::new("n", "c", TraceEventPhase::Complete, 1, 1, 1)
        };
        assert_eq!(with_all.to_json().as_object().unwrap().len(), 10);
        assert_eq!(with_all.to_json()["dur"], serde_json::json!(5));
    }

    #[test]
    fn trace_args_drops_none_values() {
        let args = trace_args(vec![
            ("model", Some(serde_json::json!("m"))),
            ("prompt_tokens", None),
            ("x", Some(serde_json::json!(true))),
        ]);
        assert_eq!(args.len(), 2);
        assert!(!args.contains_key("prompt_tokens"));
    }

    #[test]
    fn main_agent_gets_pid_one_and_subagents_a_counter() {
        let mut tracer = PerfettoTracer::new(1000);
        let main = tracer.current_agent_info("session-1", "main", None, "session-1");
        assert_eq!(main.process_id, 1);
        assert_eq!(main.thread_id, 3_343_801, "djb2-derived from the name");
        let sub =
            tracer.current_agent_info("agent-a", "researcher", Some("session-1"), "session-1");
        assert_eq!(
            sub.process_id, 2,
            "counter starts at 1 and increments first"
        );
        let sub2 = tracer.current_agent_info("agent-b", "coder", None, "session-1");
        assert_eq!(sub2.process_id, 3);
        assert_eq!(tracer.total_agent_count, 3);
        // Re-fetching does not double count and returns the same pid.
        let again = tracer.current_agent_info("agent-a", "researcher", None, "session-1");
        assert_eq!(again.process_id, 2);
        assert_eq!(tracer.total_agent_count, 3);
    }

    #[test]
    fn register_agent_bypasses_the_main_pid_rule() {
        // `registerAgent` (`:392-410`) builds the AgentInfo inline and calls
        // getProcessIdForAgent unconditionally - no session-id comparison.
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        tracer.register_agent("session-1", "clash", None);
        assert_eq!(tracer.agent_registry["session-1"].process_id, 2);
        assert_eq!(tracer.total_agent_count, 1);
        // And it emitted the three metadata events, including parent_agent only
        // when a parent exists.
        assert_eq!(tracer.metadata_events.len(), 2);
        assert_eq!(tracer.metadata_events[0].name, "process_name");
        assert_eq!(tracer.metadata_events[0].pid, 2);
        assert_eq!(
            tracer.metadata_events[0].tid, 0,
            "process_name always uses tid 0"
        );
        assert_eq!(tracer.metadata_events[1].name, "thread_name");
        assert_eq!(
            tracer.metadata_events[1].tid,
            tracer.agent_registry["session-1"].thread_id
        );
    }

    #[test]
    fn parent_agent_metadata_appears_only_with_a_parent() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        tracer.register_agent("a", "n", Some("parent-id"));
        assert_eq!(tracer.metadata_events.len(), 3);
        let parent = &tracer.metadata_events[2];
        assert_eq!(parent.name, "parent_agent");
        assert_eq!(parent.ph, TraceEventPhase::Metadata);
        assert_eq!(parent.cat, "__metadata");
        assert_eq!(parent.ts, 0, "metadata events are stamped at zero");
        assert_eq!(
            parent.args.as_ref().unwrap().get("parent_agent_id"),
            Some(&serde_json::json!("parent-id"))
        );
    }

    #[test]
    fn disabled_tracer_is_inert_everywhere() {
        let mut tracer = PerfettoTracer::new(0);
        let info = agent();
        assert_eq!(
            tracer.start_llm_request_span(&LLMRequestStart::default(), &info, 5),
            ""
        );
        assert_eq!(tracer.start_tool_span("Read", None, &info, 5), "");
        assert_eq!(tracer.start_user_input_span(None, &info, 5), "");
        assert_eq!(tracer.start_interaction_span(None, &info, 5), "");
        assert!(!tracer.end_tool_span("span_1", None, 5));
        assert!(!tracer.end_interaction_span("span_1", 5));
        tracer.emit_instant("x", "c", None, &info, 5);
        tracer.emit_counter("y", &Args::new(), &info, 5);
        tracer.register_agent("z", "z", None);
        tracer.unregister_agent("z");
        assert!(tracer.events.is_empty());
        assert!(tracer.metadata_events.is_empty());
        assert!(tracer.pending_spans.is_empty());
        assert_eq!(
            tracer.span_id_counter, 0,
            "ids are not burned while disabled"
        );
        assert_eq!(tracer.total_agent_count, 0);
    }

    #[test]
    fn unregister_frees_the_maps_but_not_the_counter_or_the_lifetime_count() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        tracer.register_agent("a1", "one", None);
        tracer.unregister_agent("a1");
        assert!(tracer.agent_registry.is_empty());
        assert!(tracer.agent_id_to_process_id.is_empty());
        assert_eq!(tracer.total_agent_count, 1, "a lifetime count, not a gauge");
        tracer.register_agent("a1", "one", None);
        assert_eq!(
            tracer.agent_registry["a1"].process_id, 3,
            "pids are never reused"
        );
        tracer.unregister_agent("does-not-exist");
    }

    #[test]
    fn llm_request_span_begin_records_the_args_with_defaults() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_llm_request_span(
            &LLMRequestStart {
                model: "claude-opus-5".into(),
                prompt_tokens: None,
                message_id: None,
                is_speculative: None,
                query_source: Some("repl_main_thread".into()),
            },
            &info,
            1234,
        );
        assert_eq!(span_id, "span_1");
        assert_eq!(tracer.events.len(), 1);
        let begin = &tracer.events[0];
        assert_eq!(begin.name, "API Call");
        assert_eq!(begin.cat, "api");
        assert_eq!(begin.ph, TraceEventPhase::Begin);
        assert_eq!(begin.ts, 1_234_000, "ms * 1000");
        let args = begin.args.as_ref().unwrap();
        assert_eq!(args.get("model"), Some(&serde_json::json!("claude-opus-5")));
        assert_eq!(
            args.get("query_source"),
            Some(&serde_json::json!("repl_main_thread"))
        );
        assert_eq!(
            args.get("is_speculative"),
            Some(&serde_json::json!(false)),
            "?? false"
        );
        assert!(!args.contains_key("prompt_tokens"), "undefined is dropped");
        assert!(!args.contains_key("message_id"));
        let pending = tracer.pending_spans.get(&span_id).unwrap();
        assert_eq!(pending.name, "API Call");
        assert_eq!(pending.category, "api");
        assert_eq!(pending.start_time, 1_234_000);
    }

    #[test]
    fn llm_end_computes_itps_otps_and_cache_hit() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_llm_request_span(
            &LLMRequestStart {
                model: "m".into(),
                prompt_tokens: Some(1000),
                ..Default::default()
            },
            &info,
            0,
        );
        // ttft 1500ms, ttlt 3500ms, output 500, cache read 300 of 1000 prompt.
        let ok = tracer.end_llm_request_span(
            &span_id,
            &LLMRequestEndTrace {
                ttft_ms: Some(1500),
                ttlt_ms: Some(3500),
                prompt_tokens: None,
                output_tokens: Some(500),
                cache_read_tokens: Some(300),
                cache_creation_tokens: Some(10),
                message_id: None,
                success: None,
                error: None,
                request_setup_ms: None,
                attempt_start_times: None,
            },
            4000,
        );
        assert!(ok);
        let end = tracer.events.last().unwrap();
        assert_eq!(end.ph, TraceEventPhase::End);
        assert_eq!(end.ts, 4_000_000);
        let args = end.args.as_ref().unwrap();
        // prompt_tokens falls back to the begin-time value (`:494-495`).
        assert_eq!(args.get("prompt_tokens"), Some(&serde_json::json!(1000)));
        // Measured: Math.round(1000/1.5*100)/100 === 666.67
        assert_eq!(args.get("itps"), Some(&serde_json::json!(666.67)));
        // samplingMs = 3500-1500 = 2000 -> 500/2 = 250 (an integer, so no ".0")
        assert_eq!(args.get("otps"), Some(&serde_json::json!(250)));
        assert_eq!(args.get("cache_hit_rate_pct"), Some(&serde_json::json!(30)));
        assert_eq!(
            args.get("success"),
            Some(&serde_json::json!(true)),
            "?? true"
        );
        assert_eq!(args.get("duration_ms"), Some(&serde_json::json!(4000)));
        assert!(!args.contains_key("error"));
        assert!(tracer.pending_spans.is_empty());
    }

    #[test]
    fn first_token_and_sampling_subspans_nest_in_order() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_llm_request_span(
            &LLMRequestStart {
                model: "m".into(),
                ..Default::default()
            },
            &info,
            1000,
        );
        tracer.end_llm_request_span(
            &span_id,
            &LLMRequestEndTrace {
                ttft_ms: Some(1000),
                ttlt_ms: Some(3000),
                output_tokens: Some(400),
                request_setup_ms: Some(500),
                ..Default::default()
            },
            3000,
        );
        let names: Vec<(&str, &str)> = tracer
            .events
            .iter()
            .map(|e| (e.name.as_str(), e.ph.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("API Call", "B"),
                ("Request Setup", "B"),
                ("Request Setup", "E"),
                ("First Token", "B"),
                ("First Token", "E"),
                ("Sampling", "B"),
                ("Sampling", "E"),
                ("API Call", "E"),
            ],
            "B/E pairs must be pushed in nesting order for Perfetto to render them"
        );
        let setup = &tracer.events[1];
        assert_eq!(
            (setup.ts, setup.name.as_str()),
            (1_000_000, "Request Setup")
        );
        assert_eq!(setup.cat, "api,setup");
        let setup_end = &tracer.events[2];
        assert_eq!(setup_end.ts, 1_000_000 + 500_000);
        let first_start = &tracer.events[3];
        assert_eq!(
            first_start.ts, 1_500_000,
            "First Token starts AFTER setup (`:615`)"
        );
        assert_eq!(first_start.cat, "api,ttft");
        assert_eq!(tracer.events[4].ts, 2_500_000);
        // Sampling duration = ttlt - ttft - setup = 3000 - 1000 - 500 = 1500ms.
        let sampling_args = tracer.events[5].args.as_ref().unwrap();
        assert_eq!(
            sampling_args.get("sampling_ms"),
            Some(&serde_json::json!(1500))
        );
        assert_eq!(tracer.events[5].cat, "api,sampling");
        assert_eq!(tracer.events[6].ts, 2_500_000 + 1_500_000);
    }

    #[test]
    fn zero_setup_and_missing_ttft_emit_no_subspans() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_llm_request_span(
            &LLMRequestStart {
                model: "m".into(),
                ..Default::default()
            },
            &info,
            0,
        );
        tracer.end_llm_request_span(&span_id, &LLMRequestEndTrace::default(), 100);
        let names: Vec<&str> = tracer.events.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["API Call", "API Call"]);
        // request_setup_ms = 0 must not create a span (`setupUs > 0`).
        let mut tracer2 = enabled_tracer(std::path::Path::new("."));
        let id2 = tracer2.start_llm_request_span(
            &LLMRequestStart {
                model: "m".into(),
                ..Default::default()
            },
            &info,
            0,
        );
        tracer2.end_llm_request_span(
            &id2,
            &LLMRequestEndTrace {
                request_setup_ms: Some(0),
                ..Default::default()
            },
            100,
        );
        assert_eq!(tracer2.events.len(), 2);
    }

    #[test]
    fn retry_attempt_subspans_are_relative_to_the_first_attempt() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_llm_request_span(
            &LLMRequestStart {
                model: "m".into(),
                ..Default::default()
            },
            &info,
            0,
        );
        tracer.end_llm_request_span(
            &span_id,
            &LLMRequestEndTrace {
                request_setup_ms: Some(3000),
                attempt_start_times: Some(vec![10_000, 11_000, 12_500]),
                ..Default::default()
            },
            5000,
        );
        let retries: Vec<&TraceEvent> = tracer
            .events
            .iter()
            .filter(|e| e.cat == "api,retry")
            .collect();
        assert_eq!(retries.len(), 4, "(n-1) attempts, each a B/E pair");
        assert_eq!(retries[0].name, "Attempt 1 (retry)");
        assert_eq!(retries[0].ts, 0, "base attempt maps to the span start");
        assert_eq!(retries[1].ts, 1_000_000);
        assert_eq!(retries[2].ts, 1_000_000);
        assert_eq!(
            retries[3].ts, 2_500_000,
            "last attempt ends at the NEXT attempt's start"
        );
        assert_eq!(
            retries[0].args.as_ref().unwrap().get("attempt"),
            Some(&serde_json::json!(1))
        );
        let setup_args = tracer
            .events
            .iter()
            .find(|e| e.name == "Request Setup" && e.ph == TraceEventPhase::Begin)
            .unwrap()
            .args
            .as_ref()
            .unwrap()
            .clone();
        assert_eq!(setup_args.get("attempt_count"), Some(&serde_json::json!(3)));
    }

    #[test]
    fn a_single_attempt_still_reports_count_one() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_llm_request_span(
            &LLMRequestStart {
                model: "m".into(),
                ..Default::default()
            },
            &info,
            0,
        );
        tracer.end_llm_request_span(
            &span_id,
            &LLMRequestEndTrace {
                request_setup_ms: Some(10),
                attempt_start_times: Some(vec![500]),
                ..Default::default()
            },
            100,
        );
        assert_eq!(
            tracer
                .events
                .iter()
                .filter(|e| e.cat == "api,retry")
                .count(),
            0
        );
        let setup_args = tracer
            .events
            .iter()
            .find(|e| e.name == "Request Setup" && e.ph == TraceEventPhase::Begin)
            .unwrap()
            .args
            .as_ref()
            .unwrap()
            .clone();
        assert_eq!(setup_args.get("attempt_count"), Some(&serde_json::json!(1)));
    }

    #[test]
    fn ending_an_unknown_or_empty_span_id_is_silent() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_llm_request_span(
            &LLMRequestStart {
                model: "m".into(),
                ..Default::default()
            },
            &info,
            0,
        );
        assert!(!tracer.end_llm_request_span("", &LLMRequestEndTrace::default(), 10));
        assert!(!tracer.end_llm_request_span("nope", &LLMRequestEndTrace::default(), 10));
        assert_eq!(tracer.events.len(), 1, "only the Begin is still there");
        assert!(tracer.end_llm_request_span(&span_id, &LLMRequestEndTrace::default(), 10));
        assert!(
            !tracer.end_llm_request_span(&span_id, &LLMRequestEndTrace::default(), 20),
            "twice is a no-op"
        );
    }

    #[test]
    fn tool_span_spreads_tool_name_first_so_a_caller_can_override_it() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let mut overrides = Args::new();
        overrides.insert("tool_name", Value::String("caller-wins".into()));
        overrides.insert("extra", Value::Bool(true));
        let span_id = tracer.start_tool_span("Bash", Some(&overrides), &info, 500);
        assert_eq!(span_id, "span_1");
        let begin = &tracer.events[0];
        assert_eq!(
            begin.name, "Tool: Bash",
            "the display name uses the argument"
        );
        assert_eq!(begin.cat, "tool");
        let args = begin.args.as_ref().unwrap();
        assert_eq!(
            args.get("tool_name"),
            Some(&serde_json::json!("caller-wins")),
            "spread order (`:703-707`)"
        );
        assert_eq!(
            args.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            vec!["tool_name", "extra"],
            "tool_name keeps position 0 because it was inserted first and overwritten in place"
        );
        assert_eq!(args.get("extra"), Some(&serde_json::json!(true)));
        tracer.end_tool_span(&span_id, None, 750);
        let end = tracer.events.last().unwrap();
        assert_eq!(end.name, "Tool: Bash");
        let end_args = end.args.as_ref().unwrap();
        assert_eq!(end_args.get("success"), Some(&serde_json::json!(true)));
        assert_eq!(end_args.get("duration_ms"), Some(&serde_json::json!(250)));
        assert!(!end_args.contains_key("error"));
        assert!(!end_args.contains_key("result_tokens"));
    }

    #[test]
    fn tool_end_carries_failure_and_token_metadata() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_tool_span("Read", None, &info, 0);
        tracer.end_tool_span(
            &span_id,
            Some(&ToolEnd {
                success: Some(false),
                error: Some("EACCES".into()),
                result_tokens: Some(12),
            }),
            10,
        );
        let args = tracer.events.last().unwrap().args.as_ref().unwrap();
        assert_eq!(args.get("success"), Some(&serde_json::json!(false)));
        assert_eq!(args.get("error"), Some(&serde_json::json!("EACCES")));
        assert_eq!(args.get("result_tokens"), Some(&serde_json::json!(12)));
        assert_eq!(
            args.get("tool_name"),
            Some(&serde_json::json!("Read")),
            "begin args survive the merge"
        );
    }

    #[test]
    fn user_input_span_records_decision_and_source() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_user_input_span(Some("tool_permission"), &info, 0);
        assert_eq!(tracer.events[0].name, "Waiting for User Input");
        assert_eq!(tracer.events[0].cat, "user_input");
        tracer.end_user_input_span(&span_id, None, 50);
        let args = tracer.events.last().unwrap().args.as_ref().unwrap();
        assert_eq!(
            args.get("context"),
            Some(&serde_json::json!("tool_permission"))
        );
        assert!(!args.contains_key("decision"));
        assert!(!args.contains_key("source"));
        assert_eq!(args.get("duration_ms"), Some(&serde_json::json!(50)));
    }

    #[test]
    fn interaction_span_length_is_the_prompt_length() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_interaction_span(Some("hello"), &info, 0);
        assert_eq!(tracer.events[0].cat, "interaction");
        assert_eq!(
            tracer.events[0]
                .args
                .as_ref()
                .unwrap()
                .get("user_prompt_length"),
            Some(&serde_json::json!(5))
        );
        tracer.end_interaction_span(&span_id, 100);
        let args = tracer.events.last().unwrap().args.as_ref().unwrap();
        assert_eq!(args.get("user_prompt_length"), Some(&serde_json::json!(5)));
        assert_eq!(args.get("duration_ms"), Some(&serde_json::json!(100)));
        // No prompt -> the key is absent, not zero.
        let mut t2 = enabled_tracer(std::path::Path::new("."));
        t2.start_interaction_span(None, &info, 0);
        assert!(
            !t2.events[0]
                .args
                .as_ref()
                .unwrap()
                .contains_key("user_prompt_length"),
            "userPrompt?.length is undefined"
        );
    }

    #[test]
    fn instant_and_counter_events_use_the_current_agent_track() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let mut info = agent();
        info.process_id = 4;
        tracer.emit_instant("checkpoint", "flow", None, &info, 10);
        let instant = &tracer.events[0];
        assert_eq!(instant.ph, TraceEventPhase::Instant);
        assert_eq!(instant.ts, 10_000);
        assert_eq!(instant.pid, 4);
        assert!(
            instant.args.is_none(),
            "an undefined args object is omitted"
        );
        let mut values = Args::new();
        values.insert("tokens", Value::from(7));
        tracer.emit_counter("usage", &values, &info, 20);
        let counter = &tracer.events[1];
        assert_eq!(counter.ph, TraceEventPhase::Counter);
        assert_eq!(
            counter.cat, "counter",
            "category is fixed, unlike instant (`:875`)"
        );
        assert_eq!(
            counter.args.as_ref().unwrap().get("tokens"),
            Some(&serde_json::json!(7))
        );
    }

    #[test]
    fn stale_eviction_emits_a_marked_end_event() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        let span_id = tracer.start_tool_span("Read", None, &info, 0);
        // now_ms is wall-clock milliseconds; the TTL is 30 minutes of them.
        let later = SPAN_TTL_MS + 60_000;
        tracer.evict_stale_spans(later);
        assert!(tracer.pending_spans.is_empty());
        let evicted = tracer.events.last().unwrap();
        assert_eq!(evicted.ph, TraceEventPhase::End);
        assert_eq!(evicted.name, "Tool: Read");
        let args = evicted.args.as_ref().unwrap();
        assert_eq!(args.get("evicted"), Some(&serde_json::json!(true)));
        assert_eq!(
            args.get("duration_ms"),
            Some(&serde_json::json!((SPAN_TTL_MS + 60_000) as i64))
        );
    }

    #[test]
    fn eviction_is_strict_about_the_ttl_boundary() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        tracer.start_tool_span("Read", None, &info, 0);
        // Exactly at the TTL: `now - start > ttlUs` is strict, so it survives.
        tracer.evict_stale_spans(SPAN_TTL_MS);
        assert_eq!(tracer.pending_spans.len(), 1);
        tracer.evict_stale_spans(SPAN_TTL_MS + 1);
        assert!(tracer.pending_spans.is_empty());
    }

    #[test]
    fn eviction_and_close_preserve_insertion_order_of_the_open_spans() {
        // Legacy iterates a JS Map (insertion order) while appending events, so
        // the order of the synthesized end events is part of the trace file.
        // A HashMap here would make those bytes vary run to run.
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        tracer.start_tool_span("First", None, &info, 0);
        tracer.start_tool_span("Second", None, &info, 0);
        tracer.start_tool_span("Third", None, &info, 0);
        tracer.close_open_spans(50);
        let closed: Vec<&str> = tracer
            .events
            .iter()
            .filter(|e| e.ph == TraceEventPhase::End)
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            closed,
            vec!["Tool: First", "Tool: Second", "Tool: Third"],
            "insertion order, not hashed order"
        );
    }

    #[test]
    fn close_open_spans_marks_them_incomplete() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        tracer.start_tool_span("A", None, &info, 0);
        tracer.start_tool_span("B", None, &info, 10);
        tracer.close_open_spans(100);
        assert!(tracer.pending_spans.is_empty());
        let closed: Vec<&TraceEvent> = tracer
            .events
            .iter()
            .filter(|e| e.ph == TraceEventPhase::End)
            .collect();
        assert_eq!(closed.len(), 2);
        for event in &closed {
            assert_eq!(
                event.args.as_ref().unwrap().get("incomplete"),
                Some(&serde_json::json!(true))
            );
        }
        assert_eq!(
            closed[0].args.as_ref().unwrap().get("duration_ms"),
            Some(&serde_json::json!(100))
        );
        assert_eq!(
            closed[1].args.as_ref().unwrap().get("duration_ms"),
            Some(&serde_json::json!(90))
        );
    }

    #[test]
    fn metadata_events_survive_event_eviction() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        tracer.emit_process_metadata(&info);
        let metadata_before = tracer.metadata_events.len();
        tracer.events.resize(
            MAX_EVENTS,
            TraceEvent::new("x", "c", TraceEventPhase::Instant, 1, 1, 1),
        );
        let dropped = tracer.evict_oldest_events();
        assert_eq!(dropped, MAX_EVENTS / 2);
        assert_eq!(
            tracer.metadata_events.len(),
            metadata_before,
            "separate vec by design"
        );
        let marker = &tracer.events[0];
        assert_eq!(marker.name, "trace_truncated");
        assert_eq!(marker.cat, "__metadata");
        assert_eq!(marker.ph, TraceEventPhase::Instant);
        assert_eq!(marker.pid, 1);
        assert_eq!(marker.tid, 0);
        assert_eq!(
            marker.args.as_ref().unwrap().get("dropped_events"),
            Some(&serde_json::json!((MAX_EVENTS / 2) as i64))
        );
        // Below the cap nothing happens, and the vector is untouched.
        let mut small = enabled_tracer(std::path::Path::new("."));
        small.events.push(TraceEvent::new(
            "only",
            "c",
            TraceEventPhase::Instant,
            5,
            1,
            1,
        ));
        assert_eq!(small.evict_oldest_events(), 0);
        assert_eq!(small.events.len(), 1);
    }

    #[test]
    fn truncation_marker_carries_the_last_dropped_timestamp() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        tracer.events = (0..MAX_EVENTS)
            .map(|i| TraceEvent::new("x", "c", TraceEventPhase::Instant, i as i64, 1, 1))
            .collect();
        tracer.evict_oldest_events();
        let marker = &tracer.events[0];
        assert_eq!(
            marker.ts,
            (MAX_EVENTS / 2 - 1) as i64,
            "dropped[length-1].ts"
        );
    }

    #[test]
    fn trace_document_puts_metadata_first_and_counts_both() {
        let mut tracer = enabled_tracer(std::path::Path::new("."));
        let info = agent();
        tracer.emit_process_metadata(&info);
        tracer.emit_instant("mark", "flow", None, &info, 1);
        let doc = tracer.build_trace_document("session-1");
        let parsed: Value = serde_json::from_str(&doc.render()).unwrap();
        let events = parsed["traceEvents"].as_array().unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(
            events[0]["ph"],
            serde_json::json!("M"),
            "metadata events lead"
        );
        assert_eq!(events[2]["ph"], serde_json::json!("i"));
        let metadata = &parsed["metadata"];
        assert_eq!(metadata["session_id"], serde_json::json!("session-1"));
        assert_eq!(
            metadata["agent_count"],
            serde_json::json!(0),
            "only register/current bump it"
        );
        assert_eq!(metadata["total_event_count"], serde_json::json!(3));
        assert_eq!(
            doc.render(),
            doc.render().clone(),
            "sanity: rendering is deterministic"
        );
        // Top-level key order follows the literal at :215-223, which a BTreeMap
        // (serde_json's default) would reverse to metadata-then-traceEvents.
        assert!(
            doc.render().starts_with("{\"traceEvents\":[")
                && doc.render().contains("],\"metadata\":{"),
            "traceEvents must precede metadata in the bytes"
        );
    }

    #[test]
    fn trace_document_bytes_match_json_stringify_key_order() {
        // Measured with probe3.ts: JSON.stringify of a legacy trace event emits
        // name,cat,ph,ts,pid,tid in literal order, and the args object keeps
        // its own insertion order. serde_json::Map would sort both alphabetically.
        let mut args = trace_args(vec![
            ("model", Some(serde_json::json!("m"))),
            ("ttft_ms", Some(serde_json::json!(1))),
            ("prompt_tokens", Some(serde_json::json!(2))),
            ("itps", Some(serde_json::json!(3))),
        ]);
        args.insert("model", serde_json::json!("overwritten"));
        let event = TraceEvent::new("n", "c", TraceEventPhase::Instant, 1, 1, 1).with_args(args);
        let mut doc = TraceDocument {
            trace_events: vec![event],
            metadata: Args::new(),
        };
        doc.metadata.insert("session_id", serde_json::json!("s"));
        assert_eq!(
            doc.render(),
            r#"{"traceEvents":[{"name":"n","cat":"c","ph":"i","ts":1,"pid":1,"tid":1,"args":{"model":"overwritten","ttft_ms":1,"prompt_tokens":2,"itps":3}}],"metadata":{"session_id":"s"}}"#
        );
        // The probe's own reference string, for the shape without args:
        assert_eq!(
            TraceDocument {
                trace_events: vec![TraceEvent::new("n", "c", TraceEventPhase::Instant, 1, 1, 1)],
                metadata: Args::new(),
            }
            .render(),
            r#"{"traceEvents":[{"name":"n","cat":"c","ph":"i","ts":1,"pid":1,"tid":1}],"metadata":{}}"#
        );
    }

    #[test]
    fn trace_serialization_redacts_credentials_prompts_and_home_paths() {
        let args = trace_args(vec![
            (
                "api_key",
                Some(serde_json::json!("sk-ant-abcdefghijklmnop")),
            ),
            ("user_prompt", Some(serde_json::json!("private prompt"))),
            (
                "file_path",
                Some(serde_json::json!(r"C:\Users\alice\repo\a.rs")),
            ),
            ("model", Some(serde_json::json!("claude-opus-4-1"))),
        ]);
        let doc = TraceDocument {
            trace_events: vec![
                TraceEvent::new("Tool: Read", "tool", TraceEventPhase::Instant, 1, 1, 1)
                    .with_args(args),
            ],
            metadata: Args::new(),
        };
        let rendered = doc.render();
        assert!(!rendered.contains("sk-ant-"), "{rendered}");
        assert!(!rendered.contains("private prompt"), "{rendered}");
        assert!(!rendered.contains("alice"), "{rendered}");
        assert!(rendered.contains("[REDACTED]"), "{rendered}");
        assert!(rendered.contains("[REDACTED_PATH]"), "{rendered}");
        assert!(rendered.contains("claude-opus-4-1"), "{rendered}");
    }

    #[test]
    fn ordered_args_replace_in_place_like_object_spread() {
        let mut args = trace_args(vec![
            ("a", Some(serde_json::json!(1))),
            ("b", Some(serde_json::json!(2))),
        ]);
        args.insert("a", serde_json::json!(9));
        args.insert("c", serde_json::json!(3));
        assert_eq!(
            args.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
        assert_eq!(args.get("a"), Some(&serde_json::json!(9)));
        args.remove("b");
        assert_eq!(
            args.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            vec!["a", "c"]
        );
        assert!(!args.contains_key("b"));
        assert_eq!(args.len(), 2);
    }

    #[test]
    fn id_map_preserves_insertion_order_through_removal() {
        let mut map: IdMap<u32> = IdMap::new();
        map.insert("x", 1);
        map.insert("y", 2);
        map.insert("z", 3);
        assert_eq!(map.keys().collect::<Vec<_>>(), vec!["x", "y", "z"]);
        assert_eq!(map.remove("y"), Some(2));
        assert_eq!(map.keys().collect::<Vec<_>>(), vec!["x", "z"]);
        // Re-inserting goes to the end, as JS Map does.
        map.insert("y", 4);
        assert_eq!(map.keys().collect::<Vec<_>>(), vec!["x", "z", "y"]);
        // Replacing keeps the position.
        map.insert("x", 5);
        assert_eq!(map.keys().collect::<Vec<_>>(), vec!["x", "z", "y"]);
        assert_eq!(map.get("x"), Some(&5));
    }

    #[test]
    fn trace_start_time_is_the_iso8601_utc_stamp() {
        // Vectors printed by new Date(ms).toISOString() under bun
        // (.scratch-tel/probe2.ts), each ms value derived from the day index
        // the same probe reported.
        assert_eq!(to_iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(to_iso8601(-1000), "1969-12-31T23:59:59.000Z");
        assert_eq!(to_iso8601(-86_400_000), "1969-12-31T00:00:00.000Z");
        assert_eq!(to_iso8601(946_684_800_000), "2000-01-01T00:00:00.000Z");
        assert_eq!(to_iso8601(1_709_164_800_000), "2024-02-29T00:00:00.000Z");
        assert_eq!(to_iso8601(1_709_193_599_123), "2024-02-29T07:59:59.123Z");
        assert_eq!(to_iso8601(1_791_676_801_234), "2026-10-11T00:00:01.234Z");
        // 2024-02-29 exists: an off-by-one in the civil-from-days table would
        // roll a leap date into March.
        assert!(to_iso8601(1_709_164_800_000).contains("-02-29"));
        // Sub-second precision is always three digits, zero-padded.
        assert!(to_iso8601(1).ends_with(".001Z"));
        assert!(to_iso8601(10).ends_with(".010Z"));
        assert!(to_iso8601(100).ends_with(".100Z"));
    }

    #[test]
    fn trace_file_is_written_under_a_created_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("nested")
            .join("deeper")
            .join("trace-x.json");
        let mut tracer = PerfettoTracer::new(0);
        tracer.enabled = true;
        tracer.trace_path = Some(path.clone());
        tracer.session_id = "sess".into();
        tracer.emit_instant("mark", "flow", None, &agent(), 5);
        assert!(tracer.write_trace_final(10).unwrap());
        assert!(path.exists(), "mkdir(dirname, recursive) then writeFile");
        assert!(tracer.trace_written);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.ends_with('\n'),
            "jsonStringify output, no trailing newline"
        );
        assert!(text.contains("\"traceEvents\""));
        // Idempotence: once written, both write paths refuse to rewrite.
        assert!(!tracer.write_trace_final(20).unwrap());
        assert!(!tracer.periodic_write().unwrap());
        std::fs::remove_file(&path).unwrap();
        assert!(
            !tracer.periodic_write().unwrap(),
            "traceWritten blocks the periodic path too (`:991`)"
        );
    }

    #[test]
    fn periodic_write_emits_a_snapshot_without_closing_spans() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trace.json");
        let mut tracer = enabled_tracer(dir.path());
        tracer.trace_path = Some(path.clone());
        let info = agent();
        let span_id = tracer.start_tool_span("Read", None, &info, 0);
        assert!(tracer.periodic_write().unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"B\""));
        assert!(
            !text.contains("incomplete"),
            "periodicWrite does not call closeOpenSpans"
        );
        assert!(
            tracer.pending_spans.contains_key(&span_id),
            "and does not consume it"
        );
        assert!(!tracer.trace_written, "only the final write sets the flag");
        // A second tick writes the fuller snapshot.
        tracer.end_tool_span(&span_id, None, 5);
        assert!(tracer.periodic_write().unwrap());
        assert!(std::fs::read_to_string(&path).unwrap().contains("\"E\""));
    }

    #[test]
    fn the_no_clone_snapshot_renderer_matches_the_document_renderer() {
        let dir = tempfile::tempdir().unwrap();
        let mut tracer = enabled_tracer(dir.path());
        let info = agent();
        let span_id = tracer.start_tool_span("Read", None, &info, 0);
        tracer.end_tool_span(&span_id, None, 4);
        tracer.emit_counter(
            "tokens",
            &trace_args(vec![("count", Some(Value::from(3)))]),
            &info,
            6,
        );

        assert_eq!(
            tracer.render_trace(&tracer.session_id),
            tracer.build_trace_document(&tracer.session_id).render(),
            "the snapshot path must emit exactly the document path's bytes"
        );
    }

    #[test]
    fn initialize_sets_the_path_and_emits_main_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let mut tracer = PerfettoTracer::new(999);
        assert!(tracer.initialize(Some("1"), true, dir.path(), "sess-9", 4321));
        assert!(tracer.enabled);
        assert_eq!(
            tracer.start_time_ms, 4321,
            "startTimeMs = Date.now() at init"
        );
        assert_eq!(
            tracer.trace_path,
            Some(default_trace_path(dir.path(), "sess-9"))
        );
        assert_eq!(
            tracer.metadata_events.len(),
            2,
            "process_name + thread_name"
        );
        assert_eq!(tracer.agent_registry["sess-9"].process_id, 1);
        // A disabled init leaves everything alone.
        let mut off = PerfettoTracer::new(0);
        assert!(!off.initialize(Some("0"), true, dir.path(), "s", 1));
        assert!(!off.enabled);
        assert!(off.trace_path.is_none());
        // An explicit path is used verbatim.
        let mut explicit = PerfettoTracer::new(0);
        assert!(explicit.initialize(
            Some(dir.path().join("t.json").to_str().unwrap()),
            true,
            dir.path(),
            "s",
            7
        ));
        assert_eq!(explicit.trace_path, Some(dir.path().join("t.json")));
    }

    #[test]
    fn document_serializes_to_the_compact_single_line_form() {
        let tracer = enabled_tracer(std::path::Path::new("."));
        let text = tracer.build_trace_document("s").render();
        assert!(!text.contains('\n'));
        assert!(text.starts_with("{\"traceEvents\":[],\"metadata\":{\"session_id\":\"s\""));
        assert!(text.ends_with("\"agent_count\":0,\"total_event_count\":0}}"));
    }

    // --- the install seam -------------------------------------------------

    fn arc_transport(transport: RecordingTransport) -> std::sync::Arc<RecordingTransport> {
        std::sync::Arc::new(transport)
    }

    #[test]
    fn install_reports_the_closed_gate_and_refuses_every_batch() {
        // Requirement: disabled gate => inert, with the reason recorded. This
        // is the state a production call site gets in this fork, with a fully
        // configured OTLP environment and a live transport attached: the gate
        // is a constant, so neither opens it.
        let transport = arc_transport(RecordingTransport::failing(
            "socket opened — must never run",
        ));
        let env = Env::new()
            .with("CLAUDE_CODE_ENABLE_TELEMETRY", "1")
            .with("OTEL_TRACES_EXPORTER", "otlp")
            .with("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:1/unused");
        let dir = tempfile::tempdir().unwrap();
        let Installation {
            mut telemetry,
            tracer,
            perfetto_enabled,
        } = install(
            &env_fn(&env),
            false,
            Some(transport.clone()),
            dir.path(),
            "session-1",
            0,
        );

        assert_eq!(
            telemetry.gate(),
            Err(InertReason::LegacyEmitterIsGutted),
            "install reads the same gate as export_gate"
        );
        assert_eq!(
            telemetry.inert_reason(),
            Some(InertReason::LegacyEmitterIsGutted)
        );
        assert!(telemetry.transport_attached(), "the caller did attach one");
        assert!(
            !perfetto_enabled && !tracer.enabled,
            "feature('PERFETTO_TRACING') false erases the block (`:260`)"
        );

        assert!(!telemetry.queue(batch()), "nothing may be queued");
        assert!(!telemetry.queue(batch()));
        assert_eq!(telemetry.pending_len(), 0);
        assert_eq!(telemetry.refused_count(), 2, "but the loss is counted");

        let report = telemetry.flush();
        assert_eq!(report.attempted, 0);
        assert_eq!(report.reason, Some(InertReason::LegacyEmitterIsGutted));
        assert_eq!(transport.batch_count(), 0, "the seam never reached a send");
    }

    #[test]
    fn install_arms_the_local_trace_writer_from_its_own_env_var() {
        // The one capability the missing call site was actually blocking:
        // Perfetto is gated on CLAUDE_CODE_PERFETTO_TRACE alone
        // (perfettoTracing.ts:254) and never consults isTelemetryEnabled, so
        // install must arm it while the OTLP gate stays shut.
        let dir = tempfile::tempdir().unwrap();
        let env = Env::new().with("CLAUDE_CODE_PERFETTO_TRACE", "1");
        let Installation {
            telemetry,
            tracer,
            perfetto_enabled,
        } = install(
            &env_fn(&env),
            true,
            None,
            dir.path(),
            "abc123",
            1_700_000_000_000,
        );

        assert!(perfetto_enabled);
        assert!(tracer.enabled, "initializePerfettoTracing's effect ran");
        assert_eq!(
            tracer.trace_path,
            Some(default_trace_path(dir.path(), "abc123")),
            "a truthy value means the default path under the config home (`:272-274`)"
        );
        assert_eq!(tracer.session_id, "abc123");
        assert_eq!(
            telemetry.perfetto_decision(),
            &PerfettoEnable::DefaultPath,
            "reported to the caller without reaching into the tracer"
        );
        assert_eq!(
            telemetry.gate(),
            Err(InertReason::LegacyEmitterIsGutted),
            "arming the local writer did not touch the export gate"
        );
        assert_eq!(
            telemetry.shutdown_timeout_ms(),
            Some(2000),
            "unset -> `|| '2000'` (`instrumentation.ts:636`)"
        );
        assert!(
            !tracer.events.is_empty() || !tracer.metadata_events.is_empty(),
            "enable emits the main-agent process metadata (`:332-333`)"
        );
    }

    #[test]
    fn install_passes_an_explicit_trace_path_through_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("my-trace.json");
        let env = Env::new().with(
            "CLAUDE_CODE_PERFETTO_TRACE",
            target.to_str().expect("temp path is utf-8"),
        );
        let Installation { tracer, .. } = install(&env_fn(&env), true, None, dir.path(), "s", 0);
        assert_eq!(
            tracer.trace_path,
            Some(target),
            "`:277` uses the value as the path"
        );
    }

    #[test]
    fn armed_handle_queues_and_then_actually_exports() {
        // Requirement: enabled gate => an event queued and then exported. In
        // this fork no *production* configuration reaches that state — see
        // export_gate_never_opens_in_this_fork — so the armed handle is built
        // by the test-only constructor, which keeps the queue/flush machinery
        // honest about what it would do rather than leaving it unexercised.
        let transport = arc_transport(RecordingTransport::new());
        let mut telemetry = InstalledTelemetry::armed_for_tests(Some(transport.clone()));
        assert_eq!(telemetry.gate(), Ok(()));
        assert_eq!(telemetry.inert_reason(), None);

        assert!(telemetry.queue(batch()));
        assert!(telemetry.queue(batch()));
        assert_eq!(telemetry.pending_len(), 2, "queued, not sent yet");
        assert_eq!(transport.batch_count(), 0);

        let report = telemetry.flush();
        assert_eq!(report.attempted, 2);
        assert_eq!(report.dropped, 0);
        assert_eq!(report.reason, None);
        assert_eq!(transport.batch_count(), 2);
        assert_eq!(telemetry.pending_len(), 0, "the queue drained in order");
        assert_eq!(transport.batches()[0].signal, TelemetrySignal::Logs);
        assert_eq!(telemetry.refused_count(), 0);
    }

    #[test]
    fn pending_batches_are_bounded_and_evictions_are_counted() {
        let mut pending = PendingExport::default();
        for _ in 0..(MAX_PENDING_TELEMETRY_BATCHES + 2) {
            pending.push(batch());
        }
        assert_eq!(pending.len(), MAX_PENDING_TELEMETRY_BATCHES);
        assert_eq!(pending.dropped_count(), 2);
        assert_eq!(
            pending.drain().len(),
            MAX_PENDING_TELEMETRY_BATCHES,
            "the surviving batches drain in order"
        );
    }

    #[test]
    fn armed_handle_without_a_transport_counts_the_loss_instead_of_panicking() {
        let mut telemetry = InstalledTelemetry::armed_for_tests(None);
        // Gate open, no transport: queue refuses (there is nowhere to send),
        // and the refusal is counted rather than dropped silently.
        assert!(!telemetry.queue(batch()));
        assert_eq!(telemetry.refused_count(), 1);
        let report = telemetry.flush();
        assert_eq!(report.attempted, 0);
        assert_eq!(
            report.reason, None,
            "the gate is open; the gap is the transport"
        );
    }

    #[test]
    fn flush_on_exit_writes_the_final_trace_and_ends_open_spans() {
        // Requirement: pending events are not silently dropped at exit. The
        // local half is the one that can genuinely deliver: an open span must
        // appear force-ended with `incomplete: true`
        // (perfettoTracing.ts:965-983, called by the final write at :1042-1071).
        let dir = tempfile::tempdir().unwrap();
        let mut tracer = enabled_tracer(dir.path());
        let info = agent();
        let span_id = tracer.start_tool_span("Read", None, &info, 0);
        assert!(tracer.pending_spans.contains_key(&span_id));

        let transport = arc_transport(RecordingTransport::new());
        let mut telemetry = InstalledTelemetry::armed_for_tests(Some(transport.clone()));
        assert!(telemetry.queue(batch()));

        let report = telemetry.flush_on_exit(&mut tracer, 50);
        assert_eq!(report.export.attempted, 1, "the pending batch went out");
        assert_eq!(report.export.dropped, 0);
        assert_eq!(transport.batch_count(), 1);
        assert!(report.perfetto_written);
        assert_eq!(report.perfetto_error, None);
        assert!(tracer.trace_written);

        let text = std::fs::read_to_string(dir.path().join("trace.json")).unwrap();
        assert!(
            text.contains("incomplete"),
            "close_open_spans ran, so the file is a complete document"
        );
        assert!(!tracer.pending_spans.contains_key(&span_id));

        // Idempotent: a second exit does not rewrite the trace, and the queue
        // is empty so nothing is sent twice.
        let again = telemetry.flush_on_exit(&mut tracer, 60);
        assert!(!again.perfetto_written);
        assert_eq!(again.export.attempted, 0);
        assert_eq!(transport.batch_count(), 1);
    }

    #[test]
    fn flush_on_exit_reports_a_refused_trace_write_without_failing() {
        // A lost trace must not turn into a failed exit. Directing the write at
        // a path that cannot be created (a file used as a directory) is the
        // failure the legacy exit handler swallows.
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let mut tracer = PerfettoTracer::new(0);
        tracer.enabled = true;
        tracer.session_id = "s".into();
        tracer.trace_path = Some(blocker.join("nested").join("trace.json"));

        let mut telemetry = InstalledTelemetry::armed_for_tests(None);
        let report = telemetry.flush_on_exit(&mut tracer, 10);
        assert!(!report.perfetto_written);
        assert!(
            report.perfetto_error.is_some(),
            "the failure is surfaced: {:?}",
            report.perfetto_error
        );
        assert!(
            !tracer.trace_written,
            "a failed write leaves the flag false (`:1042-1071`)"
        );
        assert_eq!(report.export.attempted, 0);
        assert_eq!(report.refused, 0);
    }

    #[test]
    fn a_closed_gate_at_exit_still_writes_the_local_trace() {
        // The two layers are independent, and the exit path must not let the
        // shut OTLP gate suppress the local one — that is exactly the
        // "gated on its own env var" property of the legacy code.
        let dir = tempfile::tempdir().unwrap();
        let env = Env::new().with("CLAUDE_CODE_PERFETTO_TRACE", "1");
        let Installation {
            mut telemetry,
            mut tracer,
            ..
        } = install(&env_fn(&env), true, None, dir.path(), "sess", 0);
        assert!(!telemetry.queue(batch()));

        let report = telemetry.flush_on_exit(&mut tracer, 5);
        assert_eq!(report.export.attempted, 0);
        assert_eq!(
            report.export.reason,
            Some(InertReason::LegacyEmitterIsGutted)
        );
        assert_eq!(
            report.refused, 1,
            "the dropped batch is reported, not hidden"
        );
        assert!(
            report.perfetto_written,
            "local capture survives a closed gate"
        );
        assert!(default_trace_path(dir.path(), "sess").exists());
    }

    #[test]
    fn install_is_the_only_route_a_call_site_needs_for_the_reasons() {
        // Each InertReason variant that a call site can observe, observed
        // through the seam rather than by calling the gate directly — the
        // point of an install function is that the caller does not re-derive
        // the layering.
        let dir = tempfile::tempdir().unwrap();
        let gate_of = |env: &Env| {
            install(&env_fn(env), false, None, dir.path(), "s", 0)
                .telemetry
                .inert_reason()
        };
        assert_eq!(
            gate_of(&Env::new()),
            Some(InertReason::LegacyEmitterIsGutted),
            "the constant layer wins over everything else"
        );
        // The other two reasons are evaluated under the constant, so they are
        // reachable only through the split-out layer; pin that they still
        // agree with install's own ordering.
        assert_eq!(
            privacy_and_exporter_gate(&env_fn(&Env::new().with("DISABLE_TELEMETRY", "1"))),
            Err(InertReason::PrivacyLevelOptOut)
        );
        assert_eq!(
            privacy_and_exporter_gate(&env_fn(&Env::new().with("OTEL_TRACES_EXPORTER", "none"))),
            Err(InertReason::NoExporterConfigured)
        );
    }

    #[test]
    fn drain_pending_is_shared_so_the_two_entries_cannot_diverge() {
        // export_pending and InstalledTelemetry::flush both go through
        // drain_pending. The invariant that matters is not "same report" (the
        // two handles can hold different gate decisions) but "never partially
        // sent, never re-queued": a drain empties the queue whatever the gate
        // says, so a closed path cannot accumulate a backlog.
        let env = Env::new().with("OTEL_TRACES_EXPORTER", "otlp");

        let closed_transport = arc_transport(RecordingTransport::new());
        let mut pending = PendingExport::default();
        pending.push(batch());
        pending.push(batch());
        let direct = export_pending(&mut pending, closed_transport.as_ref(), &env_fn(&env));
        assert!(matches!(
            direct,
            ExportReport {
                attempted: 0,
                dropped: 2,
                reason: Some(InertReason::LegacyEmitterIsGutted)
            }
        ));
        assert!(pending.is_empty(), "a refused drain does not re-queue");
        assert_eq!(closed_transport.batch_count(), 0);

        let open_transport = arc_transport(RecordingTransport::new());
        let mut handle = InstalledTelemetry::armed_for_tests(Some(open_transport.clone()));
        assert!(handle.queue(batch()));
        assert!(handle.queue(batch()));
        let through_install = handle.flush();
        assert_eq!(through_install.attempted, 2, "open gate + transport = sent");
        assert_eq!(through_install.dropped, 0);
        assert_eq!(handle.pending_len(), 0, "and the queue is empty either way");
        assert_eq!(open_transport.batch_count(), 2);
    }

    #[test]
    fn js_round_sends_halves_up_not_away_from_zero() {
        // Math.round(-0.5) === 0 and Math.round(-1.5) === -1 (both measured);
        // f64::round would give -1 and -2.
        assert_eq!(round2(0.005), 0.01);
        assert_eq!(js_round(0.5), 1.0);
        assert_eq!(js_round(-0.5), 0.0);
        assert_eq!(js_round(-1.5), -1.0);
        assert_eq!(js_round(2.4), 2.0);
        assert_eq!(js_round(-2.6), -3.0);
    }

    #[test]
    fn js_number_matches_json_stringify_on_floats() {
        // Measured: JSON.stringify({a:1.5,b:0.001,c:0/1000}) ===
        // {"a":1.5,"b":0.001,"c":0} - serde_json would write 0.0 and 1.0.
        assert_eq!(js_number(0.0), serde_json::json!(0));
        assert_eq!(js_number(1.5), serde_json::json!(1.5));
        assert_eq!(js_number(0.001), serde_json::json!(0.001));
        assert_eq!(js_number(2.0), serde_json::json!(2));
        let mut args = Args::new();
        args.insert("c", js_number(0.0));
        assert_eq!(args.render(), r#"{"c":0}"#);
    }
}
