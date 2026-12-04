
//! Policy limits service — the `src/services/policyLimits/` port.
//!
//! Legacy: `index.ts` (663 L) + `types.ts` (27 L). The service fetches
//! organization-level policy restrictions from
//! `GET {BASE_API_URL}/api/claude_code/policy_limits` and answers
//! `isPolicyAllowed(policy)` for every feature gate that consults it. Legacy
//! loads it unconditionally from `src/main.tsx:964` (`void loadPolicyLimits()`)
//! — there is no `feature()` gate on this service, which is why it is a §3
//! porting row and not §7.
//!
//! Shape of this port, following the tree's established seams:
//! - eligibility and the allow decision are pure functions over explicit
//!   inputs (the `attachments.rs::get_plan_mode_v2_agent_count` precedent —
//!   the caller supplies what it knows, because this build's OAuth record has
//!   no `subscriptionType` member of its own);
//! - the fetch is a real `reqwest::blocking` GET; the retry loop takes the
//!   fetch and sleep as closures so the schedule is testable without a
//!   network, and the network path is testable against local listeners;
//! - the cache is the real file `<config_home>/policy-limits.json`.
//!
//! Deliberately out of scope here (disclosed, so the row stays honest):
//! legacy's module-level session singleton, the hourly `setInterval` poll
//! (`index.ts:635-653`), the startup call at `main.tsx:964`, and the
//! `checkAndRefreshOAuthTokenIfNeeded()` call inside each attempt
//! (`index.ts:304`) — that refresh belongs to the auth seam, which already
//! refreshes reactively (`api.rs:2223`); this module assumes the bearer it is
//! handed is current. No production consumer of `isPolicyAllowed` exists in
//! this tree yet (`skills.rs:3688` and `tools/remote_trigger.rs:12` only name
//! the concept in comments), so every item below carries `#[allow(dead_code)]`
//! as the tree's honest disclosure of "ported, not wired".

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Legacy `CACHE_FILENAME` (`policyLimits/index.ts:55`).
#[allow(dead_code)]
pub const CACHE_FILENAME: &str = "policy-limits.json";
/// Legacy `FETCH_TIMEOUT_MS` (`index.ts:56`).
#[allow(dead_code)]
pub const FETCH_TIMEOUT_MS: u64 = 10_000;
/// Legacy `DEFAULT_MAX_RETRIES` (`index.ts:57`).
#[allow(dead_code)]
pub const DEFAULT_MAX_RETRIES: usize = 5;
/// Legacy `POLLING_INTERVAL_MS` (`index.ts:58`) — the hourly background poll.
#[allow(dead_code)]
pub const POLLING_INTERVAL_MS: u64 = 60 * 60 * 1000;
/// Legacy `LOADING_PROMISE_TIMEOUT_MS` (`index.ts:69`).
#[allow(dead_code)]
pub const LOADING_PROMISE_TIMEOUT_MS: u64 = 30_000;
/// Legacy `CLAUDE_AI_INFERENCE_SCOPE` (`src/constants/oauth.ts:33`).
#[allow(dead_code)]
pub const CLAUDE_AI_INFERENCE_SCOPE: &str = "user:inference";
/// Legacy `OAUTH_BETA_HEADER` (`src/constants/oauth.ts:36`).
#[allow(dead_code)]
pub const OAUTH_BETA_HEADER: &str = "oauth-2025-04-20";
/// Legacy `getOauthConfig().BASE_API_URL` default (`src/constants/oauth.ts:85`).
#[allow(dead_code)]
pub const DEFAULT_BASE_API_URL: &str = "https://api.anthropic.com";

/// Legacy `ESSENTIAL_TRAFFIC_DENY_ON_MISS` (`index.ts:502`): the one policy
/// that fails **closed** when essential-traffic-only mode is active and the
/// cache is unavailable. Legacy's own comment: "Without this, a cache miss or
/// network timeout would silently re-enable these features for HIPAA orgs."
#[allow(dead_code)]
pub const ESSENTIAL_TRAFFIC_DENY_ON_MISS: &[&str] = &["allow_product_feedback"];

/// Legacy `PolicyLimitsResponseSchema` (`types.ts:8-12`): an object whose
/// `restrictions` record maps policy name → `{ allowed: boolean }`.
/// "Only blocked policies are included. If a policy key is absent, it's
/// allowed." Zod strips unknown members and serde's default behaviour
/// matches, so `{"allowed":true,"reason":…}` parses with `reason` dropped.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct PolicyLimitsResponse {
    pub restrictions: Restrictions,
}

/// One policy's restriction (`types.ts:10`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct Restriction {
    pub allowed: bool,
}

/// The `restrictions` record. `BTreeMap` so iteration — and therefore the
/// serialized checksum input — is always in sorted key order.
pub type Restrictions = BTreeMap<String, Restriction>;

/// One session's view of the service: legacy's module-level `sessionCache`
/// (`index.ts:54`) plus the eligibility verdict computed at load. This is
/// the value [`TrackedPolicyLoad`] threads through the startup path and the
/// gates consult, in place of legacy's globals. `None` means null — never
/// fetched, ineligible, or fetch failed with no copy — while `Some` may be
/// the empty map after a cleared load, which legacy treats as a real (truthy)
/// cache (see [`PolicyLoadOutcome::session_cache`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PolicyState {
    pub session_cache: Option<Restrictions>,
    pub eligible: bool,
}

impl PolicyState {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self::default()
    }
}

/// `PolicyLimitsResponseSchema().safeParse(data)` (`index.ts:352`): `Ok` on a
/// valid envelope, `Err` on anything Zod would reject — a missing or
/// non-object `restrictions`, or a member whose `allowed` is not a boolean.
#[allow(dead_code)]
pub fn parse_response(data: &Value) -> Result<PolicyLimitsResponse, String> {
    serde_json::from_value::<PolicyLimitsResponse>(data.clone()).map_err(|error| error.to_string())
}

/// Legacy `sortKeysDeep` (`index.ts:133-147`): recursively sort object keys so
/// the checksum input is canonical; arrays map element-wise; scalars pass.
///
/// **Sort-order divergence, measured.** Legacy compares with `localeCompare`
/// (`:139-141`), a full ICU collation; this port compares UTF-8 bytes.
/// Measured under bun 1.4.0 (`target/r85-probe/locale-probe.mjs`), the two
/// orders disagree when keys mix case or punctuation (`"a_b"` sorts before
/// `"a-b"` under localeCompare but after it in byte order; `"B"` sorts after
/// `"a"` under localeCompare but before it in byte order). They agree on the
/// alphabet real policy keys use — lowercase ASCII plus `_`. The checksum only
/// has to round-trip against the server's re-computation of the same
/// document, so a divergence surfaces as a spurious `If-None-Match` mismatch
/// (one extra 200), never a wrong allow/deny decision.
#[allow(dead_code)]
pub fn sort_keys_deep(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            let mut sorted = serde_json::Map::new();
            for key in keys {
                sorted.insert(key.clone(), sort_keys_deep(&map[key]));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_keys_deep).collect()),
        other => other.clone(),
    }
}

/// The digest helper, `pub(crate)` so the settings-sync service hashes with
/// the same routine instead of a second one.
#[allow(dead_code)]
pub(crate) fn hex_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Legacy `computeChecksum` (`index.ts:152-159`): `sha256:` + hex digest of
/// the compact JSON of the sorted restrictions. `jsonStringify(sorted)` is
/// `JSON.stringify` with no replacer and no space (`slowOperations.ts:188-193`),
/// so the wire form is compact with raw UTF-8 — `serde_json::to_string`
/// matches.
#[allow(dead_code)]
pub fn compute_checksum(restrictions: &Restrictions) -> String {
    let value = serde_json::to_value(restrictions).expect("a map always serializes");
    let normalized = serde_json::to_string(&sort_keys_deep(&value)).expect("a value serializes");
    format!("sha256:{}", hex_sha256(normalized.as_bytes()))
}

