//! Port of `src/utils/attribution.ts`.
//!
//! Legacy's user-visible commit/PR attribution text is produced here — the
//! `🤖 Generated with [Claude Code](…)` line and the
//! `Co-Authored-By: <model> <noreply@anthropic.com>` trailer
//! (`src/utils/attribution.ts:79-80`). This is *not*
//! `src/utils/commitAttribution.ts`, which tracks attribution *state*
//! (`trackFileModification` at `:402`, `stateToSnapshotMessage` at `:872`).
//!
//! Every function is pure. Legacy reads process-global state directly
//! (`process.env`, `getClientType()`, `getInitialSettings()`, the memoized
//! repo-class cache); here each of those is an explicit field on
//! [`AttributionInputs`](crate::attribution::AttributionInputs) so the branches are testable without env mutation.
//! `src/utils/commitAttribution.ts` — which supplies `isInternalModelRepoCached`
//! and `sanitizeModelName` — and `src/utils/attributionTrailer.ts` are NOT
//! ported; whatever they return enters this module as an input.

use serde_json::Value;

/// `PRODUCT_URL` (`src/constants/product.ts:1`).
pub const PRODUCT_URL: &str = "https://claude.com/claude-code";

/// `CLAUDE_AI_BASE_URL` (`src/constants/product.ts:4`).
pub const CLAUDE_AI_BASE_URL: &str = "https://claude.ai";

/// `CLAUDE_AI_STAGING_BASE_URL` (`src/constants/product.ts:5`).
pub const CLAUDE_AI_STAGING_BASE_URL: &str = "https://claude-ai.staging.ant.dev";

/// `CLAUDE_AI_LOCAL_BASE_URL` (`src/constants/product.ts:6`).
pub const CLAUDE_AI_LOCAL_BASE_URL: &str = "http://localhost:4000";

/// The fallback external repos see for a deployment ID that is not publicly
/// recognized. It is capability-neutral on purpose: committing a vendor-family
/// name here would make attribution depend on which model the account defaults
/// to, which is exactly what the capability layer removes.
pub const FALLBACK_MODEL_NAME: &str = "Claude (unrecognized deployment)";

/// `TERMINAL_OUTPUT_TAGS` (`src/constants/xml.ts:16-23`), whose members are
/// `src/constants/xml.ts:8-13`.
pub const TERMINAL_OUTPUT_TAGS: [&str; 6] = [
    "bash-input",
    "bash-stdout",
    "bash-stderr",
    "local-command-stdout",
    "local-command-stderr",
    "local-command-caveat",
];

/// `AttributionTexts` (`src/utils/attribution.ts:39-42`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributionTexts {
    pub commit: String,
    pub pr: String,
}

/// Classification cached by `isInternalModelRepo()`
/// (`src/utils/commitAttribution.ts:89-108`). `null` (check not yet run) is
/// modelled as [`RepoClass::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum RepoClass {
    Internal,
    /// A remote exists but is not on the `INTERNAL_MODEL_REPOS` allowlist.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    External,
    /// No remote URL at all — not a git repo, or none configured.
    None,
    /// `repoClassCache === null` — the async check has not run yet.
    Unknown,
}

impl RepoClass {
    /// `isInternalModelRepoCached()` (`src/utils/commitAttribution.ts:106-108`).
    pub fn is_internal_cached(self) -> bool {
        self == RepoClass::Internal
    }
}

/// The settings the legacy function pulls out of `getInitialSettings()`
/// (`src/utils/attribution.ts:82`), plus the branch inputs it reads from
/// process state. Field types mirror `src/utils/settings/types.ts:337-365`:
/// `attribution.commit`/`attribution.pr` are optional strings (an empty string
/// is a *value*, and it hides attribution — the `??` at `:87-88` only defaults
/// an absent key), and `includeCoAuthoredBy` is an optional boolean whose
/// documented default is `true`.
#[derive(Debug, Clone)]
pub struct AttributionInputs<'a> {
    /// `process.env.USER_TYPE`.
    pub user_type: Option<&'a str>,
    /// `getClientType()` (`src/bootstrap/state.ts:1069-1071`).
    pub client_type: &'a str,
    /// `process.env.CLAUDE_CODE_REMOTE_SESSION_ID` (`attribution.ts:58`).
    pub remote_session_id: Option<&'a str>,
    /// `process.env.SESSION_INGRESS_URL` (`attribution.ts:60`).
    pub session_ingress_url: Option<&'a str>,
    /// The `isCseShimEnabled()` gate read by `toCompatSessionId`
    /// (`src/bridge/sessionIdCompat.ts:38-42`). Default is enabled.
    pub cse_shim_enabled: bool,
    /// `getMainLoopModel()` (`attribution.ts:73`).
    pub model: &'a str,
    /// `isInternalModelRepoCached()` — repo allowlist, synchronously cached.
    pub repo_class: RepoClass,
    /// `is1mContextDisabled()` (`src/utils/context.ts:39-41`): truthiness of
    /// `CLAUDE_CODE_DISABLE_1M_CONTEXT`. When true, a `[1m]` suffix is not
    /// parsed and display names lose their `(1M context)` tail.
    pub one_m_context_disabled: bool,
    /// Whether a `settings.attribution` object is present at all. Any present
    /// object is truthy, including `{}` — see `attribution.ts:85`.
    pub has_attribution_object: bool,
    /// `settings.attribution.commit`; `None` means the key is absent.
    pub attribution_commit: Option<&'a str>,
    /// `settings.attribution.pr`; `None` means the key is absent.
    pub attribution_pr: Option<&'a str>,
    /// `settings.includeCoAuthoredBy`; `None` means the key is absent.
    pub include_co_authored_by: Option<bool>,
    /// `CLAUDE_CODE_UNDERCOVER`, pre-truthiness-tested. Kept as a bool because
    /// `isEnvTruthy` is ported separately; see [`env_truthy`].
    pub undercover_env: bool,
}

impl<'a> AttributionInputs<'a> {
    /// `isUndercover()` (`src/utils/undercover.ts:28-37`).
    pub fn is_undercover(&self) -> bool {
        if self.user_type != Some("ant") {
            return false;
        }
        if self.undercover_env {
            return true;
        }
        // 'external', 'none' and null all resolve to ON; only 'internal' → OFF.
        self.repo_class != RepoClass::Internal
    }
}

