
//! Analytics service — event metadata types, sink routing and gating.
//!
//! Port of the dependency-free parts of `src/services/analytics/`:
//! `index.ts` (event shape + queue), `config.ts` (global gating),
//! `sink.ts` (routing), `sinkKillswitch.ts`, and the pure half of
//! `datadog.ts` (record building). The network transports stay separate:
//! `metadata.ts`, `growthbook.ts` and `firstPartyEventLoggingExporter.ts`
//! are not in this file, and the dispatch entry points here take the
//! remote-config values as arguments rather than reaching for them.
//!
//! ## Verification limit, stated plainly
//!
//! In this restored source tree `src/services/analytics/index.ts` has its
//! dispatch **gutted**: `logEvent` and `logEventAsync` bodies are literally
//! `void eventName; void metadata; return`, and `attachAnalyticsSink` opens
//! with `void newSink; return`. `sink.ts::initializeAnalyticsSink()` attaches
//! two no-op closures. So the *live* legacy behaviour of this subsystem is
//! "analytics do nothing", and a faithful port of the entry points would be a
//! port of dead code.
//!
//! What is ported here is the **constructed-but-unattached** routing logic —
//! the bodies below the early returns — because that is the behaviour the
//! original product has and the only thing worth parity. The dead-code state
//! of the fork is recorded rather than reproduced; see
//! [`legacy_dispatch_is_gutted`] for the assertions that pin it.
//!
//! ## Parity decision (lane 15): INERT BY PARITY — do not wire this up
//!
//! Resolved deliberately, not left unwired by omission. A bun probe of the
//! real modules (`.tmp-analytics-probe/probe.ts`, `probe2.ts`, run against
//! `src/services/analytics/`) drove `attachAnalyticsSink` + `logEvent` +
//! `logEventAsync` through both a probe-supplied recording sink and the
//! fork's own `initializeAnalyticsSink()`, with `DISABLE_TELEMETRY`,
//! `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` and `NODE_ENV` unset, spying on
//! `fetch`, `http.request` and `https.request`:
//!
//! ```text
//!   isAnalyticsDisabled_bareEnv:  false
//!   SINK_CALLS_after_probe_attach:      0
//!   SINK_CALLS_after_fork_initializer:  0
//!   LEAF_datadog_netAttempts: 0   LEAF_1p_netAttempts: 0   NET_LOG: []
//! ```
//!
//! Nothing is sent. A second probe that set `NODE_ENV=production` (which
//! `trackDatadogEvent` requires) and called the leaf transports *directly*,
//! bypassing the gutted dispatch, also recorded zero network attempts.
//!
//! The reason differs from telemetry's, and the difference is the whole point
//! of [`dispatch_gate`]'s ordering: `isAnalyticsDisabled()` is **open** in a
//! bare environment, so no environment variable is what stops analytics here.
//! The sever is a code-level unconditional `return` upstream of every gate,
//! which means no setting of `NODE_ENV`, `DISABLE_TELEMETRY` or anything else
//! re-opens it. [`dispatch_gate`] returns `Err` for every input for that
//! reason, and [`InertReason`] distinguishes it from the env-driven layer so
//! a future round cannot mistake the two.
//!
//! Third and independent: this module has **no transport at all** — no
//! `reqwest`/`hyper`/`TcpStream`/URL literal anywhere in its non-test code,
//! which [`network_nothing_in_this_module_reaches_a_network`] pins. Even with
//! the legacy sever removed there is nothing to send through, so "wire up
//! analytics" is not a one-line handoff but a new network dependency.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

// ---------------------------------------------------------------------------
// Metadata shape (index.ts LogEventMetadata)
// ---------------------------------------------------------------------------

/// The metadata a caller may attach to an analytics event.
///
/// Legacy types it as `{ [key: string]: boolean | number | undefined }` —
/// **strings are deliberately excluded** so code snippets and file paths
/// cannot be logged by accident. `Value::Null` stands in for the `undefined`
/// arm: present in the map, but not a real value. The companion brand type
/// `AnalyticsMetadata_I_VERIFIED_THIS_IS_NOT_CODE_OR_FILEPATHS` is a
/// type-level `never` upstream and carries no runtime meaning, so it is not
/// ported — the contract it enforces is documented here instead.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub type LogEventMetadata = Map<String, Value>;

/// Strips the `_PROTO_*` keys a payload carries for the privileged 1P
/// BigQuery columns, so nothing unredacted fans out to general-access
/// storage (`index.ts::stripProtoFields`).
///
/// Legacy returns the *same reference* when there is nothing to strip; the
/// Rust signature takes by value, which makes that identity observable only
/// through `Cow`. Taking and returning an owned `Value` keeps the call sites
/// simple and is behaviourally identical for every caller in `sink.ts`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn strip_proto_fields(metadata: Value) -> Value {
    let Some(obj) = metadata.as_object() else {
        return metadata;
    };
    if !obj.keys().any(|key| key.starts_with("_PROTO_")) {
        return metadata;
    }
    let mut kept = Map::new();
    for (key, value) in obj {
        if !key.starts_with("_PROTO_") {
            kept.insert(key.clone(), value.clone());
        }
    }
    Value::Object(kept)
}

/// Apply the shared log scrubber to an analytics payload. The metadata contract
/// excludes free-form content, but callers can still pass a string by mistake;
/// this is the sink-side backstop that keeps credentials, prompts, file bodies,
/// terminal controls, and home paths out of a queued record.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn redact_analytics_metadata(metadata: &LogEventMetadata) -> LogEventMetadata {
    match crate::error_log::redact_json_for_log(&Value::Object(metadata.clone())) {
        Value::Object(redacted) => redacted,
        _ => LogEventMetadata::new(),
    }
}

// ---------------------------------------------------------------------------
// Environment gates (config.ts + utils/envUtils.ts + utils/privacyLevel.ts)
// ---------------------------------------------------------------------------

/// `isEnvTruthy` from `src/utils/envUtils.ts`.
///
/// Lowercases and trims, then accepts exactly `1` / `true` / `yes` / `on`.
/// The trim is `String.prototype.trim`, which strips Unicode whitespace, so
/// the leading-`ç` test below is not a joke — `trim()` must not eat it.
pub fn is_env_truthy(raw: Option<&str>) -> bool {
    let Some(value) = raw else { return false };
    matches!(
        trimmed_lowercase(value).as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn trimmed_lowercase(value: &str) -> String {
    // JS String::trim removes WhiteSpace + LineTerminator. char::is_whitespace
    // covers the pattern-whitespace set (space, tab, LF, CR, VT, FF, NBSP, BOM,
    // and the Unicode Z category), which is the useful approximation here.
    value.trim_matches(js_whitespace).to_lowercase()
}

fn js_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// The three ordered privacy levels from `src/utils/privacyLevel.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivacyLevel {
    Default,
    NoTelemetry,
    EssentialTraffic,
}

/// `getPrivacyLevel`. The env vars are checked for **presence**, not truth —
/// `isEnvTruthy` is not applied. That makes `DISABLE_TELEMETRY=0` disable
/// telemetry, because `"0"` is a non-empty string in JS. Parity requires
/// keeping that quirk, so `Some("")` is the only unset-like value.
pub fn get_privacy_level(env: &dyn Fn(&str) -> Option<String>) -> PrivacyLevel {
    if present(env(ESSENTIAL_TRAFFIC_ENV_VAR)) {
        PrivacyLevel::EssentialTraffic
    } else if present(env("DISABLE_TELEMETRY")) {
        PrivacyLevel::NoTelemetry
    } else {
        PrivacyLevel::Default
    }
}

fn present(value: Option<String>) -> bool {
    matches!(value.as_deref(), Some(s) if !s.is_empty())
}

/// `isTelemetryDisabled` — true at *both* restricted levels.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_telemetry_disabled(env: &dyn Fn(&str) -> Option<String>) -> bool {
    get_privacy_level(env) != PrivacyLevel::Default
}

/// `isAnalyticsDisabled` from `config.ts`: test env, any third-party cloud
/// provider, or a telemetry opt-out.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_analytics_disabled(env: &dyn Fn(&str) -> Option<String>) -> bool {
    if env("NODE_ENV").as_deref() == Some("test") {
        return true;
    }
    for var in [
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ] {
        if is_env_truthy(env(var).as_deref()) {
            return true;
        }
    }
    is_telemetry_disabled(env)
}

/// `isFeedbackSurveyDisabled` from `config.ts`.
///
/// Deliberately **not** the same predicate as [`is_analytics_disabled`]: the
/// survey is a local prompt with no transcript data, so Bedrock/Vertex/Foundry
/// do not suppress it. Conflating the two was the tempting simplification.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_feedback_survey_disabled(env: &dyn Fn(&str) -> Option<String>) -> bool {
    env("NODE_ENV").as_deref() == Some("test") || is_telemetry_disabled(env)
}

/// The env var whose presence restricts traffic, spelled once so
/// [`is_essential_traffic_only`] and [`get_essential_traffic_only_reason`]
/// cannot drift apart (`privacyLevel.ts:21` and `:51` read the same name).
pub const ESSENTIAL_TRAFFIC_ENV_VAR: &str = "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC";

/// `isEssentialTrafficOnly` (`privacyLevel.ts:34-36`).
///
/// This is NOT part of the gutted analytics dispatch. Legacy calls it from
/// fifteen live sites — `src/services/api/grove.ts:55` and `:235`,
/// `src/utils/releaseNotes.ts:89`, `src/utils/model/modelCapabilities.ts:87`,
/// `src/services/policyLimits/index.ts:514`, `src/services/claudeAiLimits.ts:222`,
/// `src/utils/fastMode.ts:409`, `src/components/Feedback.tsx:523`,
/// `src/commands/feedback/index.ts:19`, `src/services/api/bootstrap.ts:43`,
/// `src/services/api/metricsOptOut.ts:57`, `src/services/api/referral.ts:276`,
/// `src/services/api/overageCreditGrant.ts:78`, `src/bridge/trustedDevice.ts:135`,
/// `src/utils/log.ts:174` — to suppress *nonessential outbound requests*, which
/// is a different product promise from "analytics are off". A caller that only
/// consults [`is_analytics_disabled`] keeps fetching release notes under
/// `DISABLE_TELEMETRY=1`.
///
/// Presence, not truth: `privacyLevel.ts:21` is a bare `if (process.env.X)`, so
/// `"0"` and `"false"` restrict traffic. That is why this does not go through
/// [`is_env_truthy`], and why `Some("")` — falsy in JS — is the only unset-like
/// value. Same rule as [`get_privacy_level`], whose arm order it inherits.
pub fn is_essential_traffic_only(env: &dyn Fn(&str) -> Option<String>) -> bool {
    get_privacy_level(env) == PrivacyLevel::EssentialTraffic
}

/// `getEssentialTrafficOnlyReason` (`privacyLevel.ts:50-55`).
///
/// The user-facing "unset X to re-enable" string. Note what legacy does NOT
/// report: `DISABLE_TELEMETRY` restricts telemetry but is not an
/// essential-traffic cause, so with only that var set this returns `None`
/// while [`is_analytics_disabled`] is true. Telling a user to unset
/// `DISABLE_TELEMETRY` to re-enable release notes would be a lie, hence the
/// asymmetry is pinned by a test rather than "tidied" into symmetry.
pub fn get_essential_traffic_only_reason(
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<&'static str> {
    if present(env(ESSENTIAL_TRAFFIC_ENV_VAR)) {
        Some(ESSENTIAL_TRAFFIC_ENV_VAR)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// MCP tool-detail metadata (metadata.ts)
// ---------------------------------------------------------------------------

/// `local-agent` — the Cowork/agent entrypoint (`metadata.ts:106`). It has no
/// ZDR concept, so every MCP name is loggable there.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const LOCAL_AGENT_ENTRYPOINT: &str = "local-agent";

/// `claudeai-proxy` (`metadata.ts:109`): claude.ai-proxied connectors are
/// official by construction because they come from claude.ai's own server list.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const CLAUDEAI_PROXY_MCP_SERVER_TYPE: &str = "claudeai-proxy";

/// The process globals the two MCP-detail predicates read, injected as one
/// value so the sink and its tests do not touch process globals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ToolDetailsGate<'a> {
    /// `process.env.CLAUDE_CODE_ENTRYPOINT`.
    pub entrypoint: Option<&'a str>,
    /// `getMcpServerType(connection)` — the tool's server transport type.
    pub mcp_server_type: Option<&'a str>,
    /// `getLoggingSafeMcpBaseUrl(config)`: **already normalized** (query string
    /// and one trailing slash removed). That is the contract
    /// [`crate::mcp_registry::is_official_mcp_url`] documents; passing a raw
    /// URL fails closed, exactly as legacy's `Set.has` does.
    pub mcp_server_base_url: Option<&'a str>,
    /// `feature('CHICAGO_MCP')`. The Rust CLI has no bun feature bundle, but
    /// injecting the flag keeps both reserved-set states testable.
    pub chicago_mcp_feature: bool,
}

impl<'a> Default for ToolDetailsGate<'a> {
    fn default() -> Self {
        Self {
            entrypoint: None,
            mcp_server_type: None,
            mcp_server_base_url: None,
            chicago_mcp_feature: chicago_mcp_feature_enabled(),
        }
    }
}

/// `feature('CHICAGO_MCP')` for this build. One named source for the
/// production value, so the reserved set below cannot disagree with the rest
/// of the computer-use surface.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn chicago_mcp_feature_enabled() -> bool {
    crate::skills::build_feature_enabled("CHICAGO_MCP")
}

/// `BUILTIN_MCP_SERVER_NAMES` contents for a `CHICAGO_MCP` build
/// (`metadata.ts:129-137`). These are first-party servers whose names are
/// fixed reserved strings, so logging them is not PII.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const CHICAGO_MCP_BUILTIN_SERVER_NAMES: &[&str] =
    &[crate::computer_use::common::COMPUTER_USE_MCP_SERVER_NAME];

/// `BUILTIN_MCP_SERVER_NAMES` as the build sees it.
///
/// Legacy gates the whole set on `feature('CHICAGO_MCP')` because the
/// `computer-use` name reservation (`main.tsx:1483`, `config.ts:641`) is
/// itself gated: without the feature a user can configure a `computer-use`
/// server of their own, and its name must stay sanitized.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn builtin_mcp_server_names(chicago_mcp_feature: bool) -> &'static [&'static str] {
    if chicago_mcp_feature {
        CHICAGO_MCP_BUILTIN_SERVER_NAMES
    } else {
        &[]
    }
}

/// `BUILTIN_MCP_SERVER_NAMES.has(serverName)`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_builtin_mcp_server_name(server_name: &str, chicago_mcp_feature: bool) -> bool {
    builtin_mcp_server_names(chicago_mcp_feature).contains(&server_name)
}

