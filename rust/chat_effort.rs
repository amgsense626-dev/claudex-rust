use std::collections::BTreeMap;
use std::sync::Mutex;

use super::{ProviderKind, RichOptions};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum EffortReport {
    #[default]
    Auto,
    Off,
    Requested(String),
    RequestedWithBudget {
        level: String,
        tokens: u64,
    },
    Budget(u64),
    SwitchOnly,
    CustomBody,
    Unavailable,
}

/// One resolved request plan for thinking and effort.
///
/// The report is derived from the same fields the wire adapter will emit, not
/// from a second interpretation of `RichOptions`. Protocol-specific adapters
/// still decide *where* a field goes; this type decides *what* survived
/// resolution (off, a level, a budget, both, or nothing).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EffortPlan {
    pub(crate) level: Option<String>,
    pub(crate) budget: Option<u64>,
    pub(crate) off: bool,
    pub(crate) switch_only: bool,
}

impl EffortPlan {
    pub(crate) fn report(&self) -> EffortReport {
        if self.off {
            return EffortReport::Off;
        }
        match (&self.level, self.budget) {
            (Some(level), Some(tokens)) => EffortReport::RequestedWithBudget {
                level: level.clone(),
                tokens,
            },
            (Some(level), None) => EffortReport::Requested(level.clone()),
            (None, Some(tokens)) => EffortReport::Budget(tokens),
            (None, None) if self.switch_only => EffortReport::SwitchOnly,
            (None, None) => EffortReport::Auto,
        }
    }
}

impl EffortReport {
    pub(crate) fn requested_level(&self) -> Option<&str> {
        match self {
            Self::Requested(level) | Self::RequestedWithBudget { level, .. } => Some(level),
            _ => None,
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::Auto => "auto".into(),
            Self::Off => "off".into(),
            Self::Requested(level) => format!("{level} requested"),
            Self::RequestedWithBudget { level, tokens } => {
                format!("{level} requested · {tokens} token budget")
            }
            Self::Budget(n) => format!("{n} token budget"),
            Self::SwitchOnly => "on (provider-set effort)".into(),
            Self::CustomBody => "custom request".into(),
            Self::Unavailable => "unavailable".into(),
        }
    }

    pub(crate) fn description(&self) -> String {
        match self {
            Self::Auto => "Provider default; no effort level is sent.".into(),
            Self::Off => "Thinking is off for this request.".into(),
            Self::Requested(level) => {
                format!("Request effort: {level}. The provider decides how to apply it.")
            }
            Self::RequestedWithBudget { level, tokens } => {
                format!("Request effort: {level}. Requested thinking budget: {tokens} tokens. The provider decides how to apply them.")
            }
            Self::Budget(n) => format!("Thinking budget on the wire: {n} tokens."),
            Self::SwitchOnly => {
                "Thinking switch only; the provider controls effort. No level is sent.".into()
            }
            Self::CustomBody => "A custom request body overrides the model or thinking parameters; check CLAUDE_CODE_EXTRA_BODY.".into(),
            Self::Unavailable => "Effort is not available for this request.".into(),
        }
    }
}

