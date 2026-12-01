use super::ModelTier;
use crate::{
    api::ProviderKind,
    config::{ProviderCatalog, Settings},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Default)]
pub(crate) struct AgentModelRoutes {
    settings: Value,
    profile_id: Option<String>,
}

impl AgentModelRoutes {
    /// Keep only the live catalog binding and model policy. The same snapshot is
    /// safe to hand to detached children and summary consumers without credentials.
    pub(crate) fn catalog_settings(
        config: &Value,
        active: &Settings,
        catalog: &ProviderCatalog,
    ) -> Value {
        let kind = active
            .provider
            .unwrap_or_else(|| ProviderKind::from_format(active.api_format));
        let mut matches = catalog.providers.iter().filter(|entry| {
            entry
                .provider
                .unwrap_or_else(|| ProviderKind::from_format(entry.api_format))
                == kind
                && entry.base_url.as_deref().is_some_and(|url| {
                    !url.is_empty()
                        && url.trim_end_matches('/') == active.base_url.trim_end_matches('/')
                })
        });
        let verified = matches.next().filter(|entry| {
            matches.next().is_none()
                && catalog.current_provider_id.as_deref() == Some(entry.id.as_str())
        });
        let providers: Vec<_> = verified
            .into_iter()
            .map(|entry| {
                json!({
                    "id": entry.id, "provider": kind.as_str(), "base_url": active.base_url,
                    "model": entry.model, "saved_models": entry.saved_models
                })
            })
            .collect();
        json!({"providers":providers, "modelSelection":config["modelSelection"],
            "modelOverrides":config["modelOverrides"], "availableModels":config["availableModels"]})
    }

    pub(crate) fn from_settings(config: &Value, active: &Settings) -> Self {
        let kind = active
            .provider
            .unwrap_or_else(|| ProviderKind::from_format(active.api_format));
        let mut profiles = config["providers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| {
                let url = row["base_url"].as_str().or(config["base_url"].as_str());
                let format = row["api_format"].as_str().unwrap_or("anthropic");
                let wire = row["provider"]
                    .as_str()
                    .or(config["provider"].as_str())
                    .unwrap_or(format);
                let wire = match (
                    ProviderKind::from_name(wire),
                    ProviderKind::from_name(format),
                ) {
                    (Some(ProviderKind::OpenAiChat), Some(ProviderKind::OpenAiResponses)) => {
                        Some(ProviderKind::OpenAiResponses)
                    }
                    (wire, _) => wire,
                };
                wire == Some(kind)
                    && url.is_some_and(|url| {
                        url.trim_end_matches('/') == active.base_url.trim_end_matches('/')
                    })
            });
        let profile = profiles.next().filter(|_| profiles.next().is_none());
        let mut routes = Self {
            settings: json!({
                "modelSelection": config["modelSelection"],
                "modelOverrides": config["modelOverrides"],
                "availableModels": config["availableModels"]
            }),
            ..Default::default()
        };
        if let Some(row) = profile {
            routes.profile_id = row["id"].as_str().map(str::to_owned);
        }
        routes
    }

    pub(crate) fn select(
        &self,
        tier: Option<ModelTier>,
        id: Option<&str>,
        parent: &str,
        kind: ProviderKind,
        config_dir: &Path,
    ) -> Result<String> {
        let model = match (tier, id) {
            (Some(_), Some(_)) => bail!("Agent request cannot specify both model and model_tier"),
            (Some(tier), None) => self.resolve_tier(tier, parent)?,
            (None, id) => self.resolve(id, parent, kind)?,
        };
        if model != parent {
            let allowed = if kind.is_anthropic_messages() {
                crate::model_runtime::user_model_allowed(&model, &self.settings, kind, config_dir)
            } else {
                crate::model_runtime::compat_deployment_allowed(&model, &self.settings)
            };
            if !allowed {
                bail!("Agent model '{model}' is not allowed by the session's model policy");
            }
        }
        Ok(model)
    }

    pub(crate) fn without_parent(
        &self,
        tier: Option<ModelTier>,
        id: Option<&str>,
        active: &Settings,
    ) -> Result<String> {
        let kind = active
            .provider
            .unwrap_or_else(|| ProviderKind::from_format(active.api_format));
        let select = |tier, id| self.select(tier, id, "", kind, &active.config_dir);
        let model = select(tier, id)?;
        let model = if model.is_empty() && tier != Some(ModelTier::Balance) {
            select(Some(ModelTier::Balance), None)?
        } else {
            model
        };
        if model.is_empty() {
            bail!(
                "No model configured for this compatible provider. Set --model, a provider model, or a model tier mapped to a deployment on this provider."
            );
        }
        Ok(model)
    }

    fn mapped_model(&self, tier: ModelTier) -> Result<Option<&str>> {
        let tier = tier.as_str();
        let setting = &self.settings["modelSelection"][tier];
        if setting.is_null() {
            return Ok(None);
        }
        if let Some(provider) = setting.get("providerId") {
            let provider = provider
                .as_str()
                .filter(|id| !id.is_empty())
                .with_context(|| format!("Agent tier '{tier}' has an invalid providerId"))?;
            if Some(provider) != self.profile_id.as_deref() {
                bail!(
                    "Agent tier '{tier}' selects a different or unverified provider; specify a model on the current provider instead"
                );
            }
        }
        let model = setting
            .as_str()
            .or_else(|| setting.get("model")?.as_str())
            .filter(|id| {
                !id.is_empty() && !id.chars().any(|ch| ch.is_whitespace() || ch.is_control())
            })
            .with_context(|| format!("Agent tier '{tier}' must map to a non-empty model ID"))?;
        Ok(Some(model))
    }

    pub(crate) fn resolve_tier(&self, tier: ModelTier, parent: &str) -> Result<String> {
        Ok(self
            .mapped_model(tier)?
            .filter(|id| !id.eq_ignore_ascii_case("inherit"))
            .unwrap_or(parent)
            .to_owned())
    }

    pub(crate) fn resolve(
        &self,
        id: Option<&str>,
        parent: &str,
        kind: ProviderKind,
    ) -> Result<String> {
        let Some(id) = id.filter(|value| !value.eq_ignore_ascii_case("inherit")) else {
            return Ok(parent.to_owned());
        };
        // `model` is a literal deployment ID on the current provider. Capability
        // selection is `model_tier`; a name such as `sonnet` is never rewritten
        // into a vendor model or another tier's mapping.
        Ok(crate::agents::bedrock_inherit_parent_region_prefix(
            id,
            id,
            crate::agents::bedrock_region_prefix(parent),
            kind,
        ))
    }
}