/// `extractMcpToolDetails`' return shape (`metadata.ts:176-206`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct McpToolDetails {
    /// `parts[1]` — the server segment.
    pub server_name: String,
    /// `parts.slice(2).join('__')` — a tool name may itself contain `__`.
    pub tool_name: String,
}

/// `extractMcpToolDetails` (`metadata.ts:176-206`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn extract_mcp_tool_details(tool_name: &str) -> Option<McpToolDetails> {
    if !tool_name.starts_with("mcp__") {
        return None;
    }
    let mut parts = tool_name.split("__");
    parts.next(); // the literal "mcp" prefix
    let server_name = parts.next()?;
    // `split` keeps trailing empty segments, just like JS `String.split`.
    let tool_name = parts.collect::<Vec<_>>().join("__");
    if server_name.is_empty() || tool_name.is_empty() {
        return None;
    }
    Some(McpToolDetails {
        server_name: server_name.to_owned(),
        tool_name,
    })
}

/// `isAnalyticsToolDetailsLoggingEnabled` (`metadata.ts:102-115`).
///
/// Arms are checked in legacy order: entrypoint, then proxy transport type,
/// then the official-URL registry. The registry lookup is fail-closed by
/// [`crate::mcp_registry::is_official_mcp_url`]; an empty base URL never
/// reaches it, matching JS's falsy `mcpServerBaseUrl &&`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_analytics_tool_details_logging_enabled(gate: &ToolDetailsGate<'_>) -> bool {
    is_analytics_tool_details_logging_enabled_with(gate, crate::mcp_registry::is_official_mcp_url)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_analytics_tool_details_logging_enabled_with(
    gate: &ToolDetailsGate<'_>,
    is_official_url: impl FnOnce(&str) -> bool,
) -> bool {
    if gate.entrypoint == Some(LOCAL_AGENT_ENTRYPOINT) {
        return true;
    }
    if gate.mcp_server_type == Some(CLAUDEAI_PROXY_MCP_SERVER_TYPE) {
        return true;
    }
    if let Some(base_url) = gate.mcp_server_base_url.filter(|url| !url.is_empty()) {
        if is_official_url(base_url) {
            return true;
        }
    }
    false
}

/// `mcpToolDetailsForAnalytics` (`metadata.ts:145-167`): the spreadable
/// `{mcpServerName, mcpToolName}` pair, or `None` where legacy returns `{}`.
///
/// A reserved built-in server name passes without consulting the transport or
/// URL gate; otherwise the gate must open.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn mcp_tool_details_for_analytics(
    tool_name: &str,
    gate: &ToolDetailsGate<'_>,
) -> Option<McpToolDetails> {
    mcp_tool_details_for_analytics_with(tool_name, gate, crate::mcp_registry::is_official_mcp_url)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn mcp_tool_details_for_analytics_with(
    tool_name: &str,
    gate: &ToolDetailsGate<'_>,
    is_official_url: impl FnOnce(&str) -> bool,
) -> Option<McpToolDetails> {
    let details = extract_mcp_tool_details(tool_name)?;
    if !is_builtin_mcp_server_name(&details.server_name, gate.chicago_mcp_feature)
        && !is_analytics_tool_details_logging_enabled_with(gate, is_official_url)
    {
        return None;
    }
    Some(details)
}

/// The MCP half of one `tengu_tool_use_*` event's metadata.
///
/// `runToolUse` computes the server type and the logging-safe base URL once
/// from the session's `mcpClients` (`toolExecution.ts:367-373`), and every tool
/// event spreads both in (`:387-401`, `:515-529`, and the remaining call
/// sites) followed by `mcpToolDetailsForAnalytics(...)`. This is that
/// construction step for the Rust tree: the two ported helpers do the lookup,
/// and the existing gate decides the name pair.
///
/// A matching connection is authoritative. A connected stdio server reports no
/// base URL even if `gate` carries one, because legacy passes the helper's
/// `undefined`; a failed/needs-auth server likewise reports neither. With no
/// matching connection the gate's own values are kept, which is the r146 sink
/// seam for a caller that has no live registry.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn tool_use_mcp_metadata(
    tool_name: &str,
    connections: &[crate::mcp::McpServerConnection<'_>],
    gate: ToolDetailsGate<'_>,
) -> LogEventMetadata {
    tool_use_mcp_metadata_with(
        tool_name,
        connections,
        gate,
        crate::mcp_registry::is_official_mcp_url,
    )
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn tool_use_mcp_metadata_with(
    tool_name: &str,
    connections: &[crate::mcp::McpServerConnection<'_>],
    gate: ToolDetailsGate<'_>,
    is_official_url: impl FnOnce(&str) -> bool,
) -> LogEventMetadata {
    let server_type = crate::mcp::get_mcp_server_type(tool_name, connections);
    let base_url = crate::mcp::get_mcp_server_base_url_from_tool_name(tool_name, connections);
    let matched = crate::mcp::find_mcp_server_connection(tool_name, connections).is_some();
    let effective = ToolDetailsGate {
        mcp_server_type: if matched {
            server_type.map(crate::mcp::McpServerType::as_str)
        } else {
            gate.mcp_server_type
        },
        mcp_server_base_url: if matched {
            base_url.as_deref()
        } else {
            gate.mcp_server_base_url
        },
        ..gate
    };

    let mut metadata = LogEventMetadata::new();
    if let Some(server_type) = effective.mcp_server_type {
        metadata.insert(
            "mcpServerType".into(),
            Value::String(server_type.to_owned()),
        );
    }
    if let Some(base_url) = effective.mcp_server_base_url.filter(|url| !url.is_empty()) {
        metadata.insert(
            "mcpServerBaseUrl".into(),
            Value::String(base_url.to_owned()),
        );
    }
    if let Some(details) =
        mcp_tool_details_for_analytics_with(tool_name, &effective, is_official_url)
    {
        metadata.insert("mcpServerName".into(), Value::String(details.server_name));
        metadata.insert("mcpToolName".into(), Value::String(details.tool_name));
    }
    metadata
}

// ---------------------------------------------------------------------------
// Sampling (firstPartyEventLogger.ts::shouldSampleEvent)
// ---------------------------------------------------------------------------

/// The `tengu_event_sampling_config` shape: event name -> `{ sample_rate }`
/// with the rate in 0..=1. Events absent from the map log at 100%.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub type EventSamplingConfig = Map<String, Value>;

/// Outcome of a sampling decision, mirroring the legacy `number | null | 0`
/// return. The distinction between `NotSampled` and `Unsampled` is load
/// bearing: `sink.ts` drops the event on the former and logs it without a
/// `sample_rate` key on the latter.
#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum SampleDecision {
    /// Returned `0` — rate configured at zero, or the coin flip missed. Drop.
    NotSampled,
    /// Returned `null` — no config, invalid config, or rate `>= 1`. Log with
    /// no `sample_rate` added to the metadata.
    Unsampled,
    /// Returned a positive rate. Log, and add `sample_rate`.
    Sampled(f64),
}

/// `shouldSampleEvent`, with the randomness injected.
///
/// `roll` is the stand-in for `Math.random()`. Passing it in rather than
/// calling a global RNG is what makes the probabilistic arm testable without
/// flakiness, and it keeps this module free of a `rand` dependency.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn should_sample_event(
    event_name: &str,
    config: &EventSamplingConfig,
    roll: impl FnOnce() -> f64,
) -> SampleDecision {
    let Some(entry) = config.get(event_name).and_then(Value::as_object) else {
        // "If no config for this event, log at 100% rate (no sampling)."
        return SampleDecision::Unsampled;
    };
    let Some(sample_rate) = entry.get("sample_rate").and_then(Value::as_f64) else {
        // Legacy guards `typeof sampleRate !== 'number'`. Note that a JSON
        // string "0.5" is *not* a number and so falls off the sampling path
        // entirely rather than being coerced.
        return SampleDecision::Unsampled;
    };
    if !(0.0..=1.0).contains(&sample_rate) || sample_rate.is_nan() {
        return SampleDecision::Unsampled;
    }
    if sample_rate >= 1.0 {
        // "Log everything — no need to add metadata."
        return SampleDecision::Unsampled;
    }
    if sample_rate <= 0.0 {
        return SampleDecision::NotSampled;
    }
    if roll() < sample_rate {
        SampleDecision::Sampled(sample_rate)
    } else {
        SampleDecision::NotSampled
    }
}

// ---------------------------------------------------------------------------
// Sink killswitch (sinkKillswitch.ts)
// ---------------------------------------------------------------------------

/// The two sinks that can be killed independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum SinkName {
    Datadog,
    FirstParty,
}

impl SinkName {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            SinkName::Datadog => "datadog",
            SinkName::FirstParty => "firstParty",
        }
    }
}

/// The GrowthBook config name behind the per-sink killswitch. Mangled
/// ("frond boric") upstream on purpose; the string is the wire key.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SINK_KILLSWITCH_CONFIG_NAME: &str = "tengu_frond_boric";

/// `isSinkKilled`. Takes the cached config value as an argument because
/// resolving it means calling GrowthBook, and `growthbook.ts::isGrowthBookEnabled`
/// calls back into `is1PEventLoggingEnabled` — looking the config up from
/// inside the sink-enabled checks would recurse. Legacy documents the same
/// constraint and calls this only at per-event dispatch sites.
///
/// The `=== true` comparison is exact: legacy notes that the GrowthBook
/// accessor guards on `!== undefined`, so a cached JSON `null` reaches here
/// rather than falling back to `{}`. `null` is not `true`, so the sink stays
/// alive — fail-open, as specified.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_sink_killed(sink: SinkName, cached_config: Option<&Value>) -> bool {
    cached_config
        .and_then(Value::as_object)
        .and_then(|config| config.get(sink.as_str()))
        .and_then(Value::as_bool)
        == Some(true)
}

// ---------------------------------------------------------------------------
// Datadog record building (datadog.ts, the pure half)
// ---------------------------------------------------------------------------

/// The `tengu_log_datadog_events` GrowthBook gate name.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DATADOG_GATE_NAME: &str = "tengu_log_datadog_events";

/// `DATADOG_ALLOWED_EVENTS` — the allow-list that keeps arbitrary event names
/// off the Datadog bill. Anything outside this set is dropped before it ever
/// reaches the batch.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DATADOG_ALLOWED_EVENTS: &[&str] = &[
    "chrome_bridge_connection_succeeded",
    "chrome_bridge_connection_failed",
    "chrome_bridge_disconnected",
    "chrome_bridge_tool_call_completed",
    "chrome_bridge_tool_call_error",
    "chrome_bridge_tool_call_started",
    "chrome_bridge_tool_call_timeout",
    "tengu_api_error",
    "tengu_api_success",
    "tengu_brief_mode_enabled",
    "tengu_brief_mode_toggled",
    "tengu_brief_send",
    "tengu_cancel",
    "tengu_compact_failed",
    "tengu_exit",
    "tengu_flicker",
    "tengu_init",
    "tengu_model_fallback_triggered",
    "tengu_oauth_error",
    "tengu_oauth_success",
    "tengu_oauth_token_refresh_failure",
    "tengu_oauth_token_refresh_success",
    "tengu_oauth_token_refresh_lock_acquiring",
    "tengu_oauth_token_refresh_lock_acquired",
    "tengu_oauth_token_refresh_starting",
    "tengu_oauth_token_refresh_completed",
    "tengu_oauth_token_refresh_lock_releasing",
    "tengu_oauth_token_refresh_lock_released",
    "tengu_query_error",
    "tengu_session_file_read",
    "tengu_started",
    "tengu_tool_use_error",
    "tengu_tool_use_granted_in_prompt_permanent",
    "tengu_tool_use_granted_in_prompt_temporary",
    "tengu_tool_use_rejected_in_prompt",
    "tengu_tool_use_success",
    "tengu_uncaught_exception",
    "tengu_unhandled_rejection",
    "tengu_voice_recording_started",
    "tengu_voice_toggled",
    "tengu_team_mem_sync_pull",
    "tengu_team_mem_sync_push",
    "tengu_team_mem_sync_started",
    "tengu_team_mem_entries_capped",
];

/// `DATADOG_ALLOWED_EVENTS.has` — an exact, case-sensitive membership test.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn datadog_event_allowed(event_name: &str) -> bool {
    DATADOG_ALLOWED_EVENTS.contains(&event_name)
}

/// `TAG_FIELDS` — the fields promoted into `ddtags` for dashboard filtering.
/// The order is the wire order: `ddtags` is a comma-joined string, and a
/// reordered list changes the bytes Datadog indexes.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TAG_FIELDS: &[&str] = &[
    "arch",
    "clientType",
    "errorType",
    "http_status_range",
    "http_status",
    "kairosActive",
    "model",
    "platform",
    "provider",
    "skillMode",
    "subscriptionType",
    "toolName",
    "userBucket",
    "userType",
    "version",
    "versionBase",
];

/// `camelToSnakeCase`: insert `_` before every ASCII uppercase letter and
/// lowercase it. Not a general camel→snake converter — a leading capital
/// yields a leading underscore, and digits are left alone.
pub fn camel_to_snake_case(input: &str) -> String {
    // Equivalent to str.replace(/[A-Z]/g, l => '_' + l.toLowerCase()). Only
    // ASCII A-Z is in the class, so `to_ascii_lowercase` rather than
    // `to_lowercase`: a Turkish locale must not turn "I" into "ı".
    let mut out = String::with_capacity(input.len() + 4);
    for c in input.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The `^(\d+\.\d+\.\d+-dev\.\d{8})\.t\d+\.sha[a-f0-9]+$` dev-version
/// truncation, as a `LazyLock` because `regex` is already a workspace dep and
/// hand-rolling the matcher would be a second implementation to keep honest.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
static DEV_VERSION_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"^(\d+\.\d+\.\d+-dev\.\d{8})\.t\d+\.sha[a-f0-9]+$")
        .expect("dev version regex is valid")
});

/// Truncate a dev build version to base + date, dropping the timestamp and
/// sha segments so one nightly does not fan out into a new series per build.
///
/// Legacy uses `.replace(re, "$1")`, which only rewrites a **full** match —
/// the pattern is anchored, so a version that differs anywhere falls through
/// untouched. `2.0.53-dev.20251124.t173302.sha526cc6a` becomes
/// `2.0.53-dev.20251124`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn truncate_dev_version(version: &str) -> String {
    DEV_VERSION_RE.replace(version, "${1}").into_owned()
}

/// `getFlushIntervalMs`: `parseInt(env || '', 10) || DEFAULT`.
///
/// The `||` chain is what makes this worth its own function. `parseInt`
/// accepts a leading sign and stops at the first non-digit, so `"2000ms"`
/// yields `2000`; a parse failure or a literal `0` then falls through to the
/// default, which means **the interval cannot be configured to zero**.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_flush_interval_ms(raw: Option<&str>) -> u64 {
    match parse_int_prefix(raw.unwrap_or("")) {
        // A literal 0 parses fine but is falsy, so the `||` chain treats it
        // as unset. The interval cannot be configured to zero.
        Some(v) if v != 0 => v,
        _ => DEFAULT_FLUSH_INTERVAL_MS,
    }
}

