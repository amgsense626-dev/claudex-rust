//! Model metadata catalog.
//!
//! Phase 2 makes the catalog authoritative for the call sites wired so far:
//!
//! * `compact.rs` resolves context window, max-output limits and the thinking
//!   budget ceiling through [`ModelCatalog::lookup`], so a model the table does
//!   not know gets the provider's conservative default rather than a duplicated
//!   in-module family table.
//! * `structured_io.rs` answers `model_supports_adaptive_thinking` from
//!   [`ModelCatalog::lookup_known`]; only an unknown id falls back to the
//!   legacy heuristic (whose Anthropic default is `true`, unlike the
//!   conservative default here).
//! * `providers.rs` (effort, thinking support/adaptive, thinking budget) and
//!   `api.rs` (the `standard_beta` / 1M-context beta gates) keep the Phase 1
//!   wiring: catalog first, legacy predicate as the unknown-id fallback.
//!
//! Unknown ids deliberately do not inherit a family from a substring:
//! `my-opus-4-6-clone` is unknown, while `claude-opus-4-6-20260101`,
//! `us.anthropic.claude-opus-4-6-v1:0` and `claude-sonnet-4-5@20250929` are
//! recognised through explicit version/provider suffix handling. When a caller
//! needs an answer for an unknown id it should use
//! [`ModelCatalog::default_descriptor`] (via [`ModelCatalog::lookup`]) instead
//! of re-testing model-family substrings in the caller.
//!
//! # Remaining call sites (NOT migrated in this phase)
//!
//! These still branch on model-family substrings and are intentionally left
//! untouched here; each should move to a capability bit when its owner module
//! is next opened:
//!
//! * `tools/file_tools.rs::file_read_mitigation_included`
//!   (`contains("claude-opus-4-6")` exemption).
//! * `tools/file_tools.rs::is_pdf_supported` (`contains("claude-3-haiku")`).
//! * `tool_discovery.rs` tool-search eligibility (`contains("haiku")`; the
//!   catalog already carries a placeholder `tool_search` bit).
//! * `api.rs` beta/feature predicates: `model_supports_isp`,
//!   `model_supports_context_management`, `model_supports_structured_outputs`,
//!   `vertex_model_supports_web_search`, and the Opus-4.6 check in
//!   `is_fast_mode_supported_by_model`.
//! * `api.rs` fast-mode pricing (`contains("sonnet")`, test-only).
//! * `commands.rs::advisor_model_capable` (`opus-4-6` / `sonnet-4-6`).
//! * `model_runtime.rs` fast-mode notice (`contains("opus-4-6")`) and
//!   `fallback_suggestion`'s family order.
//! * `prompt_environment.rs::get_knowledge_cutoff` family table.
//! * `providers.rs::known_non_reasoning_openai_model` and the legacy
//!   `legacy_thinking_*` helpers retained as unknown-id fallbacks/oracles.
//!
//! [`install`] is the single upgrade seam. `main.rs` does not need to call it;
//! with nothing installed [`catalog`] serves the built-in table.

use std::sync::OnceLock;

use crate::api::ProviderKind;

/// Capability bits used by the legacy gates this phase wires.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModelCapabilities {
    /// `providers::supports_effort`.
    pub(crate) effort: bool,
    /// `providers::thinking_parameters` — thinking supported on this provider.
    pub(crate) thinking: bool,
    /// `providers::thinking_parameters` — the `{type:'adaptive'}` branch.
    pub(crate) adaptive_thinking: bool,
    /// `api::model_supports_context_management`.
    pub(crate) context_management: bool,
    /// The Bedrock/Vertex arm of `model_supports_context_management`
    /// (`opus-4`/`sonnet-4`/`haiku-4`, which includes Haiku 4.5).
    pub(crate) context_management_third_party: bool,
    /// `api::model_supports_structured_outputs`.
    pub(crate) structured_outputs: bool,
    /// `api::vertex_model_supports_web_search`.
    pub(crate) web_search: bool,
    /// `tools::file_tools::is_pdf_supported`.
    pub(crate) pdf: bool,
    /// No model-specific gate exists in this phase.
    pub(crate) tool_search: bool,
    /// `api::model_betas` prompt-caching-scope gate (first-party).
    pub(crate) prompt_cache: bool,
    /// `api::is_fast_mode_supported_by_model`.
    pub(crate) fast_mode: bool,
    /// `commands::model_supports_advisor`.
    pub(crate) advisor: bool,
    /// Extra gate: legacy only offers thinking on Bedrock/Vertex for the
    /// `opus-4`/`sonnet-4` families.
    pub(crate) thinking_third_party: bool,
    /// Extra gate: legacy's `!canonical.contains("haiku")` base beta.
    pub(crate) standard_beta: bool,
    /// Extra gate: legacy's `canonical.contains("claude-")` 1M beta.
    pub(crate) one_million_context: bool,
}

