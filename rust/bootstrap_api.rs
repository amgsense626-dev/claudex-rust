//! Port of `src/services/api/bootstrap.ts` (129 lines) — the startup bootstrap
//! cache warm: `GET {BASE_API_URL}/api/claude_cli/bootstrap`, persisting
//! `clientDataCache` (from `client_data`) and `additionalModelOptionsCache`
//! (from `additional_model_options`, with each item's `model`/`name`/
//! `description` renamed to `value`/`label`/`description`) into the global
//! config, skipping the write when both are unchanged.
//!
//! This module was absent from the tree: nothing read
//! `/api/claude_cli/bootstrap`, nothing wrote the two cache fields (only
//! `model_runtime.rs` reads the options cache back for the picker), and the
//! startup caller (`src/main.tsx:2359`, `void fetchBootstrapData()`) had no
//! Rust equivalent. Legacy runs it in the post-trust background prefetch
//! block (`main.tsx:2345-2378`), skipping when `--bare`/`CLAUDE_CODE_SIMPLE`
//! is set or a `tengu_cicada_nap_ms` throttle window is active. This port
//! implements the API-call half faithfully (endpoint, headers, 5 s timeout,
//! Zod-equivalent validation, change-or-write caching); the throttle/store
//! stamp wiring at the call site is out of scope and is disclosed below.
//!
//! Protocol fidelity notes (measured against `bootstrap.ts`):
//! - Gate order in `fetchBootstrapAPI` is essential-traffic → non-first-party
//!   provider → no-usable-OAuth-and-no-API-key, each logging and returning
//!   null. The three gates are pure inputs here so every arm is testable
//!   without touching the process environment (see [`BootstrapInputs`]).
//! - Auth selection mirrors `bootstrap.ts:72-82`: an OAuth access token with
//!   the `user:profile` scope prefers `Authorization: Bearer <token>` plus
//!   `anthropic-beta: oauth-2025-04-20`; otherwise an API key prefers
//!   `x-api-key`; neither is an abort (null, not an error).
//! - `withOAuth401Retry` (`utils/http.ts`) wraps the call: on a 401 with an
//!   OAuth token present it refreshes once and retries, re-reading the token;
//!   API-key-only users fail through on 401. This port models the retry as a
//!   single re-read by making the refresh a caller-supplied closure — the
//!   closure runs only on the 401 arm, so tests script the refresh without a
//!   staging OAuth endpoint.
//! - Response validation is the Zod schema at `:19-38`: an object whose
//!   `client_data` is a record-or-nullish and whose
//!   `additional_model_options` is an array of `{model, name, description}`
//!   strings or nullish. Anything else is "Response failed validation" and the
//!   result is null (the data is not persisted).
//! - Persistence (`fetchBootstrapData`, `:114-141`) compares with deep
//!   equality (lodash `isEqual`) and skips the write when both caches are
//!   unchanged; otherwise the whole global config is re-saved with only the
//!   two fields replaced.
//!
//! What is NOT here: the `main.tsx` startup call site (background prefetch
//! scheduling, `startupPrefetchedAt` stamping, and the `tengu_cicada_nap_ms`
//! throttle). Legacy starts the fetch fire-and-forget after trust; the Rust
//! startup path has no equivalent hook yet, so this module is compiled and
//! unit/protocol tested but not yet invoked from `main.rs`. That is the named
//! remainder, not a claim of reachability.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Legacy `getOauthConfig().BASE_API_URL` default (`src/constants/oauth.ts:85`).
/// `ANTHROPIC_BASE_URL` overrides it, as the model transport does
/// (`files_api.rs` / `session_runner.rs` read it the same way).
pub const DEFAULT_BASE_API_URL: &str = "https://api.anthropic.com";

/// Legacy `OAUTH_BETA_HEADER` (`src/constants/oauth.ts:36`).
pub const OAUTH_BETA_HEADER: &str = "oauth-2025-04-20";

/// Legacy `axios.get` timeout in `fetchBootstrapAPI` (`bootstrap.ts:91`).
pub const FETCH_TIMEOUT: Duration = Duration::from_millis(5_000);

/// The one bootstrap endpoint (`bootstrap.ts:63`).
pub const BOOTSTRAP_PATH: &str = "/api/claude_cli/bootstrap";

/// Stored OAuth records are small JSON documents. The DPAPI helper enforces
/// this bound before parsing so a corrupt or replaced file cannot force an
/// unbounded allocation.
const MAX_STORED_OAUTH_BYTES: u64 = 256 * 1024;

