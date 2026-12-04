//! Port of `src/services/mcp/officialRegistry.ts`.
//!
//! Legacy keeps one module-global `Set<string>` of normalized official MCP
//! server URLs. A fire-and-forget fetch at startup fills it, and the analytics
//! metadata gate (`src/services/analytics/metadata.ts:112`) reads it to decide
//! whether an MCP base URL may be logged verbatim. The lookup is fail-closed:
//! before the fetch lands, and after it fails, every URL is non-official.
//!
//! The registry request is the one place legacy hard-codes
//! `api.anthropic.com`; there is no base-URL override, so this port keeps the
//! same constant rather than routing through a provider-aware client.

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// `https://api.anthropic.com/mcp-registry/v0/servers?version=latest&visibility=commercial`
/// (`officialRegistry.ts:40`). The query is part of the request, not a filter
/// applied locally: the registry returns only commercial-visibility servers.
pub const OFFICIAL_MCP_REGISTRY_URL: &str =
    "https://api.anthropic.com/mcp-registry/v0/servers?version=latest&visibility=commercial";

/// `axios.get(..., { timeout: 5000 })` (`officialRegistry.ts:41`). The timeout
/// covers the whole request, matching axios's `timeout` option.
pub const OFFICIAL_MCP_REGISTRY_TIMEOUT: Duration = Duration::from_secs(5);

/// `RegistryResponse` (`officialRegistry.ts:11-13`).
#[derive(Deserialize)]
struct RegistryResponse {
    servers: Vec<RegistryEntry>,
}

/// `RegistryServer` (`officialRegistry.ts:5-9`). `server` is required: legacy
/// dereferences `entry.server.remotes`, so a missing `server` is a parse-time
/// failure that the surrounding `catch` logs and swallows.
#[derive(Deserialize)]
struct RegistryEntry {
    server: RegistryServer,
}

#[derive(Deserialize)]
struct RegistryServer {
    /// `remotes?: Array<{ url: string }>` — legacy's `?? []` also covers an
    /// explicit `null`, so both missing and null collapse to an empty list.
    #[serde(default)]
    remotes: Option<Vec<RegistryRemote>>,
}

#[derive(Deserialize)]
struct RegistryRemote {
    /// Kept as `Value` so a non-string (or missing) URL is skipped without
    /// failing the whole registry document, which is what legacy's
    /// `new URL(...)` try/catch does.
    #[serde(default)]
    url: serde_json::Value,
}

/// `let officialUrls: Set<string> | undefined` (`officialRegistry.ts:17`).
/// `None` is legacy's `undefined`: fail-closed until a successful fetch.
static OFFICIAL_URLS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn lock_urls() -> MutexGuard<'static, Option<HashSet<String>>> {
    OFFICIAL_URLS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `normalizeUrl` (`officialRegistry.ts:19-27`): parse as an absolute URL,
/// drop the query string, then drop **one** trailing slash.
///
/// The result matches what `getLoggingSafeMcpBaseUrl` produces, so a direct
/// set-membership check stands in for legacy's `Set.has()`.
pub fn normalize_url(url: &str) -> Option<String> {
    let mut parsed = reqwest::Url::parse(url).ok()?;
    parsed.set_query(None);
    let normalized = parsed.to_string();
    Some(
        normalized
            .strip_suffix('/')
            .unwrap_or(&normalized)
            .to_owned(),
    )
}

/// The body half of [`prefetch_official_mcp_urls`]: parse
/// `{servers:[{server:{remotes:[{url}]}}]}` into the normalized URL set.
fn parse_registry_urls(body: &str) -> Result<HashSet<String>> {
    let document: RegistryResponse = serde_json::from_str(body)
        .context("MCP registry response was not the expected JSON shape")?;
    let mut urls = HashSet::new();
    for entry in document.servers {
        for remote in entry.server.remotes.unwrap_or_default() {
            let Some(url) = remote.url.as_str() else {
                continue;
            };
            if let Some(normalized) = normalize_url(url) {
                urls.insert(normalized);
            }
        }
    }
    Ok(urls)
}

/// The network half. `reqwest::blocking` matches the MCP remote client in
/// `mcp.rs`, and the builder timeout is the axios 5 s bound.
fn fetch_registry_body(url: &str) -> Result<String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(OFFICIAL_MCP_REGISTRY_TIMEOUT)
        .build()
        .context("could not create the MCP registry HTTP client")?;
    let response = client
        .get(url)
        .send()
        .context("MCP registry request failed")?;
    let status = response.status();
    if !status.is_success() {
        // axios rejects non-2xx by default; the caller logs and keeps the
        // previous (or `None`) set.
        bail!("MCP registry request failed with status {status}");
    }
    response
        .text()
        .context("MCP registry response body was unreadable")
}

/// Fire-and-forget fetch of the official MCP registry
/// (`prefetchOfficialMcpUrls`, `officialRegistry.ts:33-60`).
///
/// Failures are logged and swallowed: a registry outage must never fail a
/// session. On success the previous set is replaced wholesale, exactly as
/// legacy assigns `officialUrls = urls`.
pub fn prefetch_official_mcp_urls() {
    prefetch_with(|name| std::env::var(name).ok(), fetch_registry_body);
}