#[derive(Default)]
pub(super) struct GatewaySupport {
    standard: bool,
    force_switch: bool,
    /// The gateway origin the rejection keys are scoped to. A client is built
    /// for one base URL, but including it in the key keeps the cache honest if
    /// that ever stops being true and keeps two gateways from sharing an entry.
    origin: String,
    rejected: Mutex<BTreeMap<String, EffortRejection>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EffortRejection {
    Field,
    MaxAs(&'static str),
}

impl EffortRejection {
    /// Change only the generated field rejected by the provider. An enum
    /// restriction on `max` has no effect on any other requested level.
    pub(super) fn apply(self, body: &mut Value, field: &str) -> bool {
        let Some(fields) = body.as_object_mut() else {
            return false;
        };
        match self {
            Self::Field => fields.remove(field).is_some(),
            Self::MaxAs(level) if fields.get(field).and_then(Value::as_str) == Some("max") => {
                fields.insert(field.into(), json!(level));
                true
            }
            Self::MaxAs(_) => false,
        }
    }
}

/// The standard/gateway split for one (kind, host) pair.
///
/// `standard` selects the OpenAI enum contract — the two enums that stop at
/// `high` — and `toggle_only` selects the gateway's switch-only mode. This is
/// the ONE place that split is decided: the wire
/// ([`GatewaySupport::for_client`] → `ApiClient::standard_effort` →
/// [`apply_standard`]) and the picker's `Max` capability
/// (`providers::max_effort_reaches_the_wire`) both read this function, so a
/// `Max` label can never promise a level the wire would quietly send as
/// `high`.
pub(super) fn chat_effort_wire(kind: ProviderKind, host: Option<&str>) -> Result<(bool, bool)> {
    if kind == ProviderKind::OpenAiResponses {
        // `/v1/responses` has exactly one effort encoding, so it is always the
        // standard contract (`reasoning.effort`, enum stops at `high`).
        return Ok((true, false));
    }
    if kind != ProviderKind::OpenAiChat {
        return Ok((false, false));
    }
    Ok(
        match std::env::var("CLAUDEX_CHAT_EFFORT_MODE")
            .unwrap_or_default()
            .trim()
        {
            "" | "auto" => (host == Some("api.openai.com"), false),
            "standard" => (true, false),
            "toggle-only" => (false, true),
            _ => bail!("CLAUDEX_CHAT_EFFORT_MODE must be auto, standard or toggle-only"),
        },
    )
}

impl GatewaySupport {
    pub(super) fn for_client(kind: ProviderKind, host: Option<&str>, origin: &str) -> Result<Self> {
        let (standard, force_switch) = chat_effort_wire(kind, host)?;
        Ok(Self {
            standard,
            force_switch,
            origin: origin.to_owned(),
            ..Self::default()
        })
    }

    pub(super) fn is_standard(&self) -> bool {
        self.standard
    }

    /// One rejection is scoped to the (gateway origin, model, field) tuple. The
    /// field is fixed today (`reasoning_effort`), so the key is explicit about
    /// it rather than implicitly keyed on the whole body.
    fn rejection_key(&self, model: &str) -> String {
        format!("{}|{}|reasoning_effort", self.origin, model)
    }

    pub(super) fn rejection(&self, model: &str) -> Option<EffortRejection> {
        if self.force_switch {
            return Some(EffortRejection::Field);
        }
        self.rejected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.rejection_key(model))
            .copied()
    }

    pub(super) fn switch_only(&self, model: &str) -> bool {
        self.rejection(model) == Some(EffortRejection::Field)
    }

    pub(super) fn record_rejection(&self, model: &str, rejection: EffortRejection) {
        self.rejected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(self.rejection_key(model))
            .and_modify(|known| {
                if *known != EffortRejection::Field {
                    *known = rejection;
                }
            })
            .or_insert(rejection);
    }

    /// Forget every cached rejection. Explicit `/effort` changes, model swaps
    /// and provider/config rebuilds call this so one 400 does not downgrade the
    /// client for the rest of its lifetime. The "retry exactly once" semantics
    /// are per request (`ApiClient::send_with_retries`'s `downgraded` slot), not
    /// stored here.
    pub(super) fn clear_rejections(&self) {
        self.rejected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Clear rejections that belong to a different model. Called after a live
    /// model swap so the next request can negotiate from scratch without
    /// discarding unrelated cache entries.
    pub(super) fn clear_rejections_for(&self, model: &str) {
        let key = self.rejection_key(model);
        self.rejected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
    }
}

pub(super) fn explicitly_off(options: &RichOptions) -> bool {
    options.thinking_mode.as_deref() == Some("disabled")
        || options.reasoning_effort.as_deref() == Some("none")
        || crate::config::env_truthy("CLAUDE_CODE_DISABLE_THINKING")
        || (options.thinking_mode.is_none()
            && options.thinking_budget_tokens.is_none()
            && std::env::var("MAX_THINKING_TOKENS").is_ok_and(|raw| {
                !raw.is_empty()
                    && !crate::compact::js_parse_int_radix10(&raw).is_some_and(|n| n > 0)
            }))
}

/// The budget intent shared by every wire.
///
/// - Explicit `adaptive` never carries a budget (legacy discards it).
/// - Explicit `enabled` carries a positive budget, otherwise it is adaptive.
/// - With no mode, `thinking_budget_tokens` is a caller-supplied budget.
/// - `MAX_THINKING_TOKENS` is only a fallback when the caller supplied no
///   budget at all. It is not allowed to override an explicit CLI budget.
pub(super) fn requested_budget(
    options: &RichOptions,
    max_thinking_tokens: Option<i64>,
) -> Option<u64> {
    match options.thinking_mode.as_deref() {
        Some("disabled" | "adaptive") => None,
        Some("enabled") => options.thinking_budget_tokens.filter(|tokens| *tokens > 0),
        Some(_) => None,
        None => options
            .thinking_budget_tokens
            .filter(|tokens| *tokens > 0)
            .or_else(|| {
                max_thinking_tokens
                    .filter(|tokens| *tokens > 0)
                    .map(|tokens| tokens as u64)
            }),
    }
}

/// Resolve the budget after the transport's value has undergone the same
/// provider-specific cap transform as the builder. `max_tokens` here is the
/// canonical request cap; OpenAI-family bodies cap it at 8192.
pub(super) fn effective_request_budget(
    kind: ProviderKind,
    options: &RichOptions,
    max_thinking_tokens: Option<i64>,
    max_tokens: u32,
    minimum: u64,
) -> Option<u64> {
    let requested = requested_budget(options, max_thinking_tokens)?;
    let cap = match kind {
        ProviderKind::OpenAiChat | ProviderKind::OpenAiResponses | ProviderKind::Gemini => {
            max_tokens.min(8192)
        }
        _ => max_tokens,
    };
    if u64::from(cap) <= minimum {
        return None;
    }
    Some(requested.min(u64::from(cap - 1)).max(minimum))
}

/// The level a STANDARD OpenAI wire can actually carry.
///
/// `max` is an application-level choice, not a member of either OpenAI enum:
/// the Chat `reasoning_effort` field and the Responses `reasoning.effort`
/// object both stop at `high` (`none` is the extra value newer models add).
/// Legacy's only effort translation for these wires is
/// `mapEffortToResponsesReasoning` (`openaiResponsesCompat.ts:82-102`), which
/// sends `high` for `max` — `tests/effort_wire_oracle.ts:140` pins
/// `effort === 'max' ? 'high' : …` — and `resolveAppliedEffort` never hands a
/// wire a level above the highest one the model declares.
///
/// Leaving `max` on the wire is not a cosmetic difference: the provider
/// answers `invalid_value`/`unsupported_value`, and
/// [`field_rejected_for`] deliberately does NOT negotiate those codes away (a
/// retry without the field would silently change the request), so every turn
/// fails for a user who picked Max. A live capture on this tree
/// (`.iteration/round-01/probe`) showed `{"effort":"max"}` going out on
/// `/v1/responses` before this mapping existed.
///
/// Only the two standard wires reach here (`ApiClient::standard_effort`). The
/// non-standard Chat gateway keeps `max` through `providers::ChatThinking`, so
/// a gateway that understands the level still receives it.
fn standard_level(options: &RichOptions) -> Result<Option<&str>> {
    if explicitly_off(options) {
        return Ok(Some("none"));
    }
    match options.reasoning_effort.as_deref() {
        // Highest value both OpenAI enums declare. `standard_report` reads the
        // same function, so the report cannot disagree with the request.
        Some("max") => Ok(Some("high")),
        Some(level) if level.parse::<i64>().is_ok() => Ok(Some("high")),
        Some(level @ ("low" | "medium" | "high")) => Ok(Some(level)),
        None => Ok(None),
        Some(other) => bail!("unsupported reasoning_effort: {other}"),
    }
}

pub(super) fn standard_report(
    kind: ProviderKind,
    model: &str,
    options: &RichOptions,
) -> Result<EffortReport> {
    Ok(match standard_level(options)? {
        Some("none") => EffortReport::Off,
        // `(kind, model)` is the same tuple the adapter uses; a non-none level
        // must not be reported as "requested" if the wire omits it.
        Some(level) if super::model_supports_effort_for_provider(model, kind) => {
            EffortReport::Requested(level.into())
        }
        Some(_) => EffortReport::Unavailable,
        None => EffortReport::Auto,
    })
}

pub(super) fn apply_standard(
    kind: ProviderKind,
    model: &str,
    body: &mut Value,
    options: &RichOptions,
) -> Result<()> {
    let fields = body
        .as_object_mut()
        .context("expected a provider request object")?;
    let level = standard_level(options)?;
    // A level used to bypass the capability check, so a non-reasoning model
    // reported `<level> requested` while the wire carried no level at all. Both
    // the report and the encoder read this one predicate now.
    let supports_effort = super::model_supports_effort_for_provider(model, kind);
    match kind {
        ProviderKind::OpenAiChat => {
            fields.remove("enable_thinking");
            fields.remove("thinking_budget");
            if let Some(cap) = fields.remove("max_tokens") {
                fields.insert("max_completion_tokens".into(), cap);
            }
            if let Some(level) = level.filter(|_| supports_effort) {
                fields.insert("reasoning_effort".into(), json!(level));
            } else {
                fields.remove("reasoning_effort");
            }
        }
        ProviderKind::OpenAiResponses => {
            if let Some(level) = level.filter(|_| supports_effort) {
                let mut reasoning = json!({"effort":level});
                if level != "none" {
                    reasoning["summary"] = json!("auto");
                }
                fields.insert("reasoning".into(), reasoning);
            } else {
                fields.remove("reasoning");
            }
        }
        // Every other wire encoded its effort earlier (`thinking_parameters` /
        // `ChatThinking`); reaching here means `standard_effort()` misfired. An
        // error leaves the request unencoded and visible instead of panicking
        // the turn.
        other => bail!("standard effort encoding does not apply to {other:?}"),
    }
    Ok(())
}

/// Clamp a request budget to the wire's actual output cap.
///
/// `Ok(Some(tokens))` is the budget to send: at least `minimum`, and below the
/// cap. `Ok(None)` means the cap cannot hold a valid budget
/// (`max_tokens <= minimum`); the caller must degrade to adaptive/off instead
/// of failing the whole round. A below-minimum budget is clamped *up* to
/// `minimum` — Anthropic Messages (first party, Bedrock, Vertex) uses 1024,
/// every other wire uses 1 — rather than aborting the request.
pub(super) fn bound_budget(budget: u64, limit: &Value, minimum: u64) -> Result<Option<u64>> {
    let cap = limit
        .as_u64()
        .context("thinking budget requires an integer max_tokens")?;
    if cap <= minimum {
        return Ok(None);
    }
    let bounded = budget.min(cap - 1).max(minimum);
    Ok(Some(bounded))
}

pub(super) fn limit_generated_budget(
    kind: ProviderKind,
    wire: &mut Value,
    extra: &serde_json::Map<String, Value>,
    minimum: u64,
) -> Result<()> {
    let field = match kind {
        ProviderKind::OpenAiChat if !extra.contains_key("thinking_budget") => "/thinking_budget",
        k if k.is_anthropic_messages() && !extra.contains_key("thinking") => {
            "/thinking/budget_tokens"
        }
        _ => return Ok(()),
    };
    if let Some(budget) = wire.pointer(field).and_then(Value::as_u64) {
        match bound_budget(budget, &wire["max_tokens"], minimum)? {
            Some(budget) => *wire.pointer_mut(field).unwrap() = json!(budget),
            // No valid budget fits below this cap. Degrade to adaptive/off
            // rather than failing the round: drop the budget-bearing field and
            // let the provider default apply (Chat keeps `enable_thinking`).
            None => {
                let fields = wire
                    .as_object_mut()
                    .context("expected a provider request object")?;
                match kind {
                    ProviderKind::OpenAiChat => {
                        fields.remove("thinking_budget");
                    }
                    _ => {
                        fields.remove("thinking");
                    }
                }
            }
        }
    }
    Ok(())
}

/// Recompute the caller's budget against a retry-replaced output ceiling.
///
/// The adapter clamps the requested budget when it builds the body, so a body
/// reused for a retry still carries the clamp for the *previous* cap. A
/// `max_tokens` context-overflow 400 replaces that cap, so the budget has to be
/// re-derived from the request through the same seam the adapter used. Bodies
/// whose budget the operator supplied (`CLAUDE_CODE_EXTRA_BODY`) are left alone
/// for the same reason [`limit_generated_budget`] skips them.
pub(super) fn rebuild_request_budget(
    kind: ProviderKind,
    wire: &mut Value,
    model: &str,
    options: &RichOptions,
    max_tokens: u32,
    extra: &serde_json::Map<String, Value>,
) -> Result<()> {
    let field = match kind {
        ProviderKind::OpenAiChat if !extra.contains_key("thinking_budget") => "/thinking_budget",
        ProviderKind::Gemini if !extra.contains_key("generationConfig") => {
            "/generationConfig/thinkingConfig/thinkingBudget"
        }
        k if k.is_anthropic_messages() && !extra.contains_key("thinking") => {
            "/thinking/budget_tokens"
        }
        _ => return Ok(()),
    };
    if wire.pointer(field).and_then(Value::as_u64).is_none() {
        return Ok(());
    }
    if let Some(budget) =
        super::providers::effective_thinking_budget(kind, model, max_tokens, options)?
    {
        *wire.pointer_mut(field).expect("budget pointer just read") = json!(budget);
    } else if kind == ProviderKind::Gemini
        && let Some(config) = wire.get_mut("generationConfig").and_then(Value::as_object_mut)
    {
        config.remove("thinkingConfig");
    }
    Ok(())
}

pub(super) fn operator_controls(
    kind: ProviderKind,
    fields: &serde_json::Map<String, Value>,
) -> bool {
    let keys: &[&str] = match kind {
        ProviderKind::OpenAiChat => &[
            "enable_thinking",
            "thinking_budget",
            "reasoning_effort",
            "thinking",
            "reasoning",
        ],
        ProviderKind::OpenAiResponses => &["reasoning"],
        ProviderKind::Gemini => &["generationConfig"],
        _ => &["thinking"],
    };
    fields.contains_key("model") || keys.iter().any(|k| fields.contains_key(*k))
}

pub(super) fn field_rejected(status: u16, body: &str) -> bool {
    field_rejected_for(status, body, "reasoning_effort")
}

/// A value error can still leave the effort field usable. Restrict the retry
/// to a provider-declared list for the exact field. Messages about budgets,
/// tools, or unrelated validation failures keep their original error.
pub(super) fn max_alternative(status: u16, body: &str) -> Option<&'static str> {
    if !matches!(status, 400 | 422) {
        return None;
    }
    let value: Value = serde_json::from_str(body).ok()?;
    let allowed = if let Some(details) = value.get("detail").and_then(Value::as_array) {
        let [error] = details.as_slice() else {
            return None;
        };
        if error["loc"] != json!(["body", "reasoning_effort"])
            || error["type"] != "literal_error"
            || error["input"] != "max"
        {
            return None;
        }
        error.pointer("/ctx/expected")?.as_str()?
    } else {
        let error = value.get("error").unwrap_or(&value);
        if error["param"] != "reasoning_effort"
            || !matches!(
                error["code"].as_str(),
                Some("invalid_value" | "unsupported_value" | "invalid_enum_value")
            )
        {
            return None;
        }
        static LIST: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r"(?i)\b(?:supported values?(?: are)?|expected one of|(?:not|must be) one of)\b",
            )
            .unwrap()
        });
        let message = error["message"].as_str()?;
        &message[LIST.find(message)?.end()..]
    };
    let levels = ["minimal", "low", "medium", "high", "xhigh"];
    let mut highest = None;
    for word in allowed.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        match word {
            "" | "and" | "or" | "none" => continue,
            "max" => return None,
            level => match levels.iter().position(|&known| known == level) {
                Some(rank) => highest = highest.max(Some(rank)),
                None => return None,
            },
        }
    }
    highest.map(|rank| levels[rank])
}