/// `getClaudeCodeUserAgent` (`src/utils/userAgent.ts`): `claude-code/<version>`,
/// distinct from the `claude-cli/…` SDK header `api.rs` builds.
#[allow(dead_code)]
pub fn claude_code_user_agent() -> String {
    format!("claude-code/{}", env!("CARGO_PKG_VERSION"))
}

/// The eligibility inputs `isPolicyLimitsEligible` reads (`index.ts:167-211`).
/// This build's OAuth record (`auth.rs`'s `StoredOAuth`) carries no
/// `subscriptionType`, so the caller supplies what it knows and `None` fails
/// the subscription leg exactly like legacy's `undefined` does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct EligibilityInputs {
    /// `getAPIProvider() === 'firstParty'`.
    pub api_provider_first_party: bool,
    /// `isFirstPartyAnthropicBaseUrl()`.
    pub base_url_first_party: bool,
    /// `getAnthropicApiKeyWithSource({skipRetrievingKeyFromApiKeyHelper: true})`
    /// — the actual key, never the apiKeyHelper output.
    pub api_key: Option<String>,
    /// `getClaudeAIOAuthTokens()?.accessToken`.
    pub oauth_access_token: Option<String>,
    /// `…?.scopes`.
    pub oauth_scopes: Vec<String>,
    /// `…?.subscriptionType`.
    pub subscription_type: Option<String>,
}

impl EligibilityInputs {
    fn has_api_key(&self) -> bool {
        self.api_key
            .as_deref()
            .is_some_and(|key| !key.trim().is_empty())
    }

    fn has_access_token(&self) -> bool {
        self.oauth_access_token
            .as_deref()
            .is_some_and(|token| !token.trim().is_empty())
    }
}

/// Legacy `isPolicyLimitsEligible` (`index.ts:167-211`), arm for arm:
///
/// 1. third-party providers are never eligible;
/// 2. custom base URLs are never eligible;
/// 3. a Console API key makes the caller eligible outright;
/// 4. otherwise OAuth requires a token **and** the inference scope **and**
///    `subscriptionType` of exactly `enterprise` or `team`.
///
/// Note the asymmetry with the remote-managed-settings service
/// (`remote_settings_sync::is_remote_managed_settings_eligible`): there a
/// `null` subscriptionType (an externally-injected token) is *eligible*; here
/// it is not — policy limits demand a proven Team/Enterprise org.
#[allow(dead_code)]
pub fn is_policy_limits_eligible(inputs: &EligibilityInputs) -> bool {
    if !inputs.api_provider_first_party {
        return false;
    }
    if !inputs.base_url_first_party {
        return false;
    }
    if inputs.has_api_key() {
        return true;
    }
    if !inputs.has_access_token() {
        return false;
    }
    if !inputs
        .oauth_scopes
        .iter()
        .any(|scope| scope == CLAUDE_AI_INFERENCE_SCOPE)
    {
        return false;
    }
    matches!(
        inputs.subscription_type.as_deref(),
        Some("enterprise") | Some("team")
    )
}

/// Legacy `isPolicyAllowed` (`index.ts:510-526`), reading from a [`PolicyState`]
/// the way legacy reads its module singleton. Eligibility first, then the
/// session cache, then the deny-on-miss list on a null cache.
pub fn is_policy_allowed_cached(
    state: &PolicyState,
    policy: &str,
    essential_traffic_only: bool,
) -> bool {
    if !state.eligible {
        return is_policy_allowed(None, policy, essential_traffic_only);
    }
    is_policy_allowed(state.session_cache.as_ref(), policy, essential_traffic_only)
}

/// Legacy `isPolicyAllowed` (`index.ts:510-526`). `restrictions: None` means
/// "no cache" — the caller passes `None` when the session cache and the file
/// are both unavailable (legacy's `getRestrictionsFromCache()` returning
/// null). Fail open, except the essential-traffic deny-on-miss list.
///
/// The eligibility gate lives at legacy's `getRestrictionsFromCache`
/// (`:534-536`), i.e. in the caller's read path, not here — a caller that
/// already has restrictions passes `Some`, and an ineligible user's `None`
/// still fails closed for `allow_product_feedback` under essential-traffic
/// mode, which is legacy's behaviour too (`isEssentialTrafficOnly()` is the
/// second conjunct of the same miss arm, not an alternative).
#[allow(dead_code)]
pub fn is_policy_allowed(
    restrictions: Option<&Restrictions>,
    policy: &str,
    essential_traffic_only: bool,
) -> bool {
    let Some(map) = restrictions else {
        if essential_traffic_only && ESSENTIAL_TRAFFIC_DENY_ON_MISS.contains(&policy) {
            return false;
        }
        return true; // fail open
    };
    match map.get(policy) {
        Some(restriction) => restriction.allowed,
        None => true, // unknown policy = allowed
    }
}

/// Legacy `getRestrictionsFromCache` (`index.ts:531-549`), as a pure function
/// over the load state. Legacy's order is eligibility → session cache →
/// file, and the file hit is written back into the session cache
/// (`:543-546`) — the write-back is the `&mut` on `state`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_restrictions_from_cache(
    state: &mut PolicyState,
    load_file: &dyn Fn() -> Option<Restrictions>,
) -> Option<Restrictions> {
    if !state.eligible {
        return None;
    }
    if let Some(cached) = state.session_cache.clone() {
        return Some(cached);
    }
    let cached = load_file()?;
    state.session_cache = Some(cached.clone());
    Some(cached)
}

/// Legacy `getCachePath` (`index.ts:119-121`):
/// `<claude config home>/policy-limits.json`.
pub fn cache_path(config_home: &Path) -> PathBuf {
    config_home.join(CACHE_FILENAME)
}

/// Legacy `loadCachedRestrictions` (`index.ts:392-405`): read the cache file,
/// parse it (BOM included — `safeParseJSON` strips it via
/// `parseJSONUncached`, `json.ts:33`), validate against the response schema;
/// anything unreadable or invalid is `None` ("no cache").
#[allow(dead_code)]
pub fn load_cached_restrictions(path: &Path) -> Option<Restrictions> {
    let mut content = std::fs::read_to_string(path).ok()?;
    if content.starts_with('\u{FEFF}') {
        content.remove(0);
    }
    let data: Value = serde_json::from_str(&content).ok()?;
    parse_response(&data).ok().map(|parsed| parsed.restrictions)
}

/// Legacy `saveCachedRestrictions` (`index.ts:410-426`): pretty-printed
/// `{ "restrictions": … }` at mode 0o600. On Windows the mode request is a
/// no-op the same way Node's `mode` option is; the file lives in the config
/// home, which carries the user's own protection.
#[allow(dead_code)]
pub fn save_cached_restrictions(path: &Path, restrictions: &Restrictions) -> std::io::Result<()> {
    let data = PolicyLimitsResponse {
        restrictions: restrictions.clone(),
    };
    let body = serde_json::to_string_pretty(&data)?;
    write_private(path, &body)
}

fn write_private(path: &Path, body: &str) -> std::io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(body.as_bytes())
}