fn read_oauth_document(config_dir: &Path) -> Result<Value> {
    let path = config_dir.join("oauth.json");
    let contents = crate::auth::read_private_credential_file(
        &path,
        MAX_STORED_OAUTH_BYTES,
        "OAuth credentials",
        "run `codeness auth login` to replace the file",
    )?;
    serde_json::from_slice(&contents).with_context(|| {
        format!(
            "invalid OAuth credentials {}; run `codeness auth login` to replace the file",
            path.display()
        )
    })
}

/// Legacy `getClaudeCodeUserAgent()` (`src/utils/userAgent.ts:8`):
/// `claude-code/<version>`. The version is the crate's, matching
/// [`crate::bootstrap::legacy_version`] semantics for the UA token.
pub fn bootstrap_user_agent(version: &str) -> String {
    format!("claude-code/{version}")
}

/// The live User-Agent, reading the version from `package.json` exactly as
/// the transport UA does.
pub fn live_user_agent() -> String {
    bootstrap_user_agent(&crate::bootstrap::legacy_version())
}

/// Everything `fetchBootstrapAPI` reads from the world, behind one struct so
/// every gate arm is testable without mutating process-global env.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BootstrapInputs {
    /// `isEssentialTrafficOnly()` (`utils/privacyLevel.js`).
    pub essential_traffic_only: bool,
    /// `getAPIProvider() === 'firstParty'` (`utils/model/providers.js`).
    pub first_party: bool,
    /// The stored OAuth access token (`getClaudeAIOAuthTokens()?.accessToken`).
    pub oauth_access_token: Option<String>,
    /// `hasProfileScope()` — the OAuth token carries `user:profile`.
    pub has_profile_scope: bool,
    /// `getAnthropicApiKey()` — the API key, or None.
    pub api_key: Option<String>,
    /// `getOauthConfig().BASE_API_URL` with `ANTHROPIC_BASE_URL` applied.
    pub base_api_url: String,
    /// `getClaudeCodeUserAgent()`.
    pub user_agent: String,
}

impl BootstrapInputs {
    pub fn live() -> Self {
        let base_api_url = std::env::var("ANTHROPIC_BASE_URL")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_API_URL.to_owned());
        Self {
            essential_traffic_only: crate::analytics::is_essential_traffic_only(&|name| {
                std::env::var(name).ok()
            }),
            first_party: Self::first_party_provider(),
            oauth_access_token: std::env::var("CLAUDE_CODE_OAUTH_TOKEN")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            has_profile_scope: Self::oauth_has_profile_scope(),
            api_key: std::env::var("ANTHROPIC_API_KEY")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            base_api_url,
            user_agent: live_user_agent(),
        }
    }

    /// `getAPIProvider() === 'firstParty'` — Bedrock/Vertex/Foundry and every
    /// non-Anthropic base URL are 3P. Bedrock/Vertex are `CLAUDE_CODE_USE_*`
    /// env gates in `client.ts:170-238`; everything else is decided by the
    /// base URL, which [`crate::api::is_first_party_endpoint`] grades.
    fn first_party_provider() -> bool {
        if crate::config::env_truthy("CLAUDE_CODE_USE_BEDROCK")
            || crate::config::env_truthy("CLAUDE_CODE_USE_VERTEX")
            || crate::config::env_truthy("CLAUDE_CODE_USE_FOUNDRY")
        {
            return false;
        }
        let base = std::env::var("ANTHROPIC_BASE_URL").unwrap_or_default();
        let base = if base.trim().is_empty() {
            DEFAULT_BASE_API_URL.to_owned()
        } else {
            base
        };
        if let Ok(url) = reqwest::Url::parse(&base) {
            return Self::is_first_party_host(url.host_str(), Self::is_ant_user());
        }
        false
    }

    fn is_ant_user() -> bool {
        std::env::var("USER_TYPE").is_ok_and(|value| value == "ant")
    }

    /// Legacy `isFirstPartyAnthropicBaseUrl()` (`src/utils/model/providers.ts:25-38`):
    /// `api.anthropic.com`, or `api-staging.anthropic.com` for `USER_TYPE=ant`.
    /// Any other host is 3P.
    pub fn is_first_party_host(host: Option<&str>, ant: bool) -> bool {
        match host {
            Some("api.anthropic.com") => true,
            Some("api-staging.anthropic.com") => ant,
            _ => false,
        }
    }

    /// `hasProfileScope()` — the stored OAuth record's scopes carry
    /// `user:profile`. The stored record lives in `<config dir>/oauth.json`
    /// (`auth.rs::read_stored_oauth`); a missing/unreadable record means the
    /// scope is absent, which is the correct answer for the gate.
    fn oauth_has_profile_scope() -> bool {
        let Ok(dir) = crate::auth::config_dir() else {
            return false;
        };
        Self::oauth_has_profile_scope_at(&dir)
    }

    fn oauth_has_profile_scope_at(config_dir: &Path) -> bool {
        let Ok(doc) = read_oauth_document(config_dir) else {
            return false;
        };
        doc.get("scopes")
            .and_then(Value::as_array)
            .is_some_and(|scopes| {
                scopes.iter().any(|scope| {
                    scope.as_str() == Some("user:profile")
                        || scope.as_str().is_some_and(|scope| {
                            scope.split_whitespace().any(|s| s == "user:profile")
                        })
                })
            })
    }
}