/// USD per million tokens, mirroring `api::ModelCosts`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ModelPricing {
    pub(crate) input_tokens: f64,
    pub(crate) output_tokens: f64,
    pub(crate) prompt_cache_write_tokens: f64,
    pub(crate) prompt_cache_read_tokens: f64,
    pub(crate) web_search_requests: f64,
}

/// Provider-neutral model metadata. `capabilities` are as seen by the provider
/// passed to [`ModelCatalog::lookup_known`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ModelDescriptor {
    pub(crate) capabilities: ModelCapabilities,
    pub(crate) context_window: u64,
    pub(crate) max_output_default: u64,
    pub(crate) max_output_upper: u64,
    /// Legacy thinking-budget ceiling (`thinking_parameters`' `upper_limit`).
    pub(crate) thinking_budget_upper: u64,
    /// `None` means legacy's `MODEL_COSTS` has no exact entry.
    pub(crate) pricing: Option<ModelPricing>,
    pub(crate) display_name: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProviderScope {
    AnthropicMessages,
    OpenAi,
}

#[derive(Clone, Copy, Debug)]
struct CatalogEntry {
    id: &'static str,
    scope: ProviderScope,
    descriptor: ModelDescriptor,
}

/// A lookup table plus its conservative unknown-model descriptor.
#[derive(Clone, Debug)]
pub(crate) struct ModelCatalog {
    entries: Vec<CatalogEntry>,
    unknown: ModelDescriptor,
}

impl ModelCatalog {
    /// Built-in table, cloned so callers can install a custom catalogue.
    pub(crate) fn builtin() -> Self {
        Self {
            entries: builtin_entries(),
            unknown: unknown_descriptor(),
        }
    }

    /// Look up a known id. `None` means "fall back to the caller's legacy
    /// branch" (or to [`Self::default_descriptor`] when no such branch exists).
    ///
    /// Matching is prefix + a recognised version suffix, never a bare
    /// substring: the raw id must start with the family (after a recognised
    /// provider prefix / `[1m]` marker is removed).
    pub(crate) fn lookup_known(
        &self,
        model: &str,
        provider: ProviderKind,
    ) -> Option<ModelDescriptor> {
        let normalized = normalize_model(model)?;
        let scope = provider_scope(provider)?;
        let descriptor = self
            .entries
            .iter()
            .find(|entry| entry.scope == scope && matches_id(&normalized, entry.id))?
            .descriptor;
        Some(descriptor.for_provider(provider))
    }

    /// Conservative descriptor for an id the table does not know, adjusted for
    /// the provider.
    ///
    /// This is the single provider-level default seam: callers that have no
    /// legacy branch for unknown models use [`Self::lookup`], and must not
    /// re-derive a family from the id's spelling.
    pub(crate) fn default_descriptor(&self, provider: ProviderKind) -> ModelDescriptor {
        self.unknown.for_provider(provider)
    }

    /// Known descriptor or the provider's conservative default.
    pub(crate) fn lookup(&self, model: &str, provider: ProviderKind) -> ModelDescriptor {
        self.lookup_known(model, provider)
            .unwrap_or_else(|| self.default_descriptor(provider))
    }
}

fn provider_scope(provider: ProviderKind) -> Option<ProviderScope> {
    match provider {
        ProviderKind::Anthropic | ProviderKind::Bedrock | ProviderKind::Vertex => {
            Some(ProviderScope::AnthropicMessages)
        }
        ProviderKind::OpenAiChat | ProviderKind::OpenAiResponses => Some(ProviderScope::OpenAi),
        ProviderKind::Gemini => None,
    }
}