/// `isEnvTruthy` as applied to `CLAUDE_CODE_UNDERCOVER` /
/// `CLAUDE_CODE_DISABLE_1M_CONTEXT` (`src/utils/envUtils.ts:32-37`): the value
/// is lower-cased and trimmed, and only `1`/`true`/`yes`/`on` count as true.
/// An unset or empty variable is false.
pub fn env_truthy(value: Option<&str>) -> bool {
    let Some(raw) = value else {
        return false;
    };
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// `isRemoteSessionLocal` (`src/constants/product.ts:26-34`).
pub fn is_remote_session_local(session_id: Option<&str>, ingress_url: Option<&str>) -> bool {
    session_id.is_some_and(|id| id.contains("_local_"))
        || ingress_url.is_some_and(|url| url.contains("localhost"))
}

/// `isRemoteSessionStaging` (`src/constants/product.ts:12-20`).
pub fn is_remote_session_staging(session_id: Option<&str>, ingress_url: Option<&str>) -> bool {
    session_id.is_some_and(|id| id.contains("_staging_"))
        || ingress_url.is_some_and(|url| url.contains("staging"))
}

/// `getClaudeAiBaseUrl` (`src/constants/product.ts:39-50`): local wins over
/// staging, staging wins over production.
pub fn claude_ai_base_url(session_id: Option<&str>, ingress_url: Option<&str>) -> &'static str {
    if is_remote_session_local(session_id, ingress_url) {
        CLAUDE_AI_LOCAL_BASE_URL
    } else if is_remote_session_staging(session_id, ingress_url) {
        CLAUDE_AI_STAGING_BASE_URL
    } else {
        CLAUDE_AI_BASE_URL
    }
}

/// `toCompatSessionId` (`src/bridge/sessionIdCompat.ts:38-42`). The GrowthBook
/// gate is an argument because it is not ported; legacy defaults it to enabled.
pub fn to_compat_session_id(id: &str, cse_shim_enabled: bool) -> String {
    if !id.starts_with("cse_") || !cse_shim_enabled {
        return id.to_owned();
    }
    format!("session_{}", &id["cse_".len()..])
}

/// `getRemoteSessionUrl` (`src/constants/product.ts:65-76`).
pub fn remote_session_url(
    session_id: &str,
    ingress_url: Option<&str>,
    cse_shim_enabled: bool,
) -> String {
    let compat_id = to_compat_session_id(session_id, cse_shim_enabled);
    let base_url = claude_ai_base_url(Some(&compat_id), ingress_url);
    format!("{base_url}/code/{compat_id}")
}

/// `parseModelContextSuffix` (`src/utils/context.ts:43-76`) against
/// `MODEL_CONTEXT_SUFFIX_PATTERN = /\[(\d+)([km]?)\]$/i`
/// (`src/utils/context.ts:17`). Returns `(base_model, suffix_text)`.
///
/// `suffix_text` is rebuilt from the *parsed* integer, so `[007k]` renders as
/// `[7k]`, and the unit is lower-cased (`context.ts:61-64`). A zero value, an
/// empty base, or a disabled 1M context yields `None`.
///
/// Divergence, deliberate: legacy's `value` is a JS `Number`, so a digit string
/// long enough to exceed `f64::MAX` fails `Number.isFinite` (`context.ts:57`)
/// while anything below it survives; here anything past `u128` is rejected,
/// which is a far smaller window. Values above `1e21` would also stringify as
/// exponential notation in JS. No real model id gets near either.
pub fn parse_model_context_suffix(
    model: &str,
    one_m_context_disabled: bool,
) -> Option<(String, String)> {
    if one_m_context_disabled {
        return None;
    }
    let trimmed = model.trim();
    if !trimmed.ends_with(']') {
        return None;
    }
    // `body` is what sits between the `[` and the final `]`.
    let inner = &trimmed[..trimmed.len() - 1];
    let (digits_and_bracket, unit) = match inner.as_bytes().last() {
        Some(b'k') | Some(b'K') => (&inner[..inner.len() - 1], "k"),
        Some(b'm') | Some(b'M') => (&inner[..inner.len() - 1], "m"),
        _ => (inner, ""),
    };
    let open = digits_and_bracket.rfind('[')?;
    let digits = &digits_and_bracket[open + 1..];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u128 = digits.parse().ok()?;
    if value == 0 {
        return None;
    }
    let base = trimmed[..open].trim();
    if base.is_empty() {
        return None;
    }
    Some((base.to_owned(), format!("[{value}{unit}]")))
}

/// `stripModelContextSuffix` (`src/utils/context.ts:78-80`).
pub fn strip_model_context_suffix(model: &str, one_m_context_disabled: bool) -> String {
    parse_model_context_suffix(model, one_m_context_disabled)
        .map_or_else(|| model.trim().to_owned(), |(base, _)| base)
}

/// `formatContextSuffixForDisplay` (`src/utils/model/model.ts:689-691`): drop
/// the brackets and upper-case, so `[1m]` → `1M`. The caller wraps it as
/// `(1M context)` — the closing paren comes after the word `context`
/// (`model.ts:428`), not after the formatted suffix.
fn format_context_suffix_for_display(suffix: &str) -> String {
    suffix[1..suffix.len() - 1].to_ascii_uppercase()
}