/// The testable core. The env lookup is injected so the skip gate can be
/// exercised without touching process globals, and the fetch is a parameter
/// so tests never reach the network.
fn prefetch_with(env: impl Fn(&str) -> Option<String>, fetch: impl FnOnce(&str) -> Result<String>) {
    // Legacy's bare `if (process.env.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC)
    // return` — presence, not truthiness (`"0"` still skips). The analytics
    // gate carries that exact rule.
    if crate::analytics::is_essential_traffic_only(&env) {
        return;
    }
    match fetch(OFFICIAL_MCP_REGISTRY_URL).and_then(|body| parse_registry_urls(&body)) {
        Ok(urls) => {
            crate::log_debug(&format!(
                "[mcp-registry] Loaded {} official MCP URLs",
                urls.len()
            ));
            *lock_urls() = Some(urls);
        }
        Err(error) => {
            crate::log_debug(&format!("Failed to fetch MCP registry: {error:#}"));
        }
    }
}

/// `isOfficialMcpUrl` (`officialRegistry.ts:66-68`): true only for a
/// normalized URL that a successful fetch put in the set. An undefined
/// registry (never fetched, fetch failed, or reset) is `false`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_official_mcp_url(normalized_url: &str) -> bool {
    lock_urls()
        .as_ref()
        .is_some_and(|urls| urls.contains(normalized_url))
}

/// `resetOfficialMcpUrlsForTesting` (`officialRegistry.ts:70-72`). Test-only:
/// production never unsets the registry once a fetch succeeds.
#[cfg(test)]
pub fn reset_official_mcp_urls_for_testing() {
    *lock_urls() = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(
        pairs: &'a [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    /// Runs [`prefetch_with`] with a fetch that always fails, returning how many
    /// times the fetch was called (0 means the gate skipped the request).
    fn fetch_calls(env: impl Fn(&str) -> Option<String>) -> usize {
        let calls = std::cell::Cell::new(0);
        prefetch_with(env, |_| {
            calls.set(calls.get() + 1);
            bail!("test fetch is offline")
        });
        calls.get()
    }

    #[test]
    fn official_mcp_normalize_url_strips_query_and_one_trailing_slash() {
        assert_eq!(
            normalize_url("https://registry.example.com/mcp?token=1"),
            Some("https://registry.example.com/mcp".to_owned())
        );
        assert_eq!(
            normalize_url("https://registry.example.com/mcp/"),
            Some("https://registry.example.com/mcp".to_owned())
        );
        assert_eq!(
            normalize_url("https://registry.example.com/mcp/?token=1#section"),
            Some("https://registry.example.com/mcp/#section".to_owned())
        );
        // The bare origin gains a `/` from URL serialization, then loses it.
        assert_eq!(
            normalize_url("https://registry.example.com"),
            Some("https://registry.example.com".to_owned())
        );
        assert_eq!(
            normalize_url("https://registry.example.com/"),
            Some("https://registry.example.com".to_owned())
        );
    }

    #[test]
    fn official_mcp_normalize_url_rejects_unparseable_input() {
        assert_eq!(normalize_url(""), None);
        assert_eq!(normalize_url("not a url"), None);
        assert_eq!(normalize_url("/relative/path"), None);
        assert_eq!(normalize_url("https://"), None);
    }

    #[test]
    fn official_mcp_prefetch_skips_when_nonessential_traffic_is_disabled() {
        reset_official_mcp_urls_for_testing();
        let env_name = crate::analytics::ESSENTIAL_TRAFFIC_ENV_VAR;
        assert_eq!(fetch_calls(lookup(&[(env_name, "1")])), 0);
        // Presence, not truthiness: "0" and "false" still restrict traffic.
        assert_eq!(fetch_calls(lookup(&[(env_name, "0")])), 0);
        assert_eq!(fetch_calls(lookup(&[(env_name, "false")])), 0);
        // Empty is JS-falsy and does not skip.
        assert_eq!(fetch_calls(lookup(&[(env_name, "")])), 1);
        assert_eq!(fetch_calls(lookup(&[])), 1);
        // A failed fetch leaves the registry undefined: fail-closed.
        assert!(!is_official_mcp_url("https://registry.example.com/mcp"));
    }

    #[test]
    fn official_mcp_lookup_parses_registry_and_resets() {
        reset_official_mcp_urls_for_testing();
        let body = r#"{
            "servers": [
                {"server": {"remotes": [
                    {"url": "https://registry.example.com/mcp/?token=secret"},
                    {"url": "https://registry.example.com/second"}
                ]}},
                {"server": {}},
                {"server": {"remotes": [{"url": 42}, {}]}}
            ]
        }"#;
        prefetch_with(lookup(&[]), |url| {
            assert_eq!(url, OFFICIAL_MCP_REGISTRY_URL);
            Ok(body.to_owned())
        });
        assert!(is_official_mcp_url("https://registry.example.com/mcp"));
        assert!(is_official_mcp_url("https://registry.example.com/second"));
        // The lookup expects the already-normalized form.
        assert!(!is_official_mcp_url("https://registry.example.com/mcp/"));
        assert!(!is_official_mcp_url("https://other.example.com/mcp"));
        reset_official_mcp_urls_for_testing();
        assert!(!is_official_mcp_url("https://registry.example.com/mcp"));
    }

    #[test]
    fn official_mcp_malformed_registry_keeps_the_previous_set() {
        reset_official_mcp_urls_for_testing();
        prefetch_with(lookup(&[]), |_| {
            Ok(r#"{"servers":[{"server":{"remotes":[{"url":"https://registry.example.com/mcp"}]}}]}"#
                .to_owned())
        });
        assert!(is_official_mcp_url("https://registry.example.com/mcp"));
        prefetch_with(lookup(&[]), |_| Ok("not json".to_owned()));
        // Legacy's `catch` logs and leaves `officialUrls` untouched.
        assert!(is_official_mcp_url("https://registry.example.com/mcp"));
        reset_official_mcp_urls_for_testing();
    }
}
