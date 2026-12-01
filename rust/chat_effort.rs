use std::collections::BTreeSet;
use std::sync::{LazyLock, Mutex};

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
            Self::Budget(n) => format!("Requested thinking budget: {n} tokens."),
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
    rejected: Mutex<BTreeSet<String>>,
}

impl GatewaySupport {
    pub(super) fn for_client(kind: ProviderKind, host: Option<&str>) -> Result<Self> {
        let mut support = Self::default();
        if kind == ProviderKind::OpenAiChat {
            match std::env::var("CLAUDEX_CHAT_EFFORT_MODE")
                .unwrap_or_default()
                .trim()
            {
                "" | "auto" => support.standard = host == Some("api.openai.com"),
                "standard" => support.standard = true,
                "toggle-only" => support.force_switch = true,
                _ => bail!("CLAUDEX_CHAT_EFFORT_MODE must be auto, standard or toggle-only"),
            }
        }
        Ok(support)
    }

    pub(super) fn is_standard(&self) -> bool {
        self.standard
    }

    pub(super) fn switch_only(&self, model: &str) -> bool {
        self.force_switch
            || self
                .rejected
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(model)
    }

    pub(super) fn record_rejection(&self, model: &str) {
        self.rejected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(model.to_owned());
    }
}

pub(super) fn explicitly_off(options: &RichOptions) -> bool {
    options.thinking_mode.as_deref() == Some("disabled")
        || options.reasoning_effort.as_deref() == Some("none")
        || crate::config::env_truthy("CLAUDE_CODE_DISABLE_THINKING")
        || (options.thinking_mode.is_none()
            && std::env::var("MAX_THINKING_TOKENS").is_ok_and(|raw| {
                !raw.is_empty()
                    && !crate::compact::js_parse_int_radix10(&raw).is_some_and(|n| n > 0)
            }))
}

fn standard_level(options: &RichOptions) -> Result<Option<&str>> {
    if explicitly_off(options) {
        return Ok(Some("none"));
    }
    match options.reasoning_effort.as_deref() {
        Some("max") => Ok(Some("max")),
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
        Some(level) if level == "max" || super::model_supports_effort_for_provider(model, kind) => {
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
    let supports_effort =
        level == Some("max") || super::model_supports_effort_for_provider(model, kind);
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
        _ => unreachable!("only standard Chat and Responses use this encoding"),
    }
    Ok(())
}

pub(super) fn bound_budget(budget: u64, limit: &Value, minimum: u64) -> Result<u64> {
    let cap = limit
        .as_u64()
        .context("thinking budget requires an integer max_tokens")?;
    let bounded = budget.min(cap.saturating_sub(1));
    if bounded < minimum {
        bail!("thinking budget must be at least {minimum} and less than max_tokens ({cap})");
    }
    Ok(bounded)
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
        let budget = bound_budget(budget, &wire["max_tokens"], minimum)?;
        *wire.pointer_mut(field).unwrap() = json!(budget);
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
    if !matches!(status, 400 | 422) {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    if let Some(items) = value.get("detail").and_then(Value::as_array) {
        return items.len() == 1
            && items[0].get("loc") == Some(&serde_json::json!(["body", "reasoning_effort"]))
            && matches!(
                items[0]["type"].as_str(),
                Some("extra_forbidden" | "value_error.extra")
            );
    }
    let error = value.get("error").unwrap_or(&value);
    let code = error["code"].as_str().unwrap_or_default();
    if let Some(param) = error["param"].as_str() {
        if param != "reasoning_effort" {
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
    static UNKNOWN_FIELD: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?ix)^\s*(?:
                (?:unknown|unrecognized|unsupported|unexpected)\s+(?:request\s+)?(?:parameter|field|argument)(?:\s+supplied)?\s*[:=]?\s*['"`]?reasoning_effort['"`]?
                | (?:the\s+)?(?:parameter\s+)?['"`]?reasoning_effort['"`]?\s+(?:is\s+)?(?:not\s+(?:supported|allowed|recognized)|unsupported)(?:\s+(?:by|for|with)\s+(?:this|the)\s+model)?
                | additional\s+properties\s+are\s+not\s+allowed\s*\(\s*['"`]reasoning_effort['"`]\s+was\s+unexpected\s*\)
            )\s*[.!]?\s*$"#,
        )
        .expect("valid gateway validation pattern")
    });
    UNKNOWN_FIELD.is_match(msg)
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
            (1025, 1023, None),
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
                assert!(request.unwrap_err().to_string().contains("at least 1024"));
                assert_eq!(report, EffortReport::Unavailable);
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

    #[test]
    fn standard_wire_preserves_explicit_max_without_model_name_clamping() {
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
            (ApiFormat::Openai, "https://api.openai.com/v1", "gpt-4o"),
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
            assert_eq!(
                client.effort_report(&options),
                EffortReport::Requested("max".into())
            );
            if format == ApiFormat::Openai {
                assert_eq!(wire["reasoning_effort"], "max", "{model}: {wire}");
            } else {
                assert_eq!(wire["reasoning"]["effort"], "max", "{model}: {wire}");
            }
        }
    }

    #[test]
    fn chat_effort_rejections_are_local_to_a_single_client_and_model() {
        let first = GatewaySupport::default();
        let other = GatewaySupport::default();
        first.record_rejection("model-a");
        assert!(first.switch_only("model-a"));
        assert!(!first.switch_only("model-b"));
        assert!(!other.switch_only("model-a"));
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
}