impl ModelDescriptor {
    /// Apply the provider's view of a descriptor. Capability bits that only
    /// exist on the first-party wire are cleared for the third-party and
    /// OpenAI-compatible scopes.
    fn for_provider(mut self, provider: ProviderKind) -> Self {
        let base_web_search = self.capabilities.web_search;
        match provider {
            ProviderKind::Anthropic | ProviderKind::Gemini => {}
            ProviderKind::Bedrock => {
                self.capabilities.thinking = self.capabilities.thinking_third_party;
                self.capabilities.context_management =
                    self.capabilities.context_management_third_party;
                self.capabilities.structured_outputs = false;
                self.capabilities.web_search = false;
                self.capabilities.fast_mode = false;
            }
            ProviderKind::Vertex => {
                self.capabilities.thinking = self.capabilities.thinking_third_party;
                self.capabilities.context_management =
                    self.capabilities.context_management_third_party;
                self.capabilities.structured_outputs = false;
                self.capabilities.web_search = base_web_search;
                self.capabilities.fast_mode = false;
            }
            ProviderKind::OpenAiChat | ProviderKind::OpenAiResponses => {
                self.capabilities.context_management = false;
                self.capabilities.structured_outputs = false;
                self.capabilities.web_search = false;
            }
        }
        self
    }
}

static INSTALLED: OnceLock<ModelCatalog> = OnceLock::new();
static BUILTIN: OnceLock<ModelCatalog> = OnceLock::new();

/// Install a catalogue. Returns `Err` if one is already installed; `main.rs`
/// does not need to call this, the built-in table is the default.
pub(crate) fn install(catalog: ModelCatalog) -> Result<(), ModelCatalog> {
    INSTALLED.set(catalog)
}

/// The active catalogue: installed override first, built-in table otherwise.
pub(crate) fn catalog() -> &'static ModelCatalog {
    INSTALLED.get().unwrap_or_else(builtin)
}

fn builtin() -> &'static ModelCatalog {
    BUILTIN.get_or_init(ModelCatalog::builtin)
}

fn builtin_entries() -> Vec<CatalogEntry> {
    let mut entries = Vec::with_capacity(CLAUDE_ENTRIES.len() + OPENAI_ENTRIES.len());
    entries.extend_from_slice(CLAUDE_ENTRIES);
    entries.extend_from_slice(OPENAI_ENTRIES);
    entries
}

const CONTEXT_200K: u64 = 200_000;

const PRICE_OPUS_5_25: Option<ModelPricing> = Some(ModelPricing {
    input_tokens: 5.0,
    output_tokens: 25.0,
    prompt_cache_write_tokens: 6.25,
    prompt_cache_read_tokens: 0.5,
    web_search_requests: 0.01,
});
const PRICE_OPUS_15_75: Option<ModelPricing> = Some(ModelPricing {
    input_tokens: 15.0,
    output_tokens: 75.0,
    prompt_cache_write_tokens: 18.75,
    prompt_cache_read_tokens: 1.5,
    web_search_requests: 0.01,
});
const PRICE_SONNET_3_15: Option<ModelPricing> = Some(ModelPricing {
    input_tokens: 3.0,
    output_tokens: 15.0,
    prompt_cache_write_tokens: 3.75,
    prompt_cache_read_tokens: 0.3,
    web_search_requests: 0.01,
});
const PRICE_HAIKU_45: Option<ModelPricing> = Some(ModelPricing {
    input_tokens: 1.0,
    output_tokens: 5.0,
    prompt_cache_write_tokens: 1.25,
    prompt_cache_read_tokens: 0.1,
    web_search_requests: 0.01,
});
const PRICE_HAIKU_35: Option<ModelPricing> = Some(ModelPricing {
    input_tokens: 0.8,
    output_tokens: 4.0,
    prompt_cache_write_tokens: 1.0,
    prompt_cache_read_tokens: 0.08,
    web_search_requests: 0.01,
});

#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
const fn claude_caps(
    effort: bool,
    thinking: bool,
    adaptive_thinking: bool,
    structured_outputs: bool,
    fast_mode: bool,
    advisor: bool,
    pdf: bool,
    standard_beta: bool,
    thinking_third_party: bool,
) -> ModelCapabilities {
    ModelCapabilities {
        effort,
        thinking,
        adaptive_thinking,
        context_management: thinking,
        context_management_third_party: thinking,
        structured_outputs,
        web_search: thinking,
        pdf,
        tool_search: false,
        prompt_cache: true,
        fast_mode,
        advisor,
        thinking_third_party,
        standard_beta,
        one_million_context: true,
    }
}