/// Like [`field_rejected`], for a named effort field. Standard Chat rejects
/// `reasoning_effort`; standard Responses rejects the nested `reasoning` object.
pub(super) fn field_rejected_for(status: u16, body: &str, field: &str) -> bool {
    if !matches!(status, 400 | 422) {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    if let Some(items) = value.get("detail").and_then(Value::as_array) {
        return items.len() == 1
            && items[0].get("loc") == Some(&serde_json::json!(["body", field]))
            && matches!(
                items[0]["type"].as_str(),
                Some("extra_forbidden" | "value_error.extra")
            );
    }
    let error = value.get("error").unwrap_or(&value);
    let code = error["code"].as_str().unwrap_or_default();
    if let Some(param) = error["param"].as_str() {
        if param != field {
            return false;
        }
        if matches!(
            code,
            "unsupported_parameter" | "unknown_parameter" | "unrecognized_parameter"
        ) {
            return true;
        }
    }
    if matches!(
        code,
        "unsupported_value" | "invalid_value" | "invalid_enum_value"
    ) {
        return false;
    }
    let Some(msg) = error["message"].as_str() else {
        return false;
    };
    let field = regex::escape(field);
    let pattern = format!(
        r#"(?ix)^\s*(?:
            (?:unknown|unrecognized|unsupported|unexpected)\s+(?:request\s+)?(?:parameter|field|argument)(?:\s+supplied)?\s*[:=]?\s*['"`]?{field}['"`]?
            | (?:the\s+)?(?:parameter\s+)?['"`]?{field}['"`]?\s+(?:is\s+)?(?:not\s+(?:supported|allowed|recognized)|unsupported)(?:\s+(?:by|for|with)\s+(?:this|the)\s+model)?
            | additional\s+properties\s+are\s+not\s+allowed\s*\(\s*['"`]{field}['"`]\s+was\s+unexpected\s*\)
        )\s*[.!]?\s*$"#
    );
    regex::Regex::new(&pattern).is_ok_and(|regex| regex.is_match(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn official_endpoints_use_their_own_effort_contract_without_network_io() {
        use super::super::tests::{built_request_body, local_client};
        use crate::api::{ApiClient, RichMessage};
        use crate::config::ApiFormat;
        let _guard = crate::env_guard::EnvGuard::set_multiple(&[
            ("CLAUDEX_CHAT_EFFORT_MODE", "auto"),
            ("CLAUDE_CODE_DISABLE_THINKING", "0"),
            ("CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING", "1"),
            ("CLAUDE_CODE_EXTRA_BODY", "{}"),
        ]);
        let chat = local_client(ApiFormat::Openai, "https://api.openai.com/v1".into());
        let options = RichOptions {
            thinking_mode: Some("adaptive".into()),
            reasoning_effort: Some("low".into()),
            ..Default::default()
        };
        let messages = [RichMessage::user("check effort")];
        let body = chat.rich_request_body(&messages, &options, true).unwrap();
        let wire = built_request_body(
            chat.request(&body, true, true, Some(&options), None)
                .unwrap(),
        );
        assert_eq!(wire["reasoning_effort"], "low");
        assert_eq!(wire["max_completion_tokens"], 42);
        assert!(wire.get("enable_thinking").is_none() && wire.get("thinking_budget").is_none());
        assert_eq!(
            chat.effort_report(&options),
            EffortReport::Requested("low".into())
        );

        let mut settings = local_client(ApiFormat::Anthropic, "https://api.anthropic.com".into())
            .settings_snapshot();
        settings.model = "claude-opus-4-6".into();
        for (cap, budget, wanted) in [
            (1024, 2048, None),
            (1025, 1023, Some(1024)),
            (1025, 2048, Some(1024)),
        ] {
            settings.max_tokens = Some(cap);
            let client = ApiClient::new(settings.clone()).unwrap();
            let opts = RichOptions {
                thinking_mode: Some("enabled".into()),
                thinking_budget_tokens: Some(budget),
                ..options.clone()
            };
            let body = client.rich_request_body(&messages, &opts, false).unwrap();
            let request = client.request(&body, false, true, Some(&opts), None);
            let report = client.effort_report(&opts);
            if let Some(tokens) = wanted {
                assert_eq!(
                    built_request_body(request.unwrap())["thinking"]["budget_tokens"],
                    tokens
                );
                assert_eq!(
                    report,
                    EffortReport::RequestedWithBudget {
                        level: "low".into(),
                        tokens
                    }
                );
            } else {
                // `max_tokens <= minimum` cannot hold a valid budget: the wire
                // degrades to adaptive/off (no thinking block) while the level
                // still travels through output_config.
                let wire = built_request_body(request.unwrap());
                assert!(wire.get("thinking").is_none(), "{wire}");
                assert_eq!(wire["output_config"]["effort"], "low");
                assert_eq!(report, EffortReport::Requested("low".into()));
            }
        }
    }

    #[test]
    fn standard_wire_omits_effort_for_known_non_reasoning_models() {
        use super::super::tests::{built_request_body, local_client};
        use crate::api::{ApiClient, RichMessage};
        use crate::config::ApiFormat;
        let _guard = crate::env_guard::EnvGuard::set_multiple(&[
            ("CLAUDEX_CHAT_EFFORT_MODE", "auto"),
            ("CLAUDE_CODE_ALWAYS_ENABLE_EFFORT", "0"),
            ("CLAUDE_CODE_DISABLE_THINKING", "0"),
            ("CLAUDE_CODE_EXTRA_BODY", "{}"),
        ]);
        let messages = [RichMessage::user("check effort")];
        let options = RichOptions {
            thinking_mode: Some("adaptive".into()),
            reasoning_effort: Some("high".into()),
            ..Default::default()
        };
        for (format, base) in [
            (ApiFormat::Openai, "https://api.openai.com/v1"),
            (ApiFormat::OpenaiResponses, "https://api.openai.com/v1"),
        ] {
            let mut settings = local_client(format, base.into()).settings_snapshot();
            settings.model = "gpt-4o".into();
            let client = ApiClient::new(settings).unwrap();
            let body = client
                .rich_request_body(&messages, &options, false)
                .unwrap();
            let wire = built_request_body(
                client
                    .request(&body, false, true, Some(&options), None)
                    .unwrap(),
            );
            assert!(wire.get("reasoning_effort").is_none(), "{format:?}: {wire}");
            assert!(wire.get("reasoning").is_none(), "{format:?}: {wire}");
            assert!(wire.get("enable_thinking").is_none(), "{format:?}: {wire}");
            assert!(wire.get("thinking_budget").is_none(), "{format:?}: {wire}");
            assert_eq!(client.effort_report(&options), EffortReport::Unavailable);
        }

        for (format, base) in [
            (ApiFormat::Openai, "https://api.openai.com/v1"),
            (ApiFormat::OpenaiResponses, "https://api.openai.com/v1"),
        ] {
            let mut settings = local_client(format, base.into()).settings_snapshot();
            settings.model = "gpt-5.4".into();
            let client = ApiClient::new(settings).unwrap();
            let body = client
                .rich_request_body(&messages, &options, false)
                .unwrap();
            let wire = built_request_body(
                client
                    .request(&body, false, true, Some(&options), None)
                    .unwrap(),
            );
            assert_eq!(
                client.effort_report(&options),
                EffortReport::Requested("high".into())
            );
            if format == ApiFormat::Openai {
                assert_eq!(wire["reasoning_effort"], "high");
            } else {
                assert_eq!(wire["reasoning"]["effort"], "high");
            }
        }
    }

    /// Both OpenAI enums stop at `high`, so an explicit `max` must reach the
    /// standard wire as `high` — a literal `max` is an invalid enum value the
    /// retry loop will not negotiate away. The mapping is a property of the
    /// WIRE, not of the model name: an unknown chat model gets it too, and a
    /// model with no reasoning support still drops the level entirely.
    #[test]
    fn standard_wire_maps_explicit_max_to_the_top_enum_value() {
        use super::super::tests::{built_request_body, local_client};
        use crate::api::{ApiClient, RichMessage};
        use crate::config::ApiFormat;
        let _guard = crate::env_guard::EnvGuard::set_multiple(&[
            ("CLAUDEX_CHAT_EFFORT_MODE", "auto"),
            ("CLAUDE_CODE_ALWAYS_ENABLE_EFFORT", "0"),
            ("CLAUDE_CODE_DISABLE_THINKING", "0"),
            ("CLAUDE_CODE_EXTRA_BODY", "{}"),
        ]);
        let messages = [RichMessage::user("check effort")];
        let options = RichOptions {
            thinking_mode: Some("adaptive".into()),
            reasoning_effort: Some("max".into()),
            ..Default::default()
        };
        for (format, base, model) in [
            (ApiFormat::Openai, "https://api.openai.com/v1", "gpt-5.4"),
            (
                ApiFormat::Openai,
                "https://api.openai.com/v1",
                "arbitrary-chat-model",
            ),
            (
                ApiFormat::OpenaiResponses,
                "https://api.openai.com/v1",
                "gpt-5.4",
            ),
        ] {
            let mut settings = local_client(format, base.into()).settings_snapshot();
            settings.model = model.into();
            let client = ApiClient::new(settings).unwrap();
            let body = client
                .rich_request_body(&messages, &options, false)
                .unwrap();
            let wire = built_request_body(
                client
                    .request(&body, false, true, Some(&options), None)
                    .unwrap(),
            );
            // The report reads the same mapping, so it names the value the
            // provider will see rather than the level the user typed.
            assert_eq!(
                client.effort_report(&options),
                EffortReport::Requested("high".into()),
                "{model}: {wire}"
            );
            if format == ApiFormat::Openai {
                assert_eq!(wire["reasoning_effort"], "high", "{model}: {wire}");
            } else {
                assert_eq!(wire["reasoning"]["effort"], "high", "{model}: {wire}");
                assert_eq!(wire["reasoning"]["summary"], "auto", "{model}: {wire}");
            }
        }

        let mut settings =
            local_client(ApiFormat::Openai, "https://api.openai.com/v1".into()).settings_snapshot();
        settings.model = "gpt-4o".into();
        let client = ApiClient::new(settings).unwrap();
        let body = client
            .rich_request_body(&messages, &options, false)
            .unwrap();
        let wire = built_request_body(
            client
                .request(&body, false, true, Some(&options), None)
                .unwrap(),
        );
        assert!(wire.get("reasoning_effort").is_none(), "{wire}");
        assert_eq!(client.effort_report(&options), EffortReport::Unavailable);
    }

    /// The value set a standard OpenAI wire can legally receive, and the
    /// streaming body the live loop actually sends (`send_rich` builds
    /// `stream:true`). Pins the invariant rather than one case: whatever the
    /// session resolves — a named level, `max`, `none`, or a numeric
    /// `CLAUDE_CODE_EFFORT_LEVEL` — both standard wires carry one of
    /// `none | low | medium | high`, and the streaming encode is not bypassed.
    #[test]
    fn standard_openai_wires_never_stream_an_out_of_enum_level() {
        use super::super::tests::{built_request_body, local_client};
        use crate::api::{ApiClient, RichMessage};
        use crate::config::ApiFormat;
        let _guard = crate::env_guard::EnvGuard::set_multiple(&[
            ("CLAUDEX_CHAT_EFFORT_MODE", "auto"),
            ("CLAUDE_CODE_ALWAYS_ENABLE_EFFORT", "0"),
            ("CLAUDE_CODE_DISABLE_THINKING", "0"),
            ("CLAUDE_CODE_EXTRA_BODY", "{}"),
        ]);
        let messages = [RichMessage::user("stream effort")];
        let allowed = ["none", "low", "medium", "high"];
        for (format, field) in [
            (ApiFormat::Openai, "reasoning_effort"),
            (ApiFormat::OpenaiResponses, "reasoning"),
        ] {
            let mut settings =
                local_client(format, "https://api.openai.com/v1".into()).settings_snapshot();
            settings.model = "gpt-5.4".into();
            let client = ApiClient::new(settings).unwrap();
            for level in ["none", "low", "medium", "high", "max", "87"] {
                let options = RichOptions {
                    thinking_mode: Some("adaptive".into()),
                    reasoning_effort: Some(level.into()),
                    ..Default::default()
                };
                // `true` = the streaming encode `send_rich` performs.
                let body = client.rich_request_body(&messages, &options, true).unwrap();
                let wire = built_request_body(
                    client
                        .request(&body, true, true, Some(&options), None)
                        .unwrap(),
                );
                let sent = if format == ApiFormat::Openai {
                    wire.get(field).and_then(Value::as_str)
                } else {
                    wire.pointer("/reasoning/effort").and_then(Value::as_str)
                }
                .unwrap_or_else(|| panic!("{format:?}/{level}: effort missing from {wire}"));
                assert!(
                    allowed.contains(&sent),
                    "{format:?}/{level}: out-of-enum level {sent} on the wire: {wire}"
                );
                if level == "max" {
                    assert_eq!(sent, "high", "{format:?}: max must map to high");
                }
                assert_eq!(wire["stream"], json!(true), "{format:?}: not a stream body");
            }
        }
    }

    #[test]
    fn effort_wire_matrix_covers_every_provider_level_and_report() {
        use super::super::tests::{built_request_body, local_client};
        use crate::api::{ApiClient, ProviderKind, RichMessage, StaticTokenSigner};
        use crate::config::ApiFormat;
        use std::sync::Arc;

        let _guard = crate::env_guard::EnvGuard::set_multiple(&[
            ("CLAUDEX_CHAT_EFFORT_MODE", "auto"),
            ("CLAUDE_CODE_ALWAYS_ENABLE_EFFORT", "0"),
            ("CLAUDE_CODE_DISABLE_THINKING", "0"),
            ("CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING", "0"),
            ("CLAUDE_CODE_EXTRA_BODY", "{}"),
            ("MAX_THINKING_TOKENS", ""),
        ]);
        let messages = [RichMessage::user("effort matrix")];

        fn client(kind: ProviderKind, model: &str, base: &str) -> ApiClient {
            let format = match kind {
                ProviderKind::OpenAiResponses => ApiFormat::OpenaiResponses,
                ProviderKind::Anthropic
                | ProviderKind::Bedrock
                | ProviderKind::Vertex
                | ProviderKind::Gemini => ApiFormat::Anthropic,
                ProviderKind::OpenAiChat => ApiFormat::Openai,
            };
            let mut settings = local_client(format, base.into()).settings_snapshot();
            settings.model = model.into();
            settings.max_tokens = Some(32_000);
            let mut client = ApiClient::new_for_provider(settings, kind).unwrap();
            if matches!(kind, ProviderKind::Bedrock | ProviderKind::Vertex) {
                client
                    .set_request_signer(Arc::new(StaticTokenSigner::new("matrix-token").unwrap()));
            }
            client
        }

        fn wire_for(client: &ApiClient, messages: &[RichMessage], options: &RichOptions) -> Value {
            let body = client.rich_request_body(messages, options, false).unwrap();
            built_request_body(
                client
                    .request(&body, false, true, Some(options), None)
                    .unwrap(),
            )
        }

        fn wire_level(kind: ProviderKind, wire: &Value) -> Option<String> {
            let raw = match kind {
                ProviderKind::OpenAiChat => wire.get("reasoning_effort"),
                ProviderKind::OpenAiResponses => wire.pointer("/reasoning/effort"),
                ProviderKind::Anthropic | ProviderKind::Bedrock | ProviderKind::Vertex => {
                    wire.pointer("/output_config/effort")
                }
                ProviderKind::Gemini => None,
            };
            raw.and_then(Value::as_str).map(str::to_owned)
        }

        fn wire_budget(kind: ProviderKind, wire: &Value) -> Option<u64> {
            match kind {
                ProviderKind::OpenAiChat => wire.get("thinking_budget"),
                ProviderKind::Anthropic | ProviderKind::Bedrock | ProviderKind::Vertex => {
                    wire.pointer("/thinking/budget_tokens")
                }
                ProviderKind::Gemini => {
                    wire.pointer("/generationConfig/thinkingConfig/thinkingBudget")
                }
                ProviderKind::OpenAiResponses => None,
            }
            .and_then(Value::as_u64)
        }

        fn wire_enabled(kind: ProviderKind, wire: &Value) -> Option<bool> {
            (kind == ProviderKind::OpenAiChat)
                .then(|| wire.get("enable_thinking").and_then(Value::as_bool))
                .flatten()
        }

        let options = |level: Option<&str>| RichOptions {
            reasoning_effort: level.map(str::to_owned),
            thinking_mode: Some("adaptive".into()),
            ..Default::default()
        };
        let budgeted = |level: &str, tokens: u64| RichOptions {
            reasoning_effort: Some(level.into()),
            thinking_mode: Some("enabled".into()),
            thinking_budget_tokens: Some(tokens),
            ..Default::default()
        };
        // Standard Chat: the exact `reasoning_effort` field, its absence on
        // unsupported models, and the report that describes each request.
        // `max` is not in the Chat enum, so the standard wire carries `high`
        // (see `standard_level`); every other level is sent verbatim.
        for (model, supported) in [("gpt-5.4", true), ("gpt-4o", false)] {
            let client = client(ProviderKind::OpenAiChat, model, "https://api.openai.com/v1");
            for level in ["low", "medium", "high", "max"] {
                let config = options(Some(level));
                let wire = wire_for(&client, &messages, &config);
                let applied = if level == "max" { "high" } else { level };
                if supported {
                    assert_eq!(
                        wire_level(ProviderKind::OpenAiChat, &wire).as_deref(),
                        Some(applied),
                        "{model}/{level}: {wire}"
                    );
                    assert_eq!(
                        client.effort_report(&config),
                        EffortReport::Requested(applied.into()),
                        "{model}/{level}: {wire}"
                    );
                } else {
                    assert!(
                        wire_level(ProviderKind::OpenAiChat, &wire).is_none(),
                        "{wire}"
                    );
                    assert_eq!(
                        client.effort_report(&config),
                        EffortReport::Unavailable,
                        "{model}/{level}: {wire}"
                    );
                }
            }
            for (label, config, wanted) in [
                ("none", options(Some("none")), EffortReport::Off),
                ("auto", options(None), EffortReport::Auto),
            ] {
                let wire = wire_for(&client, &messages, &config);
                if label == "none" && supported {
                    assert_eq!(
                        wire_level(ProviderKind::OpenAiChat, &wire).as_deref(),
                        Some("none"),
                        "{wire}"
                    );
                } else {
                    assert!(
                        wire_level(ProviderKind::OpenAiChat, &wire).is_none(),
                        "{wire}"
                    );
                }
                assert_eq!(
                    client.effort_report(&config),
                    wanted,
                    "{model}/{label}: {wire}"
                );
            }
        }

        // Gateway Chat: levels are visible and `max` now follows the same
        // capability gate as every other level.
        for (model, supported) in [("gateway-model", true), ("gpt-4o", false)] {
            let client = client(ProviderKind::OpenAiChat, model, "http://127.0.0.1:9");
            for level in ["low", "medium", "high", "max"] {
                let config = options(Some(level));
                let wire = wire_for(&client, &messages, &config);
                assert_eq!(wire_enabled(ProviderKind::OpenAiChat, &wire), Some(true));
                if supported {
                    assert_eq!(
                        wire_level(ProviderKind::OpenAiChat, &wire).as_deref(),
                        Some(level)
                    );
                    assert_eq!(
                        client.effort_report(&config),
                        EffortReport::Requested(level.into())
                    );
                } else {
                    assert!(
                        wire_level(ProviderKind::OpenAiChat, &wire).is_none(),
                        "{wire}"
                    );
                    assert_eq!(client.effort_report(&config), EffortReport::Unavailable);
                }
            }
            let none = options(Some("none"));
            let wire = wire_for(&client, &messages, &none);
            assert_eq!(wire_enabled(ProviderKind::OpenAiChat, &wire), Some(false));
            assert_eq!(client.effort_report(&none), EffortReport::Off);
            let auto = options(None);
            let wire = wire_for(&client, &messages, &auto);
            assert_eq!(wire_enabled(ProviderKind::OpenAiChat, &wire), Some(true));
            assert!(
                wire_level(ProviderKind::OpenAiChat, &wire).is_none(),
                "{wire}"
            );
            assert_eq!(client.effort_report(&auto), EffortReport::Auto);
        }

        let gateway = client(
            ProviderKind::OpenAiChat,
            "gateway-model",
            "http://127.0.0.1:9",
        );
        let wire_value = wire_for(&gateway, &messages, &budgeted("high", 2048));
        assert_eq!(
            wire_level(ProviderKind::OpenAiChat, &wire_value).as_deref(),
            Some("high")
        );
        assert_eq!(
            wire_budget(ProviderKind::OpenAiChat, &wire_value),
            Some(2048)
        );
        assert_eq!(
            gateway.effort_report(&budgeted("high", 2048)),
            EffortReport::RequestedWithBudget {
                level: "high".into(),
                tokens: 2048
            }
        );
        let unsupported_gateway = client(ProviderKind::OpenAiChat, "gpt-4o", "http://127.0.0.1:9");
        let wire_value = wire_for(&unsupported_gateway, &messages, &budgeted("high", 2048));
        assert!(
            wire_level(ProviderKind::OpenAiChat, &wire_value).is_none(),
            "{wire_value}"
        );
        assert_eq!(
            wire_budget(ProviderKind::OpenAiChat, &wire_value),
            Some(2048),
            "{wire_value}"
        );
        assert_eq!(
            unsupported_gateway.effort_report(&budgeted("high", 2048)),
            EffortReport::Budget(2048)
        );

        // Responses: standard Chat/Responses now agree on levels and
        // unsupported-model behaviour. `max` becomes `high` for the same
        // enum reason as the Chat wire above.
        for (model, supported) in [("gpt-5.4", true), ("gpt-4o", false)] {
            let client = client(
                ProviderKind::OpenAiResponses,
                model,
                "https://api.openai.com/v1",
            );
            for level in ["low", "medium", "high", "max"] {
                let config = options(Some(level));
                let wire = wire_for(&client, &messages, &config);
                let applied = if level == "max" { "high" } else { level };
                if supported {
                    assert_eq!(
                        wire_level(ProviderKind::OpenAiResponses, &wire).as_deref(),
                        Some(applied),
                        "{model}/{level}: {wire}"
                    );
                    assert_eq!(
                        wire.pointer("/reasoning/summary"),
                        Some(&json!("auto")),
                        "{wire}"
                    );
                    assert_eq!(
                        client.effort_report(&config),
                        EffortReport::Requested(applied.into()),
                        "{model}/{level}: {wire}"
                    );
                } else {
                    assert!(
                        wire_level(ProviderKind::OpenAiResponses, &wire).is_none(),
                        "{wire}"
                    );
                    assert_eq!(client.effort_report(&config), EffortReport::Unavailable);
                }
            }
            for (label, config, wanted) in [
                ("none", options(Some("none")), EffortReport::Off),
                ("auto", options(None), EffortReport::Auto),
            ] {
                let wire = wire_for(&client, &messages, &config);
                if label == "none" && supported {
                    assert_eq!(
                        wire_level(ProviderKind::OpenAiResponses, &wire).as_deref(),
                        Some("none"),
                        "{wire}"
                    );
                } else {
                    assert!(
                        wire_level(ProviderKind::OpenAiResponses, &wire).is_none(),
                        "{wire}"
                    );
                }
                assert_eq!(
                    client.effort_report(&config),
                    wanted,
                    "{model}/{label}: {wire}"
                );
            }
        }

        // Anthropic-family wires: a directly supported level, an
        // effort-unsupported model that still enables thinking, and a model
        // with neither capability.
        for (kind, model, base) in [
            (
                ProviderKind::Anthropic,
                "claude-opus-4-6",
                "https://api.anthropic.com",
            ),
            (
                ProviderKind::Bedrock,
                "claude-sonnet-4-6",
                "https://bedrock-runtime.us-east-1.amazonaws.com",
            ),
            (
                ProviderKind::Vertex,
                "claude-sonnet-4-6",
                "https://us-central1-aiplatform.googleapis.com",
            ),
        ] {
            let client = client(kind, model, base);
            for level in ["low", "medium", "high", "max"] {
                // `max` is an application-level choice: only Opus 4.6 declares
                // `max_effort` on the Anthropic-family wires, so every other
                // model receives the highest level it advertised (`high`).
                let applied = if level == "max" && !model.contains("opus-4-6") {
                    "high"
                } else {
                    level
                };
                let config = options(Some(level));
                let wire = wire_for(&client, &messages, &config);
                assert_eq!(wire_level(kind, &wire).as_deref(), Some(applied), "{wire}");
                assert_eq!(wire_budget(kind, &wire), None, "{wire}");
                assert_eq!(
                    client.effort_report(&config),
                    EffortReport::Requested(applied.into())
                );
            }
            let none = options(Some("none"));
            let wire = wire_for(&client, &messages, &none);
            assert!(wire_level(kind, &wire).is_none() && wire_budget(kind, &wire).is_none());
            assert_eq!(client.effort_report(&none), EffortReport::Off);
            let auto = options(None);
            let wire = wire_for(&client, &messages, &auto);
            assert!(wire_level(kind, &wire).is_none(), "{wire}");
            assert_eq!(client.effort_report(&auto), EffortReport::Auto);
        }

        for (model, generated_budget) in [
            ("claude-sonnet-4-5", Some(31_999)),
            ("claude-haiku-4-5", Some(31_999)),
            ("claude-3-haiku", None),
        ] {
            let client = client(ProviderKind::Anthropic, model, "https://api.anthropic.com");
            for level in ["low", "medium", "high", "max"] {
                let config = options(Some(level));
                let wire = wire_for(&client, &messages, &config);
                assert!(
                    wire_level(ProviderKind::Anthropic, &wire).is_none(),
                    "{model}/{level}: {wire}"
                );
                assert_eq!(
                    wire_budget(ProviderKind::Anthropic, &wire),
                    generated_budget
                );
                assert_eq!(
                    client.effort_report(&config),
                    EffortReport::Unavailable,
                    "{model}/{level}: {wire}"
                );
            }
            let none = options(Some("none"));
            let wire = wire_for(&client, &messages, &none);
            assert!(wire_level(ProviderKind::Anthropic, &wire).is_none());
            assert!(wire_budget(ProviderKind::Anthropic, &wire).is_none());
            assert_eq!(client.effort_report(&none), EffortReport::Off);
            let auto = options(None);
            let wire = wire_for(&client, &messages, &auto);
            assert!(
                wire_level(ProviderKind::Anthropic, &wire).is_none(),
                "{wire}"
            );
            assert_eq!(
                client.effort_report(&auto),
                generated_budget.map_or(EffortReport::Auto, EffortReport::Budget),
                "{model}: {wire}"
            );
        }

        let opus = client(
            ProviderKind::Anthropic,
            "claude-opus-4-6",
            "https://api.anthropic.com",
        );
        let wire_value = wire_for(&opus, &messages, &budgeted("high", 2048));
        assert_eq!(
            wire_level(ProviderKind::Anthropic, &wire_value).as_deref(),
            Some("high")
        );
        assert_eq!(wire_budget(ProviderKind::Anthropic, &wire_value), None);
        assert_eq!(
            opus.effort_report(&budgeted("high", 2048)),
            EffortReport::Requested("high".into())
        );
        let sonnet = client(
            ProviderKind::Anthropic,
            "claude-sonnet-4-5",
            "https://api.anthropic.com",
        );
        let wire_value = wire_for(&sonnet, &messages, &budgeted("high", 2048));
        assert!(wire_level(ProviderKind::Anthropic, &wire_value).is_none());
        assert_eq!(
            wire_budget(ProviderKind::Anthropic, &wire_value),
            Some(2048)
        );
        assert_eq!(
            sonnet.effort_report(&budgeted("high", 2048)),
            EffortReport::Unavailable
        );

        // Gemini: every named level maps onto its fixed budget ladder. A
        // model with no thinking support must report Unavailable rather than
        // pretending the user explicitly disabled thinking.
        let gemini = client(
            ProviderKind::Gemini,
            "gemini-2.5-pro",
            "https://generativelanguage.googleapis.com",
        );
        for (level, tokens) in [
            ("low", 1024u64),
            ("medium", 4096),
            ("high", 8192),
            ("max", 8192),
        ] {
            let config = options(Some(level));
            let wire = wire_for(&gemini, &messages, &config);
            assert_eq!(
                wire_budget(ProviderKind::Gemini, &wire),
                Some(tokens),
                "{level}: {wire}"
            );
            assert_eq!(gemini.effort_report(&config), EffortReport::Budget(tokens));
        }
        for (label, config, wanted) in [
            ("none", options(Some("none")), EffortReport::Off),
            ("auto", options(None), EffortReport::Auto),
        ] {
            let wire = wire_for(&gemini, &messages, &config);
            assert!(wire_budget(ProviderKind::Gemini, &wire).is_none(), "{wire}");
            assert_eq!(gemini.effort_report(&config), wanted, "{label}: {wire}");
        }
        let no_thinking = client(
            ProviderKind::Gemini,
            "claude-3-haiku",
            "https://generativelanguage.googleapis.com",
        );
        for level in ["low", "medium", "high", "max"] {
            let config = options(Some(level));
            let wire = wire_for(&no_thinking, &messages, &config);
            assert!(wire_budget(ProviderKind::Gemini, &wire).is_none(), "{wire}");
            assert_eq!(
                no_thinking.effort_report(&config),
                EffortReport::Unavailable
            );
        }
        let wire_value = wire_for(&no_thinking, &messages, &options(None));
        assert!(
            wire_budget(ProviderKind::Gemini, &wire_value).is_none(),
            "{wire_value}"
        );
        assert_eq!(
            no_thinking.effort_report(&options(None)),
            EffortReport::Auto
        );

        let wire_value = wire_for(&gemini, &messages, &budgeted("high", 2048));
        assert_eq!(wire_budget(ProviderKind::Gemini, &wire_value), Some(8192));
        assert_eq!(
            gemini.effort_report(&budgeted("high", 2048)),
            EffortReport::Budget(8192)
        );
        let budget_only = RichOptions {
            thinking_mode: Some("enabled".into()),
            thinking_budget_tokens: Some(2048),
            ..Default::default()
        };
        let wire_value = wire_for(&gemini, &messages, &budget_only);
        assert!(
            wire_budget(ProviderKind::Gemini, &wire_value).is_none(),
            "{wire_value}"
        );
        assert_eq!(
            gemini.effort_report(&budget_only),
            EffortReport::Unavailable
        );
    }

    #[test]
    fn disabled_thinking_suppresses_effort_and_budget_on_every_wire() {
        use super::super::tests::{built_request_body, local_client};
        use crate::api::{ApiClient, ProviderKind, RichMessage, StaticTokenSigner};
        use crate::config::ApiFormat;
        use std::sync::Arc;

        let _guard = crate::env_guard::EnvGuard::set_multiple(&[
            ("CLAUDEX_CHAT_EFFORT_MODE", "auto"),
            ("CLAUDE_CODE_ALWAYS_ENABLE_EFFORT", "0"),
            ("CLAUDE_CODE_DISABLE_THINKING", "0"),
            ("CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING", "0"),
            ("CLAUDE_CODE_EXTRA_BODY", "{}"),
            ("MAX_THINKING_TOKENS", ""),
        ]);
        let options = RichOptions {
            reasoning_effort: Some("high".into()),
            thinking_mode: Some("disabled".into()),
            thinking_budget_tokens: Some(2048),
            ..Default::default()
        };
        for (kind, model, base) in [
            (
                ProviderKind::Anthropic,
                "claude-opus-4-6",
                "https://api.anthropic.com",
            ),
            (
                ProviderKind::Bedrock,
                "claude-sonnet-4-6",
                "https://bedrock-runtime.us-east-1.amazonaws.com",
            ),
            (
                ProviderKind::Vertex,
                "claude-sonnet-4-6",
                "https://us-central1-aiplatform.googleapis.com",
            ),
            (
                ProviderKind::OpenAiChat,
                "gpt-5.4",
                "https://api.openai.com/v1",
            ),
            (ProviderKind::OpenAiChat, "gpt-5.4", "http://127.0.0.1:9"),
            (
                ProviderKind::OpenAiResponses,
                "gpt-5.4",
                "https://api.openai.com/v1",
            ),
            (
                ProviderKind::Gemini,
                "gemini-2.5-pro",
                "https://generativelanguage.googleapis.com",
            ),
        ] {
            let format = match kind {
                ProviderKind::OpenAiResponses => ApiFormat::OpenaiResponses,
                ProviderKind::OpenAiChat => ApiFormat::Openai,
                _ => ApiFormat::Anthropic,
            };
            let mut settings = local_client(format, base.into()).settings_snapshot();
            settings.model = model.into();
            settings.max_tokens = Some(32_000);
            let mut client = ApiClient::new_for_provider(settings, kind).unwrap();
            if matches!(kind, ProviderKind::Bedrock | ProviderKind::Vertex) {
                client
                    .set_request_signer(Arc::new(StaticTokenSigner::new("matrix-token").unwrap()));
            }
            let body = client
                .rich_request_body(&[RichMessage::user("disabled effort")], &options, false)
                .unwrap();
            let wire = built_request_body(
                client
                    .request(&body, false, true, Some(&options), None)
                    .unwrap(),
            );
            let level = match kind {
                ProviderKind::OpenAiChat => wire.get("reasoning_effort"),
                ProviderKind::OpenAiResponses => wire.pointer("/reasoning/effort"),
                ProviderKind::Anthropic | ProviderKind::Bedrock | ProviderKind::Vertex => {
                    wire.pointer("/output_config/effort")
                }
                ProviderKind::Gemini => None,
            }
            .and_then(Value::as_str);
            assert!(
                level.is_none() || level == Some("none"),
                "{kind:?} kept a disabled level: {wire}"
            );
            assert!(wire.get("thinking").is_none(), "{kind:?}: {wire}");
            assert!(
                wire.pointer("/generationConfig/thinkingConfig").is_none(),
                "{kind:?}: {wire}"
            );
            assert!(wire.get("thinking_budget").is_none(), "{kind:?}: {wire}");
            assert_eq!(
                client.effort_report(&options),
                EffortReport::Off,
                "{kind:?}: {wire}"
            );
        }
    }

    #[test]
    fn chat_effort_rejections_are_local_to_a_single_client_and_model() {
        let first = GatewaySupport::default();
        let other = GatewaySupport::default();
        first.record_rejection("model-a", EffortRejection::Field);
        assert!(first.switch_only("model-a"));
        assert!(!first.switch_only("model-b"));
        assert!(!other.switch_only("model-a"));
    }

    #[test]
    fn chat_effort_rejection_cache_is_scoped_to_the_gateway_and_clearable() {
        let first = GatewaySupport {
            origin: "https://gateway.test/v1".into(),
            ..Default::default()
        };
        let second = GatewaySupport {
            origin: "https://other.test/v1".into(),
            ..Default::default()
        };
        first.record_rejection("model-a", EffortRejection::Field);
        assert!(first.switch_only("model-a"));
        assert!(!second.switch_only("model-a"));
        first.clear_rejections();
        assert!(!first.switch_only("model-a"));
    }

    #[test]
    fn bound_budget_clamps_up_and_reports_when_it_cannot_fit() {
        assert_eq!(bound_budget(10, &json!(100), 1024).unwrap(), None);
        assert_eq!(bound_budget(1023, &json!(2048), 1024).unwrap(), Some(1024));
        assert_eq!(bound_budget(9000, &json!(2048), 1024).unwrap(), Some(2047));
        assert_eq!(bound_budget(9000, &json!(1), 1024).unwrap(), None);
    }

    #[test]
    fn requested_budget_prefers_the_caller_and_never_revives_adaptive() {
        let explicit = |mode: Option<&str>, budget: Option<u64>| RichOptions {
            thinking_mode: mode.map(str::to_owned),
            thinking_budget_tokens: budget,
            ..Default::default()
        };
        assert_eq!(
            requested_budget(&explicit(None, Some(2048)), Some(0)),
            Some(2048)
        );
        assert_eq!(
            requested_budget(&explicit(None, Some(2048)), Some(4096)),
            Some(2048),
            "MAX_THINKING_TOKENS is a fallback, not an override"
        );
        assert_eq!(
            requested_budget(&explicit(None, None), Some(4096)),
            Some(4096)
        );
        assert_eq!(requested_budget(&explicit(None, None), Some(0)), None);
        assert_eq!(
            requested_budget(&explicit(Some("adaptive"), Some(2048)), Some(4096)),
            None,
            "adaptive must not resurrect a budget"
        );
        assert_eq!(
            requested_budget(&explicit(Some("disabled"), Some(2048)), Some(4096)),
            None
        );
        assert_eq!(
            requested_budget(&explicit(Some("enabled"), Some(2048)), Some(0)),
            Some(2048)
        );
    }

    #[test]
    fn effective_budget_uses_the_final_wire_cap() {
        let options = RichOptions {
            thinking_budget_tokens: Some(10_000),
            ..Default::default()
        };
        assert_eq!(
            effective_request_budget(ProviderKind::OpenAiChat, &options, None, 32_000, 1),
            Some(8191),
            "OpenAI-family bodies cap the wire at 8192"
        );
        assert_eq!(
            effective_request_budget(
                ProviderKind::Anthropic,
                &RichOptions {
                    thinking_mode: Some("enabled".into()),
                    thinking_budget_tokens: Some(1023),
                    ..Default::default()
                },
                None,
                2048,
                1024,
            ),
            Some(1024),
            "Anthropic's floor is applied after the cap transform"
        );
        assert_eq!(
            effective_request_budget(ProviderKind::Anthropic, &options, None, 1024, 1024,),
            None,
            "a cap at the floor cannot hold a valid budget"
        );
    }

    #[test]
    fn only_an_explicit_field_rejection_negotiates_compatibility() {
        for status in [400, 422] {
            for error in [
                json!({"param":"reasoning_effort","code":"unsupported_parameter"}),
                json!({"message":"Unknown parameter: 'reasoning_effort'."}),
                json!({"message":"Unrecognized request argument supplied: reasoning_effort"}),
            ] {
                assert!(field_rejected(status, &json!({"error":error}).to_string()));
            }
            assert!(field_rejected(
                status,
                &json!({"detail":[{"loc":["body","reasoning_effort"],"type":"extra_forbidden"}]})
                    .to_string()
            ));
            // Standard Responses rejects the nested `reasoning` object.
            assert!(field_rejected_for(
                status,
                &json!({"error":{"message":"Unknown parameter: 'reasoning'."}}).to_string(),
                "reasoning",
            ));
            assert!(field_rejected_for(
                status,
                &json!({"detail":[{"loc":["body","reasoning"],"type":"extra_forbidden"}]})
                    .to_string(),
                "reasoning",
            ));
        }
        for (s, error) in [
            (
                500,
                json!({"message":"Unknown parameter: reasoning_effort"}),
            ),
            (
                403,
                json!({"param":"reasoning_effort","code":"unsupported_parameter"}),
            ),
            (
                400,
                json!({"message":"unsupported value: high for reasoning_effort"}),
            ),
            (
                400,
                json!({"param":"tools.0.reasoning_effort","code":"unsupported_parameter"}),
            ),
            (
                400,
                json!({"message":"Unknown parameter: 'reasoning_effort_extra'"}),
            ),
            (
                400,
                json!({"message":"Unknown parameter: reasoning_effort.nested"}),
            ),
            (
                400,
                json!({"message":"Unsupported parameter reasoning_effort value 'high'"}),
            ),
            (400, json!({"message":"over budget"})),
        ] {
            assert!(!field_rejected(s, &json!({"error":error}).to_string()));
        }
    }

    #[test]
    fn gateway_max_uses_only_an_advertised_alternative_for_the_exact_field() {
        let openai = |param: &str, message: &str| {
            json!({"error":{"param":param,"code":"unsupported_value","message":message}}).to_string()
        };
        let values = "Unsupported value 'max'. Supported values are: 'none', 'medium', 'xhigh' and 'high'.";
        assert_eq!(max_alternative(400, &openai("reasoning_effort", values)), Some("xhigh"));
        assert_eq!(max_alternative(500, &openai("reasoning_effort", values)), None);
        assert_eq!(max_alternative(400, &openai("tool.reasoning_effort", values)), None);
        for message in [
            "The output token budget is too high.",
            "Supported values are 'max' and 'high'.",
            "Supported values are 'high_cost' and 'normal'.",
            "Supported values are 'none'.",
        ] {
            assert_eq!(max_alternative(400, &openai("reasoning_effort", message)), None);
        }
        let detail = json!({"loc":["body","reasoning_effort"], "type":"literal_error",
                            "input":"max", "ctx":{"expected":"'low', 'medium' or 'high'"}});
        assert_eq!(max_alternative(422, &json!({"detail":[detail]}).to_string()), Some("high"));
        assert_eq!(max_alternative(422, &json!({"detail":[detail, detail]}).to_string()), None);
    }

    #[test]
    fn gemini_max_reserves_answer_tokens_after_a_retry_changes_the_cap() {
        use super::super::tests::{built_request_body, local_client};
        use crate::api::{ApiClient, RichMessage};
        use crate::config::ApiFormat;

        let _environment = crate::env_guard::EnvGuard::set_multiple(&[
            ("CLAUDE_CODE_DISABLE_THINKING", "0"),
            ("CLAUDE_CODE_EXTRA_BODY", "{}"),
        ]);
        let mut settings = local_client(ApiFormat::Anthropic, "http://127.0.0.1:9".into())
            .settings_snapshot();
        settings.model = "gemini-2.5-pro".into();
        settings.max_tokens = Some(32_000);
        let client = ApiClient::new_for_provider(settings, ProviderKind::Gemini).unwrap();
        let options = RichOptions {
            reasoning_effort: Some("max".into()),
            thinking_mode: Some("adaptive".into()),
            ..Default::default()
        };
        let body = client.rich_request_body(&[RichMessage::user("reply")], &options, true).unwrap();
        assert_eq!(client.effort_report(&options), EffortReport::Budget(8192));
        for (retry_cap, output_cap, budget) in [
            (None, 32_000, Some(8192)),
            (Some(8192), 8192, Some(7168)),
            (Some(1500), 1500, Some(750)),
            (Some(255), 255, None),
        ] {
            let wire = built_request_body(client.request(&body, true, true, Some(&options), retry_cap).unwrap());
            let config = &wire["generationConfig"];
            assert_eq!(config["maxOutputTokens"], output_cap);
            assert_eq!(config.pointer("/thinkingConfig/thinkingBudget").and_then(Value::as_u64), budget);
            if budget.is_none() {
                assert!(config.get("thinkingConfig").is_none());
            }
        }
    }

    #[test]
    fn remembered_max_restriction_preserves_other_levels_and_model_scopes() {
        let gateway = GatewaySupport::default();
        let other_gateway = GatewaySupport::default();
        gateway.record_rejection("model-a", EffortRejection::MaxAs("high"));
        let restriction = gateway.rejection("model-a").unwrap();
        assert!(!gateway.switch_only("model-a"));
        assert_eq!(gateway.rejection("model-b"), None);
        assert_eq!(other_gateway.rejection("model-a"), None);
        for level in ["low", "medium", "high", "max"] {
            let mut body = json!({"reasoning_effort":level,"thinking_budget":2000});
            assert_eq!(restriction.apply(&mut body, "reasoning_effort"), level == "max");
            let expected = if level == "max" { "high" } else { level };
            assert_eq!(body, json!({"reasoning_effort":expected,"thinking_budget":2000}));
        }
        gateway.clear_rejections_for("model-a");
        assert_eq!(gateway.rejection("model-a"), None);
    }
}