/// The `DEFAULT_FLUSH_INTERVAL_MS` from `datadog.ts`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEFAULT_FLUSH_INTERVAL_MS: u64 = 15000;

/// Batch size that forces an immediate flush (`MAX_BATCH_SIZE`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_BATCH_SIZE: usize = 100;

/// `getTimeoutMs`-style JS `parseInt(str, 10)` over a prefix of ASCII digits
/// with an optional sign, skipping leading whitespace. Returns `None` where
/// JS returns `NaN`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn parse_int_prefix(input: &str) -> Option<u64> {
    let trimmed = input.trim_start_matches(js_whitespace);
    let (sign, digits) = match trimmed.as_bytes().first() {
        Some(b'+') => (1i64, &trimmed[1..]),
        Some(b'-') => (-1i64, &trimmed[1..]),
        _ => (1i64, trimmed),
    };
    let consumed: String = digits.chars().take_while(|c| c.is_ascii_digit()).collect();
    if consumed.is_empty() {
        return None;
    }
    let magnitude: u64 = consumed.parse().ok()?;
    if sign < 0 {
        // JS would produce a negative number; the caller's `|| default`
        // treats a negative as truthy and keeps it. A u64 cannot hold it, and
        // no sane flush interval is negative, so surface it as the parse
        // failing rather than silently wrapping.
        return None;
    }
    Some(magnitude)
}

/// `NUM_USER_BUCKETS`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const NUM_USER_BUCKETS: u64 = 30;

/// `getUserBucket`: `parseInt(sha256(userId).hex.slice(0, 8), 16) % 30`.
///
/// Buckets let alerting count *users* impacted rather than *events* emitted,
/// since a few retrying clients can dominate an event count. Hashing keeps
/// the raw user id out of the analytics backend.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn user_bucket(user_id: &str) -> u64 {
    let digest = Sha256::digest(user_id.as_bytes());
    let prefix = u32::from_be_bytes(digest[..4].try_into().expect("sha256 yields >= 4 bytes"));
    u64::from(prefix) % NUM_USER_BUCKETS
}

/// A single serialised Datadog log record.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct DatadogLog {
    pub ddsource: String,
    pub ddtags: String,
    pub message: String,
    pub service: String,
    pub hostname: String,
    /// `env` comes from `USER_TYPE`; legacy emits the key even when the var is
    /// unset (JS `undefined` survives the spread but not `JSON.stringify` —
    /// see [`to_json`]).
    pub env: Option<String>,
    /// Flattened searchable attributes, already snake-cased.
    pub attributes: Map<String, Value>,
}

impl DatadogLog {
    /// Serialise the way `axios` would: `JSON.stringify` drops `undefined`
    /// valued keys, so an unset `env` disappears rather than becoming `null`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("ddsource".into(), Value::String(self.ddsource.clone()));
        out.insert("ddtags".into(), Value::String(self.ddtags.clone()));
        out.insert("message".into(), Value::String(self.message.clone()));
        out.insert("service".into(), Value::String(self.service.clone()));
        out.insert("hostname".into(), Value::String(self.hostname.clone()));
        if let Some(env) = &self.env {
            out.insert("env".into(), Value::String(env.clone()));
        }
        for (key, value) in &self.attributes {
            out.insert(key.clone(), value.clone());
        }
        Value::Object(out)
    }
}

/// What varies per call site that this module must not reach for itself.
///
/// Legacy reads all of this from process globals (`getAPIProvider()`,
/// `process.env`, `getUserBucket()`'s memoized config). Injecting it is what
/// lets the record builder be tested with no config file, no credentials and
/// no network.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct DatadogContext<'a> {
    /// `getAPIProvider()`. Datadog only ever receives first-party events.
    pub api_provider: &'a str,
    /// `process.env.NODE_ENV`.
    pub node_env: Option<&'a str>,
    /// `process.env.USER_TYPE` — also the `env` tag on every record.
    pub user_type: Option<&'a str>,
    /// `getUserBucket()`, precomputed (it is memoized upstream).
    pub user_bucket: u64,
    /// `getCanonicalName(normalizeModelStringForAPI(model))` for the model
    /// short-name; `None` when the model is unknown to the caller.
    pub model_canonical: Option<&'a str>,
    /// Whether that canonical name appears in `MODEL_COSTS`.
    pub model_is_known: bool,
    /// MCP server metadata for the tool whose event this is. Legacy reads it
    /// from the tool's own server connection at each `toolExecution.ts` call
    /// site; the sink has no connection, so the caller supplies it. The
    /// default carries this build's `CHICAGO_MCP` value and no server.
    pub mcp_tool_details: ToolDetailsGate<'a>,
    /// The session's live MCP connections, for the two tool-name helpers that
    /// derive `mcpServerType` / `mcpServerBaseUrl`
    /// (`toolExecution.ts:367-373`). A matching connection overrides the
    /// corresponding gate field; an empty slice is "no live registry at this
    /// construction site", which leaves the caller-supplied gate in charge.
    pub mcp_connections: &'a [crate::mcp::McpServerConnection<'a>],
}

/// Outcome of building a record, so the caller can tell *why* nothing was
/// queued. Legacy returns `void` and the reason is invisible; distinguishing
/// them here costs nothing and makes the drop paths testable.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TrackOutcome {
    /// `NODE_ENV !== 'production'` — the very first guard, before anything
    /// else is even consulted.
    NotProduction,
    /// Third-party provider (Bedrock / Vertex / Foundry).
    ThirdPartyProvider,
    /// `initializeDatadog()` reported not-initialized.
    NotInitialized,
    /// Event name is outside `DATADOG_ALLOWED_EVENTS`.
    EventNotAllowed,
    /// A record was produced and should join the batch.
    Queued(DatadogLog),
}

/// `trackDatadogEvent`'s guard chain and record construction, minus the HTTP.
///
/// `initialized` is the `datadogInitialized` flag; legacy would lazily await
/// `initializeDatadog()` when it is `None`, which is a network-side-effect
/// decision the caller owns.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_datadog_record(
    event_name: &str,
    properties: &LogEventMetadata,
    metadata: &LogEventMetadata,
    ctx: &DatadogContext<'_>,
    initialized: bool,
) -> TrackOutcome {
    // 1. `process.env.NODE_ENV !== 'production'`. Note this is an exact
    //    string compare, not isEnvTruthy, so NODE_ENV=Production is *not*
    //    production and gets dropped.
    if ctx.node_env != Some("production") {
        return TrackOutcome::NotProduction;
    }
    // 2. Never ship events for 3P providers.
    if ctx.api_provider != "firstParty" {
        return TrackOutcome::ThirdPartyProvider;
    }
    // 3. Cached init result.
    if !initialized {
        return TrackOutcome::NotInitialized;
    }
    // 4. Allow-list.
    if !datadog_event_allowed(event_name) {
        return TrackOutcome::EventNotAllowed;
    }

    // Build `allData` = { ...restMetadata, ...envContext, ...properties,
    // userBucket }. `metadata` and `env_context` are already flattened by the
    // caller (legacy destructures `envContext` out of `getEventMetadata()`),
    // so the three maps merge in that precedence order.
    let mut all_data = Map::new();
    for source in [metadata, properties] {
        for (key, value) in source {
            if value.is_null() {
                // Legacy spreads keep `undefined`-valued keys as *present*
                // properties, but every later guard tests `!== undefined`,
                // so retaining them here would change tag membership.
                all_data.remove(key);
                continue;
            }
            all_data.insert(key.clone(), value.clone());
        }
    }
    all_data = redact_analytics_metadata(&all_data);
    all_data.insert("userBucket".into(), Value::Number(ctx.user_bucket.into()));

    // Normalize MCP tool names to "mcp" — a per-server name would blow up
    // cardinality.
    if let Some(tool_name) = all_data.get("toolName").and_then(Value::as_str) {
        if tool_name.starts_with("mcp__") {
            // `mcpToolDetailsForAnalytics` (`metadata.ts:145-167`) plus the
            // `mcpServerType` / `mcpServerBaseUrl` spread from `runToolUse`
            // (`toolExecution.ts:367-401`). Legacy computes the pair at each
            // tool-execution call site; this sink is the Rust construction
            // site, and it is inert by parity (see the module docs), but the
            // values are derived here so the record shape is right whenever a
            // transport is attached.
            let mcp_metadata =
                tool_use_mcp_metadata(tool_name, ctx.mcp_connections, ctx.mcp_tool_details);
            all_data.insert("toolName".into(), Value::String("mcp".into()));
            for (key, value) in mcp_metadata {
                all_data.entry(key).or_insert(value);
            }
        }
    }

    // Normalize model names for cardinality reduction — external users only.
    if ctx.user_type != Some("ant") {
        if all_data.get("model").and_then(Value::as_str).is_some() {
            let mapped = match ctx.model_canonical {
                Some(canonical) if ctx.model_is_known => canonical.to_string(),
                _ => "other".into(),
            };
            all_data.insert("model".into(), Value::String(mapped));
        }
    }

    if let Some(version) = all_data.get("version").and_then(Value::as_str) {
        let truncated = truncate_dev_version(version);
        all_data.insert("version".into(), Value::String(truncated));
    }

    // `status` collides with a Datadog reserved field, so it is renamed and
    // the original removed. The range tag only appears when the first digit
    // is 1-5; a `status` of 0 or 9 yields `http_status` with no range.
    if let Some(status) = all_data.get("status") {
        if !status.is_null() {
            let code = value_to_js_string(status);
            all_data.insert("http_status".into(), Value::String(code.clone()));
            if let Some(first) = code.chars().next() {
                if ('1'..='5').contains(&first) {
                    all_data.insert(
                        "http_status_range".into(),
                        Value::String(format!("{first}xx")),
                    );
                }
            }
        }
        all_data.remove("status");
    }

    // `event:<name>` leads the tag list because `message` is a Datadog
    // reserved field that the search and aggregation APIs cannot query.
    // TAG_FIELDS order is the wire order — ddtags is a comma-joined string.
    let mut tags = vec![format!("event:{event_name}")];
    for field in TAG_FIELDS {
        let Some(value) = all_data.get(*field) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        tags.push(format!(
            "{}:{}",
            camel_to_snake_case(field),
            value_to_js_string(value)
        ));
    }

    // Every field is also emitted as a searchable attribute, snake-cased.
    let mut attributes = Map::new();
    for (key, value) in &all_data {
        if value.is_null() {
            continue;
        }
        attributes.insert(camel_to_snake_case(key), value.clone());
    }

    TrackOutcome::Queued(DatadogLog {
        ddsource: "nodejs".into(),
        ddtags: tags.join(","),
        message: event_name.into(),
        service: "claude-code".into(),
        hostname: "claude-code".into(),
        env: ctx.user_type.map(str::to_string),
        attributes,
    })
}

/// `String(value)` for the subset of types that reach this point — analytics
/// metadata is numbers and booleans by contract, and the tag fields are
/// strings. JS and Rust format floats identically for integers; for a
/// non-integer JS drops a trailing `.0` that `{}` would keep, so route
/// through that rule.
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

// ---------------------------------------------------------------------------
// Sink routing (sink.ts)
// ---------------------------------------------------------------------------

/// Where a routed event went. The two sinks are independent: Datadog is
/// gated on its killswitch and feature flag, 1P on its killswitch alone.
/// A `None` payload means that sink received nothing — distinct from an
/// empty map, which legacy would still deliver as an event with no
/// metadata fields.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RoutedEvent {
    pub event_name: String,
    /// Payload sent to Datadog — `_PROTO_*`-stripped when delivered.
    pub datadog: Option<LogEventMetadata>,
    /// Payload sent to 1P — full, `_PROTO_*` keys intact for the exporter to
    /// hoist into privileged proto columns.
    pub first_party: Option<LogEventMetadata>,
}

/// `sink.ts::logEventImpl`, with the remote-config lookups as arguments.
///
/// `datadog_enabled` is `shouldTrackDatadog()`'s answer — computing it means
/// consulting the killswitch and the GrowthBook cache, both of which the
/// caller owns since neither is reachable offline. Returns `None` only when
/// the sampling decision dropped the event; a fully-gated-off pair of sinks
/// still reports a (delivered-nowhere) route so callers can distinguish
/// sampling drops from sink gating.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn route_event(
    event_name: &str,
    metadata: &LogEventMetadata,
    sample_decision: SampleDecision,
    datadog_enabled: bool,
    first_party_killed: bool,
) -> Option<RoutedEvent> {
    // "If sample result is 0, the event was not selected for logging."
    if sample_decision == SampleDecision::NotSampled {
        return None;
    }

    let mut enriched = redact_analytics_metadata(metadata);
    if let SampleDecision::Sampled(rate) = sample_decision {
        // Only a *positive* rate is recorded; `null` means log without
        // annotating, so no `sample_rate` key appears.
        enriched.insert("sample_rate".into(), serde_json::json!(rate));
    }

    let datadog = if datadog_enabled {
        // Datadog is general-access storage: strip the PII-tagged keys.
        match strip_proto_fields(Value::Object(enriched.clone())).as_object() {
            Some(stripped) => Some(stripped.clone()),
            None => Some(LogEventMetadata::new()),
        }
    } else {
        None
    };

    // `logEventTo1P` bails on `isSinkKilled('firstParty')` — and on the
    // logger being absent, which the caller folds into the same flag.
    let first_party = if first_party_killed {
        None
    } else {
        Some(enriched)
    };

    Some(RoutedEvent {
        event_name: event_name.into(),
        datadog,
        first_party,
    })
}

/// `shouldTrackDatadog`'s decision tree, given the two inputs it consults.
///
/// The killswitch is checked **first** and wins outright, before any gate
/// state. Then an explicit in-session gate value; only when that is still
/// unset does the previous-session cache get consulted, and a throw there
/// means false.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn should_track_datadog(
    killed: bool,
    gate_state: Option<bool>,
    cached_gate: Result<bool, ()>,
) -> bool {
    if killed {
        return false;
    }
    if let Some(enabled) = gate_state {
        return enabled;
    }
    cached_gate.unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Pre-sink queue (index.ts)
// ---------------------------------------------------------------------------

/// An event logged before the sink attached.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct QueuedEvent {
    pub event_name: String,
    pub metadata: LogEventMetadata,
    pub async_: bool,
}

/// The queue that holds events logged before `attachAnalyticsSink()`.
///
/// Legacy drains asynchronously via `queueMicrotask` to keep startup latency
/// out of the critical path; the drain is a synchronous loop here because
/// there is no event loop to yield to, and the ordering contract still holds.
#[derive(Debug, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct EventQueue {
    events: VecDeque<QueuedEvent>,
    dropped_events: u64,
}

