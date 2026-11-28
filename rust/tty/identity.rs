//! Session identity display: model, auth status, effort level.
//!
//! The [`Identity`] struct resolves the footer and logo lines
//! once at [`InteractiveState::open`] instead of printing literals. The
//! hermetic [`Default`] is what a test fixture gets: this fork's default model
//! (`api.rs:1754`), logged out, legacy's default effort.

/// This fork's default model id (`api.rs:1754`; legacy renders it `Sonnet 4.6`).
const DEFAULT_MODEL_ID: &str = "claude-sonnet-4-6";

/// `MAX_SHOW_COUNT` (`KirakiraNotice.tsx:9`).
pub const KIRAKIRA_MAX_SHOW_COUNT: u32 = 6;

/// The global-config key legacy persists the notice's exposure under
/// (`KirakiraNotice.tsx:14`, `config.ts`'s `opus1mMergeNoticeSeenCount`).
const KIRAKIRA_SEEN_KEY: &str = "opus1mMergeNoticeSeenCount";

#[derive(Clone, Debug)]
pub struct Identity {
    /// Public display name, already through [`crate::api::render_model_name`].
    pub model: String,
    pub logged_in: bool,
    /// `low|medium|high|max`, the value the footer's `/effort` segment prints.
    pub effort: String,
    /// Whether the user explicitly chose an effort level. Legacy appends the
    /// `with … effort` suffix to the logo's model line only when
    /// `effortValue` is set; the footer still reports the resolved default.
    pub effort_explicit: bool,
    /// Legacy's billing column: the subscription name for a subscriber, or
    /// `API Usage FREE!` for a BYO-key/provider session.
    pub billing: String,
    /// `getSubscriptionName()` (`auth.ts:1718-1733`) for a Claude.ai
    /// subscriber, `None` for a BYO-key/provider session.
    pub subscription: Option<String>,
    /// Account identity for the footer row when the session is signed in:
    /// the OAuth account's e-mail, else its organization. `None` when the
    /// credential carries no account record (`getAccountInformation()`'s
    /// "nothing to show" arms).
    pub account: Option<String>,
    /// `@name ·` prefix legacy prepends to the cwd line when a custom agent is
    /// active (`CondensedLogo.tsx:80-114`).
    pub agent: Option<String>,
    /// `shouldShowKirakiraNotice()` (`KirakiraNotice.tsx:11-15`) for this run:
    /// the 1m-merge gate AND `opus1mMergeNoticeSeenCount < 6`.
    pub kirakira: bool,
}

/// The persisted provider row's model, read straight from `config.json`.
///
/// This port deliberately does NOT re-publish the row into `ANTHROPIC_MODEL`
/// (`config::reset_persisted_provider_env` drops legacy's re-layer so a stored
/// key cannot outrank an explicitly routed credential), which means the
/// environment alone would leave the footer and Status tab on the default
/// model while requests actually use the row's model.
fn provider_model_from_config(config: &serde_json::Value) -> Option<String> {
    let id = config.get("current_provider_id")?.as_str()?;
    config
        .get("providers")?
        .as_array()?
        .iter()
        .find(|row| row.get("id").and_then(serde_json::Value::as_str) == Some(id))
        .and_then(|row| row.get("model").and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_owned)
}

/// `getLogoDisplayData()` reads the active custom provider's display name and
/// prefixes it to `API Usage FREE!`. The config row is the Rust equivalent of
/// `readCurrentCustomApiProvider()`.
fn provider_name_from_config(config: &serde_json::Value) -> Option<String> {
    let id = config.get("current_provider_id")?.as_str()?;
    config
        .get("providers")?
        .as_array()?
        .iter()
        .find(|row| row.get("id").and_then(serde_json::Value::as_str) == Some(id))
        .and_then(|row| row.get("name").and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

fn current_provider_model() -> Option<String> {
    let home = crate::config::claudex_home()?;
    let raw = std::fs::read_to_string(home.join("config.json")).ok()?;
    let config: serde_json::Value = serde_json::from_str(&raw).ok()?;
    provider_model_from_config(&config)
}

fn current_provider_name() -> Option<String> {
    let home = crate::config::claudex_home()?;
    let raw = std::fs::read_to_string(home.join("config.json")).ok()?;
    let config: serde_json::Value = serde_json::from_str(&raw).ok()?;
    provider_name_from_config(&config)
}

/// `getMainLoopModel()`'s `ANTHROPIC_MODEL || settings.model || default` with
/// this port's provider row standing in for the environment leg legacy fills
/// by re-laying `applyPersistedCustomApiEndpointEnv`.
fn display_model() -> Option<String> {
    ["ANTHROPIC_MODEL", "CLAUDEX_MODEL"]
        .iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        })
        .or_else(current_provider_model)
}

