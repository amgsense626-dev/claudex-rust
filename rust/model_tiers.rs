mod routes;

use serde_json::Value;

pub(crate) use routes::AgentModelRoutes;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    Fast,
    Balance,
    Quality,
}

impl ModelTier {
    pub const ALL: [Self; 3] = [Self::Fast, Self::Balance, Self::Quality];

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|tier| tier.as_str().eq_ignore_ascii_case(value))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balance => "balance",
            Self::Quality => "quality",
        }
    }

    pub fn header(self) -> &'static str {
        match self {
            Self::Fast => "Choose the model for the fast tier.",
            Self::Balance => "Choose the model for the balance tier.",
            Self::Quality => "Choose the model for the quality tier.",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Fast => "Fast",
            Self::Balance => "Balance",
            Self::Quality => "Quality",
        }
    }
}

/// A provider-neutral target named by an Agent or settings alias.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModelAliasTarget {
    Tier(ModelTier),
    Best,
    Plan,
    Model {
        model: String,
        tier: Option<ModelTier>,
    },
}

impl ModelAliasTarget {
    pub(crate) fn tier(&self) -> Option<ModelTier> {
        match self {
            Self::Tier(tier) => Some(*tier),
            Self::Best => Some(ModelTier::Quality),
            Self::Plan => Some(ModelTier::Balance),
            Self::Model { tier, .. } => *tier,
        }
    }
}

/// Resolve a user-configured alias before consulting the legacy compatibility
/// table. A model-alias value is either a capability name or a concrete
/// deployment ID. The object form can declare a capability for an opaque ID.
pub(crate) fn configured_alias(settings: &Value, name: &str) -> Option<ModelAliasTarget> {
    let aliases = settings.get("modelAliases")?.as_object()?;
    let (_, value) = aliases
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(name.trim()))?;
    if let Some(value) = value.as_str() {
        return alias_value(value, None);
    }
    let object = value.as_object()?;
    let model = object.get("model")?.as_str()?.trim();
    if model.is_empty() {
        return None;
    }
    let tier = object
        .get("tier")
        .and_then(Value::as_str)
        .and_then(ModelTier::parse);
    Some(ModelAliasTarget::Model {
        model: model.to_owned(),
        tier: tier.or_else(|| legacy_capability(model)),
    })
}

fn alias_value(value: &str, declared_tier: Option<ModelTier>) -> Option<ModelAliasTarget> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(tier) = ModelTier::parse(value) {
        return Some(ModelAliasTarget::Tier(tier));
    }
    if let Some(role) = role_alias(value) {
        return Some(role);
    }
    if let Some(target) = legacy_alias(value) {
        return Some(target);
    }
    Some(ModelAliasTarget::Model {
        model: value.to_owned(),
        tier: declared_tier.or_else(|| legacy_capability(value)),
    })
}

/// Resolve a global CLI/model-runtime alias. This is the single compatibility
/// boundary for legacy family names; Agent definitions resolve only
/// [`configured_alias`] so their `model` field stays opaque.
pub(crate) fn model_alias(settings: &Value, name: &str) -> Option<ModelAliasTarget> {
    configured_alias(settings, name).or_else(|| {
        let name = name.trim();
        ModelTier::parse(name)
            .map(ModelAliasTarget::Tier)
            .or_else(|| role_alias(name))
            .or_else(|| legacy_alias(name))
    })
}

/// Role aliases describe intent, not a vendor model family.
fn role_alias(reference: &str) -> Option<ModelAliasTarget> {
    match split_context_suffix(reference)
        .0
        .to_ascii_lowercase()
        .as_str()
    {
        "best" => Some(ModelAliasTarget::Best),
        "plan" => Some(ModelAliasTarget::Plan),
        _ => None,
    }
}

/// Find the capability declared for a concrete deployment. This keeps command
/// capability checks independent of model-name parsing.
pub(crate) fn configured_capability_for_model(settings: &Value, model: &str) -> Option<ModelTier> {
    let model = model.trim();
    if let Some(tier) = ModelTier::parse(model) {
        return Some(tier);
    }
    if let Some(aliases) = settings.get("modelAliases").and_then(Value::as_object) {
        for (alias, value) in aliases {
            if alias.eq_ignore_ascii_case(model)
                && let Some(target) = configured_alias(settings, alias)
                && let Some(tier) = target.tier()
            {
                return Some(tier);
            }
            if value
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|configured| configured == model)
                && let Some(tier) = value
                    .get("tier")
                    .and_then(Value::as_str)
                    .and_then(ModelTier::parse)
            {
                return Some(tier);
            }
        }
    }
    if let Some(selection) = settings.get("modelSelection").and_then(Value::as_object) {
        for tier in ModelTier::ALL {
            let value = &selection[tier.as_str()];
            let configured = value
                .as_str()
                .or_else(|| value.get("model").and_then(Value::as_str));
            if configured.is_some_and(|configured| configured == model) {
                return Some(tier);
            }
        }
    }
    legacy_capability(model)
}