const fn claude_descriptor(
    capabilities: ModelCapabilities,
    max_output_default: u64,
    max_output_upper: u64,
    thinking_budget_upper: u64,
    pricing: Option<ModelPricing>,
    display_name: Option<&'static str>,
) -> ModelDescriptor {
    ModelDescriptor {
        capabilities,
        context_window: CONTEXT_200K,
        max_output_default,
        max_output_upper,
        thinking_budget_upper,
        pricing,
        display_name,
    }
}

const fn openai_caps(effort: bool) -> ModelCapabilities {
    ModelCapabilities {
        effort,
        thinking: true,
        adaptive_thinking: true,
        context_management: false,
        context_management_third_party: false,
        structured_outputs: false,
        web_search: false,
        pdf: false,
        tool_search: false,
        prompt_cache: true,
        fast_mode: false,
        advisor: false,
        thinking_third_party: true,
        standard_beta: true,
        one_million_context: false,
    }
}

const fn openai_descriptor(effort: bool, display_name: &'static str) -> ModelDescriptor {
    ModelDescriptor {
        capabilities: openai_caps(effort),
        context_window: CONTEXT_200K,
        max_output_default: 32_000,
        max_output_upper: 64_000,
        thinking_budget_upper: 64_000,
        pricing: None,
        display_name: Some(display_name),
    }
}

fn unknown_descriptor() -> ModelDescriptor {
    ModelDescriptor {
        capabilities: ModelCapabilities::default(),
        context_window: CONTEXT_200K,
        max_output_default: 32_000,
        max_output_upper: 64_000,
        thinking_budget_upper: 64_000,
        pricing: None,
        display_name: None,
    }
}

fn normalize_model(model: &str) -> Option<String> {
    let trimmed = strip_context_suffix(model);
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("claude-") {
        return Some(lower);
    }
    let marker = "anthropic.claude-";
    if let Some(index) = lower.find(marker) {
        return Some(format!("claude-{}", &lower[index + marker.len()..]));
    }
    // OpenAI ids are opaque but still exact/version matched (`gpt-4o`,
    // `gpt-4o-2024-08-06`). Keep them lowercased for comparison.
    Some(lower)
}

fn matches_id(normalized: &str, family: &str) -> bool {
    match normalized.strip_prefix(family) {
        Some("") => true,
        Some(suffix) => is_version_suffix(suffix),
        None => false,
    }
}

/// Accept the suffix forms shipped ids actually use:
/// `-20250929`, `-2024-08-06`, `-0613`, `-v1:0`, `-20250929-v1:0`, `@20250929`.
/// Reject human words such as `-clone`, `-preview` or `-mini` (those have
/// their own exact entries).
fn is_version_suffix(suffix: &str) -> bool {
    if let Some(rest) = suffix.strip_prefix('@') {
        return !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit());
    }
    let Some(rest) = suffix.strip_prefix('-') else {
        return false;
    };
    if rest == "latest" {
        return true;
    }
    let rest = rest.strip_prefix('v').unwrap_or(rest);
    !rest.is_empty()
        && rest
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_digit())
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'-' | b':' | b'.' | b'v'))
}

/// Legacy `stripModelContextSuffix` (`src/utils/context.ts:78-80`).
fn strip_context_suffix(model: &str) -> &str {
    let trimmed = model.trim();
    let Some(rest) = trimmed.strip_suffix(']') else {
        return trimmed;
    };
    let Some(open) = rest.rfind('[') else {
        return trimmed;
    };
    let body = &rest[open + 1..];
    let digits = body.strip_suffix(['k', 'K', 'm', 'M']).unwrap_or(body);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return trimmed;
    }
    &trimmed[..open]
}