/// The first-party model strings `getModelStrings()` resolves to for the
/// anthropic provider (`src/utils/model/modelStrings.ts:136-145` →
/// `getBuiltinModelStrings` at `:25-31` → the `firstParty` column of
/// `ALL_MODEL_CONFIGS`, `src/utils/model/configs.ts:87-99` and each config
/// constant at `:9-84`). Switch-arm order and labels are
/// `src/utils/model/model.ts:431-453`.
///
/// Bedrock/Vertex/foundry IDs and `applyModelOverrides` are NOT ported, so on
/// those providers legacy would resolve different strings and a real public
/// model would fall through to `None` here exactly as legacy's `default:` arm
/// (`model.ts:454-455`) does for any unmatched name.
const PUBLIC_MODEL_DISPLAY_NAMES: [(&str, &str); 11] = [
    ("claude-opus-4-6", "Opus 4.6"),
    ("claude-opus-4-5-20251101", "Opus 4.5"),
    ("claude-opus-4-1-20250805", "Opus 4.1"),
    ("claude-opus-4-20250514", "Opus 4"),
    ("claude-sonnet-4-6", "Sonnet 4.6"),
    ("claude-sonnet-4-5-20250929", "Sonnet 4.5"),
    ("claude-sonnet-4-20250514", "Sonnet 4"),
    ("claude-3-7-sonnet-20250219", "Sonnet 3.7"),
    ("claude-3-5-sonnet-20241022", "Sonnet 3.5"),
    ("claude-haiku-4-5-20251001", "Haiku 4.5"),
    ("claude-3-5-haiku-20241022", "Haiku 3.5"),
];

/// `getPublicModelDisplayName` (`src/utils/model/model.ts:424-457`).
pub fn public_model_display_name(model: &str, one_m_context_disabled: bool) -> Option<String> {
    let suffix_text = parse_model_context_suffix(model, one_m_context_disabled).map(|(_, s)| s);
    let base_model = strip_model_context_suffix(model, one_m_context_disabled);
    let suffix = match suffix_text {
        Some(text) => format!(" ({} context)", format_context_suffix_for_display(&text)),
        None => String::new(),
    };
    let name = PUBLIC_MODEL_DISPLAY_NAMES
        .iter()
        .find(|(id, _)| *id == base_model)
        .map(|(_, display)| *display)?;
    Some(format!("{name}{suffix}"))
}

/// `getPublicModelName` (`src/utils/model/model.ts:499-505`). Unknown models
/// keep the exact string in parentheses rather than a codename-free alias.
pub fn public_model_name(model: &str, one_m_context_disabled: bool) -> String {
    match public_model_display_name(model, one_m_context_disabled) {
        Some(display) => format!("Claude {display}"),
        None => format!("Claude ({model})"),
    }
}

/// `sanitizeModelName` (`src/utils/commitAttribution.ts:154-168`). Lives here
/// because `getEnhancedPRAttribution` is its only consumer reachable from this
/// module; the rest of `commitAttribution.ts` is unported. Arm order matters —
/// `opus-4-6` before `opus-4`, and so on.
pub fn sanitize_model_name(short_name: &str) -> &'static str {
    for (marker, public) in [
        ("opus-4-6", "claude-opus-4-6"),
        ("opus-4-5", "claude-opus-4-5"),
        ("opus-4-1", "claude-opus-4-1"),
        ("opus-4", "claude-opus-4"),
        ("sonnet-4-6", "claude-sonnet-4-6"),
        ("sonnet-4-5", "claude-sonnet-4-5"),
        ("sonnet-4", "claude-sonnet-4"),
        ("sonnet-3-7", "claude-sonnet-3-7"),
        ("haiku-4-5", "claude-haiku-4-5"),
        ("haiku-3-5", "claude-haiku-3-5"),
    ] {
        if short_name.contains(marker) {
            return public;
        }
    }
    "claude"
}

/// `getAttributionTexts` (`src/utils/attribution.ts:52-98`).
pub fn get_attribution_texts(inputs: &AttributionInputs<'_>) -> AttributionTexts {
    // :53-55 — undercover wins over everything, including remote mode.
    if inputs.user_type == Some("ant") && inputs.is_undercover() {
        return AttributionTexts {
            commit: String::new(),
            pr: String::new(),
        };
    }

    // :57-68 — a remote client substitutes the session URL for both texts, and
    // emits nothing when there is no persistable session.
    if inputs.client_type == "remote" {
        if let Some(remote_session_id) = inputs.remote_session_id {
            if !is_remote_session_local(Some(remote_session_id), inputs.session_ingress_url) {
                let url = remote_session_url(
                    remote_session_id,
                    inputs.session_ingress_url,
                    inputs.cse_shim_enabled,
                );
                return AttributionTexts {
                    commit: url.clone(),
                    pr: url,
                };
            }
        }
        return AttributionTexts {
            commit: String::new(),
            pr: String::new(),
        };
    }

    // :73-80 — the codename leak guard. An unrecognized model in an external
    // repo gets the hardcoded fallback name instead of `getPublicModelName`,
    // which would interpolate the raw model id.
    let is_known_public_model =
        public_model_display_name(inputs.model, inputs.one_m_context_disabled).is_some();
    let model_name = if inputs.repo_class.is_internal_cached() || is_known_public_model {
        public_model_name(inputs.model, inputs.one_m_context_disabled)
    } else {
        FALLBACK_MODEL_NAME.to_owned()
    };
    let default_pr = format!("🤖 Generated with [Claude Code]({PRODUCT_URL})");
    let default_commit = format!("Co-Authored-By: {model_name} <noreply@anthropic.com>");

    // :85-90 — a present `attribution` object short-circuits
    // `includeCoAuthoredBy` entirely, even when both of its keys are absent.
    if inputs.has_attribution_object {
        let commit = match inputs.attribution_commit {
            Some(commit) => commit.to_owned(),
            None => default_commit,
        };
        let pr = match inputs.attribution_pr {
            Some(pr) => pr.to_owned(),
            None => default_pr,
        };
        return AttributionTexts { commit, pr };
    }

    // :93-95 — only an explicit `false` suppresses; `true` and absent both
    // fall through to the defaults.
    if inputs.include_co_authored_by == Some(false) {
        return AttributionTexts {
            commit: String::new(),
            pr: String::new(),
        };
    }

    AttributionTexts {
        commit: default_commit,
        pr: default_pr,
    }
}

/// `isTerminalOutput` (`src/utils/attribution.ts:104-111`).
fn is_terminal_output(content: &str) -> bool {
    TERMINAL_OUTPUT_TAGS
        .iter()
        .any(|tag| content.contains(&format!("<{tag}>")))
}