/// The custom agent name displayed on the cwd line (`getLogoDisplayData()`'s
/// `agentName`, `CondensedLogo.tsx:80-114`). The Rust option lives on the
/// process; the persisted `agent` key is the current-settings stand-in.
fn display_agent() -> Option<String> {
    ["CLAUDE_CODE_AGENT", "CLAUDEX_AGENT"]
        .iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        })
        .or_else(|| {
            let home = crate::config::claudex_home()?;
            let raw = std::fs::read_to_string(home.join("config.json")).ok()?;
            let config: serde_json::Value = serde_json::from_str(&raw).ok()?;
            config
                .get("agent")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
}

/// Legacy's `LogoV2` full-vs-condensed choice: an explicit force, or a project
/// whose onboarding has not completed after four sightings. Release notes are
/// the third legacy trigger; this port has no release-notes reader, so a
/// caller that knows one is unseen can pass [`force`].
pub fn full_logo_visible(project: &str) -> bool {
    let force = crate::config::env_truthy(
        std::env::var("CLAUDE_CODE_FORCE_FULL_LOGO")
            .ok()
            .as_deref(),
    );
    let config = crate::config::claudex_home()
        .and_then(|home| std::fs::read_to_string(home.join("config.json")).ok())
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .unwrap_or_default();
    let project_path = std::path::Path::new(project);
    let key = crate::config::normalize_path_for_config_key(project_path);
    let entry = config
        .get("projects")
        .and_then(|projects| projects.get(&key));
    let onboarding_complete = entry
        .and_then(|entry| entry.get("hasCompletedProjectOnboarding"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || crate::tty::logo_full::project_onboarding_complete(project_path);
    let onboarding_seen = entry
        .and_then(|entry| entry.get("projectOnboardingSeenCount"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    crate::tty::logo_full::should_show_full_logo(force, onboarding_complete, onboarding_seen)
}

impl Default for Identity {
    fn default() -> Self {
        Self {
            model: crate::api::render_model_name(DEFAULT_MODEL_ID),
            logged_in: false,
            effort: "high".to_owned(),
            effort_explicit: false,
            billing: "API Usage FREE!".to_owned(),
            subscription: None,
            account: None,
            agent: None,
            // A fresh config on the first-party provider shows the notice
            // (legacy: enabled && seenCount 0 < 6).
            kirakira: true,
        }
    }
}

/// Whether the footer represents an interactive Claude.ai login, rather than
/// an environment credential that can authenticate API requests but has no
/// `/login` account behind it (`Notifications.tsx`).
fn footer_logged_in(status: &crate::auth::AuthStatus) -> bool {
    status.persistent_credentials || status.auth_method == "claude.ai"
}

impl Identity {
    /// Resolve from the same process state the rest of the CLI reads: the
    /// model override env vars, the auth store, and the effort env var. Every
    /// failure degrades to the [`Default`] value rather than blocking startup.
    pub fn resolve() -> Self {
        let model = display_model().unwrap_or_else(|| DEFAULT_MODEL_ID.to_owned());
        let status = crate::auth::inspect().ok();
        // `Notifications.tsx`'s signed-out warning describes the Claude.ai
        // login, not whether a provider has any usable request credential.
        // `auth::inspect().logged_in` is deliberately true for an environment
        // API key; using it here hid `Not logged in · Run /login` in precisely
        // the default BYO-key configuration where legacy paints that warning.
        let logged_in = status.as_ref().is_some_and(footer_logged_in);
        let effort = [
            "CLAUDE_CODE_EFFORT_LEVEL",
            "CLAUDE_EFFORT",
            "CLAUDEX_EFFORT",
        ]
        .iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| matches!(value.as_str(), "low" | "medium" | "high" | "max"))
        })
        .unwrap_or_else(|| "high".to_owned());
        let effort_explicit = [
            "CLAUDE_CODE_EFFORT_LEVEL",
            "CLAUDE_EFFORT",
            "CLAUDEX_EFFORT",
        ]
        .iter()
        .any(|key| {
            std::env::var(key)
                .ok()
                .map(|value| value.trim().to_ascii_lowercase())
                .is_some_and(|value| {
                    matches!(value.as_str(), "low" | "medium" | "high" | "max")
                })
        });

        // `isClaudeAISubscriber()` (`auth.ts:1568-1574`): a stored /login
        // record is the arm a claude.ai subscriber takes. Env-var API keys and
        // env OAuth tokens are service keys with inference-only scopes; the
        // Rust `persistent_credentials` flag is exactly the stored-record arm.
        let subscriber = status
            .as_ref()
            .is_some_and(|status| status.persistent_credentials);
        let subscription_type = status
            .as_ref()
            .and_then(|status| status.subscription_type.clone());
        // `getSubscriptionName()`'s default arm is `Claude API`, so a stored
        // subscriber whose tier the Rust store does not carry still gets a
        // subscription label rather than the BYO-key one.
        let subscription =
            subscriber.then(|| subscription_display_name(subscription_type.as_deref()).to_owned());
        // `logoV2Utils.ts:259-261`: subscriber → subscription name; otherwise
        // `<providerLabel>API Usage FREE!`, where providerLabel includes its
        // trailing ` · ` separator.
        let billing = subscription.clone().unwrap_or_else(|| {
            let provider = current_provider_name()
                .map(|name| format!("{name} \u{b7} "))
                .unwrap_or_default();
            format!("{provider}API Usage FREE!")
        });

        // `isOpus1mMergeEnabled()` (`model.ts:389-406`): only the first-party
        // provider reaches the notice.
        let first_party = status
            .as_ref()
            .map(|status| status.api_provider == "anthropic")
            .unwrap_or(true);
        let context_disabled = crate::config::env_truthy(
            std::env::var("CLAUDE_CODE_DISABLE_1M_CONTEXT")
                .ok()
                .as_deref(),
        );
        let kirakira = kirakira_visible(
            opus1m_merge_enabled(
                context_disabled,
                subscriber,
                subscription_type.as_deref(),
                first_party,
            ),
            kirakira_seen_count(),
        );
        let account = if logged_in {
            stored_account_identity()
        } else {
            None
        };
        let agent = display_agent();
        Self {
            model: crate::api::render_model_name(&model),
            logged_in,
            effort,
            effort_explicit,
            billing,
            subscription,
            account,
            agent,
            kirakira,
        }
    }
}

/// `shouldShowKirakiraNotice`'s second half: `seenCount < MAX_SHOW_COUNT`.
fn kirakira_visible(enabled: bool, seen: u32) -> bool {
    enabled && seen < KIRAKIRA_MAX_SHOW_COUNT
}

/// `isOpus1mMergeEnabled()` (`src/utils/model/model.ts:389-406`).
///
/// Inputs are the decisions that function reads: `is1mContextDisabled()`,
/// `isProSubscriber()`, `getAPIProvider() !== 'firstParty'`, and the
/// fail-closed guard for a subscriber whose tier is unknown.
fn opus1m_merge_enabled(
    context_disabled: bool,
    subscriber: bool,
    subscription_type: Option<&str>,
    first_party: bool,
) -> bool {
    if context_disabled || subscription_type == Some("pro") || !first_party {
        return false;
    }
    if subscriber && subscription_type.is_none() {
        return false;
    }
    true
}

/// `getSubscriptionName()` (`src/utils/auth.ts:1718-1733`). `auth.rs` keeps
/// its own copy private; this is the same table, including the `Claude API`
/// default arm.
fn subscription_display_name(subscription_type: Option<&str>) -> &'static str {
    match subscription_type {
        Some("enterprise") => "Claude Enterprise",
        Some("team") => "Claude Team",
        Some("max") => "Claude Max",
        Some("pro") => "Claude Pro",
        _ => "Claude API",
    }
}

/// `<config_dir>/config.json`'s `opus1mMergeNoticeSeenCount`, defaulting to 0
/// exactly as `getGlobalConfig().opus1mMergeNoticeSeenCount ?? 0` does.
fn kirakira_seen_count() -> u32 {
    let Some(home) = crate::config::claudex_home() else {
        return 0;
    };
    let file = home.join("config.json");
    let defaults = crate::config::default_global_config();
    let loaded =
        crate::config::load_global_config(&file, &defaults, &home.join("backups"), 0).config;
    loaded
        .get(KIRAKIRA_SEEN_KEY)
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or(0)
}

/// `KirakiraNotice.tsx:16-28`'s mount effect: the count only ever moves
/// forward, and it is persisted into the global config. Best-effort, like
/// legacy's `saveGlobalConfig` call: a failed write must not break startup.
pub fn record_kirakira_shown() {
    let Some(home) = crate::config::claudex_home() else {
        return;
    };
    let file = home.join("config.json");
    let backups = home.join("backups");
    let defaults = crate::config::default_global_config();
    let mut config = crate::config::load_global_config(&file, &defaults, &backups, 0).config;
    let seen = config
        .get(KIRAKIRA_SEEN_KEY)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let next = seen.saturating_add(1);
    if next == seen {
        return;
    }
    config[KIRAKIRA_SEEN_KEY] = serde_json::json!(next);
    let _ = crate::config::save_global_config_with_backup_dir(
        &file,
        &config,
        &defaults,
        Some(backups.as_path()),
    );
}

/// `getOauthAccountInfo()?.emailAddress`, else the organization name, from
/// the Rust credential record's `account` envelope. Legacy reads the same
/// fields from its global config's `oauthAccount`; the Rust CLI keeps them in
/// `oauth.json` (see `OauthAccountInfo` in `auth.rs`).
fn stored_account_identity() -> Option<String> {
    let dir = crate::auth::config_dir().ok()?;
    let contents = std::fs::read_to_string(dir.join("oauth.json")).ok()?;
    let stripped = contents.strip_prefix('\u{feff}').unwrap_or(&contents);
    let value: serde_json::Value = serde_json::from_str(stripped).ok()?;
    let account = value.get("account").unwrap_or(&value);
    let field = |keys: &[&str]| {
        keys.iter().find_map(|key| {
            let snake = crate::analytics::camel_to_snake_case(key);
            account
                .get(*key)
                .or_else(|| account.get(snake.as_str()))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        })
    };
    field(&["emailAddress", "email_address"])
        .or_else(|| field(&["organizationName", "organization_name"]))
        .or_else(|| field(&["displayName", "display_name"]))
}

impl Identity {
    fn effort_suffix(&self) -> String {
        if !self.effort_explicit {
            return String::new();
        }
        match self.effort.as_str() {
            "" => String::new(),
            "none" => " with no thinking".to_owned(),
            level => format!(" with {level} effort"),
        }
    }

    /// The model column with legacy's `getEffortSuffix` appended
    /// (`CondensedLogo.tsx:74`).
    pub fn model_display(&self) -> String {
        format!("{}{}", self.model, self.effort_suffix())
    }

    /// `Sonnet 4.6 with high effort · API Usage FREE!` — legacy's second logo
    /// row (`CondensedLogo.tsx:74-79`, `logoV2Utils.ts:261`).
    pub fn model_line(&self) -> String {
        format!("{} \u{b7} {}", self.model_display(), self.billing)
    }

    /// `● high · /effort` (`EffortIndicator.ts:24`). The footer reports the
    /// resolved effort level even when no explicit level was chosen, which is
    /// why this is independent of [`Self::effort_suffix`]'s `effort_explicit`
    /// gate.
    pub fn effort_line(&self) -> String {
        let symbol = match self.effort.as_str() {
            "low" => "\u{25cb}",
            "medium" => "\u{25d0}",
            "max" => "\u{25c9}",
            _ => "\u{25cf}",
        };
        format!("{symbol} {} \u{b7} /effort", self.effort)
    }
}