// Entries are ordered most-specific first (`opus-4-6` before `opus-4`).
static CLAUDE_ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        id: "claude-opus-4-6",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(true, true, true, true, true, true, true, true, true),
            64_000,
            128_000,
            128_000,
            PRICE_OPUS_5_25,
            Some("Opus 4.6"),
        ),
    },
    CatalogEntry {
        id: "claude-sonnet-4-6",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(true, true, true, true, false, true, true, true, true),
            32_000,
            128_000,
            128_000,
            PRICE_SONNET_3_15,
            Some("Sonnet 4.6"),
        ),
    },
    CatalogEntry {
        id: "claude-opus-4-5",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, true, false, true, false, false, true, true, true),
            32_000,
            64_000,
            64_000,
            PRICE_OPUS_5_25,
            Some("Opus 4.5"),
        ),
    },
    CatalogEntry {
        id: "claude-sonnet-4-5",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, true, false, true, false, false, true, true, true),
            32_000,
            64_000,
            64_000,
            PRICE_SONNET_3_15,
            Some("Sonnet 4.5"),
        ),
    },
    CatalogEntry {
        id: "claude-sonnet-4",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, true, false, false, false, false, true, true, true),
            32_000,
            64_000,
            64_000,
            PRICE_SONNET_3_15,
            Some("Sonnet 4"),
        ),
    },
    CatalogEntry {
        id: "claude-opus-4-1",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, true, false, true, false, false, true, true, true),
            32_000,
            32_000,
            32_000,
            PRICE_OPUS_15_75,
            Some("Opus 4.1"),
        ),
    },
    CatalogEntry {
        id: "claude-opus-4",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, true, false, false, false, false, true, true, true),
            32_000,
            32_000,
            32_000,
            PRICE_OPUS_15_75,
            Some("Opus 4"),
        ),
    },
    CatalogEntry {
        id: "claude-haiku-4-5",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, true, false, true, false, false, true, false, false),
            32_000,
            64_000,
            64_000,
            PRICE_HAIKU_45,
            Some("Haiku 4.5"),
        ),
    },
    CatalogEntry {
        id: "claude-3-7-sonnet",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, false, false, false, false, false, true, true, false),
            32_000,
            64_000,
            64_000,
            PRICE_SONNET_3_15,
            Some("Claude 3.7 Sonnet"),
        ),
    },
    CatalogEntry {
        id: "claude-3-5-sonnet",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, false, false, false, false, false, true, true, false),
            8_192,
            8_192,
            64_000,
            PRICE_SONNET_3_15,
            Some("Claude 3.5 Sonnet"),
        ),
    },
    CatalogEntry {
        id: "claude-3-5-haiku",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, false, false, false, false, false, true, false, false),
            8_192,
            8_192,
            64_000,
            PRICE_HAIKU_35,
            Some("Claude 3.5 Haiku"),
        ),
    },
    CatalogEntry {
        id: "claude-3-opus",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, false, false, false, false, false, true, true, false),
            4_096,
            4_096,
            64_000,
            None,
            None,
        ),
    },
    CatalogEntry {
        id: "claude-3-sonnet",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(false, false, false, false, false, false, true, true, false),
            8_192,
            8_192,
            64_000,
            None,
            None,
        ),
    },
    CatalogEntry {
        id: "claude-3-haiku",
        scope: ProviderScope::AnthropicMessages,
        descriptor: claude_descriptor(
            claude_caps(
                false, false, false, false, false, false, false, false, false,
            ),
            4_096,
            4_096,
            64_000,
            None,
            None,
        ),
    },
];