/// `countUserPromptsInMessages` (`src/utils/attribution.ts:119-162`).
///
/// `messages` is the entry array already filtered to non-sidechain entries
/// (legacy types it structurally at `:120` and filters in
/// `countUserPromptsFromEntries` at `:171-177`, which needs the unported
/// transcript reader).
pub fn count_user_prompts_in_messages(messages: &[Value]) -> usize {
    let mut count = 0;

    for message in messages {
        if message.get("type").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(content) = message.get("message").and_then(|m| m.get("content")) else {
            continue;
        };
        if content.is_null() {
            continue;
        }

        let has_user_text = match content {
            Value::String(text) => {
                if is_terminal_output(text) {
                    continue;
                }
                !text.trim().is_empty()
            }
            Value::Array(blocks) => blocks.iter().any(|block| {
                // `!block || typeof block !== 'object' || !('type' in block)`
                // — `:143-145`.
                let Some(object) = block.as_object() else {
                    return false;
                };
                if !object.contains_key("type") {
                    return false;
                }
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => block
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|text| !is_terminal_output(text)),
                    Some("image") | Some("document") => true,
                    _ => false,
                }
            }),
            _ => false,
        };

        if has_user_text {
            count += 1;
        }
    }

    count
}

/// Extra inputs for [`get_enhanced_pr_attribution`]: the values legacy
/// computes through unported I/O at `attribution.ts:344-349` and `:383-385`.
#[derive(Debug, Clone)]
pub struct EnhancedPrInputs<'a> {
    /// `getPRAttributionData(appState)?.summary.claudePercent` (`:351`).
    /// `Math.round`ed upstream (`commitAttribution.ts:716-717`), so integral.
    pub claude_percent: Option<u32>,
    /// `getTranscriptStats().promptCount` (`:251-282`, unported reader).
    pub prompt_count: u32,
    /// `getTranscriptStats().memoryAccessCount`.
    pub memory_access_count: u32,
    /// `getCanonicalName(getMainLoopModel())` (`:358`) — the short name before
    /// sanitizing.
    pub canonical_model: &'a str,
    /// The AWAITED `isInternalModelRepo()` (`:348`, `:359`, `:383`). This is
    /// deliberately separate from `AttributionInputs::repo_class`, which models
    /// the synchronous *cache* legacy uses at `:76`.
    pub is_internal_repo: bool,
    /// `attributionData` non-null (`:383`).
    pub has_attribution_data: bool,
    /// `feature('COMMIT_ATTRIBUTION')` (`:383`).
    pub feature_commit_attribution: bool,
    /// `buildPRTrailers(attributionData, appState.attribution).join('\n')`
    /// (`:385`) — `src/utils/attributionTrailer.ts` is unported, so a caller
    /// supplies this once it exists. `None` contributes nothing.
    pub pr_trailers: Option<&'a str>,
}