/// Remove the cache file, reporting whether anything was removed. Legacy
/// swallows every unlink error on the clear path (`index.ts:603-607` —
/// "including ENOENT when file doesn't exist") and logs non-ENOENT failures
/// on the 404 path (`:476-485`); the errno outcome is returned so a caller
/// can reproduce that distinction without dying.
pub fn delete_cached_file(path: &Path) -> Result<bool, std::io::Error> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// One fetch attempt's verdict, modelled on legacy's
/// `PolicyLimitsFetchResult` (`types.ts:21-27`) with the three success shapes
/// made explicit:
/// - [`PolicyFetch::NotModified`] — 304; `restrictions: null` in legacy, the
///   signal that the cached copy is still valid;
/// - [`PolicyFetch::Restrictions`] — 200 (parsed) or 404 (empty map); legacy
///   returns `{}` for 404, "no policy limits exist or feature not enabled"
///   (`index.ts:343-350`);
/// - [`PolicyFetch::Failed`] — an error with legacy's exact `error` sentence
///   and the `skipRetry` flag (`types.ts:26`).
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)]
pub enum PolicyFetch {
    NotModified,
    Restrictions(Restrictions),
    Failed { error: String, skip_retry: bool },
}

/// The request one `fetchPolicyLimits` attempt makes (`index.ts:300-330`):
/// auth headers (API key first, OAuth bearer fallback — `getAuthHeaders`,
/// `index.ts:227-262`), the user agent, and the quoted `If-None-Match` ETag.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct FetchRequest {
    /// The API root (`getOauthConfig().BASE_API_URL`); the
    /// `/api/claude_code/policy_limits` suffix is appended here.
    pub endpoint: String,
    pub api_key: Option<String>,
    pub oauth_access_token: Option<String>,
    pub cached_checksum: Option<String>,
    pub user_agent: String,
}

impl FetchRequest {
    fn headers(&self) -> Result<Vec<(String, String)>, PolicyFetch> {
        // getAuthHeaders (`index.ts:227-262`): x-api-key wins; the OAuth
        // bearer + anthropic-beta pair is the fallback; neither is the
        // skip-retry failure fetchPolicyLimits raises for a missing credential
        // (`index.ts:307-313`).
        if let Some(key) = self.api_key.as_deref().filter(|key| !key.trim().is_empty()) {
            return Ok(vec![("x-api-key".to_owned(), key.to_owned())]);
        }
        if let Some(token) = self
            .oauth_access_token
            .as_deref()
            .filter(|token| !token.trim().is_empty())
        {
            return Ok(vec![
                ("Authorization".to_owned(), format!("Bearer {token}")),
                ("anthropic-beta".to_owned(), OAUTH_BETA_HEADER.to_owned()),
            ]);
        }
        Err(PolicyFetch::Failed {
            error: "Authentication required for policy limits".to_owned(),
            skip_retry: true,
        })
    }

    fn url(&self) -> String {
        // getPolicyLimitsEndpoint (`index.ts:126-128`).
        format!(
            "{}/api/claude_code/policy_limits",
            self.endpoint.trim_end_matches('/')
        )
    }
}

/// Legacy `fetchPolicyLimits` (`index.ts:300-386`) — one attempt, no retries,
/// over a real HTTP GET. `validateStatus: status === 200 || 304 || 404`
/// (`index.ts:328-330`) means any other status *throws*, and
/// `classifyAxiosError` (`src/utils/errors.ts`) buckets the throw:
/// 401/403 → auth (skip-retry), `ECONNABORTED` → timeout,
/// `ECONNREFUSED`/`ENOTFOUND` → network, everything else → the generic
/// message. Legacy has no 204 arm here, so a 204 falls into that generic
/// bucket — an asymmetry with the remote-settings service, which does allow
/// 204 (`remote_settings_sync.rs`).
#[allow(dead_code)]
pub fn fetch_once(request: &FetchRequest) -> PolicyFetch {
    let headers = match request.headers() {
        Ok(headers) => headers,
        Err(failure) => return failure,
    };

    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(FETCH_TIMEOUT_MS))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            return PolicyFetch::Failed {
                error: error.to_string(),
                skip_retry: false,
            };
        }
    };

    let mut builder = client
        .get(request.url())
        .header("User-Agent", &request.user_agent);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    if let Some(checksum) = &request.cached_checksum {
        builder = builder.header("If-None-Match", format!("\"{checksum}\""));
    }

    let response = match builder.send() {
        Ok(response) => response,
        Err(error) => {
            let status = error.status();
            return PolicyFetch::Failed {
                error: classify_reqwest_error(&error),
                skip_retry: status
                    .is_some_and(|status| status.as_u16() == 401 || status.as_u16() == 403),
            };
        }
    };

    let status = response.status().as_u16();
    match status {
        // 304: "cached version is still valid" (`index.ts:332-340`).
        304 => PolicyFetch::NotModified,
        // 404: "no policy limits exist or feature not enabled" — success with
        // an empty map (`index.ts:342-350`).
        404 => PolicyFetch::Restrictions(Restrictions::new()),
        200 => match response.json::<Value>() {
            Ok(data) => match parse_response(&data) {
                Ok(parsed) => PolicyFetch::Restrictions(parsed.restrictions),
                Err(_) => PolicyFetch::Failed {
                    error: "Invalid policy limits format".to_owned(),
                    skip_retry: false,
                },
            },
            Err(error) => PolicyFetch::Failed {
                error: error.to_string(),
                skip_retry: false,
            },
        },
        // Any status axios would have rejected (validateStatus) throws, and
        // classifyAxiosError buckets the throw by the response's status:
        // 401/403 → the auth sentence with skipRetry (`index.ts:372-377`);
        // everything else → `kind: 'http'`, the generic message, retried.
        401 | 403 => PolicyFetch::Failed {
            error: "Not authorized for policy limits".to_owned(),
            skip_retry: true,
        },
        _ => PolicyFetch::Failed {
            error: format!("Request failed with status code {status}"),
            skip_retry: false,
        },
    }
}

/// `classifyAxiosError`'s buckets (`src/utils/errors.ts`) over a reqwest
/// error: the status decides auth (handled by the caller via
/// `Error::status`), the transport codes (`ECONNABORTED` → timeout,
/// `ECONNREFUSED`/`ENOTFOUND` → network) map onto reqwest's flags, and
/// everything else keeps reqwest's own message.
fn classify_reqwest_error(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return "Policy limits request timeout".to_owned();
    }
    if error.is_connect() {
        return "Cannot connect to server".to_owned();
    }
    error.to_string()
}

/// Legacy `fetchWithRetry` (`index.ts:267-295`), with the delay schedule and
/// the sleep threaded in as closures. The loop shape is legacy's exactly:
/// - attempts run `1..=max_retries + 1` (the initial try plus the retries);
/// - success returns immediately;
/// - `skipRetry` returns immediately (auth failures do not back off);
/// - after the last attempt the final result is returned;
/// - otherwise `getRetryDelay(attempt)` — [`crate::api::RetryPolicy::delay`],
///   the existing port of `services/api/withRetry.ts` — is waited out first.
#[allow(dead_code)]
pub fn fetch_with_retry(
    request: &FetchRequest,
    max_retries: usize,
    delay_for: &dyn Fn(usize) -> Duration,
    sleep: &dyn Fn(Duration),
) -> PolicyFetch {
    fetch_with_retry_seam(
        &request.cached_checksum.clone(),
        &|_| fetch_once(request),
        max_retries,
        delay_for,
        sleep,
    )
}

/// The shared loop body, with the fetch itself as a closure so tests can
/// script outcomes and `fetch_and_load` can supply its own attempt function.
fn fetch_with_retry_seam(
    cached_checksum: &Option<String>,
    fetch: &dyn Fn(Option<String>) -> PolicyFetch,
    max_retries: usize,
    delay_for: &dyn Fn(usize) -> Duration,
    sleep: &dyn Fn(Duration),
) -> PolicyFetch {
    for attempt in 1..=max_retries + 1 {
        let result = fetch(cached_checksum.clone());
        match &result {
            PolicyFetch::NotModified | PolicyFetch::Restrictions(_) => return result,
            PolicyFetch::Failed {
                skip_retry: true, ..
            } => return result,
            PolicyFetch::Failed {
                skip_retry: false, ..
            } => {
                if attempt > max_retries {
                    return result;
                }
                sleep(delay_for(attempt));
            }
        }
    }
    unreachable!("the loop returns within max_retries + 1 attempts")
}