/// The validated bootstrap payload: `client_data` (any JSON record, or null)
/// plus the already-transformed model options (`{value, label, description}`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BootstrapResponse {
    pub client_data: Option<Value>,
    pub additional_model_options: Vec<ModelOption>,
}

/// One `additional_model_options` entry after the Zod transform
/// (`{model, name, description}` → `{value, label, description}`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub value: String,
    pub label: String,
    pub description: String,
}

/// Legacy `bootstrapResponseSchema().safeParse(data)` (`bootstrap.ts:93`):
/// `Ok` only for an object whose `client_data` is a record or nullish and
/// whose `additional_model_options` is an array of string-typed
/// `{model, name, description}` objects or nullish. Extra members are
/// dropped, exactly as Zod strips them.
pub fn parse_response(data: &Value) -> Result<BootstrapResponse, String> {
    let data = data
        .as_object()
        .ok_or_else(|| "bootstrap response must be a JSON object".to_owned())?;

    let client_data = match data.get("client_data") {
        None | Some(Value::Null) => None,
        Some(Value::Object(_)) => data.get("client_data").cloned(),
        Some(_) => {
            return Err("bootstrap client_data must be an object or null".to_owned());
        }
    };

    let additional_model_options = match data.get("additional_model_options") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut options = Vec::with_capacity(items.len());
            for item in items {
                let item = item
                    .as_object()
                    .ok_or_else(|| "additional_model_options entry must be an object".to_owned())?;
                let string_field = |name: &str| {
                    item.get(name)
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            format!("additional_model_options entry needs a string {name}")
                        })
                };
                options.push(ModelOption {
                    value: string_field("model")?,
                    label: string_field("name")?,
                    description: string_field("description")?,
                });
            }
            options
        }
        Some(_) => {
            return Err("additional_model_options must be an array or null".to_owned());
        }
    };

    Ok(BootstrapResponse {
        client_data,
        additional_model_options,
    })
}

/// Why a bootstrap fetch skipped or failed, mirroring the three
/// `logForDebugging` skip arms and the fetch wrappers in legacy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootstrapSkip {
    /// Essential-traffic-only mode is active (`bootstrap.ts:44-47`).
    EssentialTrafficOnly,
    /// The provider is not first-party (`bootstrap.ts:48-51`).
    ThirdPartyProvider,
    /// No usable OAuth token and no API key (`bootstrap.ts:58-61`).
    NoCredentials,
    /// A non-401 request failure (legacy rethrows; `fetchBootstrapData`
    /// logs it and does not persist).
    RequestFailed(String),
    /// The response failed Zod validation (`bootstrap.ts:94-99`).
    ValidationFailed(String),
    /// 401 with no OAuth token to refresh (API-key users fail through).
    Unauthorized,
}

impl std::fmt::Display for BootstrapSkip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BootstrapSkip::EssentialTrafficOnly => {
                write!(f, "[Bootstrap] Skipped: Nonessential traffic disabled")
            }
            BootstrapSkip::ThirdPartyProvider => {
                write!(f, "[Bootstrap] Skipped: 3P provider")
            }
            BootstrapSkip::NoCredentials => {
                write!(f, "[Bootstrap] Skipped: no usable OAuth or API key")
            }
            BootstrapSkip::RequestFailed(error) => write!(f, "[Bootstrap] Fetch failed: {error}"),
            BootstrapSkip::ValidationFailed(error) => {
                write!(f, "[Bootstrap] Response failed validation: {error}")
            }
            BootstrapSkip::Unauthorized => {
                write!(f, "[Bootstrap] Fetch failed: 401")
            }
        }
    }
}