/// Map a legacy model family name or legacy deployment ID to a capability.
/// This is the compatibility boundary. Core selection code only consumes the
/// returned [`ModelTier`].
pub(crate) fn legacy_capability(reference: &str) -> Option<ModelTier> {
    let base = split_context_suffix(reference).0.to_ascii_lowercase();
    match base.as_str() {
        "haiku" | "sonnet" | "opus" | "fable" | "best" | "opusplan" => {
            legacy_alias(reference).and_then(|target| target.tier())
        }
        _ => {
            let family_prefix = base.starts_with("haiku-")
                || base.starts_with("sonnet-")
                || base.starts_with("opus-")
                || base.starts_with("fable-");
            let vendor_id = base.starts_with("claude-")
                || base.starts_with("anthropic.claude-")
                || base.contains(".anthropic.claude-");
            if !family_prefix && !vendor_id {
                return None;
            }
            family_from_tokens(&base)
        }
    }
}

/// The old vendor aliases are kept here so Agent parsing, command display and
/// model runtime selection do not each maintain their own name tables.
fn legacy_alias(reference: &str) -> Option<ModelAliasTarget> {
    let (base, _) = split_context_suffix(reference);
    match base.to_ascii_lowercase().as_str() {
        "haiku" => Some(ModelAliasTarget::Tier(ModelTier::Fast)),
        "sonnet" => Some(ModelAliasTarget::Tier(ModelTier::Balance)),
        // Fable has no capability declaration in existing configuration. The
        // frontier family is treated as Quality so old files remain loadable.
        "opus" | "fable" => Some(ModelAliasTarget::Tier(ModelTier::Quality)),
        "best" => Some(ModelAliasTarget::Best),
        "opusplan" => Some(ModelAliasTarget::Plan),
        _ => legacy_capability_for_vendor_id(reference),
    }
}

pub(crate) fn is_legacy_alias(reference: &str) -> bool {
    matches!(
        split_context_suffix(reference)
            .0
            .to_ascii_lowercase()
            .as_str(),
        "haiku" | "sonnet" | "opus" | "fable" | "best" | "opusplan"
    )
}

pub(crate) fn is_legacy_alias_literal(reference: &str) -> bool {
    matches!(
        reference.trim().to_ascii_lowercase().as_str(),
        "haiku"
            | "sonnet"
            | "opus"
            | "fable"
            | "best"
            | "opusplan"
            | "sonnet[1m]"
            | "opus[1m]"
            | "fable[1m]"
    )
}

fn legacy_capability_for_vendor_id(reference: &str) -> Option<ModelAliasTarget> {
    let base = split_context_suffix(reference).0.to_ascii_lowercase();
    let family_prefix = base.starts_with("haiku-")
        || base.starts_with("sonnet-")
        || base.starts_with("opus-")
        || base.starts_with("fable-");
    let vendor_id = base.starts_with("claude-")
        || base.starts_with("anthropic.claude-")
        || base.contains(".anthropic.claude-");
    if !family_prefix && !vendor_id {
        return None;
    }
    // A versioned vendor ID is a concrete deployment, not an alias for the
    // tier default. Keep its text and attach the inferred capability.
    family_from_tokens(&base).map(|tier| ModelAliasTarget::Model {
        model: split_context_suffix(reference).0.trim().to_owned(),
        tier: Some(tier),
    })
}

/// Older first-party Quality IDs that legacy may remap. The provider adapter
/// decides whether remapping is enabled for the active route.
pub(crate) fn legacy_remap_capability(reference: &str) -> Option<ModelTier> {
    let base = split_context_suffix(reference).0.to_ascii_lowercase();
    matches!(
        base.as_str(),
        "claude-opus-4-20250514"
            | "claude-opus-4-1-20250805"
            | "claude-opus-4-0"
            | "claude-opus-4-1"
    )
    .then_some(ModelTier::Quality)
}