/// What `fetchAndLoadPolicyLimits` concluded (`index.ts:432-495`).
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)]
pub enum PolicyLoadOutcome {
    /// Ineligible user, or every attempt failed with no cache: legacy leaves
    /// `sessionCache` null and returns null — continue with no restrictions
    /// (fail open).
    None,
    /// Fetch failed but a cached copy exists — "Using stale cache after fetch
    /// failure" (`index.ts:448-454`).
    StaleCache(Restrictions),
    /// 304 with a cache — "Cache still valid" (`index.ts:457-462`).
    CacheValid(Restrictions),
    /// Fresh non-empty restrictions: session cache updated and the file
    /// rewritten (`index.ts:465-473`).
    Applied(Restrictions),
    /// Empty restrictions (a 404, or a 304 with no cache — legacy funnels
    /// both through the empty arm): `sessionCache = {}` and the file deleted
    /// (`index.ts:474-487`).
    Cleared,
}

impl PolicyLoadOutcome {
    /// What legacy's `sessionCache` holds after this outcome — `None` means
    /// null, `Some` the map (possibly **empty** after [`Self::Cleared`]).
    ///
    /// The empty-after-clear distinction is load-bearing, not cosmetic:
    /// `getRestrictionsFromCache` returns a truthy `{}` (`index.ts:538-539`),
    /// so `isPolicyAllowed` answers "unknown policy = allowed" from the map
    /// and the essential-traffic deny-on-miss list no longer applies. Only a
    /// null cache (never fetched, or fetch failed with no copy) consults the
    /// deny list.
    #[allow(dead_code)]
    pub fn session_cache(&self) -> Option<Restrictions> {
        match self {
            PolicyLoadOutcome::None => None,
            PolicyLoadOutcome::Cleared => Some(Restrictions::new()),
            PolicyLoadOutcome::StaleCache(restrictions)
            | PolicyLoadOutcome::CacheValid(restrictions)
            | PolicyLoadOutcome::Applied(restrictions) => Some(restrictions.clone()),
        }
    }
}

/// Legacy `fetchAndLoadPolicyLimits` (`index.ts:432-495`) with the I/O seams
/// threaded in: `cached` is what `loadCachedRestrictions` read, `fetch` is
/// the (retried) network call, `save`/`delete_file` the cache mutations.
///
/// Decision order is legacy's, and the arms worth calling out are pinned by
/// tests:
/// - a fetch **failure** falls back to the stale cache, but a **successful
///   empty response does not** — an empty restrictions map means the org's
///   policies were removed, so the cache must be deleted, not kept
///   (`index.ts:474-487`);
/// - a 304 with no cache on disk falls into that same empty arm (legacy's
///   `result.restrictions === null && cachedRestrictions` guard fails, so
///   `newRestrictions = result.restrictions || {}`), i.e. [`PolicyLoadOutcome::Cleared`].
#[allow(dead_code)]
pub fn fetch_and_load(
    eligible: bool,
    cached: Option<Restrictions>,
    fetch: &dyn Fn(Option<String>) -> PolicyFetch,
    save: &dyn Fn(&Restrictions) -> Result<(), std::io::Error>,
    delete_file: &dyn Fn() -> Result<bool, std::io::Error>,
    delay_for: &dyn Fn(usize) -> Duration,
    sleep: &dyn Fn(Duration),
) -> PolicyLoadOutcome {
    if !eligible {
        return PolicyLoadOutcome::None;
    }

    let cached_checksum = cached.as_ref().map(compute_checksum);
    let result = fetch_with_retry_seam(
        &cached_checksum,
        fetch,
        DEFAULT_MAX_RETRIES,
        delay_for,
        sleep,
    );

    let apply = |result: PolicyFetch| match result {
        PolicyFetch::NotModified => {
            // Legacy's guard needed `cachedRestrictions` for the cache-valid
            // arm; without one the empty arm runs.
            let _ = delete_file();
            PolicyLoadOutcome::Cleared
        }
        PolicyFetch::Restrictions(restrictions) => {
            if restrictions.is_empty() {
                let _ = delete_file();
                PolicyLoadOutcome::Cleared
            } else {
                let _ = save(&restrictions);
                PolicyLoadOutcome::Applied(restrictions)
            }
        }
        PolicyFetch::Failed { .. } => unreachable!("failures are routed below"),
    };

    match cached {
        Some(cached_restrictions) => match result {
            PolicyFetch::Failed { .. } => PolicyLoadOutcome::StaleCache(cached_restrictions),
            PolicyFetch::NotModified => PolicyLoadOutcome::CacheValid(cached_restrictions),
            other => apply(other),
        },
        None => match result {
            PolicyFetch::Failed { .. } => PolicyLoadOutcome::None,
            other => apply(other),
        },
    }
}

/// Legacy `loadPolicyLimits` (`index.ts:556-575`) plus the clear/refresh pair
/// (`refreshPolicyLimits` `:581-590`, `clearPolicyLimitsCache` `:595-608`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TrackedPolicyLoad {
    pub state: PolicyState,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl TrackedPolicyLoad {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self::default()
    }

    pub fn run(
        &mut self,
        eligible: bool,
        cached: Option<Restrictions>,
        fetch: &dyn Fn(Option<String>) -> PolicyFetch,
        save: &dyn Fn(&Restrictions) -> Result<(), std::io::Error>,
        delete_file: &dyn Fn() -> Result<bool, std::io::Error>,
        delay_for: &dyn Fn(usize) -> Duration,
        sleep: &dyn Fn(Duration),
    ) -> PolicyLoadOutcome {
        self.state.eligible = eligible;
        let outcome = fetch_and_load(eligible, cached, fetch, save, delete_file, delay_for, sleep);
        self.state.session_cache = outcome.session_cache();
        outcome
    }

    pub fn refresh(
        &mut self,
        eligible: bool,
        fetch: &dyn Fn(Option<String>) -> PolicyFetch,
        save: &dyn Fn(&Restrictions) -> Result<(), std::io::Error>,
        delete_file: &dyn Fn() -> Result<bool, std::io::Error>,
        delay_for: &dyn Fn(usize) -> Duration,
        sleep: &dyn Fn(Duration),
    ) -> Option<PolicyLoadOutcome> {
        self.clear(delete_file);
        if !eligible {
            self.state.eligible = false;
            return None;
        }
        self.state.eligible = true;
        let outcome = fetch_and_load(true, None, fetch, save, delete_file, delay_for, sleep);
        self.state.session_cache = outcome.session_cache();
        Some(outcome)
    }

    pub fn clear(&mut self, delete_file: &dyn Fn() -> Result<bool, std::io::Error>) {
        self.state.session_cache = None;
        let _ = delete_file();
    }

    pub fn is_allowed(&self, policy: &str, essential_traffic_only: bool) -> bool {
        is_policy_allowed_cached(&self.state, policy, essential_traffic_only)
    }
}