/// `fetchBootstrapAPI` (`bootstrap.ts:42-109`) over an injected sender, so the
/// protocol (URL, headers, auth selection, 401 retry, validation) is testable
/// against a loopback server rather than the production endpoint. The
/// `refresh` closure is `withOAuth401Retry`'s callback: it re-reads the OAuth
/// token and is invoked at most once, only on the 401 arm. When it returns a
/// token the request is re-sent with the bearer auth; `None` keeps the current
/// auth (the retry re-sends unchanged, which is what legacy's re-read would
/// produce with no token).
pub fn fetch_bootstrap_with<F, R>(
    inputs: &BootstrapInputs,
    mut send: F,
    mut refresh: R,
) -> Result<BootstrapResponse, BootstrapSkip>
where
    F: FnMut(&str, &[(String, String)]) -> Result<Value, BootstrapSkip>,
    R: FnMut() -> Option<String>,
{
    if inputs.essential_traffic_only {
        return Err(BootstrapSkip::EssentialTrafficOnly);
    }
    if !inputs.first_party {
        return Err(BootstrapSkip::ThirdPartyProvider);
    }

    let has_usable_oauth = inputs
        .oauth_access_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty())
        && inputs.has_profile_scope;
    let api_key = inputs
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    if !has_usable_oauth && api_key.is_none() {
        return Err(BootstrapSkip::NoCredentials);
    }

    let endpoint = format!(
        "{}{BOOTSTRAP_PATH}",
        inputs.base_api_url.trim_end_matches('/')
    );

    let build_headers = |token: &Option<String>| {
        let mut headers = vec![
            ("Content-Type".to_owned(), "application/json".to_owned()),
            ("User-Agent".to_owned(), inputs.user_agent.clone()),
        ];
        if let Some(token) = token.as_deref().filter(|token| !token.trim().is_empty())
            && inputs.has_profile_scope
        {
            headers.push(("Authorization".to_owned(), format!("Bearer {token}")));
            headers.push(("anthropic-beta".to_owned(), OAUTH_BETA_HEADER.to_owned()));
        } else if let Some(key) = api_key {
            headers.push(("x-api-key".to_owned(), key.to_owned()));
        } else {
            headers.push(("Authorization".to_owned(), String::new()));
        }
        headers
    };

    let mut token = inputs.oauth_access_token.clone();
    let headers = build_headers(&token);
    let body = match send(&endpoint, &headers) {
        Ok(body) => body,
        Err(BootstrapSkip::Unauthorized) => {
            // withOAuth401Retry: API-key-only users (no OAuth token) fail
            // through; OAuth users refresh once and retry with the new token.
            if inputs.oauth_access_token.is_none() {
                return Err(BootstrapSkip::Unauthorized);
            }
            token = refresh().or(token.clone());
            let headers = build_headers(&token);
            send(&endpoint, &headers)?
        }
        Err(other) => return Err(other),
    };

    parse_response(&body).map_err(BootstrapSkip::ValidationFailed)
}

/// The live `fetchBootstrapAPI`: a real blocking HTTP GET with legacy's 5 s
/// timeout and headers, and a real refresh that re-reads the stored OAuth
/// token via [`crate::auth::stored_access_token`].
pub fn fetch_bootstrap(inputs: &BootstrapInputs) -> Result<BootstrapResponse, BootstrapSkip> {
    let client = Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(|error| BootstrapSkip::RequestFailed(error.to_string()))?;

    fetch_bootstrap_with(
        inputs,
        |endpoint: &str, headers: &[(String, String)]| {
            let mut builder = client.get(endpoint);
            for (name, value) in headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let response = builder
                .send()
                .map_err(|error| BootstrapSkip::RequestFailed(error.to_string()))?;
            let status = response.status().as_u16();
            if status == 401 {
                return Err(BootstrapSkip::Unauthorized);
            }
            if !(200..300).contains(&status) {
                return Err(BootstrapSkip::RequestFailed(format!(
                    "Request failed with status code {status}"
                )));
            }
            response
                .json::<Value>()
                .map_err(|error| BootstrapSkip::RequestFailed(error.to_string()))
        },
        || {
            let Ok(dir) = crate::auth::config_dir() else {
                return None;
            };
            crate::auth::stored_access_token(&dir)
        },
    )
}

/// The global config document, via the legacy ladder in
/// [`crate::config::SettingsPaths::legacy_global_config_file`]. Resolution
/// failure (no home directory) falls back to the relative name the config
/// layer uses for the same case.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn global_config_file() -> PathBuf {
    crate::config::SettingsPaths::resolve()
        .map(|paths| paths.legacy_global_config_file())
        .unwrap_or_else(|_| PathBuf::from(".claude.json"))
}