fn family_from_tokens(lower: &str) -> Option<ModelTier> {
    let tokens: Vec<&str> = lower
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    let family = |name: &str| tokens.iter().any(|token| *token == name);
    let known_version = tokens.iter().any(|token| {
        token
            .parse::<u32>()
            .is_ok_and(|version| (3..=4).contains(&version))
    });
    if family("fable") {
        Some(ModelTier::Quality)
    } else if !known_version {
        None
    } else if family("haiku") {
        Some(ModelTier::Fast)
    } else if family("sonnet") {
        Some(ModelTier::Balance)
    } else if family("opus") {
        Some(ModelTier::Quality)
    } else {
        None
    }
}

/// Split a trailing numeric context marker such as `[1m]`.
pub(crate) fn split_context_suffix(reference: &str) -> (&str, &str) {
    let reference = reference.trim();
    if !reference.ends_with(']') {
        return (reference, "");
    }
    let Some(index) = reference.rfind('[') else {
        return (reference, "");
    };
    let content = &reference[index + 1..reference.len() - 1];
    let digits = content
        .strip_suffix(['k', 'K', 'm', 'M'])
        .unwrap_or(content);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return (reference, "");
    }
    (&reference[..index], &reference[index..])
}

/// Append an Agent-requested context marker to a configured default unless the
/// mapping already selected a context. Provider adapters decide what the marker
/// means on their wire.
pub(crate) fn with_context(model: &str, suffix: &str) -> String {
    if suffix.is_empty() || !split_context_suffix(model).1.is_empty() {
        model.to_owned()
    } else {
        format!("{model}{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn configured_aliases_precede_legacy_compatibility() {
        let settings = json!({
            "modelAliases": {
                "review": "quality",
                "fast-lane": {"model": "Org/Fast-v2", "tier": "fast"},
                "sonnet": "Org/Custom-Sonnet",
                "literal-opus": {"model": "opus", "tier": "quality"}
            }
        });
        assert_eq!(
            model_alias(&settings, "review"),
            Some(ModelAliasTarget::Tier(ModelTier::Quality))
        );
        assert_eq!(
            model_alias(&settings, "fast-lane"),
            Some(ModelAliasTarget::Model {
                model: "Org/Fast-v2".into(),
                tier: Some(ModelTier::Fast)
            })
        );
        assert_eq!(
            model_alias(&settings, "SONNET"),
            Some(ModelAliasTarget::Model {
                model: "Org/Custom-Sonnet".into(),
                tier: None
            })
        );
        assert_eq!(
            model_alias(&settings, "literal-opus"),
            Some(ModelAliasTarget::Model {
                model: "opus".into(),
                tier: Some(ModelTier::Quality)
            })
        );
    }

    #[test]
    fn legacy_names_and_ids_map_to_capabilities_only_at_the_compatibility_boundary() {
        assert_eq!(legacy_capability("haiku"), Some(ModelTier::Fast));
        assert_eq!(
            legacy_capability("claude-sonnet-4-5-20250929"),
            Some(ModelTier::Balance)
        );
        assert_eq!(
            legacy_capability("us.anthropic.claude-opus-4-6-v1"),
            Some(ModelTier::Quality)
        );
        assert_eq!(legacy_capability("fable[1m]"), Some(ModelTier::Quality));
        assert_eq!(legacy_capability("Org/custom-sonnet"), None);
    }

    #[test]
    fn capability_parsing_stays_canonical_and_roles_are_explicit() {
        assert_eq!(ModelTier::parse("BALANCE"), Some(ModelTier::Balance));
        assert_eq!(ModelTier::parse("sonnet"), None);
        assert_eq!(
            model_alias(&json!({}), "best"),
            Some(ModelAliasTarget::Best)
        );
        assert_eq!(
            model_alias(&json!({}), "plan"),
            Some(ModelAliasTarget::Plan)
        );
        // The global alias boundary still understands legacy family names for
        // CLI/model-runtime compatibility. Agent definitions do not: they use
        // `configured_alias` and keep `model` opaque.
        assert_eq!(
            model_alias(&json!({}), "opusplan"),
            Some(ModelAliasTarget::Plan)
        );
        assert_eq!(
            model_alias(&json!({}), "sonnet"),
            Some(ModelAliasTarget::Tier(ModelTier::Balance))
        );
    }
}