static OPENAI_ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        id: "gpt-4o-mini",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(false, "GPT-4o mini"),
    },
    CatalogEntry {
        id: "gpt-4o",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(false, "GPT-4o"),
    },
    CatalogEntry {
        id: "gpt-4.1-mini",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(false, "GPT-4.1 mini"),
    },
    CatalogEntry {
        id: "gpt-4.1-nano",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(false, "GPT-4.1 nano"),
    },
    CatalogEntry {
        id: "gpt-4.1",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(false, "GPT-4.1"),
    },
    CatalogEntry {
        id: "gpt-4-turbo",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(false, "GPT-4 Turbo"),
    },
    CatalogEntry {
        id: "gpt-4",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(false, "GPT-4"),
    },
    CatalogEntry {
        id: "gpt-3.5-turbo",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(false, "GPT-3.5 Turbo"),
    },
    CatalogEntry {
        id: "gpt-3.5",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(false, "GPT-3.5"),
    },
    CatalogEntry {
        id: "gpt-5.4-mini",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(true, "GPT-5.4 mini"),
    },
    CatalogEntry {
        id: "gpt-5.4",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(true, "GPT-5.4"),
    },
    CatalogEntry {
        id: "gpt-5-mini",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(true, "GPT-5 mini"),
    },
    CatalogEntry {
        id: "gpt-5",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(true, "GPT-5"),
    },
    CatalogEntry {
        id: "o4-mini",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(true, "o4-mini"),
    },
    CatalogEntry {
        id: "o3-mini",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(true, "o3-mini"),
    },
    CatalogEntry {
        id: "o3",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(true, "o3"),
    },
    CatalogEntry {
        id: "o1-mini",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(true, "o1-mini"),
    },
    CatalogEntry {
        id: "o1",
        scope: ProviderScope::OpenAi,
        descriptor: openai_descriptor(true, "o1"),
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ProviderKind;

    #[test]
    fn shipped_ids_and_provider_suffixes_resolve() {
        let catalog = ModelCatalog::builtin();
        for (id, provider) in [
            ("claude-opus-4-6", ProviderKind::Anthropic),
            ("claude-opus-4-6-20260101", ProviderKind::Anthropic),
            ("claude-opus-4-6[1m]", ProviderKind::Anthropic),
            ("us.anthropic.claude-opus-4-6-v1:0", ProviderKind::Bedrock),
            ("claude-opus-4-6@20250929", ProviderKind::Vertex),
            ("gpt-4o", ProviderKind::OpenAiChat),
            ("gpt-5.4", ProviderKind::OpenAiChat),
        ] {
            assert!(
                catalog.lookup_known(id, provider).is_some(),
                "{id} {provider:?}"
            );
        }
    }

    #[test]
    fn fabricated_ids_do_not_hit_substring_rules() {
        let catalog = ModelCatalog::builtin();
        for (id, provider) in [
            ("my-opus-4-6-clone", ProviderKind::Anthropic),
            ("fake-claude-opus-4-6", ProviderKind::Anthropic),
            ("claude-opus-4-6-preview", ProviderKind::Anthropic),
            ("gpt-4o-clone", ProviderKind::OpenAiChat),
        ] {
            assert!(
                catalog.lookup_known(id, provider).is_none(),
                "{id} {provider:?}"
            );
        }
    }

    #[test]
    fn unknown_default_is_conservative() {
        let descriptor = ModelCatalog::builtin().lookup("totally-unknown", ProviderKind::Anthropic);
        assert!(!descriptor.capabilities.effort);
        assert!(!descriptor.capabilities.thinking);
        assert_eq!(descriptor.context_window, 200_000);
        assert_eq!(descriptor.max_output_default, 32_000);
        assert_eq!(descriptor.max_output_upper, 64_000);
    }

    #[test]
    fn provider_default_descriptor_is_the_conservative_baseline() {
        let catalog = ModelCatalog::builtin();
        for provider in [
            ProviderKind::Anthropic,
            ProviderKind::Bedrock,
            ProviderKind::Vertex,
            ProviderKind::OpenAiChat,
            ProviderKind::OpenAiResponses,
            ProviderKind::Gemini,
        ] {
            let descriptor = catalog.default_descriptor(provider);
            assert_eq!(
                descriptor,
                ModelDescriptor {
                    capabilities: ModelCapabilities::default(),
                    context_window: 200_000,
                    max_output_default: 32_000,
                    max_output_upper: 64_000,
                    thinking_budget_upper: 64_000,
                    pricing: None,
                    display_name: None,
                },
                "{provider:?}"
            );
            // `lookup` must route an unknown id to the same provider default.
            assert_eq!(
                catalog.lookup("totally-unknown", provider),
                descriptor,
                "{provider:?}"
            );
        }
    }

    #[test]
    fn default_descriptor_carries_no_model_family_inference() {
        // Even an id that embeds a real family name must not borrow it.
        let catalog = ModelCatalog::builtin();
        assert!(
            catalog
                .lookup_known("my-opus-4-6-clone", ProviderKind::Anthropic)
                .is_none()
        );
        assert_eq!(
            catalog.lookup("my-opus-4-6-clone", ProviderKind::Anthropic),
            catalog.default_descriptor(ProviderKind::Anthropic)
        );
    }
}