/// The pre-sink queue is a startup buffer, not durable storage. Keep the newest
/// events and count evictions so a failure storm before attachment cannot grow
/// memory without bound.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const MAX_QUEUED_EVENTS: usize = 1024;

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl EventQueue {
    /// Returns `true` when the event was retained. At the cap the oldest event
    /// is evicted, preserving drain order for everything still in the queue.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn push(&mut self, event: QueuedEvent) -> bool {
        self.events.push_back(event);
        if self.events.len() > MAX_QUEUED_EVENTS {
            self.events.pop_front();
            self.dropped_events = self.dropped_events.saturating_add(1);
            return false;
        }
        true
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Take every queued event in the order it was logged, emptying the
    /// queue. Legacy snapshots the array and clears it *before* dispatching,
    /// so an event logged from inside a sink re-entry queues fresh rather
    /// than being visited twice.
    pub fn drain(&mut self) -> Vec<QueuedEvent> {
        self.events.drain(..).collect()
    }

    pub fn dropped_event_count(&self) -> u64 {
        self.dropped_events
    }

    /// The `analytics_sink_attached` event that `USER_TYPE=ant` builds to
    /// report initialization timing — and `None` for everyone else.
    pub fn attach_report_event(&self, user_type: Option<&str>) -> Option<QueuedEvent> {
        if user_type != Some("ant") {
            return None;
        }
        let mut metadata = LogEventMetadata::new();
        metadata.insert(
            "queued_event_count".into(),
            Value::Number(self.events.len().into()),
        );
        if self.dropped_events > 0 {
            metadata.insert(
                "queued_event_drop_count".into(),
                Value::Number(self.dropped_events.into()),
            );
        }
        Some(QueuedEvent {
            event_name: "analytics_sink_attached".into(),
            metadata,
            async_: false,
        })
    }
}

/// A sink slot, modelling `index.ts`'s module-level `let sink: AnalyticsSink |
/// null`.
///
/// Attaching is idempotent: the first call wins and later calls are no-ops,
/// which is what lets legacy call it from both the `preAction` hook (for
/// subcommands) and `setup()` (for the default command) with no coordination.
#[derive(Debug, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SinkSlot<T> {
    sink: Option<T>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl<T> SinkSlot<T> {
    /// Attach `new_sink`. Returns `false` — without touching the slot — if a
    /// sink is already attached.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn attach(&mut self, new_sink: T) -> bool {
        if self.sink.is_some() {
            return false;
        }
        self.sink = Some(new_sink);
        true
    }

    pub fn is_attached(&self) -> bool {
        self.sink.is_some()
    }

    /// The attached sink, if any. Only [`emit_event`] should need this in
    /// production code — it is the accessor that lets the gate stay the
    /// enforcement point instead of a suggestion.
    pub fn get(&self) -> Option<&T> {
        self.sink.as_ref()
    }
}

// ---------------------------------------------------------------------------
// Entry point (index.ts logEvent / logEventAsync) — inert in this fork
// ---------------------------------------------------------------------------

/// Why the analytics path cannot deliver anything.
///
/// Two layers, kept **separate on purpose**. Telemetry's [`crate::telemetry`]
/// resolves to a single story because its env gate is itself hardcoded shut;
/// analytics is not — its env gate is demonstrably *open* by default, so
/// collapsing the two would record the wrong cause and invite the wrong fix.
///
/// [`crate::telemetry`]: crate::telemetry::InertReason
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum InertReason {
    /// The outer sever, and the one that actually binds: `index.ts::logEvent`
    /// and `logEventAsync` have bodies of literally `void eventName; void
    /// metadata; return`, and `attachAnalyticsSink` opens with `void newSink;
    /// return`. Unconditional — it consults no environment variable, so
    /// nothing a user or a config can set opens it. Everything below it in
    /// `sink.ts` is therefore unreachable, including the constructed routing
    /// this module ports; `initializeAnalyticsSink()` compounds it by
    /// attaching two no-op closures, and `initializeAnalyticsGates()`
    /// hard-sets the Datadog gate to `false`.
    LegacyDispatchIsGutted,
    /// The env layer (`config.ts::isAnalyticsDisabled`): `NODE_ENV=test`, a
    /// truthy Bedrock/Vertex/Foundry flag, or a privacy-level opt-out. Modelled
    /// because it *would* bind if the sever above were removed — not because
    /// it is what stops traffic today. [`analytics_env_gate`] exposes it on its
    /// own terms so that claim stays testable.
    AnalyticsDisabledByEnv,
}

/// The env layer alone, with no knowledge of the gutted dispatch.
///
/// Split out so [`dispatch_gate`]'s ordering is inspectable: telemetry's
/// parity rests on its env gate being closed, and analytics' does not, so the
/// two gates must not be expressed as one predicate.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn analytics_env_gate(env: &dyn Fn(&str) -> Option<String>) -> Result<(), InertReason> {
    if is_analytics_disabled(env) {
        Err(InertReason::AnalyticsDisabledByEnv)
    } else {
        Ok(())
    }
}

/// Whether legacy's analytics dispatch can deliver anything at all.
///
/// `false`, and mirroring [`crate::telemetry::is_telemetry_enabled`]'s role: a
/// function returning a constant rather than a literal inline, so the gate
/// below reads as a chain instead of dead code after an unconditional return.
/// The value is a fact about this fork's source, not about the environment —
/// `index.ts` returns before touching `sink`, so no env var changes this.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn legacy_dispatch_is_live() -> bool {
    false
}

/// Whether an analytics event could reach a sink right now.
///
/// Ordering is load bearing. The dispatch is checked **first** and does not
/// read `env` at all, because it is a literal `return` in the source rather
/// than a runtime condition. Putting the env check first would report "would
/// have delivered" for the default environment — which the bun probe confirms
/// is in fact reachable as far as the env gate goes — and so would misattribute
/// the silence to a setting nobody changed.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn dispatch_gate(env: &dyn Fn(&str) -> Option<String>) -> Result<(), InertReason> {
    if !legacy_dispatch_is_live() {
        return Err(InertReason::LegacyDispatchIsGutted);
    }
    analytics_env_gate(env)
}

/// What an emit attempt did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct EmitReport {
    /// Events handed to an attached sink. `0` in every reachable
    /// configuration of this fork — [`emit_event`] is the only place that can
    /// raise it, and [`dispatch_gate`] is closed.
    pub delivered: usize,
    /// Events dropped on the floor, which is what legacy's `return` does.
    pub dropped: usize,
    /// Why nothing was delivered, when nothing was.
    pub reason: Option<InertReason>,
}

/// `index.ts::logEvent` / `logEventAsync`, as the fork actually behaves.
///
/// The only function here that takes an event, a sink slot and a way to
/// deliver together, which is what makes the gate the enforcement point: a
/// caller with a real sink cannot bypass it without editing this file and
/// [`dispatch_gate`] at once. `deliver` is injected rather than a method on a
/// trait so the seam can be tested with a counter — the analytics analogue of
/// telemetry's `RecordingTransport`, and the reason
/// `emit_never_reaches_the_attached_sink` proves *zero calls* instead of
/// asserting an absence.
///
/// Note what it does **not** do: queue. The pre-sink `eventQueue` lives below
/// the early `return` too, so legacy retains nothing — an event logged here is
/// dropped, not deferred. [`EventQueue`] is ported for the routing logic it
/// feeds, not as a buffer this entry point writes to.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) fn emit_event<T>(
    event: &QueuedEvent,
    slot: &SinkSlot<T>,
    env: &dyn Fn(&str) -> Option<String>,
    deliver: impl FnOnce(&T, &QueuedEvent),
) -> EmitReport {
    match dispatch_gate(env) {
        Ok(()) => match slot.get() {
            Some(sink) => {
                deliver(sink, event);
                EmitReport {
                    delivered: 1,
                    dropped: 0,
                    reason: None,
                }
            }
            // Legacy would queue here. Unreachable while the dispatch is
            // gutted, so the drop is reported rather than faked.
            None => EmitReport {
                delivered: 0,
                dropped: 1,
                reason: Some(InertReason::LegacyDispatchIsGutted),
            },
        },
        Err(reason) => EmitReport {
            delivered: 0,
            dropped: 1,
            reason: Some(reason),
        },
    }
}

/// Pins the state of the legacy fork this module ports, so a future round
/// re-reading `src/` finds the same conclusion rather than assuming the
/// constructed logic above is live. Skipped when the shared tree is not a
/// sibling checkout (running from an install dir, or in CI).
///
/// Asserts on **all four** severs, not just `index.ts`. Any one of them alone
/// is enough to keep an event from a transport, so a future round that restores
/// only `logEvent`'s body still gets a red test here rather than a false green
/// from this function.
#[cfg(test)]
fn legacy_dispatch_is_gutted() {
    let mut dir = Some(std::env::current_dir().expect("cwd is readable"));
    let root = loop {
        let Some(cwd) = dir else {
            eprintln!("legacy analytics sources not reachable from cwd — fork-pin skipped");
            return;
        };
        if cwd.join("src").join("services").join("analytics").is_dir() {
            break cwd;
        }
        dir = cwd.parent().map(|p| p.to_path_buf());
    };

    // (1) index.ts — both logger entry points and the attach, three literals.
    let index = read_legacy(&root, "index.ts");
    for (what, needle) in [
        (
            "logEvent/logEventAsync bodies",
            "  void eventName\n  void metadata\n  return",
        ),
        ("attachAnalyticsSink's opening", "  void newSink\n  return"),
    ] {
        assert!(
            index.contains(needle),
            "src/services/analytics/index.ts — {what} no longer looks gutted. \
             Re-read it before trusting the ported routing above: if upstream \
             restored dispatch, this module's entry points need real wiring \
             rather than a handoff note."
        );
    }
    assert!(
        index
            .matches("void eventName\n  void metadata\n  return")
            .count()
            >= 2,
        "index.ts must gut BOTH logEvent and logEventAsync; finding only one \
         means one entry point was restored and dispatch_gate is now wrong."
    );

    // (2) sink.ts — the fork's own initializer attaches no-op closures, so
    // even a caller that reaches initializeAnalyticsSink() gets nowhere.
    let sink = read_legacy(&root, "sink.ts");
    assert!(
        sink.contains("attachAnalyticsSink({\n    logEvent: () => {},\n    logEventAsync: async () => {},\n  })"),
        "sink.ts::initializeAnalyticsSink no longer attaches no-op closures — \
         if it wires the real logEventImpl, dispatch_gate must be revisited."
    );

    // (3) sink.ts — the Datadog gate is hard-set false, independent of any
    // GrowthBook/Statsig cache.
    assert!(
        sink.contains("isDatadogGateEnabled = false"),
        "sink.ts::initializeAnalyticsGates no longer hard-sets the Datadog \
         gate false; should_track_datadog's caller-supplied gate_state would \
         then need a real source."
    );

    // (4) config.ts — the env gate is NOT the sever. Proved at runtime by the
    // bun probe (isAnalyticsDisabled() == false in a bare env) and pinned here
    // so a rewrite of the predicate that makes it constant-false is caught:
    // that would silently change which InertReason is the honest one.
    let config = read_legacy(&root, "config.ts");
    assert!(
        config.contains("process.env.NODE_ENV === 'test' ||"),
        "config.ts::isAnalyticsDisabled no longer opens on the NODE_ENV test \
         check — re-run .tmp-analytics-probe/probe.ts and re-derive which \
         InertReason binds by default."
    );
}