/// `getEnhancedPRAttribution` (`src/utils/attribution.ts:297-393`), minus the
/// `logForDebugging` calls at `:333`, `:340`, `:353`, `:365`, `:387` and `:391`.
pub fn get_enhanced_pr_attribution(
    inputs: &AttributionInputs<'_>,
    pr: &EnhancedPrInputs<'_>,
) -> String {
    // :300-302
    if inputs.user_type == Some("ant") && inputs.is_undercover() {
        return String::new();
    }

    // :304-314 — note the remote branch ignores custom settings entirely.
    if inputs.client_type == "remote" {
        if let Some(remote_session_id) = inputs.remote_session_id {
            if !is_remote_session_local(Some(remote_session_id), inputs.session_ingress_url) {
                return remote_session_url(
                    remote_session_id,
                    inputs.session_ingress_url,
                    inputs.cse_shim_enabled,
                );
            }
        }
        return String::new();
    }

    // :319-321 — truthiness, not `??`: an empty custom `pr` is skipped here and
    // the default attribution is built instead.
    if let Some(custom) = inputs.attribution_pr {
        if !custom.is_empty() {
            return custom.to_owned();
        }
    }

    // :324-326
    if inputs.include_co_authored_by == Some(false) {
        return String::new();
    }

    let default_attribution = format!("🤖 Generated with [Claude Code]({PRODUCT_URL})");

    let claude_percent = pr.claude_percent.unwrap_or(0);
    let prompt_count = pr.prompt_count;
    let memory_access_count = pr.memory_access_count;

    // :357-361 — internal repos keep the real canonical name; external repos
    // get the sanitized public equivalent.
    let short_model_name = if pr.is_internal_repo {
        pr.canonical_model.to_owned()
    } else {
        sanitize_model_name(pr.canonical_model).to_owned()
    };

    // :364-367 — nothing to report, so the plain default.
    if claude_percent == 0 && prompt_count == 0 && memory_access_count == 0 {
        return default_attribution;
    }

    // :370-374
    let mem_suffix = if memory_access_count > 0 {
        let noun = if memory_access_count == 1 {
            "memory"
        } else {
            "memories"
        };
        format!(", {memory_access_count} {noun} recalled")
    } else {
        String::new()
    };
    let summary = format!(
        "🤖 Generated with [Claude Code]({PRODUCT_URL}) ({claude_percent}% {prompt_count}-shotted by {short_model_name}{mem_suffix})"
    );

    // :383-389 — `${summary}\n\n${trailers.join('\n')}`.
    if pr.feature_commit_attribution && pr.is_internal_repo && pr.has_attribution_data {
        if let Some(trailers) = pr.pr_trailers {
            return format!("{summary}\n\n{trailers}");
        }
    }

    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs<'a>(model: &'a str) -> AttributionInputs<'a> {
        AttributionInputs {
            user_type: None,
            client_type: "cli",
            remote_session_id: None,
            session_ingress_url: None,
            cse_shim_enabled: true,
            model,
            repo_class: RepoClass::Unknown,
            one_m_context_disabled: false,
            has_attribution_object: false,
            attribution_commit: None,
            attribution_pr: None,
            include_co_authored_by: None,
            undercover_env: false,
        }
    }

    fn pr_inputs<'a>() -> EnhancedPrInputs<'a> {
        EnhancedPrInputs {
            claude_percent: None,
            prompt_count: 0,
            memory_access_count: 0,
            canonical_model: "claude-opus-4-6",
            is_internal_repo: false,
            has_attribution_data: false,
            feature_commit_attribution: false,
            pr_trailers: None,
        }
    }

    /// `base|suffix`, or `NONE` — keeps the suffix-parse assertions readable.
    fn parse(model: &str, one_m_disabled: bool) -> String {
        match parse_model_context_suffix(model, one_m_disabled) {
            Some((base, suffix)) => format!("{base}|{suffix}"),
            None => "NONE".to_owned(),
        }
    }

    const DEFAULT_PR: &str = "🤖 Generated with [Claude Code](https://claude.com/claude-code)";
    const DEFAULT_COMMIT: &str = "Co-Authored-By: Claude Opus 4.6 <noreply@anthropic.com>";
    const FALLBACK_COMMIT: &str =
        "Co-Authored-By: Claude (unrecognized deployment) <noreply@anthropic.com>";

    #[test]
    fn default_commit_trailer_bytes_are_exact() {
        // attribution.ts:80 with a known public model (model.ts:432-433).
        let texts = get_attribution_texts(&inputs("claude-opus-4-6"));
        assert_eq!(
            texts.commit,
            "Co-Authored-By: Claude Opus 4.6 <noreply@anthropic.com>"
        );
    }

    #[test]
    fn default_pr_line_bytes_are_exact() {
        // attribution.ts:79 + product.ts:1.
        let texts = get_attribution_texts(&inputs("claude-opus-4-6"));
        assert_eq!(texts.pr, DEFAULT_PR);
        // The emoji is one char, so a byte-only check could miss a variant
        // selector; pin both.
        assert_eq!(texts.pr.as_bytes(), DEFAULT_PR.as_bytes());
        assert_eq!(texts.pr.chars().count(), 62);
    }

    #[test]
    fn include_co_authored_by_false_suppresses_both_texts() {
        // attribution.ts:93-95.
        let mut i = inputs("claude-opus-4-6");
        i.include_co_authored_by = Some(false);
        assert_eq!(
            get_attribution_texts(&i),
            AttributionTexts {
                commit: String::new(),
                pr: String::new()
            }
        );
    }

    #[test]
    fn include_co_authored_by_true_and_absent_both_keep_defaults() {
        // The documented default is true (settings/types.ts:359-365), and only
        // an explicit false suppresses.
        let mut truthy = inputs("claude-opus-4-6");
        truthy.include_co_authored_by = Some(true);
        let absent = inputs("claude-opus-4-6");
        assert_eq!(
            get_attribution_texts(&truthy),
            get_attribution_texts(&absent)
        );
        assert!(!get_attribution_texts(&truthy).commit.is_empty());
    }

    #[test]
    fn attribution_object_beats_include_co_authored_by() {
        // attribution.ts:85-90 is reached before :93.
        let mut i = inputs("claude-opus-4-6");
        i.include_co_authored_by = Some(false);
        i.has_attribution_object = true;
        i.attribution_commit = Some("Co-Authored-By: Nobody <n@example.com>");
        let texts = get_attribution_texts(&i);
        assert_eq!(texts.commit, "Co-Authored-By: Nobody <n@example.com>");
        // The absent `pr` key still gets the default, not the suppression.
        assert_eq!(texts.pr, DEFAULT_PR);
    }

    #[test]
    fn empty_attribution_object_yields_both_defaults() {
        // `settings.attribution` is truthy even when `{}` (`:85`), and `??`
        // only substitutes for an absent key (`:87-88`).
        let mut i = inputs("claude-opus-4-6");
        i.has_attribution_object = true;
        assert_eq!(
            get_attribution_texts(&i),
            get_attribution_texts(&inputs("claude-opus-4-6"))
        );
        // …but it still beats includeCoAuthoredBy=false.
        let mut suppressed = i.clone();
        suppressed.include_co_authored_by = Some(false);
        assert_eq!(get_attribution_texts(&suppressed).commit, DEFAULT_COMMIT);
    }

    #[test]
    fn empty_string_commit_hides_only_the_commit() {
        // settings/types.ts:339-345: "Empty string hides attribution."
        let mut i = inputs("claude-opus-4-6");
        i.has_attribution_object = true;
        i.attribution_commit = Some("");
        let texts = get_attribution_texts(&i);
        assert_eq!(texts.commit, "");
        assert_eq!(texts.pr, DEFAULT_PR);
    }

    #[test]
    fn unknown_model_in_external_repo_uses_the_hardcoded_fallback() {
        // attribution.ts:74-78: not cached-internal and not a known public
        // model → FALLBACK_MODEL_NAME, so a codename cannot leak.
        let mut i = inputs("tengu-internal-v3");
        i.repo_class = RepoClass::External;
        let texts = get_attribution_texts(&i);
        assert_eq!(texts.commit, FALLBACK_COMMIT);
        // Only the model name is guarded; the PR line is unchanged.
        assert_eq!(texts.pr, DEFAULT_PR);
    }

    #[test]
    fn unknown_model_in_internal_repo_keeps_the_raw_name() {
        // getPublicModelName's `Claude ({model})` arm (model.ts:504) is used
        // verbatim once the repo is allowlisted.
        let mut i = inputs("tengu-internal-v3");
        i.repo_class = RepoClass::Internal;
        assert_eq!(
            get_attribution_texts(&i).commit,
            "Co-Authored-By: Claude (tengu-internal-v3) <noreply@anthropic.com>"
        );
    }

    #[test]
    fn unconfirmed_repo_class_still_falls_back_externally() {
        // isInternalModelRepoCached() is false until the check runs
        // (commitAttribution.ts:106-108), so `Unknown` behaves like `External`
        // for the leak guard — including `None` (no remote).
        for class in [RepoClass::Unknown, RepoClass::None] {
            let mut i = inputs("tengu-internal-v3");
            i.repo_class = class;
            assert_eq!(
                get_attribution_texts(&i).commit,
                FALLBACK_COMMIT,
                "{class:?}"
            );
        }
    }

    #[test]
    fn model_with_context_suffix_renders_the_display_tail() {
        // attribution.ts:75-78 via model.ts:425-433 + context.ts:61-64.
        let mut i = inputs("claude-opus-4-6[1m]");
        i.repo_class = RepoClass::Internal;
        assert_eq!(
            get_attribution_texts(&i).commit,
            "Co-Authored-By: Claude Opus 4.6 (1M context) <noreply@anthropic.com>"
        );

        // is1mContextDisabled makes the suffix unparseable, so the id no longer
        // matches a public name and the external fallback applies.
        i.one_m_context_disabled = true;
        i.repo_class = RepoClass::External;
        assert_eq!(get_attribution_texts(&i).commit, FALLBACK_COMMIT);

        // …while an internal repo leaks the raw suffixed id instead.
        i.repo_class = RepoClass::Internal;
        assert_eq!(
            get_attribution_texts(&i).commit,
            "Co-Authored-By: Claude (claude-opus-4-6[1m]) <noreply@anthropic.com>"
        );
    }

    #[test]
    fn bare_alias_is_not_a_public_display_name() {
        // Only a full model id matches (model.ts:431-455).
        assert_eq!(
            public_model_display_name("claude-sonnet-4-6[1m]", false).as_deref(),
            Some("Sonnet 4.6 (1M context)")
        );
        assert_eq!(public_model_display_name("sonnet[1m]", false), None);
        assert_eq!(
            public_model_name("sonnet[1m]", false),
            "Claude (sonnet[1m])"
        );
    }

    #[test]
    fn every_public_model_id_maps_to_its_display_name() {
        // model.ts:431-453 over configs.ts:9-84.
        let cases = [
            ("claude-opus-4-6", "Opus 4.6"),
            ("claude-opus-4-5-20251101", "Opus 4.5"),
            ("claude-opus-4-1-20250805", "Opus 4.1"),
            ("claude-opus-4-20250514", "Opus 4"),
            ("claude-sonnet-4-6", "Sonnet 4.6"),
            ("claude-sonnet-4-5-20250929", "Sonnet 4.5"),
            ("claude-sonnet-4-20250514", "Sonnet 4"),
            ("claude-3-7-sonnet-20250219", "Sonnet 3.7"),
            ("claude-3-5-sonnet-20241022", "Sonnet 3.5"),
            ("claude-haiku-4-5-20251001", "Haiku 4.5"),
            ("claude-3-5-haiku-20241022", "Haiku 3.5"),
        ];
        assert_eq!(cases.len(), PUBLIC_MODEL_DISPLAY_NAMES.len());
        for (id, display) in cases {
            assert_eq!(
                public_model_name(id, false),
                format!("Claude {display}"),
                "{id}"
            );
            assert_eq!(
                get_attribution_texts(&inputs(id)).commit,
                format!("Co-Authored-By: Claude {display} <noreply@anthropic.com>")
            );
        }
    }

    #[test]
    fn undercover_builds_emit_no_text_at_all() {
        // attribution.ts:53-55 and :300-302. Only an `ant` build can be
        // undercover (undercover.ts:29).
        let mut i = inputs("claude-opus-4-6");
        i.user_type = Some("ant");
        assert!(i.is_undercover(), "an unconfirmed repo class is ON");
        let texts = get_attribution_texts(&i);
        assert_eq!(texts.commit, "");
        assert_eq!(texts.pr, "");
        assert_eq!(get_enhanced_pr_attribution(&i, &pr_inputs()), "");

        // A positively-confirmed internal repo turns it OFF.
        i.repo_class = RepoClass::Internal;
        assert!(!i.is_undercover());
        assert!(!get_attribution_texts(&i).commit.is_empty());

        // CLAUDE_CODE_UNDERCOVER overrides that confirmation.
        i.undercover_env = true;
        assert!(i.is_undercover());
        assert_eq!(get_attribution_texts(&i).commit, "");

        // A non-ant build can never be undercover, even with the var set.
        let mut external = inputs("claude-opus-4-6");
        external.user_type = Some("external");
        external.undercover_env = true;
        assert!(!external.is_undercover());
    }

    #[test]
    fn env_truthy_matches_the_legacy_value_set() {
        // envUtils.ts:32-37.
        for truthy in ["1", " TRUE ", "yes", "On"] {
            assert!(env_truthy(Some(truthy)), "{truthy}");
        }
        for falsy in ["", "0", "nope", "false", "off", "no"] {
            assert!(!env_truthy(Some(falsy)), "{falsy}");
        }
        assert!(!env_truthy(None));
    }

    #[test]
    fn remote_client_replaces_both_texts_with_the_session_url() {
        // attribution.ts:57-68.
        let mut i = inputs("claude-opus-4-6");
        i.client_type = "remote";
        i.remote_session_id = Some("session_abc");
        let texts = get_attribution_texts(&i);
        assert_eq!(texts.commit, "https://claude.ai/code/session_abc");
        assert_eq!(texts.pr, "https://claude.ai/code/session_abc");
    }

    #[test]
    fn remote_client_custom_settings_are_ignored() {
        // The remote branch returns before :85, so a custom commit never
        // reaches it.
        let mut i = inputs("claude-opus-4-6");
        i.client_type = "remote";
        i.remote_session_id = Some("session_abc");
        i.has_attribution_object = true;
        i.attribution_commit = Some("mine");
        assert_eq!(
            get_attribution_texts(&i).commit,
            "https://claude.ai/code/session_abc"
        );
    }

    #[test]
    fn remote_client_without_a_persistable_session_emits_nothing() {
        // No session id at all (`:67`), and a `_local_` id skipped at `:62`.
        let mut i = inputs("claude-opus-4-6");
        i.client_type = "remote";
        assert_eq!(get_attribution_texts(&i).commit, "");
        assert_eq!(get_attribution_texts(&i).pr, "");
        i.remote_session_id = Some("cse_local_abc");
        assert_eq!(get_attribution_texts(&i).commit, "");
        assert_eq!(get_enhanced_pr_attribution(&i, &pr_inputs()), "");
        // An ingress URL containing localhost is the other skip condition.
        i.remote_session_id = Some("session_abc");
        i.session_ingress_url = Some("http://localhost:4000");
        assert_eq!(get_attribution_texts(&i).commit, "");
        assert_eq!(get_enhanced_pr_attribution(&i, &pr_inputs()), "");
    }

    #[test]
    fn remote_session_url_retags_and_selects_base() {
        // sessionIdCompat.ts:38-42 + product.ts:39-50,65-76.
        assert_eq!(
            remote_session_url("cse_deadbeef", None, true),
            "https://claude.ai/code/session_deadbeef"
        );
        // Gate off → no re-tag.
        assert_eq!(
            remote_session_url("cse_deadbeef", None, false),
            "https://claude.ai/code/cse_deadbeef"
        );
        // Non-cse ids are untouched.
        assert_eq!(to_compat_session_id("session_x", true), "session_x");
        assert_eq!(
            remote_session_url("cse_staging_x", None, true),
            "https://claude-ai.staging.ant.dev/code/session_staging_x"
        );
        // The retagged id still contains `_local_` (the separator underscore
        // survives `cse_`→`session_`), so the local base is selected. In the
        // real caller such an id never gets here: `attribution.ts:62` tests the
        // ORIGINAL id and skips local sessions outright.
        assert_eq!(
            remote_session_url("cse_local_x", None, true),
            "http://localhost:4000/code/session_local_x"
        );
        // An ingress localhost URL forces the local base regardless.
        assert_eq!(
            remote_session_url("session_x", Some("http://localhost:9"), true),
            "http://localhost:4000/code/session_x"
        );
    }

    #[test]
    fn enhanced_pr_summary_bytes_are_exact() {
        // attribution.ts:374.
        let mut pr = pr_inputs();
        pr.claude_percent = Some(93);
        pr.prompt_count = 3;
        pr.memory_access_count = 2;
        pr.is_internal_repo = true;
        assert_eq!(
            get_enhanced_pr_attribution(&inputs("claude-opus-4-6"), &pr),
            "🤖 Generated with [Claude Code](https://claude.com/claude-code) (93% 3-shotted by claude-opus-4-6, 2 memories recalled)"
        );
    }

    #[test]
    fn enhanced_pr_memory_suffix_pluralizes_and_omits_zero() {
        // attribution.ts:370-373.
        let i = inputs("claude-opus-4-6");
        let mut pr = pr_inputs();
        pr.is_internal_repo = true;
        pr.prompt_count = 1;
        pr.memory_access_count = 1;
        assert!(get_enhanced_pr_attribution(&i, &pr).ends_with(", 1 memory recalled)"));
        pr.memory_access_count = 0;
        assert!(get_enhanced_pr_attribution(&i, &pr).ends_with("1-shotted by claude-opus-4-6)"));
        pr.claude_percent = Some(5);
        pr.prompt_count = 0;
        assert!(get_enhanced_pr_attribution(&i, &pr).contains("(5% 0-shotted"));
    }

    #[test]
    fn enhanced_pr_sanitizes_the_model_name_for_external_repos() {
        // attribution.ts:357-361 → commitAttribution.ts:154-168.
        let mut pr = pr_inputs();
        pr.claude_percent = Some(50);
        pr.is_internal_repo = false;
        assert_eq!(
            get_enhanced_pr_attribution(&inputs("claude-opus-4-6"), &pr),
            "🤖 Generated with [Claude Code](https://claude.com/claude-code) (50% 0-shotted by claude-opus-4-6)"
        );
        pr.canonical_model = "capybara-v3-fast";
        assert!(get_enhanced_pr_attribution(&inputs("x"), &pr).contains("by claude)"));
        assert_eq!(sanitize_model_name("opus-4-5-preview"), "claude-opus-4-5");
        // Arm order: `opus-4-6` must be tested before `opus-4`.
        assert_eq!(sanitize_model_name("opus-4-6"), "claude-opus-4-6");
        assert_eq!(sanitize_model_name("sonnet-4-5"), "claude-sonnet-4-5");
        assert_eq!(sanitize_model_name("haiku-3-5"), "claude-haiku-3-5");
    }

    #[test]
    fn enhanced_pr_async_internal_flag_not_the_cache_decides_the_name() {
        // :348/:359 await isInternalModelRepo(); :76 uses the cache. A repo the
        // async check confirms but the cache has not picked up yet still gets
        // the unsanitized name here.
        let mut i = inputs("claude-opus-4-6");
        i.repo_class = RepoClass::Unknown;
        let mut pr = pr_inputs();
        pr.claude_percent = Some(1);
        pr.is_internal_repo = true;
        pr.canonical_model = "capybara-v3-fast";
        assert!(get_enhanced_pr_attribution(&i, &pr).contains("by capybara-v3-fast)"));
    }

    #[test]
    fn enhanced_pr_with_no_stats_returns_the_plain_default() {
        // attribution.ts:364-367 — percent is `?? 0`, so all-zero means no data.
        assert_eq!(
            get_enhanced_pr_attribution(&inputs("claude-opus-4-6"), &pr_inputs()),
            DEFAULT_PR
        );
    }

    #[test]
    fn enhanced_pr_custom_text_short_circuits_everything() {
        // attribution.ts:319-321.
        let mut i = inputs("claude-opus-4-6");
        i.attribution_pr = Some("shipped by hand");
        let mut pr = pr_inputs();
        pr.prompt_count = 7;
        assert_eq!(get_enhanced_pr_attribution(&i, &pr), "shipped by hand");
    }

    #[test]
    fn enhanced_pr_empty_custom_text_falls_through_unlike_get_attribution_texts() {
        // :319 tests truthiness where :88 uses `??`, so an empty custom pr is
        // *returned* by get_attribution_texts but ignored here.
        let mut i = inputs("claude-opus-4-6");
        i.has_attribution_object = true;
        i.attribution_pr = Some("");
        assert_eq!(get_attribution_texts(&i).pr, "");
        assert_eq!(get_enhanced_pr_attribution(&i, &pr_inputs()), DEFAULT_PR);
    }

    #[test]
    fn enhanced_pr_co_authored_by_false_returns_empty() {
        // attribution.ts:324-326.
        let mut i = inputs("claude-opus-4-6");
        i.include_co_authored_by = Some(false);
        let mut pr = pr_inputs();
        pr.prompt_count = 4;
        assert_eq!(get_enhanced_pr_attribution(&i, &pr), "");
    }

    #[test]
    fn enhanced_pr_trailers_only_attach_for_internal_feature_flagged_runs() {
        // attribution.ts:383-389.
        let i = inputs("claude-opus-4-6");
        let mut pr = pr_inputs();
        pr.prompt_count = 2;
        pr.is_internal_repo = true;
        pr.has_attribution_data = true;
        pr.feature_commit_attribution = true;
        pr.pr_trailers = Some("Co-Authored-By: X\nReviewed-by: Y");
        assert_eq!(
            get_enhanced_pr_attribution(&i, &pr),
            format!(
                "{DEFAULT_PR} (0% 2-shotted by claude-opus-4-6)\n\nCo-Authored-By: X\nReviewed-by: Y"
            )
        );

        // Feature off → no trailer block.
        pr.feature_commit_attribution = false;
        assert!(!get_enhanced_pr_attribution(&i, &pr).contains("Reviewed-by"));
        // Internal repo required.
        pr.feature_commit_attribution = true;
        pr.is_internal_repo = false;
        assert!(!get_enhanced_pr_attribution(&i, &pr).contains("Reviewed-by"));
        // Attribution data required.
        pr.is_internal_repo = true;
        pr.has_attribution_data = false;
        assert!(!get_enhanced_pr_attribution(&i, &pr).contains("Reviewed-by"));
        // Trailers absent → nothing appended, not even the blank line.
        pr.has_attribution_data = true;
        pr.pr_trailers = None;
        assert_eq!(
            get_enhanced_pr_attribution(&i, &pr),
            format!("{DEFAULT_PR} (0% 2-shotted by claude-opus-4-6)")
        );
    }

    #[test]
    fn counts_user_prompts_and_skips_terminal_output() {
        // attribution.ts:119-162 with xml.ts:16-23.
        let messages: Vec<Value> = serde_json::from_str(
            r#"[
              {"type":"user","message":{"content":"hello"}},
              {"type":"user","message":{"content":"   "}},
              {"type":"user","message":{"content":"<bash-stdout>ran it</bash-stdout>"}},
              {"type":"user","message":{"content":"<bash-input>ls</bash-input>"}},
              {"type":"user","message":{"content":"<local-command-stdout>x</local-command-stdout>"}},
              {"type":"user","message":{"content":"<local-command-stderr>x</local-command-stderr>"}},
              {"type":"user","message":{"content":"<local-command-caveat>x</local-command-caveat>"}},
              {"type":"user","message":{"content":"<bash-stderr>x</bash-stderr>"}},
              {"type":"user","message":{"content":[{"type":"text","text":"real"},{"type":"text","text":"more"}]}},
              {"type":"user","message":{"content":[{"type":"tool_result","content":"nope"}]}},
              {"type":"user","message":{"content":[{"type":"image"}]}},
              {"type":"user","message":{"content":[{"type":"document"}]}},
              {"type":"user","message":{"content":[]}},
              {"type":"user","message":{"content":""}},
              {"type":"user","message":{"content":null}},
              {"type":"user"},
              {"type":"assistant","message":{"content":"hi"}},
              {"type":"user","message":{"content":[{"no_type":true}]}},
              {"type":"user","message":{"content":[{"type":"text","text":42}]}},
              {"type":"user","message":{"content":[{"type":"text"}]}},
              {"type":"user","message":{"content":[{"type":"text","text":"<bash-input>a</bash-input>"}]}},
              {"type":"user","message":{"content":42}},
              {"type":"user","message":{"content":{"a":1}}},
              {"type":"user","message":null},
              {"message":{"content":"no type"}}
            ]"#,
        )
        .unwrap();
        // Counted: row 1 ("hello"), row 9 (text array), image, document = 4.
        assert_eq!(count_user_prompts_in_messages(&messages), 4);
    }

    #[test]
    fn empty_message_list_counts_zero() {
        assert_eq!(count_user_prompts_in_messages(&[]), 0);
    }

    #[test]
    fn terminal_tag_detection_needs_the_open_bracket() {
        // `content.includes(`<${tag}>`)` — a bare tag name is not enough
        // (attribution.ts:106).
        assert!(!is_terminal_output("see bash-stdout for details"));
        assert!(is_terminal_output("see <bash-stdout> for details"));
        assert!(is_terminal_output("<bash-input>"));
    }

    #[test]
    fn context_suffix_parsing_edges() {
        // context.ts:43-76 against the anchored /\[(\d+)([km]?)\]$/i.
        assert_eq!(parse("claude-opus-4-6[1m]", false), "claude-opus-4-6|[1m]");
        // The suffix text is rebuilt from the parsed integer.
        assert_eq!(parse("m[007k]", false), "m|[7k]");
        assert_eq!(parse("m[2M]", false), "m|[2m]");
        assert_eq!(parse("m[3]", false), "m|[3]");
        assert_eq!(parse("m[0m]", false), "NONE");
        assert_eq!(parse("m[0]", false), "NONE");
        assert_eq!(parse("[1m]", false), "NONE", "empty base");
        assert_eq!(parse("m[1x]", false), "NONE");
        assert_eq!(parse("m[]", false), "NONE");
        assert_eq!(parse("m[k]", false), "NONE");
        assert_eq!(parse("m[1mm]", false), "NONE");
        assert_eq!(parse("m[1m", false), "NONE", "unterminated");
        assert_eq!(parse("m[1m]x", false), "NONE", "not anchored at end");
        // A `]` earlier in the string must not confuse the scan.
        assert_eq!(parse("a[b]c[1m]", false), "a[b]c|[1m]");
        // Whitespace: legacy trims the model first, then slices.
        assert_eq!(parse("  m[1m]  ", false), "m|[1m]");
        assert_eq!(parse("m [1m]", false), "m|[1m]", "inner trim of the base");
        assert_eq!(parse("m[1m]", true), "NONE");
        assert_eq!(strip_model_context_suffix("m[1m]", true), "m[1m]");
        assert_eq!(strip_model_context_suffix("m[1m]", false), "m");
        assert_eq!(strip_model_context_suffix("no suffix", false), "no suffix");
        assert_eq!(strip_model_context_suffix("  padded  ", false), "padded");
    }
}