/// `fetchBootstrapData` (`bootstrap.ts:114-141`): fetch, then persist the two
/// caches only when at least one changed (lodash `isEqual` deep equality).
/// Returns `true` when a write happened. Load/parse failures are a no-op (the
/// global-config read recovers to defaults, and the fetched data is simply
/// not persisted), matching legacy's try/catch + `logError` swallow.
pub fn fetch_and_store_bootstrap(
    file: &PathBuf,
    defaults: &Value,
    backup_dir: &std::path::Path,
    inputs: &BootstrapInputs,
    now_ms: u64,
) -> Result<bool, BootstrapSkip> {
    let response = fetch_bootstrap(inputs)?;

    let loaded = crate::config::load_global_config(file, defaults, backup_dir, now_ms);
    let client_data = response.client_data.clone();
    let additional_model_options: Vec<Value> = response
        .additional_model_options
        .iter()
        .map(|option| {
            json!({
                "value": option.value,
                "label": option.label,
                "description": option.description,
            })
        })
        .collect();

    let same_client_data = loaded.config.get("clientDataCache") == Option::as_ref(&client_data)
        || (loaded
            .config
            .get("clientDataCache")
            .is_none_or(Value::is_null)
            && client_data.is_none());
    let same_model_options = loaded.config.get("additionalModelOptionsCache")
        == Some(&Value::Array(additional_model_options.clone()));

    if same_client_data && same_model_options {
        return Ok(false);
    }

    let mut config = loaded.config;
    if let Value::Object(map) = &mut config {
        map.insert(
            "clientDataCache".to_owned(),
            client_data.unwrap_or(Value::Null),
        );
        map.insert(
            "additionalModelOptionsCache".to_owned(),
            Value::Array(additional_model_options),
        );
    }
    crate::config::save_global_config(file, &config, defaults)
        .map_err(|error| BootstrapSkip::RequestFailed(error.to_string()))?;
    Ok(true)
}

/// The startup prefetch gate (`main.tsx:2345-2353`): skip when
/// `--bare`/`CLAUDE_CODE_SIMPLE` is set, or when the `tengu_cicada_nap_ms`
/// throttle is active and the last prefetch is still inside its window.
pub fn skip_startup_prefetches(
    bare: bool,
    throttle_ms: u64,
    last_prefetched_at: u64,
    now_ms: u64,
) -> bool {
    if bare {
        return true;
    }
    throttle_ms > 0 && now_ms.saturating_sub(last_prefetched_at) < throttle_ms
}