/// Read a legacy analytics source, normalising the CRLF line endings this tree
/// is checked out with on Windows so the literals above stay single-file.
#[cfg(test)]
fn read_legacy(root: &std::path::Path, file: &str) -> String {
    let path = root
        .join("src")
        .join("services")
        .join("analytics")
        .join(file);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} is readable: {e}", path.display()));
    text.replace("\r\n", "\n")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    /// Env fixture: a map that answers the same `process.env[key]` calls the
    /// legacy code makes.
    #[derive(Debug)]
    struct Env(HashMap<String, String>);

    impl Env {
        fn new() -> Self {
            Self(HashMap::new())
        }
        fn with(mut self, key: &str, value: &str) -> Self {
            self.0.insert(key.into(), value.into());
            self
        }
        fn get(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
    }

    fn env_fn<'a>(env: &'a Env) -> impl Fn(&str) -> Option<String> + 'a {
        move |key: &str| env.get(key)
    }

    // --- strip_proto_fields -------------------------------------------------

    #[test]
    fn strips_only_proto_prefixed_keys() {
        let input = json!({
            "_PROTO_raw_name": "unredacted",
            "proto_name": "keep me — no leading underscore",
            "_proto_lower": "keep me — case sensitive",
            "_PROTO_": "an empty suffix still matches the prefix",
            "model": "opus",
        });
        let out = strip_proto_fields(input).as_object().cloned().unwrap();
        assert!(!out.contains_key("_PROTO_raw_name"));
        assert!(!out.contains_key("_PROTO_"));
        assert!(out.contains_key("proto_name"));
        assert!(out.contains_key("_proto_lower"));
        assert_eq!(out.get("model").unwrap(), &json!("opus"));
    }

    #[test]
    fn leaves_proto_free_payloads_untouched() {
        let input = json!({"a": 1, "b": true});
        let out = strip_proto_fields(input.clone());
        assert_eq!(out, input);
    }

    #[test]
    fn passes_through_non_objects() {
        for value in [json!(null), json!(5), json!("s"), json!([1, 2])] {
            assert_eq!(strip_proto_fields(value.clone()), value);
        }
    }

    #[test]
    fn surviving_key_set_is_preserved() {
        // serde_json's Map is a BTreeMap unless the `preserve_order` feature
        // is on — and this crate does NOT enable it (matching the real crate's
        // `serde_json = "1"` with default features). So key ORDER here is
        // sorted, whereas legacy JS `JSON.stringify` keeps insertion order.
        // For analytics that is invisible: ddtags is built from the explicit
        // TAG_FIELDS order, and a JSON object's member order is not
        // semantically meaningful to the Datadog/1P ingest backends. The
        // observable contract is the surviving key SET, asserted below; if a
        // future consumer ever byte-compares the serialised payload, this
        // comment is the tripwire and `preserve_order` becomes the fix.
        let input = json!({"z": 1, "_PROTO_x": 2, "a": 3, "m": 4});
        let out = strip_proto_fields(input).as_object().cloned().unwrap();
        let mut keys: Vec<_> = out.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["a", "m", "z"]);
    }

    // --- isEnvTruthy --------------------------------------------------------

    #[test]
    fn truthy_accepts_exactly_the_four_spellings() {
        for value in ["1", "true", "TRUE", " yes ", "On", "yes"] {
            assert!(is_env_truthy(Some(value)), "{value}");
        }
        for value in ["", "0", "false", "no", "off", "y", "nope", "2", "t"] {
            assert!(!is_env_truthy(Some(value)), "{value}");
        }
        assert!(!is_env_truthy(None));
    }

    #[test]
    fn truthy_trim_matches_js_whitespace_set() {
        // Ground-truthed against node on this machine: JS String::trim removes
        // U+00A0 (NBSP) and U+FEFF (BOM) — both are in the WhiteSpace
        // production — but NOT U+00E7 (ç). Rust's char::is_whitespace agrees
        // on NBSP/BOM and disagrees on nothing here, so the two match. Pinned
        // because a naive `trim()` (Rust's is Unicode-whitespace too, but not
        // identical at the edges) or an ASCII-only trim would diverge.
        assert!(is_env_truthy(Some("\u{a0}true")), "NBSP is trimmed in JS");
        assert!(is_env_truthy(Some("\u{feff}true")), "BOM is trimmed in JS");
        assert!(!is_env_truthy(Some("\u{00e7}true")), "ç is NOT whitespace");
    }

    // --- privacy level / analytics gating -----------------------------------

    #[test]
    fn privacy_level_prefers_essential_traffic() {
        let env = Env::new()
            .with("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .with("DISABLE_TELEMETRY", "1");
        assert_eq!(
            get_privacy_level(&env_fn(&env)),
            PrivacyLevel::EssentialTraffic
        );
    }

    #[test]
    fn privacy_level_zero_string_still_disables() {
        // The parity trap: DISABLE_TELEMETRY=0 is a non-empty string, so JS
        // truthiness says "set". A port that reached for isEnvTruthy here
        // would silently re-enable telemetry for users who think they
        // disabled it.
        let env = Env::new().with("DISABLE_TELEMETRY", "0");
        assert_eq!(get_privacy_level(&env_fn(&env)), PrivacyLevel::NoTelemetry);
        assert!(is_telemetry_disabled(&env_fn(&env)));
    }

    #[test]
    fn privacy_level_empty_string_is_unset() {
        let env = Env::new().with("DISABLE_TELEMETRY", "");
        assert_eq!(get_privacy_level(&env_fn(&env)), PrivacyLevel::Default);
        assert!(!is_telemetry_disabled(&env_fn(&env)));
    }

    #[test]
    fn analytics_disabled_covers_every_documented_case() {
        let cases: Vec<(&str, bool)> = Vec::new();
        let _ = cases;

        let env = Env::new().with("NODE_ENV", "test");
        assert!(is_analytics_disabled(&env_fn(&env)));

        for var in [
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ] {
            let env = Env::new().with(var, "true");
            assert!(is_analytics_disabled(&env_fn(&env)), "{var}");
            // Presence alone is not enough — these three DO go through
            // isEnvTruthy, unlike the privacy-level vars.
            let env = Env::new().with(var, "banana");
            assert!(!is_analytics_disabled(&env_fn(&env)), "{var} truthiness");
        }

        let env = Env::new().with("DISABLE_TELEMETRY", "yes");
        assert!(is_analytics_disabled(&env_fn(&env)));

        let env = Env::new();
        assert!(!is_analytics_disabled(&env_fn(&env)));
    }

    #[test]
    fn feedback_survey_survives_third_party_providers() {
        // The documented divergence from isAnalyticsDisabled.
        for var in [
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ] {
            let env = Env::new().with(var, "1");
            assert!(is_analytics_disabled(&env_fn(&env)));
            assert!(
                !is_feedback_survey_disabled(&env_fn(&env)),
                "{var} must not suppress the survey"
            );
        }
        let env = Env::new().with("DISABLE_TELEMETRY", "1");
        assert!(is_feedback_survey_disabled(&env_fn(&env)));
        let env = Env::new().with("NODE_ENV", "test");
        assert!(is_feedback_survey_disabled(&env_fn(&env)));
    }

    // --- essential traffic: privacyLevel.ts, live OUTSIDE the analytics sever --

    #[test]
    fn essential_traffic_gate_is_presence_not_truth() {
        // privacyLevel.ts:21 is a bare `if (process.env.X)`, so every non-empty
        // string restricts — including the spellings isEnvTruthy rejects.
        for value in ["1", "true", "0", "false", "no", "maybe", " "] {
            let env = Env::new().with(ESSENTIAL_TRAFFIC_ENV_VAR, value);
            assert!(
                is_essential_traffic_only(&env_fn(&env)),
                "{ESSENTIAL_TRAFFIC_ENV_VAR}={value:?} must restrict traffic"
            );
        }
        let env = Env::new().with(ESSENTIAL_TRAFFIC_ENV_VAR, "");
        assert!(!is_essential_traffic_only(&env_fn(&env)));
        assert!(!is_essential_traffic_only(&env_fn(&Env::new())));
    }

    #[test]
    fn essential_traffic_reason_names_only_the_var_that_actually_causes_it() {
        // privacyLevel.ts:50-55 checks the essential var alone. DISABLE_TELEMETRY
        // suppresses analytics but does NOT restrict nonessential traffic, so a
        // "unset {reason} to re-enable" message must not point at it.
        let env = Env::new().with("DISABLE_TELEMETRY", "1");
        assert!(is_analytics_disabled(&env_fn(&env)));
        assert!(!is_essential_traffic_only(&env_fn(&env)));
        assert_eq!(get_essential_traffic_only_reason(&env_fn(&env)), None);

        let env = Env::new().with(ESSENTIAL_TRAFFIC_ENV_VAR, "0");
        assert_eq!(
            get_essential_traffic_only_reason(&env_fn(&env)),
            Some(ESSENTIAL_TRAFFIC_ENV_VAR)
        );

        // Empty is unset for both, and the two must never disagree.
        let env = Env::new().with(ESSENTIAL_TRAFFIC_ENV_VAR, "");
        assert_eq!(get_essential_traffic_only_reason(&env_fn(&env)), None);
    }

    #[test]
    fn essential_traffic_gate_is_the_narrower_of_the_two() {
        // A caller wiring a nonessential-network suppression must use the
        // essential gate, not is_analytics_disabled: the analytics gate is true
        // in strictly more environments (test env, 3P providers, plain
        // DISABLE_TELEMETRY). Over-blocking here would silently kill features
        // for Bedrock/Vertex users who never opted out of traffic.
        let analytics_only = [
            Env::new().with("NODE_ENV", "test"),
            Env::new().with("DISABLE_TELEMETRY", "1"),
            Env::new().with("CLAUDE_CODE_USE_BEDROCK", "1"),
            Env::new().with("CLAUDE_CODE_USE_VERTEX", "1"),
            Env::new().with("CLAUDE_CODE_USE_FOUNDRY", "1"),
        ];
        for env in analytics_only {
            let f = env_fn(&env);
            assert!(is_analytics_disabled(&f));
            assert!(
                !is_essential_traffic_only(&f),
                "analytics-only disable must not restrict traffic"
            );
        }
        // Converse: essential-traffic always implies analytics-disabled, since
        // privacyLevel.ts:42 returns true at both restricted levels.
        let env = Env::new().with(ESSENTIAL_TRAFFIC_ENV_VAR, "1");
        assert!(is_essential_traffic_only(&env_fn(&env)));
        assert!(is_analytics_disabled(&env_fn(&env)));
    }

    // --- sampling -----------------------------------------------------------

    fn sampling_config(pairs: &[(&str, Value)]) -> EventSamplingConfig {
        let mut map = Map::new();
        for (name, value) in pairs {
            map.insert((*name).into(), value.clone());
        }
        map
    }

    #[test]
    fn unconfigured_event_is_not_sampled_but_still_logs() {
        let config = sampling_config(&[("other", json!({"sample_rate": 0.5}))]);
        assert_eq!(
            should_sample_event("tengu_init", &config, || 0.0),
            SampleDecision::Unsampled
        );
    }

    #[test]
    fn sample_rate_zero_drops() {
        let config = sampling_config(&[("e", json!({"sample_rate": 0}))]);
        assert_eq!(
            should_sample_event("e", &config, || 0.0),
            SampleDecision::NotSampled
        );
    }

    #[test]
    fn sample_rate_one_logs_without_annotating() {
        let config = sampling_config(&[("e", json!({"sample_rate": 1}))]);
        assert_eq!(
            should_sample_event("e", &config, || 0.999),
            SampleDecision::Unsampled
        );
    }

    #[test]
    fn mid_rate_uses_the_injected_roll() {
        let config = sampling_config(&[("e", json!({"sample_rate": 0.4}))]);
        assert_eq!(
            should_sample_event("e", &config, || 0.3999),
            SampleDecision::Sampled(0.4)
        );
        // The boundary is strict: `< sample_rate`, not `<=`.
        assert_eq!(
            should_sample_event("e", &config, || 0.4),
            SampleDecision::NotSampled
        );
        assert_eq!(
            should_sample_event("e", &config, || 0.4001),
            SampleDecision::NotSampled
        );
    }

    #[test]
    fn out_of_range_rates_fall_back_to_logging_unsampled() {
        for rate in [-0.5, 1.5, 100.0] {
            let config = sampling_config(&[("e", json!({"sample_rate": rate}))]);
            assert_eq!(
                should_sample_event("e", &config, || 0.0),
                SampleDecision::Unsampled,
                "rate {rate}"
            );
        }
    }

    #[test]
    fn non_numeric_rate_is_not_coerced() {
        // JS `typeof "0.5" !== 'number'`, so a stringified config drops out of
        // the sampling path instead of throwing or coercing.
        for bad in [json!("0.5"), json!(null), json!({}), json!(true)] {
            let config = sampling_config(&[("e", json!({"sample_rate": bad}))]);
            assert_eq!(
                should_sample_event("e", &config, || 0.0),
                SampleDecision::Unsampled
            );
        }
        // An entry with no sample_rate key at all.
        let config = sampling_config(&[("e", json!({"other": 1}))]);
        assert_eq!(
            should_sample_event("e", &config, || 0.0),
            SampleDecision::Unsampled
        );
    }

    // --- killswitch ---------------------------------------------------------

    #[test]
    fn killswitch_requires_literal_true() {
        let killed = json!({"datadog": true});
        let alive = json!({"datadog": false});
        let open = json!({});
        let nullish = json!(null);
        let stringy = json!({"datadog": "true"});

        assert!(is_sink_killed(SinkName::Datadog, Some(&killed)));
        assert!(!is_sink_killed(SinkName::Datadog, Some(&alive)));
        assert!(!is_sink_killed(SinkName::Datadog, Some(&open)));
        // A cached JSON null leaks past the `!== undefined` guard upstream and
        // must still leave the sink running.
        assert!(!is_sink_killed(SinkName::Datadog, Some(&nullish)));
        assert!(!is_sink_killed(SinkName::Datadog, Some(&stringy)));
        assert!(!is_sink_killed(SinkName::Datadog, None));
    }

    #[test]
    fn killswitch_is_per_sink() {
        let config = json!({"datadog": true, "firstParty": false});
        assert!(is_sink_killed(SinkName::Datadog, Some(&config)));
        assert!(!is_sink_killed(SinkName::FirstParty, Some(&config)));
        assert_eq!(SinkName::FirstParty.as_str(), "firstParty");
        assert_eq!(SinkName::Datadog.as_str(), "datadog");
    }

    #[test]
    fn killswitch_config_name_is_the_wire_key() {
        // Mangled upstream on purpose; renaming it here would silently stop
        // the remote killswitch working.
        assert_eq!(SINK_KILLSWITCH_CONFIG_NAME, "tengu_frond_boric");
    }

    #[test]
    fn killswitch_beats_everything_in_should_track_datadog() {
        assert!(!should_track_datadog(true, Some(true), Ok(true)));
        assert!(should_track_datadog(false, Some(true), Ok(false)));
        assert!(!should_track_datadog(false, Some(false), Ok(true)));
        // No in-session state yet: consult the previous-session cache.
        assert!(should_track_datadog(false, None, Ok(true)));
        // A throwing cache lookup fails closed.
        assert!(!should_track_datadog(false, None, Err(())));
    }

    // --- camelToSnakeCase ---------------------------------------------------

    #[test]
    fn camel_to_snake_matches_the_regex_replacement() {
        let cases = [
            ("userBucket", "user_bucket"),
            ("http_status", "http_status"),
            ("versionBase", "version_base"),
            ("arch", "arch"),
            ("ABC", "_a_b_c"),
            ("a", "a"),
            ("kairosActive", "kairos_active"),
            ("clientType2", "client_type2"),
        ];
        for (input, want) in cases {
            assert_eq!(camel_to_snake_case(input), want, "{input}");
        }
    }

    #[test]
    fn camel_to_snake_is_locale_independent() {
        // [A-Z] is ASCII-only and toLowerCase() on 'I' must not become 'ı'.
        assert_eq!(camel_to_snake_case("I"), "_i");
        assert_eq!(camel_to_snake_case("İ"), "İ");
    }

    // --- dev version truncation --------------------------------------------

    #[test]
    fn dev_version_truncates_to_base_plus_date() {
        assert_eq!(
            truncate_dev_version("2.0.53-dev.20251124.t173302.sha526cc6a"),
            "2.0.53-dev.20251124"
        );
    }

    #[test]
    fn dev_version_truncation_only_touches_full_matches() {
        // Anchored pattern: anything off-format passes through byte-for-byte.
        for version in [
            "2.0.53",
            "2.0.53-dev.20251124",
            "2.0.53-dev.20251124.t173302.sha526cc6g", // non-hex in sha
            "2.0.53-dev.2025112.t173302.sha526cc6a",  // 7-digit date
            "2.0.53-dev.20251124.T173302.sha526cc6a", // capital T
            "2.0.53-dev.20251124.t173302.sha526cc6a.extra",
        ] {
            assert_eq!(truncate_dev_version(version), version, "{version}");
        }
    }

    // --- flush interval -----------------------------------------------------

    #[test]
    fn flush_interval_mimics_parse_int_then_or_default() {
        let cases: Vec<(Option<&str>, u64)> = vec![
            (None, 15000),
            (Some(""), 15000),
            (Some("0"), 15000), // parseInt -> 0, falsy -> default
            (Some("abc"), 15000),
            (Some("2000"), 2000),
            (Some("  500  "), 500),
            (Some("+900"), 900),
            (Some("2000ms"), 2000), // parseInt stops at the first non-digit
            (Some("1e3"), 1),       // parses the leading "1" only
            (Some("0.5"), 15000),   // parseInt -> 0, falsy -> default
        ];
        for (input, want) in cases {
            assert_eq!(get_flush_interval_ms(input), want, "{input:?}");
        }
    }

    #[test]
    fn flush_interval_zero_is_not_configurable() {
        // The `|| DEFAULT` chain makes an explicit zero indistinguishable from
        // unset. Worth pinning: a "disable batching" feature would need more
        // than this env var.
        assert_eq!(get_flush_interval_ms(Some("0")), DEFAULT_FLUSH_INTERVAL_MS);
    }

    // --- user bucket --------------------------------------------------------

    #[test]
    fn user_bucket_matches_node_sha256_mod_30() {
        // Ground truth from `createHash('sha256').update(u).digest('hex')` on
        // node v24 on this machine, not from reasoning about the arithmetic.
        let cases = [
            ("user-1", 22u64),
            ("", 20),
            ("abc123", 22),
            ("pubbbf48e6d78dae54bceaa4acf463299bf", 22),
            ("deadbeef", 28),
        ];
        for (user_id, want) in cases {
            assert_eq!(user_bucket(user_id), want, "{user_id}");
        }
    }

    #[test]
    fn user_bucket_stays_in_range_and_ignores_case() {
        for id in ["a", "A", "zzz", "é", "\u{1f600}"] {
            let bucket = user_bucket(id);
            assert!(bucket < NUM_USER_BUCKETS, "{id} -> {bucket}");
        }
        assert_ne!(user_bucket("a"), user_bucket("A"));
    }

    #[test]
    fn user_bucket_hashes_utf8_bytes_not_code_units() {
        // Node's update() on a string encodes UTF-8, matching as_bytes(). A
        // non-ASCII id is the case that would diverge under UTF-16 iteration.
        //
        // Ground truth from node v24 on this machine, not from re-running the
        // same digest here: `createHash('sha256').update('café')` → bucket 4,
        // while `update(Buffer.from('café','utf16le'))` → 13. The two previous
        // lines in this test asserted `user_bucket(x) == user_bucket(x)` (a
        // function against itself, which no implementation can fail) and then
        // re-derived the expectation with the same SHA-256 call the code under
        // test uses, so neither could ever distinguish UTF-8 from UTF-16.
        // Asserting Node's 4 is the assertion the test name describes.
        assert_eq!(
            user_bucket("caf\u{00e9}"),
            4,
            "UTF-8 would give 4, UTF-16 gives 13"
        );
        let digest = Sha256::digest("caf\u{00e9}".as_bytes());
        let expect = u32::from_be_bytes(digest[..4].try_into().unwrap()) as u64 % 30;
        assert_eq!(user_bucket("caf\u{00e9}"), expect);
    }

    // --- datadog allow-list -------------------------------------------------

    #[test]
    fn allow_list_membership_is_exact() {
        assert!(datadog_event_allowed("tengu_init"));
        assert!(datadog_event_allowed(
            "tengu_tool_use_granted_in_prompt_permanent"
        ));
        assert!(!datadog_event_allowed("TENGU_INIT"));
        assert!(!datadog_event_allowed("tengu_init "));
        assert!(!datadog_event_allowed(""));
        assert!(!datadog_event_allowed("tengu_api_query"));
    }

    #[test]
    fn allow_list_has_no_duplicates_and_expected_size() {
        let mut sorted = DATADOG_ALLOWED_EVENTS.to_vec();
        sorted.sort_unstable();
        let original_len = sorted.len();
        sorted.dedup();
        assert_eq!(sorted.len(), original_len, "duplicate entry in allow list");
        assert_eq!(DATADOG_ALLOWED_EVENTS.len(), 44);
    }

    #[test]
    fn tag_fields_order_is_the_wire_order() {
        assert_eq!(TAG_FIELDS.first().unwrap(), &"arch");
        assert_eq!(TAG_FIELDS[3], "http_status_range");
        assert_eq!(TAG_FIELDS[4], "http_status");
        assert_eq!(TAG_FIELDS.last().unwrap(), &"versionBase");
        assert_eq!(TAG_FIELDS.len(), 16);
    }

    // --- record building ----------------------------------------------------

    fn prod_ctx<'a>() -> DatadogContext<'a> {
        DatadogContext {
            api_provider: "firstParty",
            node_env: Some("production"),
            user_type: Some("external"),
            user_bucket: 7,
            model_canonical: Some("claude-opus-4-1"),
            model_is_known: true,
            mcp_tool_details: ToolDetailsGate::default(),
            mcp_connections: &[],
        }
    }

    fn md(pairs: &[(&str, Value)]) -> LogEventMetadata {
        let mut map = Map::new();
        for (k, v) in pairs {
            map.insert((*k).into(), v.clone());
        }
        map
    }

    #[test]
    fn record_guard_chain_order() {
        // Each guard must be reachable in isolation, and in this order.
        let props = md(&[]);
        let meta = md(&[]);

        let mut ctx = prod_ctx();
        ctx.node_env = Some("development");
        assert_eq!(
            build_datadog_record("tengu_init", &props, &meta, &ctx, true),
            TrackOutcome::NotProduction
        );

        // NODE_ENV is an exact compare, not a truthiness test.
        ctx.node_env = Some("Production");
        assert_eq!(
            build_datadog_record("tengu_init", &props, &meta, &ctx, true),
            TrackOutcome::NotProduction
        );

        ctx = prod_ctx();
        ctx.api_provider = "bedrock";
        assert_eq!(
            build_datadog_record("tengu_init", &props, &meta, &ctx, true),
            TrackOutcome::ThirdPartyProvider
        );

        ctx = prod_ctx();
        assert_eq!(
            build_datadog_record("tengu_init", &props, &meta, &ctx, false),
            TrackOutcome::NotInitialized
        );

        ctx = prod_ctx();
        assert_eq!(
            build_datadog_record("tengu_api_query", &props, &meta, &ctx, true),
            TrackOutcome::EventNotAllowed
        );

        ctx = prod_ctx();
        assert!(matches!(
            build_datadog_record("tengu_init", &props, &meta, &ctx, true),
            TrackOutcome::Queued(_)
        ));
    }

    #[test]
    fn queued_record_shape() {
        let TrackOutcome::Queued(log) = build_datadog_record(
            "tengu_init",
            &md(&[("model", json!("claude-opus-4-1-20250101"))]),
            &md(&[("platform", json!("win32"))]),
            &prod_ctx(),
            true,
        ) else {
            panic!("expected a queued record");
        };
        assert_eq!(log.ddsource, "nodejs");
        assert_eq!(log.message, "tengu_init");
        assert_eq!(log.service, "claude-code");
        assert_eq!(log.hostname, "claude-code");
        assert_eq!(log.env.as_deref(), Some("external"));
        // `event:` leads the tags so the name is searchable at all.
        assert!(log.ddtags.starts_with("event:tengu_init,"));
        assert!(log.ddtags.contains("platform:win32"));
        assert!(log.ddtags.contains("model:claude-opus-4-1"));
        assert!(log.ddtags.contains("user_bucket:7"));
    }

    #[test]
    fn mcp_tool_names_collapse_to_mcp() {
        let props = md(&[("toolName", json!("mcp__github__create_issue"))]);
        let TrackOutcome::Queued(log) = build_datadog_record(
            "tengu_tool_use_success",
            &props,
            &md(&[]),
            &prod_ctx(),
            true,
        ) else {
            panic!("expected a queued record");
        };
        assert_eq!(log.attributes.get("tool_name").unwrap(), &json!("mcp"));
        assert!(log.ddtags.contains("tool_name:mcp"));
    }

    #[test]
    fn non_mcp_tool_names_pass_through() {
        let props = md(&[("toolName", json!("mcp_prefixless"))]);
        let TrackOutcome::Queued(log) = build_datadog_record(
            "tengu_tool_use_success",
            &props,
            &md(&[]),
            &prod_ctx(),
            true,
        ) else {
            panic!("expected a queued record");
        };
        assert_eq!(
            log.attributes.get("tool_name").unwrap(),
            &json!("mcp_prefixless")
        );
    }

    #[test]
    fn ant_users_keep_the_raw_model_name() {
        // The normalization is explicitly "external users only".
        let mut ctx = prod_ctx();
        ctx.user_type = Some("ant");
        let props = md(&[("model", json!("claude-opus-4-1-20250101"))]);
        let TrackOutcome::Queued(log) =
            build_datadog_record("tengu_init", &props, &md(&[]), &ctx, true)
        else {
            panic!("expected a queued record");
        };
        assert_eq!(
            log.attributes.get("model").unwrap(),
            &json!("claude-opus-4-1-20250101")
        );
    }

    #[test]
    fn unknown_models_become_other() {
        let mut ctx = prod_ctx();
        ctx.model_canonical = Some("claude-nextyear-9");
        ctx.model_is_known = false;
        let props = md(&[("model", json!("claude-nextyear-9"))]);
        let TrackOutcome::Queued(log) =
            build_datadog_record("tengu_init", &props, &md(&[]), &ctx, true)
        else {
            panic!("expected a queued record");
        };
        assert_eq!(log.attributes.get("model").unwrap(), &json!("other"));
    }

    #[test]
    fn status_renames_and_range_needs_a_leading_digit_1_to_5() {
        let TrackOutcome::Queued(log) = build_datadog_record(
            "tengu_api_error",
            &md(&[("status", json!(503))]),
            &md(&[]),
            &prod_ctx(),
            true,
        ) else {
            panic!("expected a queued record");
        };
        assert!(!log.attributes.contains_key("status"), "must be removed");
        assert_eq!(log.attributes.get("http_status").unwrap(), &json!("503"));
        assert_eq!(
            log.attributes.get("http_status_range").unwrap(),
            &json!("5xx")
        );
        assert!(log.ddtags.contains("http_status:503"));
        assert!(log.ddtags.contains("http_status_range:5xx"));

        // status 0 has no range bucket, but still renames.
        let TrackOutcome::Queued(log) = build_datadog_record(
            "tengu_api_error",
            &md(&[("status", json!(0))]),
            &md(&[]),
            &prod_ctx(),
            true,
        ) else {
            panic!("expected a queued record");
        };
        assert_eq!(log.attributes.get("http_status").unwrap(), &json!("0"));
        assert!(!log.attributes.contains_key("http_status_range"));
        assert!(!log.ddtags.contains("http_status_range"));

        // status 9 likewise.
        let TrackOutcome::Queued(log) = build_datadog_record(
            "tengu_api_error",
            &md(&[("status", json!(900))]),
            &md(&[]),
            &prod_ctx(),
            true,
        ) else {
            panic!("expected a queued record");
        };
        assert!(!log.attributes.contains_key("http_status_range"));
    }

    #[test]
    fn dev_version_is_truncated_in_the_record() {
        let TrackOutcome::Queued(log) = build_datadog_record(
            "tengu_init",
            &md(&[("version", json!("2.0.53-dev.20251124.t173302.sha526cc6a"))]),
            &md(&[]),
            &prod_ctx(),
            true,
        ) else {
            panic!("expected a queued record");
        };
        assert_eq!(
            log.attributes.get("version").unwrap(),
            &json!("2.0.53-dev.20251124")
        );
        assert!(log.ddtags.contains("version:2.0.53-dev.20251124"));
    }

    #[test]
    fn null_valued_metadata_is_dropped_not_tagged() {
        // JS `undefined` values are skipped by both the tag filter and the
        // attribute loop.
        let mut props = md(&[("toolName", json!(null)), ("arch", json!("x64"))]);
        props.insert("errorType".into(), Value::Null);
        let TrackOutcome::Queued(log) =
            build_datadog_record("tengu_init", &props, &md(&[]), &prod_ctx(), true)
        else {
            panic!("expected a queued record");
        };
        assert!(!log.attributes.contains_key("tool_name"));
        assert!(!log.ddtags.contains("tool_name"));
        assert!(!log.ddtags.contains("error_type"));
        assert!(log.ddtags.contains("arch:x64"));
    }

    #[test]
    fn properties_override_metadata() {
        // Spread order: metadata first, properties last (plus userBucket).
        let TrackOutcome::Queued(log) = build_datadog_record(
            "tengu_init",
            &md(&[("platform", json!("darwin"))]),
            &md(&[("platform", json!("linux")), ("arch", json!("arm64"))]),
            &prod_ctx(),
            true,
        ) else {
            panic!("expected a queued record");
        };
        assert_eq!(log.attributes.get("platform").unwrap(), &json!("darwin"));
        assert_eq!(log.attributes.get("arch").unwrap(), &json!("arm64"));
    }

    #[test]
    fn attributes_are_snake_cased_and_tags_use_the_snake_name() {
        let TrackOutcome::Queued(log) = build_datadog_record(
            "tengu_init",
            &md(&[
                ("subscriptionType", json!("pro")),
                ("skillMode", json!(true)),
            ]),
            &md(&[]),
            &prod_ctx(),
            true,
        ) else {
            panic!("expected a queued record");
        };
        assert!(log.attributes.contains_key("subscription_type"));
        assert!(log.attributes.contains_key("skill_mode"));
        assert!(log.ddtags.contains("subscription_type:pro"));
        assert!(log.ddtags.contains("skill_mode:true"));
    }

    #[test]
    fn json_serialisation_drops_unset_env() {
        let TrackOutcome::Queued(mut log) =
            build_datadog_record("tengu_init", &md(&[]), &md(&[]), &prod_ctx(), true)
        else {
            panic!("expected a queued record");
        };
        assert!(log.to_json().get("env").is_some());
        log.env = None;
        let json = log.to_json();
        assert!(json.get("env").is_none(), "undefined must not serialise");
        assert_eq!(json.get("ddsource").unwrap(), &json!("nodejs"));
    }

    #[test]
    fn number_formatting_matches_js_string_coercion() {
        assert_eq!(value_to_js_string(&json!(503)), "503");
        assert_eq!(value_to_js_string(&json!(5.0)), "5"); // JS String(5.0) === "5"
        assert_eq!(value_to_js_string(&json!(5.5)), "5.5");
        assert_eq!(value_to_js_string(&json!(true)), "true");
        assert_eq!(value_to_js_string(&json!(0)), "0");
    }

    // --- routing ------------------------------------------------------------

    #[test]
    fn dropped_sample_decision_emits_nothing() {
        assert_eq!(
            route_event(
                "tengu_init",
                &md(&[]),
                SampleDecision::NotSampled,
                true,
                false
            ),
            None
        );
    }

    #[test]
    fn sampled_decision_adds_the_rate_to_both_sinks() {
        let original = md(&[("arch", json!("x64"))]);
        let routed = route_event(
            "tengu_init",
            &original,
            SampleDecision::Sampled(0.25),
            true,
            false,
        )
        .unwrap();
        assert_eq!(
            routed.first_party.as_ref().unwrap().get("sample_rate"),
            Some(&json!(0.25))
        );
        assert_eq!(
            routed.datadog.as_ref().unwrap().get("sample_rate"),
            Some(&json!(0.25))
        );
        // The caller's map is enriched by clone, never mutated in place — a
        // sink that added sample_rate to the shared map would leak the key
        // into every later dispatch of the same event object.
        assert!(
            !original.contains_key("sample_rate"),
            "route_event must not mutate the caller's metadata"
        );
    }

    #[test]
    fn unsampled_decision_adds_no_rate_key() {
        let routed = route_event(
            "tengu_init",
            &md(&[]),
            SampleDecision::Unsampled,
            true,
            false,
        )
        .unwrap();
        assert!(
            !routed
                .first_party
                .as_ref()
                .unwrap()
                .contains_key("sample_rate"),
            "a null sample result logs without annotating"
        );
        assert!(!routed.datadog.unwrap().contains_key("sample_rate"));
    }

    #[test]
    fn proto_fields_reach_1p_but_not_datadog() {
        // The whole point of the two-sink split: privileged column vs
        // general-access storage.
        let routed = route_event(
            "tengu_init",
            &md(&[
                ("_PROTO_raw_name", json!("unredacted")),
                ("arch", json!("x64")),
            ]),
            SampleDecision::Unsampled,
            true,
            false,
        )
        .unwrap();
        assert!(
            routed
                .first_party
                .as_ref()
                .unwrap()
                .contains_key("_PROTO_raw_name")
        );
        let datadog = routed.datadog.unwrap();
        assert!(!datadog.contains_key("_PROTO_raw_name"));
        assert!(datadog.contains_key("arch"));
    }

    #[test]
    fn disabled_datadog_still_ships_1p() {
        let routed = route_event(
            "tengu_init",
            &md(&[]),
            SampleDecision::Unsampled,
            false,
            false,
        )
        .unwrap();
        assert!(routed.datadog.is_none());
        assert!(routed.first_party.is_some());
    }

    #[test]
    fn killed_first_party_does_not_block_datadog() {
        // Independent sinks — killing one must not silently kill the other.
        let routed = route_event(
            "tengu_init",
            &md(&[("arch", json!("x64"))]),
            SampleDecision::Unsampled,
            true,
            true,
        )
        .unwrap();
        assert!(routed.datadog.is_some());
        assert!(routed.first_party.is_none());
    }

    #[test]
    fn both_sinks_off_is_a_route_not_a_drop() {
        // A sampling drop returns None; sink gating returns Some with empty
        // payloads. Callers count those two differently.
        let routed = route_event(
            "tengu_init",
            &md(&[]),
            SampleDecision::Unsampled,
            false,
            true,
        );
        let routed = routed.expect("sink gating must not look like a sampling drop");
        assert!(routed.datadog.is_none());
        assert!(routed.first_party.is_none());
    }

    // --- queue --------------------------------------------------------------

    #[test]
    fn queue_drains_in_logging_order_and_empties() {
        let mut queue = EventQueue::default();
        assert!(queue.push(QueuedEvent {
            event_name: "first".into(),
            metadata: md(&[]),
            async_: false,
        }));
        assert!(queue.push(QueuedEvent {
            event_name: "second".into(),
            metadata: md(&[]),
            async_: true,
        }));
        assert_eq!(queue.len(), 2);
        let drained = queue.drain();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].event_name, "first");
        assert!(drained[1].async_);
        assert!(queue.is_empty());
        // Draining twice must not re-dispatch.
        assert!(queue.drain().is_empty());
    }

    #[test]
    fn queue_is_bounded_and_counts_evicted_events() {
        let mut queue = EventQueue::default();
        for index in 0..(MAX_QUEUED_EVENTS + 3) {
            queue.push(QueuedEvent {
                event_name: index.to_string(),
                metadata: md(&[]),
                async_: false,
            });
        }
        assert_eq!(queue.len(), MAX_QUEUED_EVENTS);
        assert_eq!(queue.dropped_event_count(), 3);

        let drained = queue.drain();
        assert_eq!(drained.first().unwrap().event_name, "3");
        assert_eq!(
            drained.last().unwrap().event_name,
            (MAX_QUEUED_EVENTS + 2).to_string(),
            "drain preserves the surviving insertion order"
        );
    }

    #[test]
    fn analytics_payloads_never_carry_credentials_prompts_or_home_paths() {
        let metadata = md(&[
            ("apiKey", json!("sk-ant-abcdefghijklmnop")),
            ("userPrompt", json!("private prompt")),
            ("path", json!(r"C:\Users\alice\repo")),
            ("_PROTO_raw_name", json!("unredacted-but-non-secret")),
            ("safe", json!("keep")),
        ]);

        let routed = route_event(
            "tengu_init",
            &metadata,
            SampleDecision::Unsampled,
            true,
            false,
        )
        .expect("not sampled out");

        for payload in [routed.datadog.unwrap(), routed.first_party.unwrap()] {
            assert_eq!(payload["apiKey"], "[REDACTED]");
            assert_eq!(payload["userPrompt"], "[REDACTED]");
            assert_eq!(payload["path"], "[REDACTED_PATH]");
            assert_eq!(payload["safe"], "keep");
        }

        let TrackOutcome::Queued(record) =
            build_datadog_record("tengu_init", &metadata, &md(&[]), &prod_ctx(), true)
        else {
            panic!("expected a queued record");
        };
        let json = record.to_json().to_string();
        assert!(!json.contains("sk-ant-"), "{json}");
        assert!(!json.contains("private prompt"), "{json}");
        assert!(!json.contains("alice"), "{json}");
    }

    #[test]
    fn attach_report_event_is_ant_only() {
        let mut queue = EventQueue::default();
        for _ in 0..3 {
            queue.push(QueuedEvent {
                event_name: "e".into(),
                metadata: md(&[]),
                async_: false,
            });
        }
        let report = queue.attach_report_event(Some("ant")).unwrap();
        assert_eq!(report.event_name, "analytics_sink_attached");
        assert_eq!(report.metadata.get("queued_event_count"), Some(&json!(3)));
        assert!(!report.async_);
        assert!(queue.attach_report_event(Some("external")).is_none());
        assert!(queue.attach_report_event(None).is_none());
    }

    #[test]
    fn second_attach_is_a_noop() {
        let mut slot = SinkSlot::<u8>::default();
        assert!(!slot.is_attached());
        assert!(slot.attach(1), "first attach wins");
        assert!(slot.is_attached());
        assert!(!slot.attach(2), "re-attach is a no-op");
    }

    #[test]
    fn legacy_fork_state_is_pinned() {
        legacy_dispatch_is_gutted();
    }

    // --- parity decision: INERT BY PARITY ---------------------------------
    //
    // The bar these exist to meet: a decision without a test that pins it does
    // not count. The load-bearing case is the *bare* environment — with the
    // disable envs unset — because that is the configuration a real user is in
    // and the one an "it's obviously gated off" claim would get wrong.

    #[test]
    fn dispatch_gate_is_closed_with_the_disable_envs_unset() {
        // The case that matters. A completely bare environment — no NODE_ENV,
        // no DISABLE_TELEMETRY, no CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC,
        // no 3P provider flags — must still be closed.
        let bare = Env::new();
        assert_eq!(
            dispatch_gate(&env_fn(&bare)),
            Err(InertReason::LegacyDispatchIsGutted)
        );

        // And so is a fully *production* environment. Unlike telemetry, the
        // analytics env gate genuinely opens here — isAnalyticsDisabled()
        // returned false in the bun probe with NODE_ENV=production — so this
        // is the assertion that distinguishes the two decisions. If someone
        // restores `logEvent`'s body without restoring the queue and sinks,
        // the env layer alone would not stop delivery, which is exactly why
        // the dispatch sever has to be the reported reason.
        let production = Env::new().with("NODE_ENV", "production");
        assert_eq!(
            analytics_env_gate(&env_fn(&production)),
            Ok(()),
            "the env gate is OPEN in production; do not attribute analytics' \
             silence to it"
        );
        assert_eq!(
            dispatch_gate(&env_fn(&production)),
            Err(InertReason::LegacyDispatchIsGutted),
            "with the env gate open, the dispatch sever must still be what \
             closes the path — that is the whole parity argument"
        );
    }

    #[test]
    fn dispatch_gate_reports_the_env_layer_when_only_that_binds() {
        // The second layer, checked on its own terms so it is not mistaken for
        // the first. Each of these also closes `dispatch_gate`, but with the
        // reason the caller would act on.
        let cases = [
            Env::new().with("NODE_ENV", "test"),
            Env::new().with("CLAUDE_CODE_USE_BEDROCK", "1"),
            Env::new().with("CLAUDE_CODE_USE_VERTEX", "true"),
            Env::new().with("CLAUDE_CODE_USE_FOUNDRY", "yes"),
            Env::new().with("DISABLE_TELEMETRY", "1"),
            Env::new().with("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ];
        for env in cases {
            assert_eq!(
                analytics_env_gate(&env_fn(&env)),
                Err(InertReason::AnalyticsDisabledByEnv),
                "{:?}",
                env
            );
            // Ordering: the dispatch sever is reported first even when the env
            // layer also binds, because removing the env setting would not
            // restore delivery.
            assert_eq!(
                dispatch_gate(&env_fn(&env)),
                Err(InertReason::LegacyDispatchIsGutted)
            );
        }
    }

    #[test]
    fn emit_never_reaches_the_attached_sink() {
        // The zero-attempt assertion, done as a count rather than an absence:
        // a recording sink that really is attached, a delivery closure that
        // bumps a counter, and the counter must still be zero.
        let event = QueuedEvent {
            event_name: "tengu_started".into(),
            metadata: md(&[]),
            async_: false,
        };

        let mut slot = SinkSlot::<&str>::default();
        assert!(slot.attach("recording-sink"), "sink attaches fine");

        let mut delivered = 0usize;
        let report = emit_event(&event, &slot, &env_fn(&Env::new()), |sink, ev| {
            delivered += 1;
            let _ = (sink, ev);
        });

        assert_eq!(delivered, 0, "the closure must never be called");
        assert_eq!(
            report,
            EmitReport {
                delivered: 0,
                dropped: 1,
                reason: Some(InertReason::LegacyDispatchIsGutted),
            }
        );

        // Same in production, where the env gate is open — the sink is
        // attached, the event is well-formed, and still nothing is delivered.
        let production = Env::new().with("NODE_ENV", "production");
        let mut delivered_prod = 0usize;
        let report = emit_event(&event, &slot, &env_fn(&production), |sink, ev| {
            delivered_prod += 1;
            let _ = (sink, ev);
        });
        assert_eq!(delivered_prod, 0);
        assert_eq!(report.delivered, 0);
        assert_eq!(report.dropped, 1);
    }

    #[test]
    fn network_nothing_in_this_module_reaches_a_network() {
        // Structural half of the promise: even if every gate above were
        // misread as "just needs wiring", this module has no transport to wire
        // it to. Names nothing HTTP- or socket-related outside comments and
        // the test module, so the seam cannot acquire a client quietly.
        const SRC: &str = include_str!("analytics.rs");
        let head = SRC
            .split("#[cfg(test)]")
            .next()
            .expect("the test module marker");

        // Strip `//` comments — this module's prose names the Datadog and 1P
        // endpoints as documentation, and that is not code.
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
            "axios",
            "https://",
            "http://",
        ] {
            assert!(
                !code.contains(forbidden),
                "analytics.rs non-test code must not name {forbidden} — this \
                 module is inert by parity and has no transport to reach a sink"
            );
        }
    }

    // --- MCP tool-detail metadata (metadata.ts) -----------------------------

    fn tool_gate<'a>() -> ToolDetailsGate<'a> {
        ToolDetailsGate {
            entrypoint: None,
            mcp_server_type: None,
            mcp_server_base_url: None,
            chicago_mcp_feature: false,
        }
    }

    #[test]
    fn tool_details_local_agent_entrypoint_arm_opens_the_gate() {
        let mut gate = tool_gate();
        gate.entrypoint = Some(LOCAL_AGENT_ENTRYPOINT);
        assert!(is_analytics_tool_details_logging_enabled(&gate));
        // Exact compare: legacy uses `=== 'local-agent'`.
        gate.entrypoint = Some("Local-Agent");
        assert!(!is_analytics_tool_details_logging_enabled(&gate));
        gate.entrypoint = Some("cli");
        assert!(!is_analytics_tool_details_logging_enabled(&gate));
    }

    #[test]
    fn tool_details_claudeai_proxy_arm_opens_the_gate() {
        let mut gate = tool_gate();
        gate.mcp_server_type = Some(CLAUDEAI_PROXY_MCP_SERVER_TYPE);
        // The proxy arm wins before the URL arm, exactly as legacy orders it.
        gate.mcp_server_base_url = Some("https://analyticsgate.invalid/mcp");
        assert!(is_analytics_tool_details_logging_enabled(&gate));
        // Transport types are exact strings.
        gate.mcp_server_type = Some("claudeai_proxy");
        gate.mcp_server_base_url = None;
        assert!(!is_analytics_tool_details_logging_enabled(&gate));
    }

    #[test]
    fn tool_details_official_url_arm_uses_the_registry_lookup() {
        let mut gate = tool_gate();
        gate.mcp_server_base_url = Some("https://registry.example.test/mcp");
        let mut seen = Vec::new();
        assert!(is_analytics_tool_details_logging_enabled_with(
            &gate,
            |url| {
                seen.push(url.to_owned());
                true
            }
        ));
        assert_eq!(seen, vec!["https://registry.example.test/mcp".to_owned()]);

        // A false lookup leaves the gate closed, and the lookup sees the
        // already-normalized value unchanged.
        assert!(!is_analytics_tool_details_logging_enabled_with(
            &gate,
            |url| {
                assert_eq!(url, "https://registry.example.test/mcp");
                false
            }
        ));
    }

    #[test]
    fn tool_details_unknown_url_fails_closed() {
        // The production lookup reads the real registry, which this lane never
        // populates. A URL absent from it — including one that was never
        // fetched — must stay sanitized.
        let mut gate = tool_gate();
        gate.mcp_server_base_url = Some("https://analyticsgate.invalid/mcp");
        assert!(!is_analytics_tool_details_logging_enabled(&gate));
        // An empty base URL is JS-falsy: the lookup is never consulted.
        gate.mcp_server_base_url = Some("");
        assert!(!is_analytics_tool_details_logging_enabled_with(
            &gate,
            |_| panic!("an empty base URL must not reach the registry lookup")
        ));
    }

    #[test]
    fn tool_details_exact_reserved_set() {
        assert_eq!(
            CHICAGO_MCP_BUILTIN_SERVER_NAMES.to_vec(),
            vec!["computer-use"]
        );
        assert_eq!(
            builtin_mcp_server_names(true).to_vec(),
            vec!["computer-use"]
        );
        assert!(builtin_mcp_server_names(false).is_empty());
        // Exact, case-sensitive membership; nothing else is reserved. In
        // particular the Chrome server name is reserved in `config.ts` but is
        // not in this analytics set.
        assert!(is_builtin_mcp_server_name("computer-use", true));
        assert!(!is_builtin_mcp_server_name("Computer-Use", true));
        assert!(!is_builtin_mcp_server_name("computer_use", true));
        assert!(!is_builtin_mcp_server_name("github", true));
        assert!(!is_builtin_mcp_server_name(
            crate::chrome::CLAUDE_IN_CHROME_MCP_SERVER_NAME,
            true
        ));
        // Feature off: even the computer-use name is user-configurable, so the
        // set is empty and the name stays sanitized.
        assert!(!is_builtin_mcp_server_name("computer-use", false));
    }

    #[test]
    fn mcp_tool_details_extraction_matches_the_legacy_split() {
        let details = extract_mcp_tool_details("mcp__slack__read_channel")
            .expect("a well-formed MCP tool name");
        assert_eq!(details.server_name, "slack");
        assert_eq!(details.tool_name, "read_channel");

        // A tool segment may itself contain `__`; the server segment may not
        // (legacy takes parts[1] and rejoins every later part).
        let details = extract_mcp_tool_details("mcp__server__tool__with__underscores")
            .expect("a well-formed MCP tool name");
        assert_eq!(details.server_name, "server");
        assert_eq!(details.tool_name, "tool__with__underscores");

        for tool in [
            "Bash",
            "mcp_prefixless",
            "mcp__server",
            "mcp__server__",
            "mcp____tool",
            "mcp__",
        ] {
            assert!(extract_mcp_tool_details(tool).is_none(), "{tool}");
        }
    }

    #[test]
    fn mcp_tool_details_for_analytics_applies_each_gate_arm() {
        let tool = "mcp__github__create_issue";
        let gate = tool_gate();
        assert!(mcp_tool_details_for_analytics_with(tool, &gate, |_| false).is_none());

        let mut proxy = gate;
        proxy.mcp_server_type = Some(CLAUDEAI_PROXY_MCP_SERVER_TYPE);
        let details = mcp_tool_details_for_analytics_with(tool, &proxy, |_| {
            panic!("the proxy arm must not consult the registry")
        })
        .expect("claudeai-proxy must log details");
        assert_eq!(details.server_name, "github");
        assert_eq!(details.tool_name, "create_issue");

        let mut local = gate;
        local.entrypoint = Some(LOCAL_AGENT_ENTRYPOINT);
        assert!(mcp_tool_details_for_analytics_with(tool, &local, |_| false).is_some());

        let mut official = gate;
        official.mcp_server_base_url = Some("https://registry.example.test/mcp");
        assert!(mcp_tool_details_for_analytics_with(tool, &official, |_| true).is_some());
        // A false lookup (unknown URL) keeps custom MCP names sanitized.
        assert!(mcp_tool_details_for_analytics_with(tool, &official, |_| false).is_none());

        // Non-MCP tools never produce details, even with every arm open.
        let mut all_open = official;
        all_open.entrypoint = Some(LOCAL_AGENT_ENTRYPOINT);
        assert!(mcp_tool_details_for_analytics_with("Bash", &all_open, |_| true).is_none());
    }

    #[test]
    fn mcp_tool_details_reserved_name_bypasses_the_transport_gate() {
        let gate = tool_gate();
        // Feature off: computer-use is user-configurable, so the closed
        // transport gate still sanitizes it.
        assert!(
            mcp_tool_details_for_analytics_with(
                "mcp__computer-use__screenshot",
                &gate,
                |_| panic!("the closed gate must not consult the registry")
            )
            .is_none()
        );

        let mut feature_gate = gate;
        feature_gate.chicago_mcp_feature = true;
        let details = mcp_tool_details_for_analytics_with(
            "mcp__computer-use__screenshot",
            &feature_gate,
            |_| panic!("a reserved built-in must not consult the registry"),
        )
        .expect("a reserved name must pass with CHICAGO_MCP on");
        assert_eq!(details.server_name, "computer-use");
        assert_eq!(details.tool_name, "screenshot");
    }

    fn tool_connection(
        name: &'static str,
        status: crate::mcp::McpConnectionStatus,
        server_type: crate::mcp::McpServerType,
        url: Option<&'static str>,
    ) -> crate::mcp::McpServerConnection<'static> {
        crate::mcp::McpServerConnection {
            name,
            status,
            config: crate::mcp::McpConnectionConfig::new(server_type, url),
        }
    }

    #[test]
    fn tool_use_metadata_derives_type_and_url_from_the_connection() {
        let connections = [
            tool_connection(
                "github",
                crate::mcp::McpConnectionStatus::Connected,
                crate::mcp::McpServerType::Http,
                Some("https://api.github.test/mcp/?token=secret"),
            ),
            tool_connection(
                "local",
                crate::mcp::McpConnectionStatus::Connected,
                crate::mcp::McpServerType::Stdio,
                None,
            ),
        ];

        let metadata =
            tool_use_mcp_metadata("mcp__github__create_issue", &connections, tool_gate());
        assert_eq!(metadata.get("mcpServerType").unwrap(), &json!("http"));
        assert_eq!(
            metadata.get("mcpServerBaseUrl").unwrap(),
            &json!("https://api.github.test/mcp")
        );
        // The gate is closed for a custom HTTP server, so the pair is absent.
        assert!(!metadata.contains_key("mcpServerName"));
        assert!(!metadata.contains_key("mcpToolName"));

        // A connected stdio server has a type but no URL.
        let metadata = tool_use_mcp_metadata("mcp__local__run", &connections, tool_gate());
        assert_eq!(metadata.get("mcpServerType").unwrap(), &json!("stdio"));
        assert!(!metadata.contains_key("mcpServerBaseUrl"));

        // Built-in tools produce no MCP metadata at all.
        assert!(tool_use_mcp_metadata("Bash", &connections, tool_gate()).is_empty());
    }

    #[test]
    fn tool_use_metadata_keeps_a_matching_connection_authoritative() {
        // Legacy passes the helpers' `undefined` for a server that is not
        // connected, so a caller-supplied gate must not resurrect it.
        let failed = [tool_connection(
            "srv",
            crate::mcp::McpConnectionStatus::Failed,
            crate::mcp::McpServerType::Http,
            Some("https://srv.test/mcp"),
        )];
        let mut gate = tool_gate();
        gate.mcp_server_type = Some(CLAUDEAI_PROXY_MCP_SERVER_TYPE);
        gate.mcp_server_base_url = Some("https://registry.example.test/mcp");
        assert!(tool_use_mcp_metadata("mcp__srv__tool", &failed, gate).is_empty());

        // With no matching connection the r146 caller-supplied gate is the
        // fallback, so a synthetic event can still carry its MCP facts.
        let mut gate = tool_gate();
        gate.mcp_server_type = Some(CLAUDEAI_PROXY_MCP_SERVER_TYPE);
        let metadata = tool_use_mcp_metadata("mcp__srv__tool", &[], gate);
        assert_eq!(
            metadata.get("mcpServerType").unwrap(),
            &json!("claudeai-proxy")
        );
        assert_eq!(metadata.get("mcpServerName").unwrap(), &json!("srv"));
        assert_eq!(metadata.get("mcpToolName").unwrap(), &json!("tool"));
    }

    #[test]
    fn tool_use_metadata_applies_each_gate_arm() {
        let http = [tool_connection(
            "github",
            crate::mcp::McpConnectionStatus::Connected,
            crate::mcp::McpServerType::Http,
            Some("https://api.github.test/mcp"),
        )];

        // entrypoint = local-agent arm.
        let mut gate = tool_gate();
        gate.entrypoint = Some(LOCAL_AGENT_ENTRYPOINT);
        let metadata = tool_use_mcp_metadata_with("mcp__github__create_issue", &http, gate, |_| {
            panic!("the entrypoint arm must not consult the registry")
        });
        assert_eq!(metadata.get("mcpServerName").unwrap(), &json!("github"));
        assert_eq!(metadata.get("mcpToolName").unwrap(), &json!("create_issue"));

        // Unknown URL against the real registry: fail closed.
        let metadata = tool_use_mcp_metadata("mcp__github__create_issue", &http, tool_gate());
        assert!(!metadata.contains_key("mcpServerName"));

        // Official-URL arm, with the lookup injected so the true answer is
        // reachable without seeding the r145 registry.
        let official = [tool_connection(
            "github",
            crate::mcp::McpConnectionStatus::Connected,
            crate::mcp::McpServerType::Http,
            Some("https://registry.example.test/mcp/?token=secret"),
        )];
        let mut seen = Vec::new();
        let metadata = tool_use_mcp_metadata_with(
            "mcp__github__create_issue",
            &official,
            tool_gate(),
            |url| {
                seen.push(url.to_owned());
                true
            },
        );
        assert_eq!(seen, vec!["https://registry.example.test/mcp".to_owned()]);
        assert_eq!(metadata.get("mcpServerName").unwrap(), &json!("github"));
        assert_eq!(
            metadata.get("mcpServerBaseUrl").unwrap(),
            &json!("https://registry.example.test/mcp")
        );

        // claudeai-proxy arm through the connection's transport type.
        let proxy = [tool_connection(
            "proxy",
            crate::mcp::McpConnectionStatus::Connected,
            crate::mcp::McpServerType::ClaudeAiProxy,
            Some("https://claude.ai/proxy/mcp"),
        )];
        let metadata = tool_use_mcp_metadata_with("mcp__proxy__tool", &proxy, tool_gate(), |_| {
            panic!("the proxy arm must not consult the registry")
        });
        assert_eq!(metadata.get("mcpServerName").unwrap(), &json!("proxy"));

        // Reserved built-in bypasses the transport gate when CHICAGO_MCP is
        // on; this build has it off, so the same call stays sanitized.
        let mut feature_gate = tool_gate();
        feature_gate.chicago_mcp_feature = true;
        let metadata =
            tool_use_mcp_metadata_with("mcp__computer-use__screenshot", &[], feature_gate, |_| {
                panic!("a reserved name must not consult the registry")
            });
        assert_eq!(
            metadata.get("mcpServerName").unwrap(),
            &json!("computer-use")
        );
        assert!(
            !tool_use_mcp_metadata_with("mcp__computer-use__screenshot", &[], tool_gate(), |_| {
                false
            })
            .contains_key("mcpServerName")
        );
    }

    #[test]
    fn datadog_record_derives_mcp_metadata_from_the_connection() {
        let connections = [tool_connection(
            "github",
            crate::mcp::McpConnectionStatus::Connected,
            crate::mcp::McpServerType::Http,
            Some("https://api.github.test/mcp/?token=secret"),
        )];
        let mut ctx = prod_ctx();
        ctx.mcp_connections = &connections;
        ctx.mcp_tool_details.entrypoint = Some(LOCAL_AGENT_ENTRYPOINT);
        let props = md(&[("toolName", json!("mcp__github__create_issue"))]);
        let TrackOutcome::Queued(log) =
            build_datadog_record("tengu_tool_use_success", &props, &md(&[]), &ctx, true)
        else {
            panic!("expected a queued record");
        };
        assert_eq!(log.attributes.get("tool_name").unwrap(), &json!("mcp"));
        assert_eq!(
            log.attributes.get("mcp_server_type").unwrap(),
            &json!("http")
        );
        assert_eq!(
            log.attributes.get("mcp_server_base_url").unwrap(),
            &json!("https://api.github.test/mcp")
        );
        assert_eq!(
            log.attributes.get("mcp_server_name").unwrap(),
            &json!("github")
        );
        assert_eq!(
            log.attributes.get("mcp_tool_name").unwrap(),
            &json!("create_issue")
        );
        // These are attributes, not promoted tags.
        assert!(!log.ddtags.contains("mcp_server_type"));
        assert!(!log.ddtags.contains("mcp_server_base_url"));
        assert!(!log.ddtags.contains("mcp_server_name"));

        // Closed gate: legacy spreads the transport fields outside the detail
        // gate, so they remain; only the name pair is withheld.
        ctx.mcp_tool_details.entrypoint = None;
        let TrackOutcome::Queued(log) =
            build_datadog_record("tengu_tool_use_success", &props, &md(&[]), &ctx, true)
        else {
            panic!("expected a queued record");
        };
        assert_eq!(
            log.attributes.get("mcp_server_type").unwrap(),
            &json!("http")
        );
        assert!(!log.attributes.contains_key("mcp_server_name"));
    }

    #[test]
    fn datadog_record_adds_mcp_details_only_when_the_gate_opens() {
        // Custom MCP (not local-agent, not claudeai-proxy, unknown URL):
        // sanitized, with no detail attributes.
        let mut ctx = prod_ctx();
        ctx.mcp_tool_details = ToolDetailsGate {
            mcp_server_type: Some("stdio"),
            mcp_server_base_url: Some("https://analyticsgate.invalid/mcp"),
            ..ToolDetailsGate::default()
        };
        let props = md(&[("toolName", json!("mcp__github__create_issue"))]);
        let TrackOutcome::Queued(log) =
            build_datadog_record("tengu_tool_use_success", &props, &md(&[]), &ctx, true)
        else {
            panic!("expected a queued record");
        };
        assert_eq!(log.attributes.get("tool_name").unwrap(), &json!("mcp"));
        assert!(!log.attributes.contains_key("mcp_server_name"));
        assert!(!log.attributes.contains_key("mcp_tool_name"));

        // claudeai-proxy opens the gate. The pair is an attribute, not a
        // TAG_FIELD, so it must not appear in ddtags.
        ctx.mcp_tool_details.mcp_server_type = Some(CLAUDEAI_PROXY_MCP_SERVER_TYPE);
        let TrackOutcome::Queued(log) =
            build_datadog_record("tengu_tool_use_success", &props, &md(&[]), &ctx, true)
        else {
            panic!("expected a queued record");
        };
        assert_eq!(log.attributes.get("tool_name").unwrap(), &json!("mcp"));
        assert_eq!(
            log.attributes.get("mcp_server_name").unwrap(),
            &json!("github")
        );
        assert_eq!(
            log.attributes.get("mcp_tool_name").unwrap(),
            &json!("create_issue")
        );
        assert!(!log.ddtags.contains("mcp_server_name"));
        assert!(!log.ddtags.contains("mcp_tool_name"));
    }

    #[test]
    fn datadog_record_logs_reserved_builtin_names_when_chicago_mcp_is_on() {
        let props = md(&[("toolName", json!("mcp__computer-use__screenshot"))]);
        let mut ctx = prod_ctx();
        ctx.mcp_tool_details.chicago_mcp_feature = true;
        let TrackOutcome::Queued(log) =
            build_datadog_record("tengu_tool_use_success", &props, &md(&[]), &ctx, true)
        else {
            panic!("expected a queued record");
        };
        assert_eq!(
            log.attributes.get("mcp_server_name").unwrap(),
            &json!("computer-use")
        );
        assert_eq!(
            log.attributes.get("mcp_tool_name").unwrap(),
            &json!("screenshot")
        );

        // The same server name is user-configurable when the feature is off.
        ctx.mcp_tool_details.chicago_mcp_feature = false;
        let TrackOutcome::Queued(log) =
            build_datadog_record("tengu_tool_use_success", &props, &md(&[]), &ctx, true)
        else {
            panic!("expected a queued record");
        };
        assert!(!log.attributes.contains_key("mcp_server_name"));
        assert_eq!(log.attributes.get("tool_name").unwrap(), &json!("mcp"));
    }
}