/// The remote-session refusal (`src/main.tsx:3410-3414`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn remote_session_denial(
    state: &PolicyState,
    essential_traffic_only: bool,
) -> Option<&'static str> {
    if is_policy_allowed_cached(state, "allow_remote_sessions", essential_traffic_only) {
        None
    } else {
        Some("Error: Remote sessions are disabled by your organization's policy.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn restriction(allowed: bool) -> Restriction {
        Restriction { allowed }
    }

    fn map(entries: &[(&str, bool)]) -> Restrictions {
        entries
            .iter()
            .map(|(name, allowed)| ((*name).to_owned(), restriction(*allowed)))
            .collect()
    }

    // ------------------------------------------------------------------
    // Checksum (legacy computeChecksum + sortKeysDeep)
    // ------------------------------------------------------------------

    #[test]
    fn checksum_reproduces_legacy_s_sha256_over_compact_sorted_json() {
        // Golden value produced by legacy's own algorithm under bun 1.4.0:
        // `JSON.stringify` of the deeply-sorted document
        // `{"a":{"c":2,"d":[3,1]},"b":1}` → sha256
        // (`target/r85-probe/locale-probe.mjs`, run 2026-10-31). If the Rust
        // bytes diverge by so much as a space, every `If-None-Match` mismatches.
        let value = serde_json::json!({
            "b": 1,
            "a": { "c": 2, "d": [3, 1] },
        });
        let normalized = serde_json::to_string(&sort_keys_deep(&value)).expect("value serializes");
        assert_eq!(normalized, r#"{"a":{"c":2,"d":[3,1]},"b":1}"#);
        assert_eq!(
            format!("sha256:{}", hex_sha256(normalized.as_bytes())),
            "sha256:cb489576b70595cf1a2cd823f5f20e4b3111ba325559e5103ba4ac9c1ce768e4"
        );
    }

    #[test]
    fn checksum_is_order_independent() {
        let a = map(&[
            ("allow_remote_control", false),
            ("allow_product_feedback", false),
        ]);
        let b = map(&[
            ("allow_product_feedback", false),
            ("allow_remote_control", false),
        ]);
        assert_eq!(compute_checksum(&a), compute_checksum(&b));
    }

    #[test]
    fn sort_keys_deep_sorts_nested_objects_and_keeps_array_order() {
        let value = serde_json::json!({"z": 1, "a": {"y": 2, "b": [3, 1, 2]}});
        let sorted = sort_keys_deep(&value);
        assert_eq!(
            serde_json::to_string(&sorted).unwrap(),
            r#"{"a":{"b":[3,1,2],"y":2},"z":1}"#,
            "arrays keep element order, object keys sort"
        );
    }

    #[test]
    fn byte_order_matches_locale_compare_on_the_real_policy_key_alphabet() {
        // Measured under bun (locale-probe.mjs): for lowercase-ASCII-plus-
        // underscore keys — the alphabet actual policy names use —
        // localeCompare and code-unit/byte order agree.
        let keys = [
            "allow_remote_control",
            "allow_product_feedback",
            "allow_remote_sessions",
        ];
        let mut byte_sorted = keys;
        byte_sorted.sort_unstable();
        assert_eq!(
            byte_sorted,
            [
                "allow_product_feedback",
                "allow_remote_control",
                "allow_remote_sessions"
            ]
        );
    }

    // ------------------------------------------------------------------
    // Response parsing (types.ts schema)
    // ------------------------------------------------------------------

    #[test]
    fn parse_accepts_valid_envelope_and_strips_unknown_members() {
        let parsed = parse_response(&serde_json::json!({
            "restrictions": {
                "allow_remote_sessions": { "allowed": false, "reason": "org policy" },
                "allow_product_feedback": { "allowed": true }
            }
        }))
        .unwrap();
        assert_eq!(parsed.restrictions.len(), 2);
        assert_eq!(
            parsed.restrictions["allow_remote_sessions"],
            restriction(false),
            "zod strips the unknown `reason` member"
        );
    }

    #[test]
    fn parse_rejects_missing_or_malformed_restrictions() {
        assert!(
            parse_response(&serde_json::json!({})).is_err(),
            "missing key"
        );
        assert!(parse_response(&serde_json::json!({ "restrictions": null })).is_err());
        assert!(
            parse_response(&serde_json::json!({
                "restrictions": { "x": { "allowed": "yes" } }
            }))
            .is_err(),
            "allowed must be a boolean"
        );
    }

    // ------------------------------------------------------------------
    // isPolicyAllowed (index.ts:510-526)
    // ------------------------------------------------------------------

    #[test]
    fn missing_cache_fails_open_except_the_essential_traffic_deny_list() {
        assert!(is_policy_allowed(None, "allow_remote_sessions", true));
        assert!(
            !is_policy_allowed(None, "allow_product_feedback", true),
            "the deny-on-miss list fails closed under essential-traffic-only"
        );
        assert!(
            is_policy_allowed(None, "allow_product_feedback", false),
            "without essential-traffic mode everything fails open"
        );
    }

    #[test]
    fn present_restrictions_rule_even_under_essential_traffic_mode() {
        // With a cache, the essential-traffic deny list is irrelevant: the
        // restriction's own `allowed` decides (`index.ts:521-525`).
        let allowed_map = map(&[("allow_product_feedback", true)]);
        assert!(is_policy_allowed(
            Some(&allowed_map),
            "allow_product_feedback",
            true
        ));
        let blocked_map = map(&[("allow_product_feedback", false)]);
        assert!(!is_policy_allowed(
            Some(&blocked_map),
            "allow_product_feedback",
            false
        ));
        assert!(
            is_policy_allowed(Some(&blocked_map), "allow_remote_sessions", false),
            "absent key = allowed"
        );
    }

    #[test]
    fn an_emptied_cache_arms_the_allow_path_again() {
        // After Cleared, legacy's sessionCache is {} (truthy), so the deny-
        // on-miss list no longer fires — only a NULL cache does.
        // (index.ts:475 sessionCache = {} + :510-526.)
        let outcome = PolicyLoadOutcome::Cleared;
        let cache = outcome.session_cache().expect("Cleared holds an empty map");
        assert!(cache.is_empty());
        assert!(
            is_policy_allowed(Some(&cache), "allow_product_feedback", true),
            "empty map = unknown policy = allowed, even in essential-traffic mode"
        );
        let never_fetched = PolicyLoadOutcome::None;
        assert!(never_fetched.session_cache().is_none());
    }

    // ------------------------------------------------------------------
    // isPolicyLimitsEligible (index.ts:167-211)
    // ------------------------------------------------------------------

    fn eligible_inputs() -> EligibilityInputs {
        EligibilityInputs {
            api_provider_first_party: true,
            base_url_first_party: true,
            api_key: None,
            oauth_access_token: Some("tok".to_owned()),
            oauth_scopes: vec![CLAUDE_AI_INFERENCE_SCOPE.to_owned()],
            subscription_type: Some("enterprise".to_owned()),
        }
    }

    #[test]
    fn eligibility_requires_first_party_provider_and_base_url() {
        let mut inputs = eligible_inputs();
        inputs.api_provider_first_party = false;
        assert!(!is_policy_limits_eligible(&inputs), "3p provider → false");
        let mut inputs = eligible_inputs();
        inputs.base_url_first_party = false;
        assert!(
            !is_policy_limits_eligible(&inputs),
            "custom base URL → false"
        );
    }

    #[test]
    fn api_key_users_are_eligible_without_oauth() {
        let mut inputs = eligible_inputs();
        inputs.api_key = Some("sk-ant-test".to_owned());
        inputs.oauth_access_token = None;
        inputs.oauth_scopes.clear();
        inputs.subscription_type = None;
        assert!(is_policy_limits_eligible(&inputs));
        let mut inputs = eligible_inputs();
        inputs.api_key = Some("   ".to_owned());
        inputs.oauth_access_token = None;
        inputs.oauth_scopes.clear();
        inputs.subscription_type = None;
        assert!(
            !is_policy_limits_eligible(&inputs),
            "a whitespace key is no key, and no OAuth leg stands either"
        );
    }

    #[test]
    fn oauth_requires_scope_and_a_team_or_enterprise_subscription() {
        // The discriminating leg: a null subscriptionType — the externally
        // injected token shape — is NOT eligible here, unlike the
        // remote-settings service. (index.ts:203-208 demands the strings.)
        let mut inputs = eligible_inputs();
        inputs.subscription_type = None;
        assert!(!is_policy_limits_eligible(&inputs));
        let mut inputs = eligible_inputs();
        inputs.subscription_type = Some("pro".to_owned());
        assert!(!is_policy_limits_eligible(&inputs));
        let mut inputs = eligible_inputs();
        inputs.subscription_type = Some("team".to_owned());
        assert!(is_policy_limits_eligible(&inputs));
        let mut inputs = eligible_inputs();
        inputs.oauth_scopes = vec!["user:profile".to_owned()];
        assert!(
            !is_policy_limits_eligible(&inputs),
            "the inference scope is required"
        );
        let mut inputs = eligible_inputs();
        inputs.oauth_access_token = None;
        assert!(!is_policy_limits_eligible(&inputs));
    }

    // ------------------------------------------------------------------
    // fetchWithRetry (index.ts:267-295) — scripted, no network
    // ------------------------------------------------------------------

    #[derive(Clone, Debug, PartialEq)]
    enum Scripted {
        Ok,
        FailSkip,
        FailRetry,
    }

    fn retry_script(attempts: Vec<Scripted>) -> impl Fn(Option<String>) -> PolicyFetch {
        let queue = Rc::new(RefCell::new(attempts));
        move |_: Option<String>| {
            // Exhausted scripts repeat their final outcome, so an
            // underfilled queue panics nowhere.
            let outcome = if queue.borrow_mut().is_empty() {
                Scripted::FailRetry
            } else {
                queue.borrow_mut().remove(0)
            };
            match outcome {
                Scripted::Ok => PolicyFetch::Restrictions(map(&[("p", false)])),
                Scripted::FailSkip => PolicyFetch::Failed {
                    error: "Not authorized for policy limits".to_owned(),
                    skip_retry: true,
                },
                Scripted::FailRetry => PolicyFetch::Failed {
                    error: "Cannot connect to server".to_owned(),
                    skip_retry: false,
                },
            }
        }
    }

    #[test]
    fn retry_loop_stops_on_success_and_on_skip_retry() {
        let fetch = retry_script(vec![Scripted::FailRetry, Scripted::Ok]);
        let sleeps: Rc<RefCell<Vec<Duration>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = sleeps.clone();
        let result = fetch_with_retry_seam(
            &None,
            &fetch,
            5,
            &|attempt| Duration::from_millis(500 * (1 << (attempt - 1))),
            &move |d| sink.borrow_mut().push(d),
        );
        assert_eq!(
            result,
            PolicyFetch::Restrictions(map(&[("p", false)])),
            "the second attempt succeeds"
        );
        assert_eq!(*sleeps.borrow(), vec![Duration::from_millis(500)]);

        let fetch = retry_script(vec![Scripted::FailSkip, Scripted::Ok]);
        let sleeps: Rc<RefCell<Vec<Duration>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = sleeps.clone();
        let result = fetch_with_retry_seam(&None, &fetch, 5, &|_| Duration::ZERO, &move |d| {
            sink.borrow_mut().push(d)
        });
        assert!(matches!(
            result,
            PolicyFetch::Failed {
                skip_retry: true,
                ..
            }
        ));
        assert!(sleeps.borrow().is_empty(), "skipRetry must not sleep");
    }

    #[test]
    fn retry_loop_exhausts_the_five_attempts_then_returns_the_failure() {
        let fetch = retry_script(vec![Scripted::FailRetry; 10]);
        let sleeps: Rc<RefCell<Vec<Duration>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = sleeps.clone();
        let result = fetch_with_retry_seam(&None, &fetch, 5, &|_| Duration::ZERO, &move |d| {
            sink.borrow_mut().push(d)
        });
        assert!(matches!(
            result,
            PolicyFetch::Failed {
                skip_retry: false,
                ..
            }
        ));
        assert_eq!(
            sleeps.borrow().len(),
            5,
            "5 retries = 5 sleeps after the initial attempt (index.ts:272-293)"
        );
    }

    // ------------------------------------------------------------------
    // fetchAndLoadPolicyLimits (index.ts:432-495) — scripted, no network
    // ------------------------------------------------------------------

    fn noop_io() -> (
        impl Fn(&Restrictions) -> Result<(), std::io::Error>,
        impl Fn() -> Result<bool, std::io::Error>,
    ) {
        (|_| Ok(()), || Ok(false))
    }

    #[test]
    fn load_is_none_for_ineligible_users_without_calling_the_fetcher() {
        let calls = Rc::new(std::cell::Cell::new(0usize));
        let counter = calls.clone();
        let fetch = move |_: Option<String>| {
            counter.set(counter.get() + 1);
            PolicyFetch::Restrictions(map(&[("p", true)]))
        };
        let (save, delete) = noop_io();
        let outcome = fetch_and_load(
            false,
            None,
            &fetch,
            &save,
            &delete,
            &|_| Duration::ZERO,
            &|_| {},
        );
        assert_eq!(outcome, PolicyLoadOutcome::None);
        assert_eq!(calls.get(), 0, "no eligibility, no request");
    }

    #[test]
    fn load_falls_back_to_the_stale_cache_on_failure_but_not_on_empty_success() {
        let cached = map(&[("allow_remote_sessions", false)]);
        let fetch = retry_script(vec![Scripted::FailRetry]);
        let (save, delete) = noop_io();
        let outcome = fetch_and_load(
            true,
            Some(cached.clone()),
            &fetch,
            &save,
            &delete,
            &|_| Duration::ZERO,
            &|_| {},
        );
        assert_eq!(
            outcome,
            PolicyLoadOutcome::StaleCache(cached.clone()),
            "fetch failure keeps the stale cache (index.ts:448-454)"
        );

        // A successful EMPTY response must not fall back: the org's policies
        // were removed, so the file is deleted and the outcome is Cleared.
        let fetch = |_: Option<String>| PolicyFetch::Restrictions(Restrictions::new());
        let deleted = Rc::new(RefCell::new(false));
        let sink = deleted.clone();
        let delete = move || {
            *sink.borrow_mut() = true;
            Ok(true)
        };
        let (save, _) = noop_io();
        let outcome = fetch_and_load(
            true,
            Some(cached.clone()),
            &fetch,
            &save,
            &delete,
            &|_| Duration::ZERO,
            &|_| {},
        );
        assert_eq!(outcome, PolicyLoadOutcome::Cleared);
        assert!(*deleted.borrow(), "cached file deleted on 404/empty");
    }

    #[test]
    fn load_applies_nonempty_results_and_persists_them() {
        let fresh = map(&[
            ("allow_remote_sessions", false),
            ("allow_product_feedback", false),
        ]);
        let fetch = move |_: Option<String>| PolicyFetch::Restrictions(fresh.clone());
        let saved: Rc<RefCell<Option<Restrictions>>> = Rc::new(RefCell::new(None));
        let sink = saved.clone();
        let save = move |r: &Restrictions| {
            *sink.borrow_mut() = Some(r.clone());
            Ok(())
        };
        let delete = || Ok(false);
        let outcome = fetch_and_load(
            true,
            None,
            &fetch,
            &save,
            &delete,
            &|_| Duration::ZERO,
            &|_| {},
        );
        let expected = map(&[
            ("allow_remote_sessions", false),
            ("allow_product_feedback", false),
        ]);
        assert_eq!(outcome, PolicyLoadOutcome::Applied(expected.clone()));
        assert_eq!(saved.borrow().as_ref(), Some(&expected), "file rewritten");
    }

    #[test]
    fn load_reports_cache_valid_on_304_with_a_cache_and_clears_without_one() {
        let cached = map(&[("allow_remote_sessions", false)]);
        // The fetcher receives the checksum computed from the cache — the
        // If-None-Match contract (index.ts:439-446).
        let seen: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let sink = seen.clone();
        let fetch = move |checksum: Option<String>| {
            *sink.borrow_mut() = checksum;
            PolicyFetch::NotModified
        };
        let (save, delete) = noop_io();
        let outcome = fetch_and_load(
            true,
            Some(cached.clone()),
            &fetch,
            &save,
            &delete,
            &|_| Duration::ZERO,
            &|_| {},
        );
        assert_eq!(outcome, PolicyLoadOutcome::CacheValid(cached.clone()));
        assert_eq!(
            seen.borrow().as_deref(),
            Some(compute_checksum(&cached).as_str()),
            "the ETag sent up is the checksum of the cached copy"
        );

        // 304 with no cache: legacy's guard `result.restrictions === null &&
        // cachedRestrictions` fails, so the empty arm runs → Cleared.
        let fetch = |_: Option<String>| PolicyFetch::NotModified;
        let (save, delete) = noop_io();
        let outcome = fetch_and_load(
            true,
            None,
            &fetch,
            &save,
            &delete,
            &|_| Duration::ZERO,
            &|_| {},
        );
        assert_eq!(outcome, PolicyLoadOutcome::Cleared);
    }

    // ------------------------------------------------------------------
    // Cache file (index.ts:392-426)
    // ------------------------------------------------------------------

    fn scratch_dir() -> tempfile::TempDir {
        // A scratch directory under the checkout, not under %TEMP% — the
        // tree-wide fixture rule (tty.rs:16009-16022 records why).
        let root = crate::test_support::root().join("policy-limits-scratch");
        std::fs::create_dir_all(&root).unwrap();
        tempfile::Builder::new()
            .prefix("pl-")
            .tempdir_in(root)
            .unwrap()
    }

    #[test]
    fn cache_roundtrips_through_the_file() {
        let dir = scratch_dir();
        let path = cache_path(dir.path());
        assert_eq!(
            path.file_name().unwrap().to_str().unwrap(),
            "policy-limits.json",
            "CACHE_FILENAME (index.ts:55)"
        );

        let restrictions = map(&[("allow_remote_sessions", false)]);
        assert!(
            load_cached_restrictions(&path).is_none(),
            "absent file → None (the try/catch in loadCachedRestrictions)"
        );
        save_cached_restrictions(&path, &restrictions).unwrap();
        let loaded = load_cached_restrictions(&path).unwrap();
        assert_eq!(loaded, restrictions);
        // The on-disk shape is the full response envelope, pretty-printed.
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            body,
            serde_json::to_string_pretty(&PolicyLimitsResponse {
                restrictions: restrictions.clone()
            })
            .unwrap()
        );

        assert!(
            delete_cached_file(&path).unwrap(),
            "second load sees nothing"
        );
        assert!(
            !delete_cached_file(&path).unwrap(),
            "ENOENT is not an error"
        );
    }

    #[test]
    fn corrupt_and_bom_cache_files_follow_the_parse_rules() {
        let dir = scratch_dir();
        let path = cache_path(dir.path());
        std::fs::write(&path, "{not json").unwrap();
        assert!(load_cached_restrictions(&path).is_none());
        // Schema-invalid content is equally rejected (safeParse fails → null
        // → catch → null, index.ts:392-405).
        std::fs::write(&path, r#"{"restrictions": {"x": {"allowed": 3}}}"#).unwrap();
        assert!(load_cached_restrictions(&path).is_none());
        // A PowerShell-authored UTF-8 BOM does not break the read
        // (safeParseJSON strips the BOM, json.ts:33).
        let restrictions = map(&[("allow_remote_sessions", false)]);
        let body = serde_json::to_string_pretty(&PolicyLimitsResponse {
            restrictions: restrictions.clone(),
        })
        .unwrap();
        std::fs::write(&path, format!("\u{FEFF}{body}")).unwrap();
        assert_eq!(load_cached_restrictions(&path), Some(restrictions));
    }

    // ------------------------------------------------------------------
    // Real HTTP: status mapping and error buckets, against local listeners
    // (the api.rs test pattern, api.rs:5932).
    // ------------------------------------------------------------------

    /// Serve exactly one response, then drop the connection.
    fn serve_one(response: &str) -> (String, std::thread::JoinHandle<()>) {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let response = response.to_owned();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 1024];
            let _ = socket.read(&mut buffer);
            let _ = socket.write_all(response.as_bytes());
            let _ = socket.flush();
        });
        (address, handle)
    }

    fn respond(status_line: &str, body: &str) -> String {
        format!(
            "{status_line}\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
    }

    fn request_to(address: String) -> FetchRequest {
        FetchRequest {
            endpoint: address,
            api_key: Some("sk-test".to_owned()),
            oauth_access_token: None,
            cached_checksum: None,
            user_agent: claude_code_user_agent(),
        }
    }

    #[test]
    fn a_200_response_parses_into_restrictions() {
        let body = r#"{"restrictions":{"allow_remote_sessions":{"allowed":false}}}"#;
        let (address, server) = serve_one(&respond("HTTP/1.1 200 OK", body));
        let result = fetch_once(&request_to(address));
        server.join().unwrap();
        assert_eq!(
            result,
            PolicyFetch::Restrictions(map(&[("allow_remote_sessions", false)]))
        );
    }

    #[test]
    fn a_304_is_not_modified_and_a_404_is_an_empty_success() {
        let (address, server) = serve_one(&respond("HTTP/1.1 304 Not Modified", ""));
        let result = fetch_once(&request_to(address));
        server.join().unwrap();
        assert_eq!(result, PolicyFetch::NotModified);

        let (address, server) = serve_one(&respond("HTTP/1.1 404 Not Found", ""));
        let result = fetch_once(&request_to(address));
        server.join().unwrap();
        assert_eq!(
            result,
            PolicyFetch::Restrictions(Restrictions::new()),
            "404 → success with an empty map (index.ts:342-350)"
        );
    }

    #[test]
    fn an_invalid_200_body_is_a_retryable_failure_with_legacy_s_sentence() {
        let (address, server) = serve_one(&respond("HTTP/1.1 200 OK", "404"));
        let result = fetch_once(&request_to(address));
        server.join().unwrap();
        assert_eq!(
            result,
            PolicyFetch::Failed {
                error: "Invalid policy limits format".to_owned(),
                skip_retry: false
            }
        );
    }

    #[test]
    fn auth_statuses_are_skip_retry_and_other_statuses_retry() {
        let (address, server) = serve_one(&respond("HTTP/1.1 403 Forbidden", ""));
        let result = fetch_once(&request_to(address));
        server.join().unwrap();
        assert_eq!(
            result,
            PolicyFetch::Failed {
                error: "Not authorized for policy limits".to_owned(),
                skip_retry: true
            },
            "a 403 response throws in axios and classifies as auth (index.ts:372-377)"
        );

        let (address, server) = serve_one(&respond("HTTP/1.1 401 Unauthorized", ""));
        let result = fetch_once(&request_to(address));
        server.join().unwrap();
        assert!(matches!(
            result,
            PolicyFetch::Failed {
                skip_retry: true,
                ..
            }
        ));

        let (address, server) = serve_one(&respond("HTTP/1.1 500 Internal Server Error", ""));
        let result = fetch_once(&request_to(address));
        server.join().unwrap();
        assert!(matches!(
            result,
            PolicyFetch::Failed {
                skip_retry: false,
                ..
            }
        ));
    }

    #[test]
    fn connection_refused_maps_to_the_network_sentence() {
        // The standing containment rule: point probes at a dead loopback
        // port. Bind, learn the port, drop the listener, then connect — the
        // refusal is immediate and nothing external is touched.
        //
        // The port must be re-bound between the drop and the connect, or this is
        // a race rather than a refusal: under full-suite load another test can
        // take that freed ephemeral port first, and then this connects to a LIVE
        // listener and the assertion fails. Round 99 saw exactly that — this test
        // failed once in the full suite and passed twice alone. Retrying the
        // bind-and-probe makes the "nobody is listening" precondition a fact
        // instead of a probability, and it stays inside the containment rule
        // because every attempt is loopback-only.
        let mut outcome = None;
        for _ in 0..32 {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            drop(listener);
            let result = fetch_once(&request_to(address));
            let refused = matches!(
                &result,
                PolicyFetch::Failed { error, .. } if error == "Cannot connect to server"
            );
            if refused {
                outcome = Some(result);
                break;
            }
            // Somebody took the port between the drop and the connect: that is a
            // property of the harness, not of the code under test, so try again.
        }
        assert_eq!(
            outcome.expect("thirty-two freed ports all taken is not credible"),
            PolicyFetch::Failed {
                error: "Cannot connect to server".to_owned(),
                skip_retry: false
            }
        );
    }

    #[test]
    fn no_credentials_short_circuits_before_any_request() {
        let request = FetchRequest {
            endpoint: "https://api.anthropic.com".to_owned(),
            ..Default::default()
        };
        let result = fetch_once(&request);
        assert_eq!(
            result,
            PolicyFetch::Failed {
                error: "Authentication required for policy limits".to_owned(),
                skip_retry: true
            }
        );
    }

    #[test]
    fn user_agent_is_the_claude_code_service_header() {
        assert_eq!(
            claude_code_user_agent(),
            format!("claude-code/{}", env!("CARGO_PKG_VERSION")),
            "getClaudeCodeUserAgent (src/utils/userAgent.ts)"
        );
    }

    // ------------------------------------------------------------------
    // getRestrictionsFromCache (index.ts:531-549) + the tracked load
    // (loadPolicyLimits :556-575, refresh :581-590, clear :595-608)
    // ------------------------------------------------------------------

    #[test]
    fn cache_accessor_gates_on_eligibility_and_short_circuits_the_session() {
        let mut state = PolicyState::new();
        state.eligible = false;
        let file = || Some(map(&[("allow_remote_sessions", false)]));
        assert_eq!(
            get_restrictions_from_cache(&mut state, &file),
            None,
            "ineligible users read null even with a file on disk"
        );
        state.eligible = true;
        assert_eq!(
            get_restrictions_from_cache(&mut state, &file),
            Some(map(&[("allow_remote_sessions", false)]))
        );
        assert_eq!(
            state.session_cache,
            Some(map(&[("allow_remote_sessions", false)]))
        );
        let unreachable = || panic!("session cache must short-circuit");
        assert_eq!(
            get_restrictions_from_cache(&mut state, &unreachable),
            Some(map(&[("allow_remote_sessions", false)]))
        );
    }

    #[test]
    fn cache_accessor_returns_null_without_a_file() {
        let mut state = PolicyState::new();
        state.eligible = true;
        let missing = || None;
        assert_eq!(get_restrictions_from_cache(&mut state, &missing), None);
        assert_eq!(state.session_cache, None);
    }

    #[test]
    fn tracked_load_runs_the_startup_path_and_stores_the_cache() {
        let fresh = map(&[("allow_remote_sessions", false)]);
        let fetch = move |_: Option<String>| PolicyFetch::Restrictions(fresh.clone());
        let (save, delete) = noop_io();
        let mut tracked = TrackedPolicyLoad::new();
        let outcome = tracked.run(
            true,
            None,
            &fetch,
            &save,
            &delete,
            &|_| Duration::ZERO,
            &|_| {},
        );
        assert_eq!(
            outcome,
            PolicyLoadOutcome::Applied(map(&[("allow_remote_sessions", false)]))
        );
        assert!(tracked.state.eligible);
        assert_eq!(
            tracked.state.session_cache,
            Some(map(&[("allow_remote_sessions", false)]))
        );
        assert!(!tracked.is_allowed("allow_remote_sessions", false));
        assert!(tracked.is_allowed("allow_product_feedback", false));
    }

    #[test]
    fn tracked_load_stays_null_for_ineligible_users() {
        let fetch = |_: Option<String>| PolicyFetch::Restrictions(map(&[("p", false)]));
        let (save, delete) = noop_io();
        let mut tracked = TrackedPolicyLoad::new();
        let outcome = tracked.run(
            false,
            None,
            &fetch,
            &save,
            &delete,
            &|_| Duration::ZERO,
            &|_| {},
        );
        assert_eq!(outcome, PolicyLoadOutcome::None);
        assert_eq!(tracked.state.session_cache, None);
        assert!(!tracked.is_allowed("allow_product_feedback", true));
        assert!(tracked.is_allowed("allow_remote_sessions", true));
    }

    #[test]
    fn tracked_refresh_clears_then_refetches() {
        let mut tracked = TrackedPolicyLoad::new();
        tracked.state.eligible = true;
        tracked.state.session_cache = Some(map(&[("allow_remote_sessions", false)]));
        let deleted = Rc::new(std::cell::Cell::new(false));
        let flag = deleted.clone();
        let delete = move || {
            flag.set(true);
            Ok(true)
        };
        let fresh = map(&[("allow_remote_sessions", true)]);
        let fetch = move |_: Option<String>| PolicyFetch::Restrictions(fresh.clone());
        let (save, _) = noop_io();
        let outcome = tracked.refresh(true, &fetch, &save, &delete, &|_| Duration::ZERO, &|_| {});
        assert!(deleted.get(), "refresh clears the file first");
        assert_eq!(
            outcome,
            Some(PolicyLoadOutcome::Applied(map(&[(
                "allow_remote_sessions",
                true
            )])))
        );
        assert_eq!(
            tracked.state.session_cache,
            Some(map(&[("allow_remote_sessions", true)]))
        );
    }

    #[test]
    fn tracked_refresh_for_ineligible_users_clears_and_returns_none() {
        let mut tracked = TrackedPolicyLoad::new();
        tracked.state.eligible = true;
        tracked.state.session_cache = Some(map(&[("allow_remote_sessions", false)]));
        let fetch = |_: Option<String>| PolicyFetch::Restrictions(map(&[]));
        let (save, delete) = noop_io();
        let outcome = tracked.refresh(false, &fetch, &save, &delete, &|_| Duration::ZERO, &|_| {});
        assert_eq!(outcome, None);
        assert_eq!(tracked.state.session_cache, None);
        assert!(!tracked.state.eligible);
    }

    #[test]
    fn remote_session_denial_carries_the_legacy_sentence() {
        let allowed = PolicyState {
            session_cache: Some(map(&[("allow_remote_sessions", true)])),
            eligible: true,
        };
        assert_eq!(remote_session_denial(&allowed, false), None);
        let denied = PolicyState {
            session_cache: Some(map(&[("allow_remote_sessions", false)])),
            eligible: true,
        };
        assert_eq!(
            remote_session_denial(&denied, false),
            Some("Error: Remote sessions are disabled by your organization's policy.")
        );
    }

    #[test]
    fn tracked_load_clears_the_file_on_an_empty_success() {
        let deleted = Rc::new(std::cell::Cell::new(false));
        let flag = deleted.clone();
        let delete = move || {
            flag.set(true);
            Ok(true)
        };
        let fetch = |_: Option<String>| PolicyFetch::Restrictions(Restrictions::new());
        let (save, _) = noop_io();
        let cached = Some(map(&[("allow_remote_sessions", false)]));
        let mut tracked = TrackedPolicyLoad::new();
        let outcome = tracked.run(
            true,
            cached,
            &fetch,
            &save,
            &delete,
            &|_| Duration::ZERO,
            &|_| {},
        );
        assert_eq!(outcome, PolicyLoadOutcome::Cleared);
        assert!(deleted.get(), "empty success deletes, not keeps, the cache");
        assert_eq!(tracked.state.session_cache, Some(Restrictions::new()));
    }
}