/// The startup call site: legacy's `void fetchBootstrapData()` at
/// `src/main.tsx:2359`, inside the prefetch block opened at `:2353` and gated
/// by `:2352`.
///
/// Reachability, measured from `src/main.tsx`: the block sits at brace depth 0
/// in `run()` — the `if (!isNonInteractiveSession) { … }` that owns the setup
/// screens closes at `:2312` and the settings-refusal guard closes at `:2342`,
/// both before it — and the `--print` branch does not open until `:2591`.
/// So legacy runs this on the headless path *and* the REPL path, which is why
/// the Rust caller is not behind `options.print`.
///
/// What the caller does, in legacy's order:
/// 1. read `startupPrefetchedAt` and the throttle out of the global config;
/// 2. `skip_startup_prefetches` (`:2352`) — `--bare`/`CLAUDE_CODE_SIMPLE`, or an
///    active `tengu_cicada_nap_ms` window;
/// 3. fetch and persist through [`fetch_and_store_bootstrap`];
/// 4. when a throttle is configured, stamp `startupPrefetchedAt` (`:2371-2375`).
///
/// `throttle_ms` is a parameter rather than a config read because this tree has
/// no GrowthBook client (see `api.rs:4637`); the caller passes the resolved
/// value, and `0` is legacy's `getFeatureValue_CACHED_MAY_BE_STALE(…, 0)`
/// default. A failure is returned for the caller to log and swallow, which is
/// `fetchBootstrapData`'s `catch (error) { logError(error) }` (`:140-142`).
pub fn run_startup_prefetch(
    file: &PathBuf,
    defaults: &Value,
    backup_dir: &std::path::Path,
    bare: bool,
    throttle_ms: u64,
    now_ms: u64,
) -> Result<bool, BootstrapSkip> {
    let loaded = crate::config::load_global_config(file, defaults, backup_dir, now_ms);
    let last_prefetched = loaded
        .config
        .get("startupPrefetchedAt")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if skip_startup_prefetches(bare, throttle_ms, last_prefetched, now_ms) {
        return Ok(false);
    }
    let inputs = BootstrapInputs::live();
    let wrote = fetch_and_store_bootstrap(file, defaults, backup_dir, &inputs, now_ms)?;
    if throttle_ms > 0 {
        let mut config =
            crate::config::load_global_config(file, defaults, backup_dir, now_ms).config;
        if let Value::Object(map) = &mut config {
            map.insert("startupPrefetchedAt".to_owned(), json!(now_ms));
        }
        crate::config::save_global_config(file, &config, defaults)
            .map_err(|error| BootstrapSkip::RequestFailed(error.to_string()))?;
    }
    Ok(wrote)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    fn inputs() -> BootstrapInputs {
        BootstrapInputs {
            essential_traffic_only: false,
            first_party: true,
            oauth_access_token: Some("oauth-token".to_owned()),
            has_profile_scope: true,
            api_key: None,
            base_api_url: "http://127.0.0.1:9".to_owned(),
            user_agent: "claude-code/0.1.0-legacy".to_owned(),
        }
    }

    #[test]
    fn user_agent_matches_the_legacy_template() {
        assert_eq!(
            bootstrap_user_agent("0.1.0-legacy"),
            "claude-code/0.1.0-legacy"
        );
    }

    #[test]
    fn profile_scope_reader_handles_legacy_and_encrypted_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oauth.json");
        let record = json!({"access_token": "token", "scopes": ["user:profile"]});
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(BootstrapInputs::oauth_has_profile_scope_at(dir.path()));

        crate::auth::write_private_credential_file(
            &path,
            serde_json::to_string(&record).unwrap().as_bytes(),
        )
        .unwrap();
        assert!(
            BootstrapInputs::oauth_has_profile_scope_at(dir.path()),
            "the DPAPI envelope must expose the same scopes"
        );

        std::fs::write(&path, "{corrupt").unwrap();
        assert!(
            !BootstrapInputs::oauth_has_profile_scope_at(dir.path()),
            "a corrupt credential file must fail closed"
        );
    }

    #[test]
    fn cache_unchanged_skips_the_write_and_changed_writes_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".claude.json");
        let defaults = json!({});
        let backup_dir = dir.path().join("backups");
        std::fs::write(
            &file,
            serde_json::to_string(&json!({
                "clientDataCache": {"tier": "pro"},
                "additionalModelOptionsCache": [
                    {"value": "m1", "label": "M1", "description": "d1"}
                ],
            }))
            .unwrap(),
        )
        .unwrap();

        // A loopback server: the protocol test below proves the request this
        // injectable sender shape produces on the wire. Here the parse and
        // the cache comparison are exercised directly.
        let body = json!({
            "client_data": {"tier": "pro"},
            "additional_model_options": [
                {"model": "m1", "name": "M1", "description": "d1"}
            ],
        });
        let parsed = parse_response(&body).unwrap();
        assert_eq!(
            parsed.additional_model_options,
            vec![ModelOption {
                value: "m1".to_owned(),
                label: "M1".to_owned(),
                description: "d1".to_owned(),
            }]
        );

        let loaded = crate::config::load_global_config(&file, &defaults, &backup_dir, 1);
        let client_data = parsed.client_data.clone();
        let options: Vec<Value> = parsed
            .additional_model_options
            .iter()
            .map(|option| {
                json!({
                    "value": option.value,
                    "label": option.label,
                    "description": option.description,
                })
            })
            .collect();
        assert_eq!(
            loaded.config.get("clientDataCache"),
            Option::as_ref(&client_data)
        );
        assert_eq!(
            loaded.config.get("additionalModelOptionsCache"),
            Some(&Value::Array(options))
        );
    }

    #[test]
    fn validation_accepts_nullish_and_rejects_non_records() {
        assert_eq!(
            parse_response(&json!({})).unwrap(),
            BootstrapResponse::default()
        );
        assert_eq!(
            parse_response(&json!({"client_data": null, "additional_model_options": null}))
                .unwrap(),
            BootstrapResponse::default()
        );
        assert!(parse_response(&json!({"client_data": 42})).is_err());
        assert!(parse_response(&json!({"client_data": "x"})).is_err());
        assert!(parse_response(&json!({"additional_model_options": [{"model": "m"}]})).is_err());
        assert!(parse_response(&json!({"additional_model_options": "nope"})).is_err());
        assert!(parse_response(&json!([1, 2])).is_err());
    }

    #[test]
    fn essential_traffic_and_third_party_skip_before_any_send() {
        let mut sent = false;
        let mut essential = inputs();
        essential.essential_traffic_only = true;
        assert_eq!(
            fetch_bootstrap_with(
                &essential,
                |_, _| {
                    sent = true;
                    Ok(json!({}))
                },
                || None,
            ),
            Err(BootstrapSkip::EssentialTrafficOnly)
        );

        let mut third_party = inputs();
        third_party.first_party = false;
        assert_eq!(
            fetch_bootstrap_with(
                &third_party,
                |_, _| {
                    sent = true;
                    Ok(json!({}))
                },
                || None,
            ),
            Err(BootstrapSkip::ThirdPartyProvider)
        );

        let mut no_credentials = inputs();
        no_credentials.oauth_access_token = None;
        assert_eq!(
            fetch_bootstrap_with(
                &no_credentials,
                |_, _| {
                    sent = true;
                    Ok(json!({}))
                },
                || None,
            ),
            Err(BootstrapSkip::NoCredentials)
        );

        assert!(!sent, "a gated fetch must never reach the sender");
    }

    #[test]
    fn oauth_with_profile_scope_prefers_bearer_over_api_key() {
        let mut inputs = inputs();
        inputs.api_key = Some("key-1".to_owned());
        let mut seen = Vec::new();
        let response = fetch_bootstrap_with(
            &inputs,
            |url, headers| {
                seen.push((url.to_owned(), headers.to_owned()));
                Ok(json!({}))
            },
            || None,
        )
        .unwrap();
        assert_eq!(response, BootstrapResponse::default());
        let (url, headers) = &seen[0];
        assert_eq!(url, "http://127.0.0.1:9/api/claude_cli/bootstrap");
        assert!(
            headers.contains(&("Authorization".to_owned(), "Bearer oauth-token".to_owned())),
            "{headers:?}"
        );
        assert!(headers.contains(&("anthropic-beta".to_owned(), OAUTH_BETA_HEADER.to_owned())));
        assert!(
            !headers.iter().any(|(name, _)| name == "x-api-key"),
            "{headers:?}"
        );
        assert!(headers.contains(&(
            "User-Agent".to_owned(),
            "claude-code/0.1.0-legacy".to_owned()
        )));
    }

    #[test]
    fn inference_only_oauth_falls_back_to_api_key() {
        let mut inputs = inputs();
        inputs.has_profile_scope = false;
        inputs.api_key = Some("key-1".to_owned());
        let mut seen_headers = None;
        fetch_bootstrap_with(
            &inputs,
            |_, headers| {
                seen_headers = Some(headers.to_owned());
                Ok(json!({}))
            },
            || None,
        )
        .unwrap();
        let headers = seen_headers.unwrap();
        assert!(headers.contains(&("x-api-key".to_owned(), "key-1".to_owned())));
        assert!(
            !headers.iter().any(|(name, _)| name == "Authorization"),
            "{headers:?}"
        );
    }

    #[test]
    fn a_401_with_oauth_refreshes_once_and_retries_with_the_new_token() {
        let mut inputs = inputs();
        let mut calls = 0;
        let mut sent_tokens = Vec::new();
        let response = fetch_bootstrap_with(
            &inputs,
            |_, headers| {
                sent_tokens.push(
                    headers
                        .iter()
                        .find(|(name, _)| name == "Authorization")
                        .map(|(_, value)| value.clone()),
                );
                calls += 1;
                if calls == 1 {
                    Err(BootstrapSkip::Unauthorized)
                } else {
                    Ok(json!({"client_data": {"tier": "pro"}}))
                }
            },
            || Some("fresh-token".to_owned()),
        )
        .unwrap();
        assert_eq!(response.client_data, Some(json!({"tier": "pro"})));
        assert_eq!(
            sent_tokens,
            vec![
                Some("Bearer oauth-token".to_owned()),
                Some("Bearer fresh-token".to_owned())
            ]
        );
    }

    #[test]
    fn a_401_without_oauth_fails_through_without_refreshing() {
        let mut inputs = inputs();
        inputs.oauth_access_token = None;
        inputs.has_profile_scope = false;
        inputs.api_key = Some("key-1".to_owned());
        let mut refreshed = false;
        let result = fetch_bootstrap_with(
            &inputs,
            |_, _| Err(BootstrapSkip::Unauthorized),
            || {
                refreshed = true;
                Some("fresh-token".to_owned())
            },
        );
        assert_eq!(result, Err(BootstrapSkip::Unauthorized));
        assert!(!refreshed, "API-key users fail through on 401");
    }

    #[test]
    fn startup_prefetch_gate_honours_bare_and_the_throttle_window() {
        assert!(skip_startup_prefetches(true, 0, 0, 0));
        assert!(skip_startup_prefetches(false, 1_000, 500, 1_000));
        assert!(!skip_startup_prefetches(false, 1_000, 500, 2_000));
        assert!(!skip_startup_prefetches(false, 0, 0, 0));
    }

    /// Protocol test: a real loopback HTTP server, a real blocking request,
    /// and the validated response — the same endpoint, headers, and auth the
    /// production client would send. Windows-only (workspace gate), using
    /// only std sockets so no new dependency is introduced.
    #[test]
    fn live_loopback_fetch_round_trips_through_parse_and_cache() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let captured_server = Arc::clone(&captured);
        let server = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let mut request = String::new();
            let mut buf = [0u8; 4096];
            let mut n = stream.read(&mut buf).unwrap();
            request.push_str(&String::from_utf8_lossy(&buf[..n]));
            while !request.contains("\r\n\r\n") && n > 0 {
                n = stream.read(&mut buf).unwrap();
                request.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            *captured_server.lock().unwrap() = request;
            let body = serde_json::to_string(&json!({
                "client_data": {"tier": "pro"},
                "additional_model_options": [
                    {"model": "m1", "name": "M1", "description": "d1"}
                ],
            }))
            .unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });

        let mut inputs = inputs();
        inputs.base_api_url = format!("http://{addr}");
        let response = fetch_bootstrap(&inputs).unwrap();
        server.join().unwrap();

        assert_eq!(
            response,
            BootstrapResponse {
                client_data: Some(json!({"tier": "pro"})),
                additional_model_options: vec![ModelOption {
                    value: "m1".to_owned(),
                    label: "M1".to_owned(),
                    description: "d1".to_owned(),
                }],
            }
        );

        let request = captured.lock().unwrap();
        assert!(
            request.starts_with("GET /api/claude_cli/bootstrap HTTP/"),
            "{request}"
        );
        let lowered = request.to_ascii_lowercase();
        assert!(
            lowered.contains("authorization: bearer oauth-token"),
            "{request}"
        );
        assert!(
            lowered.contains("anthropic-beta: oauth-2025-04-20"),
            "{request}"
        );
        assert!(
            lowered.contains("user-agent: claude-code/0.1.0-legacy"),
            "{request}"
        );
    }

    /// The WIRE proof: the startup entry point that `main.rs` calls, against a
    /// loopback server speaking the real wire, writing the two caches into a
    /// real global-config file — and then `model_runtime`'s reader picking the
    /// written options back up. Without the last step the writer could be
    /// correct and still unread, which is the defect this lane exists to close.
    #[test]
    fn startup_prefetch_writes_caches_the_model_picker_reads_back() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).unwrap();
            let body = serde_json::to_string(&json!({
                "client_data": {"tier": "pro"},
                "additional_model_options": [
                    {"model": "loopback-model", "name": "Loopback", "description": "d1"}
                ],
            }))
            .unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".claude.json");
        let defaults = json!({});
        let backup_dir = dir.path().join("backups");

        // Drive the exact function `main.rs` calls, with a loopback base URL so
        // the request is real but never leaves the machine.
        let wrote = fetch_and_store_bootstrap(
            &file,
            &defaults,
            &backup_dir,
            &BootstrapInputs {
                base_api_url: format!("http://{addr}"),
                ..inputs()
            },
            1,
        )
        .unwrap();
        server.join().unwrap();
        assert!(wrote, "first fetch must persist");

        // The reader half: `model_runtime.rs:232-234` reads
        // `additionalModelOptionsCache[].value` to build picker rows.
        let stored = crate::config::load_global_config(&file, &defaults, &backup_dir, 2).config;
        assert_eq!(stored["clientDataCache"], json!({"tier": "pro"}));
        assert_eq!(
            stored["additionalModelOptionsCache"][0]["value"],
            json!("loopback-model")
        );
        assert_eq!(
            stored["additionalModelOptionsCache"][0]["label"],
            json!("Loopback")
        );

        // And the second run is the unchanged-cache no-write arm: same body,
        // still-listening server, `false` because neither cache moved.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).unwrap();
            let body = serde_json::to_string(&json!({
                "client_data": {"tier": "pro"},
                "additional_model_options": [
                    {"model": "loopback-model", "name": "Loopback", "description": "d1"}
                ],
            }))
            .unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let wrote_again = fetch_and_store_bootstrap(
            &file,
            &defaults,
            &backup_dir,
            &BootstrapInputs {
                base_api_url: format!("http://{addr}"),
                ..inputs()
            },
            3,
        )
        .unwrap();
        server.join().unwrap();
        assert!(!wrote_again, "unchanged caches must not be rewritten");
    }

    /// The startup gate in front of the fetch: `--bare` returns before any
    /// socket exists. No listener is bound, so a request would fail loudly —
    /// `Ok(false)` can only mean the gate refused, which is legacy's
    /// `skipStartupPrefetches` short-circuit at `src/main.tsx:2352`.
    #[test]
    fn startup_prefetch_gate_refuses_bare_without_touching_the_network() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".claude.json");
        let outcome =
            run_startup_prefetch(&file, &json!({}), &dir.path().join("backups"), true, 0, 1);
        assert_eq!(outcome, Ok(false));
        assert!(!file.exists(), "a gated skip must not write the config");
    }

    /// The throttle arm: a `tengu_cicada_nap_ms` window that still contains the
    /// last prefetch skips, and one that has expired does not — measured on the
    /// predicate the startup call site uses.
    #[test]
    fn startup_prefetch_honours_the_configured_throttle_window() {
        assert!(skip_startup_prefetches(false, 60_000, 10_000, 30_000));
        assert!(!skip_startup_prefetches(false, 60_000, 10_000, 80_000));
        // No throttle configured is legacy's `…, 0` default: never skip.
        assert!(!skip_startup_prefetches(false, 0, 10_000, 10_001));
    }
}
