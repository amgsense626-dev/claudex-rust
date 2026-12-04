
//! `src/bridge/trustedDevice.ts` — trusted-device token source for bridge
//! (remote-control) sessions.
//!
//! ## Reachability verdict (re-measured 2026-11-14; the r98 "not wired" note
//! ## was stale and is corrected here)
//!
//! This module is the *policy* half of the port, and it **is now wired**:
//!
//! - `bridge_api.rs:760` declares `BridgeApiDeps::get_trusted_device_token`,
//!   `trusted_device_token_provider` (`bridge_api.rs:795-838`) builds the
//!   live-gate closure, and `get_headers` pushes `X-Trusted-Device-Token` when
//!   it yields a non-empty token — the port of `src/bridge/bridgeApi.ts:84-86`.
//! - The production construction at `main.rs:5155` sets the field to
//!   `bridge_init::trusted_device_token_provider()` (`main.rs:5161`), so the
//!   header is emitted on the live path whenever the session bridge is used.
//! - `trusted_device_token_provider` (`bridge_init.rs:1680-1713`) supplies the
//!   three production inputs: the gate read live from
//!   `~/.claude.json`'s `cachedGrowthBookFeatures`, `std::env::var` for the
//!   shadowing env token, and `~/.claude/.credentials.json` for the stored
//!   token. The gate is consulted on every request, matching
//!   `trustedDevice.ts:43-44`; only the token lookup is memoized.
//!
//! The feature still cannot *start* in this restored build: the session bridge
//! itself is gated on `feature('BRIDGE_MODE')`, which is statically false
//! (`bridge_init.rs:501`), and the token gate
//! `tengu_sessions_elevated_auth_enforcement` (`trustedDevice.ts:33`) defaults
//! **false** in the GrowthBook cache. That is a runtime-gate fact about the
//! host, not a missing caller in this module — the wiring chain above is
//! complete, and the two seams it connects (`token_for_request`,
//! `decide_enrollment`) are the ones exercised by this file's tests.
//!
//! ## Deliberate scope reduction
//!
//! The brief asked to port "the PURE, independently-testable part (token
//! parse/format/expiry)". There is no such code here to port. Measured against
//! all 210 lines of `src/bridge/trustedDevice.ts` (read in full): the token is
//! `string | undefined` end to end (`:45-59`), it is written to secure storage
//! verbatim (`:190`), and it is copied into a header verbatim
//! (`src/bridge/bridgeApi.ts:86`). The file never parses it, never reads an `exp`
//! claim, and never compares a timestamp; the 90-day rolling expiry (`:27`) is
//! entirely server-owned. Implementing a decoder here would be invented parity —
//! the "round-trip" of a token this module does not transform is a tautology.
//!
//! `lifecycle.rs:2751 decode_jwt_payload` and `lifecycle.rs:2587
//! decode_work_secret` were checked and are NOT used: the former is the
//! `header.payload.signature` + `session_ingress_` prefix decoder for JWTs
//! (`decodeJwtPayload`, `lifecycle.rs:2745-2764`), and a trusted-device token has
//! no established JWT shape. Feeding one through it would fabricate structure the
//! server never promised.
//!
//! What *is* genuinely pure and load-bearing — and therefore ported — is the
//! precedence order, the truthiness traps, the gate coupling, the enrollment
//! decision cascade, and the memoization contract.

use serde_json::Value;

/// `TRUSTED_DEVICE_GATE` (`trustedDevice.ts:33`).
pub const TRUSTED_DEVICE_GATE: &str = "tengu_sessions_elevated_auth_enforcement";

/// The env var that shadows any stored token (`trustedDevice.ts:47`, `:112`).
pub const TRUSTED_DEVICE_TOKEN_ENV_VAR: &str = "CLAUDE_TRUSTED_DEVICE_TOKEN";

/// The secure-storage key (`trustedDevice.ts:51`, `:79`, `:190`).
pub const TRUSTED_DEVICE_STORAGE_KEY: &str = "trustedDeviceToken";

/// JS truthiness for the two strings legacy tests with a bare `if (...)`.
///
/// Both `:48` (`if (envToken)`) and `:126` (`if (!accessToken)`) are truthiness
/// checks, so the empty string is unset. This is a real trap: an enterprise
/// wrapper exporting `CLAUDE_TRUSTED_DEVICE_TOKEN=""` does *not* shadow the
/// stored token, and does *not* suppress enrollment (`:112` is the same test).
fn js_truthy(value: Option<&str>) -> bool {
    matches!(value, Some(s) if !s.is_empty())
}

/// JS truthiness for a JSON value, for the `data?.trustedDeviceToken` test at
/// `:79`. `null`, `false`, `0`, `0n`, `""` and `undefined` (absent) are falsy;
/// every object and array is truthy, including `[]` and `{}`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_truthy_value(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Port of the `readStoredToken` *body* (`trustedDevice.ts:45-52`), without its
/// memoization (see [`MemoizedToken`]) and without its storage read (injected as
/// `stored`, the value `getSecureStorage().read()?.trustedDeviceToken` produced).
///
/// Env wins whenever it is set. Legacy reads the env var inside the memo, so a
/// token that arrives in storage later stays invisible for the lifetime of the
/// cache — that ordering lives in [`MemoizedToken::get`], not here.
pub fn read_stored_token(
    env: &dyn Fn(&str) -> Option<String>,
    stored: Option<&str>,
) -> Option<String> {
    let env_token = env(TRUSTED_DEVICE_TOKEN_ENV_VAR);
    if js_truthy(env_token.as_deref()) {
        env_token
    } else {
        stored.map(str::to_owned)
    }
}

/// Port of `getTrustedDeviceToken` (`trustedDevice.ts:54-59`).
///
/// Gate off → `None`, unconditionally, without consulting env or storage. The
/// gate is evaluated live by the caller on every request (`:43-44` says so
/// explicitly: only the storage read is memoized), which is why `gate_enabled` is
/// a parameter rather than part of the cache.
pub fn token_for_request(
    gate_enabled: bool,
    env: &dyn Fn(&str) -> Option<String>,
    stored: Option<&str>,
) -> Option<String> {
    if !gate_enabled {
        return None;
    }
    read_stored_token(env, stored)
}

/// Port of `clearTrustedDeviceTokenCache` (`trustedDevice.ts:61-63`).
///
/// Note what this does *not* check: the gate. `logout.tsx:2` calls it after
/// logout, and a cached token must be dropped whether or not enforcement is on —
/// contrast [`forget_credential`], which returns early when the gate is off.
/// That asymmetry is the whole of `LogoutOutcome.cache_cleared`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn clear_token_cache(cache: &mut MemoizedToken) {
    cache.clear();
}

/// What `clearTrustedDeviceToken` (`trustedDevice.ts:72-87`) does to a storage
/// document.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ForgetOutcome {
    /// `Some(doc)` when `secureStorage.update(doc)` must be called, i.e. when
    /// `:79`'s `if (data?.trustedDeviceToken)` passed. `None` means no write.
    pub storage_write: Option<Value>,
    /// Whether `readStoredToken.cache?.clear?.()` at `:86` runs.
    pub cache_cleared: bool,
    /// Whether the storage read threw (`:83` catch) — best-effort, never
    /// propagated: "don't block login if storage is inaccessible" (`:84`).
    pub read_failed: bool,
}

/// Port of `clearTrustedDeviceToken` (`trustedDevice.ts:72-87`) with the storage
/// read/write injected.
///
/// Three independent behaviours, all pinned:
/// 1. Gate off (`:73-75`) → early return: nothing deleted, **and the memo cache
///    is not cleared either**. The `return` precedes `:86`.
/// 2. A *falsy* stored token (`""`) is not deleted and triggers no write, because
///    `:79` is a truthiness test, not a key-existence test. So a stored empty
///    string survives logout.
/// 3. The cache clear at `:86` is outside the `try`, so it runs even when the
///    read throws.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn forget_credential(gate_enabled: bool, storage: StorageRead) -> ForgetOutcome {
    if !gate_enabled {
        return ForgetOutcome {
            storage_write: None,
            cache_cleared: false,
            read_failed: false,
        };
    }
    match storage {
        StorageRead::Threw => ForgetOutcome {
            storage_write: None,
            cache_cleared: true,
            read_failed: true,
        },
        StorageRead::Value(None) => ForgetOutcome {
            storage_write: None,
            cache_cleared: true,
            read_failed: false,
        },
        StorageRead::Value(Some(mut doc)) => {
            let mut wrote = None;
            // `:79`'s `if (data?.trustedDeviceToken)` is JS truthiness over
            // whatever is stored, not a string check. Upstream the field is typed
            // `string | undefined`, but a corrupt document holding e.g. `0` is
            // falsy and survives, while `123` is truthy and is deleted — so the
            // arm follows the *value*, exactly as legacy does.
            let present = doc
                .get(TRUSTED_DEVICE_STORAGE_KEY)
                .is_some_and(js_truthy_value);
            if present {
                if let Some(map) = doc.as_object_mut() {
                    map.remove(TRUSTED_DEVICE_STORAGE_KEY);
                }
                wrote = Some(doc);
            }
            ForgetOutcome {
                storage_write: wrote,
                cache_cleared: true,
                read_failed: false,
            }
        }
    }
}

/// The shape of `getSecureStorage().read()` as the callers see it: a document,
/// nothing at all, or an exception.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum StorageRead {
    /// Read succeeded. `None` is a falsy result (`data?.` at `:79`, `!storageData`
    /// at `:184`).
    Value(Option<Value>),
    /// The read threw. Legacy swallows this at `:83` and catches it at `:202`.
    Threw,
}

/// Port of `enrollTrustedDevice` (`trustedDevice.ts:98-210`) as a pure decision.
///
/// Legacy is a linear cascade of `return`s, each logging a different reason
/// (`logForDebugging`, `:105`-`:208`). The order is load-bearing: an account with
/// no OAuth token *and* essential-traffic-only set reports "No OAuth token",
/// because `:126` precedes `:135`. A future host must map each arm to the legacy
/// log string verbatim; the arm is named here so the mapping cannot drift
/// silently.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum EnrollmentStep {
    /// `:103-108` — `checkGate_CACHED_OR_BLOCKING` resolved false.
    GateOff,
    /// `:112-117` — env var set, so any enrolled token would be shadowed.
    EnvTokenAlreadySet,
    /// `:126-129` — no OAuth access token.
    NoOauthToken,
    /// `:135-140` — `isEssentialTrafficOnly()` (`src/utils/privacyLevel.ts:34`).
    EssentialTrafficOnly,
    /// `:160-165` — the POST itself threw (timeout, DNS, ≥500 via
    /// `validateStatus: s => s < 500` at `:157`).
    RequestFailed,
    /// `:167-172` — resolved, but with a status `accept_enrollment_status`
    /// rejects. The 200-char response-body slice at `:169` is the host's problem.
    Rejected { status: u16 },
    /// `:175-180` — 200/201 with a missing, non-string, or empty `device_token`.
    MissingDeviceToken,
    /// `:184-189` — storage read returned falsy, so there is nothing to update.
    StorageUnreadable,
    /// `:202-206` — the read threw. Legacy logs "Storage write failed" for this
    /// too, since `:183` sits inside the `try` at `:182`.
    StorageReadThrew,
    /// `:192-197` — `secureStorage.update()` reported `success: false`.
    StorageWriteFailed,
    /// `:198-201` — token persisted and the memo cache invalidated. `token` is
    /// the value `:190` writes under [`TRUSTED_DEVICE_STORAGE_KEY`]; the host must
    /// perform that write, because this function has no storage handle.
    /// `device_id` is the log payload only (`:200`), never used for a decision.
    ///
    /// Warning: `#[derive(Debug)]` prints `token` verbatim. A host that logs this
    /// step for a successful enrollment is logging a credential.
    Enrolled {
        token: String,
        device_id: Option<String>,
    },
}

/// The parts of the HTTP response and storage round that a caller can observe.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct EnrollmentResponse<'a> {
    /// `true` when `axios.post` threw (`:160`).
    pub request_failed: bool,
    /// HTTP status, meaningful only when `!request_failed`.
    pub status: u16,
    /// Parsed response body, i.e. `{ device_token?, device_id? }` (`:145-148`).
    /// `Value::Null` models an absent body.
    pub body: Value,
    /// What the second `secureStorage.read()` at `:183` produced.
    pub storage: StorageRead,
    /// `secureStorage.update(..).success` at `:191-192`. Ignored unless a token
    /// was actually persisted.
    pub write_success: bool,
    /// The OAuth access token from `getClaudeAIOAuthTokens()?.accessToken`
    /// (`:125`), as a borrow so the host never has to hand over ownership.
    pub oauth_access_token: Option<&'a str>,
}

impl<'a> EnrollmentResponse<'a> {
    /// A response that got as far as a `200` with a usable body and writable
    /// storage. Test shorthand; not a canned success — every arm stays reachable.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn enrolled(token: &str, device_id: Option<&str>) -> Self {
        Self {
            request_failed: false,
            status: 200,
            body: body_of(Some(token), device_id),
            storage: StorageRead::Value(Some(Value::Object(serde_json::Map::new()))),
            write_success: true,
            oauth_access_token: Some("synthetic-oauth-access-token"),
        }
    }
}

/// Synthesize the `{ device_token, device_id }` response shape (`:145-148`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn body_of(token: Option<&str>, device_id: Option<&str>) -> Value {
    let mut map = serde_json::Map::new();
    if let Some(token) = token {
        map.insert("device_token".into(), Value::String(token.into()));
    }
    if let Some(device_id) = device_id {
        map.insert("device_id".into(), Value::String(device_id.into()));
    }
    Value::Object(map)
}

/// `response.status !== 200 && response.status !== 201` inverted
/// (`trustedDevice.ts:167`).
///
/// Exactly two accepted statuses — so a `204 No Content` from a future server is
/// a hard enrollment failure, not "close enough". Pinned separately from
/// `decide_enrollment` because it is the one predicate here worth reading on its
/// own.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn accept_enrollment_status(status: u16) -> bool {
    status == 200 || status == 201
}

/// The full enrollment decision, in legacy's evaluation order.
///
/// `env` and `essential_traffic_only` are the `:112` and `:135` reads; the gate at
/// `:103` is `checkGate_CACHED_OR_BLOCKING`, which (unlike `isGateEnabled`) also
/// consults the eval-harness overrides (`growthbook.ts:894-902`) — the caller
/// owns that and passes the resolved boolean.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn decide_enrollment(
    gate_enabled: bool,
    env: &dyn Fn(&str) -> Option<String>,
    essential_traffic_only: bool,
    response: &EnrollmentResponse<'_>,
) -> EnrollmentStep {
    if !gate_enabled {
        return EnrollmentStep::GateOff;
    }
    if js_truthy(env(TRUSTED_DEVICE_TOKEN_ENV_VAR).as_deref()) {
        return EnrollmentStep::EnvTokenAlreadySet;
    }
    if !js_truthy(response.oauth_access_token) {
        return EnrollmentStep::NoOauthToken;
    }
    if essential_traffic_only {
        return EnrollmentStep::EssentialTrafficOnly;
    }
    if response.request_failed {
        return EnrollmentStep::RequestFailed;
    }
    if !accept_enrollment_status(response.status) {
        return EnrollmentStep::Rejected {
            status: response.status,
        };
    }
    let Some(token) = response_body_token(&response.body) else {
        return EnrollmentStep::MissingDeviceToken;
    };
    let doc = match &response.storage {
        StorageRead::Threw => return EnrollmentStep::StorageReadThrew,
        // A JSON `null` document is falsy in JS, so `:184`'s `if (!storageData)`
        // catches it exactly like an absent one: unreadable, not a write failure.
        StorageRead::Value(None) | StorageRead::Value(Some(Value::Null)) => {
            return EnrollmentStep::StorageUnreadable;
        }
        StorageRead::Value(Some(doc)) => doc,
    };
    if !response.write_success {
        return EnrollmentStep::StorageWriteFailed;
    }
    // `:190` assigns onto whatever `:183` returned. Under strict mode
    // (`trustedDevice.ts` is an ES module) that assignment throws only on a
    // PRIMITIVE receiver — string, number, boolean — and lands in the `:202`
    // catch, whose log text is also "Storage write failed", so
    // `StorageWriteFailed` is the faithful arm for those, and `write_success`
    // is moot because `:191` never ran. An ARRAY does not throw: arrays are
    // objects, the expando assignment succeeds, and legacy proceeds to
    // `:191`'s update() exactly as it would for a plain object — so an array
    // document takes the same path. Measured under both bun and node
    // (string/number/boolean throw; array and object do not):
    // `.lane-probe/strict-assign-probe.mjs`, added by the r85 verification
    // fixture after its first draft rejected arrays. The write itself belongs
    // to the host: this function has no storage handle, so
    // [`EnrollmentStep::Enrolled`] hands back the exact token to persist.
    match doc {
        Value::String(_) | Value::Number(_) | Value::Bool(_) => {
            return EnrollmentStep::StorageWriteFailed;
        }
        _ => {}
    }
    // `:200` — `response.data.device_id ?? 'unknown'`. `??` fires only on
    // `null`/`undefined`, NOT on other falsy or non-string values: a bun probe of
    // `({device_id: 7}).device_id ?? 'unknown'` returns `7`, not `'unknown'`. So a
    // corrupt non-string id would be logged verbatim by legacy. This port models
    // "absent or JSON null" as `device_id: None` (the host substitutes the log text
    // `'unknown'`); a numeric/stringified id is out of contract — `device_id` is
    // typed `string | undefined` upstream (`:147`) and never gates a decision.
    // See `a_numeric_device_id_diverges_from_the_log_text_legacy_would_print`.
    let device_id = response
        .body
        .get("device_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    EnrollmentStep::Enrolled { token, device_id }
}

/// `response.data?.device_token` plus the `!token || typeof token !== 'string'`
/// guard (`trustedDevice.ts:174-180`).
///
/// A non-string `device_token` (number, object, JSON null) and an empty string
/// both fail here, and an absent `data` body fails too. The wire field is named
/// `device_token` (`:146`) and is *different* from the storage key
/// [`TRUSTED_DEVICE_STORAGE_KEY`]; reading only the wire name is what `:174` does,
/// so a body keyed the storage way is `MissingDeviceToken` — pinned by
/// `response_body_token_reads_only_the_wire_name`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn response_body_token(body: &Value) -> Option<String> {
    body.get("device_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
}

/// The one pure expression of `:150` that carries real risk of drift: Node's
/// `process.platform` is *not* Rust's `std::env::consts::OS` spelling. `win32` vs
/// `windows`, `macos` vs `macos`, `linux` matches. The server only ever stores
/// this as a display label, but a host that passes `std::env::consts::OS` through
/// unchanged enrolls every Windows box as `"windows"`.
///
/// `home` is `hostname()` from `os` (`:3`); it is a parameter so this stays
/// testable and so no real machine name is baked into the tree.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn enrollment_display_name(node_platform: &str, home: &str) -> String {
    format!("Claude Code on {home} · {node_platform}")
}

/// Map a Rust `std::env::consts::OS` value onto Node's `process.platform`
/// spelling, for [`enrollment_display_name`]. Unknown platforms are passed
/// through rather than guessed at.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn node_platform_for(rust_os: &str) -> &str {
    match rust_os {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

/// The memoized half of `readStoredToken` (`trustedDevice.ts:45` + `:62`, `:86`,
/// `:198`).
///
/// `lodash-es/memoize` with no resolver keys on the first argument — always
/// `undefined` here — and, critically, **caches an `undefined` result**, because
/// `cache.has(key)` answers presence, not value. So the first call sticks for the
/// lifetime of the cache even if it found nothing, which is exactly why enrollment
/// completion clears it (`:198`) and why logout clears it (`:61`). Getting this
/// wrong in the other direction (not caching misses) would make a
/// storage-less machine spawn the macOS `security` subprocess on every bridge
/// poll — the ~40ms cost the comment at `:39` names.
#[derive(Debug, Default)]
pub struct MemoizedToken {
    slot: Option<Option<String>>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl MemoizedToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// `readStoredToken()` — compute on miss, replay forever otherwise.
    pub fn get(&mut self, compute: &dyn Fn() -> Option<String>) -> Option<String> {
        if let Some(cached) = &self.slot {
            return cached.clone();
        }
        let value = compute();
        self.slot = Some(value.clone());
        value
    }

    /// `readStoredToken.cache?.clear?.()` — the optional-chained `?.` in legacy
    /// means the call can't throw; this one can't either.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn clear(&mut self) {
        self.slot = None;
    }

    /// Whether the next [`get`](Self::get) will call `compute`. Not a legacy
    /// concept; exists so the tests can pin "misses are cached" without a spy.
    pub fn is_populated(&self) -> bool {
        self.slot.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Every value here is synthetic. No credential from any real store appears
    /// in this file, in these tests, or in any fixture they build.
    fn env_with(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |key: &str| owned.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn no_env() -> impl Fn(&str) -> Option<String> {
        |_| None
    }

    // --- Step-0 premise: the legacy module performs no token parsing ---------

    #[test]
    fn the_token_is_opaque_end_to_end() {
        // A token with no dots, no JSON, and no `exp` is stored and sent as-is.
        // If this ever stops being true, the scope note at the top of this file
        // is stale and a decoder becomes necessary.
        let token = "TD-TEST-1-not-a-jwt";
        let got = token_for_request(true, &no_env(), Some(token));
        assert_eq!(got.as_deref(), Some(token));
    }

    #[test]
    fn decode_jwt_payload_does_not_fit_a_trusted_device_token() {
        // Measured claim from the header comment: reusing the lifecycle decoder
        // would reject the opaque shape it is fed. `TD-TEST-2` has zero dots, so
        // `decode_jwt_payload` returns None (lifecycle.rs:2756-2760).
        assert!(crate::lifecycle::decode_jwt_payload("TD-TEST-2").is_none());
    }

    // --- readStoredToken precedence (:45-52) --------------------------------

    #[test]
    fn env_token_shadows_stored_token() {
        let env = env_with(&[(TRUSTED_DEVICE_TOKEN_ENV_VAR, "TD-TEST-3")]);
        let got = read_stored_token(&env, Some("TD-TEST-4-stored"));
        assert_eq!(got.as_deref(), Some("TD-TEST-3"));
    }

    #[test]
    fn stored_token_is_used_when_env_is_unset() {
        assert_eq!(
            read_stored_token(&no_env(), Some("TD-TEST-5")).as_deref(),
            Some("TD-TEST-5")
        );
    }

    #[test]
    fn empty_env_var_is_falsy_so_it_does_not_shadow_storage() {
        // `:48` is `if (envToken)`, not `if (envToken !== undefined)`.
        let env = env_with(&[(TRUSTED_DEVICE_TOKEN_ENV_VAR, "")]);
        assert_eq!(
            read_stored_token(&env, Some("TD-TEST-6")).as_deref(),
            Some("TD-TEST-6")
        );
    }

    #[test]
    fn both_sources_absent_is_none() {
        assert_eq!(read_stored_token(&no_env(), None), None);
    }

    // --- getTrustedDeviceToken gate coupling (:54-59) -----------------------

    #[test]
    fn gate_off_returns_none_even_with_an_env_token() {
        let env = env_with(&[(TRUSTED_DEVICE_TOKEN_ENV_VAR, "TD-TEST-7")]);
        assert_eq!(token_for_request(false, &env, Some("TD-TEST-8")), None);
    }

    #[test]
    fn gate_on_passes_the_precedence_result_through() {
        let env = env_with(&[(TRUSTED_DEVICE_TOKEN_ENV_VAR, "TD-TEST-9")]);
        assert_eq!(
            token_for_request(true, &env, Some("TD-TEST-10")).as_deref(),
            Some("TD-TEST-9")
        );
    }

    // --- memoization contract (:45, :62, :86, :198) -------------------------

    #[test]
    fn a_hit_is_computed_once_and_replayed() {
        let mut cache = MemoizedToken::new();
        // `compute` is `&dyn Fn`, so the counter needs interior mutability —
        // `Cell` rather than an `Rc<RefCell<_>>`, since nothing crosses threads.
        let calls = std::cell::Cell::new(0u32);
        for _ in 0..3 {
            cache.get(&|| {
                calls.set(calls.get() + 1);
                Some("TD-TEST-11".to_string())
            });
        }
        assert_eq!(calls.get(), 1, "the storage read must not re-run per poll");
        assert!(cache.is_populated());
    }

    #[test]
    fn a_miss_is_cached_too_which_is_why_enrollment_clears() {
        // `cache.has(key)` answers presence, so `undefined` is a cached value.
        let mut cache = MemoizedToken::new();
        let calls = std::cell::Cell::new(0u32);
        let first = cache.get(&|| {
            calls.set(calls.get() + 1);
            None
        });
        let second = cache.get(&|| {
            calls.set(calls.get() + 1);
            Some("TD-TEST-12-appeared-later".to_string())
        });
        assert_eq!(first, None);
        assert_eq!(second, None, "the late-arriving token stays invisible");
        assert_eq!(calls.get(), 1);
        assert!(cache.is_populated(), "a populated slot holding `None`");
    }

    #[test]
    fn clear_forces_a_recompute() {
        let mut cache = MemoizedToken::new();
        cache.get(&|| None);
        clear_token_cache(&mut cache);
        assert!(!cache.is_populated());
        let got = cache.get(&|| Some("TD-TEST-13".to_string()));
        assert_eq!(got.as_deref(), Some("TD-TEST-13"));
    }

    // --- clearTrustedDeviceToken (:72-87) -----------------------------------

    #[test]
    fn gate_off_skips_everything_including_the_cache_clear() {
        // The `return` at `:74` precedes `:86`.
        let doc = StorageRead::Value(Some(json!({ TRUSTED_DEVICE_STORAGE_KEY: "TD-TEST-14" })));
        let out = forget_credential(false, doc);
        assert!(out.storage_write.is_none());
        assert!(!out.cache_cleared);
        assert!(!out.read_failed);
    }

    #[test]
    fn a_real_token_is_deleted_and_the_document_written_back() {
        let doc = StorageRead::Value(Some(json!({
            TRUSTED_DEVICE_STORAGE_KEY: "TD-TEST-15",
            "claudeAiOauth": { "x": 1 },
        })));
        let out = forget_credential(true, doc);
        let written = out.storage_write.expect("update() must be called");
        assert!(written.get(TRUSTED_DEVICE_STORAGE_KEY).is_none());
        assert_eq!(written["claudeAiOauth"]["x"], json!(1), "sibling keys kept");
        assert!(out.cache_cleared);
        assert!(!out.read_failed);
    }

    #[test]
    fn an_empty_stored_token_survives_logout() {
        // `:79`'s `if (data?.trustedDeviceToken)` is truthiness, so `""` is never
        // deleted and never written — but the cache clear still runs.
        let doc = StorageRead::Value(Some(json!({ TRUSTED_DEVICE_STORAGE_KEY: "" })));
        let out = forget_credential(true, doc);
        assert!(out.storage_write.is_none(), "no update() for a falsy token");
        assert!(out.cache_cleared);
    }

    #[test]
    fn truthiness_not_key_existence_decides_the_delete() {
        // `:79` is `if (data?.trustedDeviceToken)`. A truthy non-string (corrupt
        // storage) is deleted; a falsy one survives. Both then clear the cache.
        for (value, deleted) in [
            (json!("TD-TEST-28"), true),
            (json!(123), true),
            (json!(true), true),
            (json!({}), true),
            (json!(""), false),
            (json!(0), false),
            (json!(-0.0), false),
            (json!(false), false),
            (json!(null), false),
        ] {
            let doc =
                StorageRead::Value(Some(json!({ TRUSTED_DEVICE_STORAGE_KEY: value.clone() })));
            let out = forget_credential(true, doc);
            assert_eq!(
                out.storage_write.is_some(),
                deleted,
                "stored value {value:?}: deleted={deleted}"
            );
            if let Some(written) = &out.storage_write {
                assert!(
                    written.get(TRUSTED_DEVICE_STORAGE_KEY).is_none(),
                    "{value:?} must be gone from the written-back document"
                );
            }
            assert!(out.cache_cleared, "{value:?} still clears the memo");
        }
    }

    #[test]
    fn a_thrown_read_still_clears_the_cache() {
        let out = forget_credential(true, StorageRead::Threw);
        assert!(out.read_failed);
        assert!(out.storage_write.is_none());
        assert!(out.cache_cleared, "`:86` sits outside the try/catch");
    }

    #[test]
    fn an_absent_document_writes_nothing_but_clears_the_cache() {
        let out = forget_credential(true, StorageRead::Value(None));
        assert!(out.storage_write.is_none());
        assert!(out.cache_cleared);
        assert!(!out.read_failed);
    }

    // --- enrollTrustedDevice cascade order (:98-210) ------------------------

    fn response() -> EnrollmentResponse<'static> {
        EnrollmentResponse::enrolled("TD-TEST-16", Some("TD-TEST-device-a"))
    }

    #[test]
    fn happy_path_persists_and_reports_the_device_id() {
        let step = decide_enrollment(true, &no_env(), false, &response());
        assert_eq!(
            step,
            EnrollmentStep::Enrolled {
                token: "TD-TEST-16".into(),
                device_id: Some("TD-TEST-device-a".into())
            }
        );
    }

    #[test]
    fn gate_off_short_circuits_before_anything_else() {
        let resp = EnrollmentResponse {
            oauth_access_token: None,
            ..response()
        };
        assert_eq!(
            decide_enrollment(false, &no_env(), true, &resp),
            EnrollmentStep::GateOff
        );
    }

    #[test]
    fn env_token_beats_every_later_guard() {
        let env = env_with(&[(TRUSTED_DEVICE_TOKEN_ENV_VAR, "TD-TEST-17")]);
        let resp = EnrollmentResponse {
            oauth_access_token: None,
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &env, true, &resp),
            EnrollmentStep::EnvTokenAlreadySet
        );
    }

    #[test]
    fn missing_oauth_token_is_reported_before_essential_traffic() {
        // `:126` precedes `:135`. Both conditions hold; only the first arm fires.
        let resp = EnrollmentResponse {
            oauth_access_token: None,
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), true, &resp),
            EnrollmentStep::NoOauthToken
        );
    }

    #[test]
    fn empty_oauth_token_is_falsy() {
        let resp = EnrollmentResponse {
            oauth_access_token: Some(""),
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::NoOauthToken
        );
    }

    #[test]
    fn essential_traffic_only_blocks_enrollment() {
        assert_eq!(
            decide_enrollment(true, &no_env(), true, &response()),
            EnrollmentStep::EssentialTrafficOnly
        );
    }

    #[test]
    fn request_failure_outranks_status_and_body() {
        let resp = EnrollmentResponse {
            request_failed: true,
            status: 500,
            body: Value::Null,
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::RequestFailed
        );
    }

    #[test]
    fn only_200_and_201_are_accepted() {
        // `:167` names exactly two statuses. 204 in particular is a rejection.
        assert!(accept_enrollment_status(200));
        assert!(accept_enrollment_status(201));
        for status in [199, 202, 204, 300, 400, 403, 500, 0] {
            assert!(!accept_enrollment_status(status), "{status}");
        }
        for status in [202, 204, 403] {
            let resp = EnrollmentResponse {
                status,
                ..response()
            };
            assert_eq!(
                decide_enrollment(true, &no_env(), false, &resp),
                EnrollmentStep::Rejected { status }
            );
        }
    }

    #[test]
    fn a_403_stale_session_is_a_rejection_not_a_request_failure() {
        // `validateStatus: s => s < 500` (`:157`) means 4xx resolves rather than
        // throwing, so it reaches `:167`. 500 and above throws instead.
        let resp = EnrollmentResponse {
            status: 403,
            body: json!({ "error": "stale_session" }),
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::Rejected { status: 403 }
        );
    }

    #[test]
    fn every_unusable_device_token_shape_is_missing_device_token() {
        for body in [
            Value::Null,
            json!({}),
            json!({ "device_token": "" }),
            json!({ "device_token": null }),
            json!({ "device_token": 7 }),
            json!({ "device_token": { "v": "TD-TEST-18" } }),
            json!({ "device_id": "TD-TEST-device-b" }),
        ] {
            let resp = EnrollmentResponse { body, ..response() };
            assert_eq!(
                decide_enrollment(true, &no_env(), false, &resp),
                EnrollmentStep::MissingDeviceToken,
                "body was {:?}",
                resp.body
            );
        }
    }

    #[test]
    fn storage_arms_follow_the_token_check() {
        let unreadable = EnrollmentResponse {
            storage: StorageRead::Value(None),
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &unreadable),
            EnrollmentStep::StorageUnreadable
        );
        let threw = EnrollmentResponse {
            storage: StorageRead::Threw,
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &threw),
            EnrollmentStep::StorageReadThrew
        );
        let write_failed = EnrollmentResponse {
            write_success: false,
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &write_failed),
            EnrollmentStep::StorageWriteFailed
        );
    }

    #[test]
    fn a_write_failure_is_checked_before_the_body_is_mutated() {
        // Ordering probe: `write_success: false` must not be able to report
        // `Enrolled`, since `:192` returns before `:198`.
        let resp = EnrollmentResponse {
            write_success: false,
            status: 201,
            ..response()
        };
        assert_ne!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::Enrolled {
                token: "TD-TEST-16".into(),
                device_id: Some("TD-TEST-device-a".into())
            }
        );
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::StorageWriteFailed
        );
    }

    #[test]
    fn a_primitive_storage_document_is_a_write_failure_not_a_silent_skip() {
        // `:190` assigns onto whatever `:183` returned. A truthy PRIMITIVE passes
        // the `!storageData` guard, and the assignment throws under strict mode →
        // `:202` catch, i.e. "Storage write failed". Arrays do NOT throw — they
        // are objects — and are pinned separately by the r85 fixture; the
        // previous loop wrongly included `json!([1, 2])` here.
        for doc in [json!("TD-TEST-27"), json!(7), json!(true)] {
            let resp = EnrollmentResponse {
                storage: StorageRead::Value(Some(doc.clone())),
                ..response()
            };
            assert_eq!(
                decide_enrollment(true, &no_env(), false, &resp),
                EnrollmentStep::StorageWriteFailed,
                "document was {doc:?}"
            );
        }
    }

    #[test]
    fn an_array_document_proceeds_like_an_object_because_js_arrays_accept_expando_properties() {
        // Measured under bun and node (`.lane-probe/strict-assign-probe.mjs`):
        // `[1,2].trustedDeviceToken = "t"` does NOT throw — arrays are objects —
        // so `trustedDevice.ts:190` succeeds and legacy reaches `:191`'s
        // update() and can enroll. The pre-r85 arm returned StorageWriteFailed
        // for arrays, misreading strict mode.
        let resp = EnrollmentResponse {
            storage: StorageRead::Value(Some(json!(["TD-TEST-31"]))),
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::Enrolled {
                token: "TD-TEST-16".into(),
                device_id: Some("TD-TEST-device-a".into())
            }
        );
    }

    #[test]
    fn absent_device_id_enrolls_anyway() {
        // `:200`'s `?? 'unknown'` is log text only.
        let resp = EnrollmentResponse::enrolled("TD-TEST-19", None);
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::Enrolled {
                token: "TD-TEST-19".into(),
                device_id: None
            }
        );
    }

    #[test]
    fn a_json_null_device_id_collapses_to_none() {
        let resp = EnrollmentResponse {
            body: json!({ "device_token": "TD-TEST-20", "device_id": null }),
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::Enrolled {
                token: "TD-TEST-20".into(),
                device_id: None
            }
        );
    }

    #[test]
    fn a_numeric_device_id_diverges_from_the_log_text_legacy_would_print() {
        // PROBE-DISCOVERED divergence, pinned rather than papered over. Legacy's
        // `data.device_id ?? 'unknown'` (`:200`) does NOT collapse a number: a bun
        // run of `({device_id: 7}).device_id ?? 'unknown'` yields `7`. This port
        // reports `None` because `.and_then(Value::as_str)` rejects a number. The
        // two only differ for a corrupt response that violates the declared
        // `device_id?: string` (`:147`), and `device_id` never gates a decision —
        // enrollment still succeeds either way, which is what this asserts.
        let resp = EnrollmentResponse {
            body: json!({ "device_token": "TD-TEST-29", "device_id": 7 }),
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::Enrolled {
                token: "TD-TEST-29".into(),
                device_id: None,
            },
            "enrollment must still succeed; only the log label differs"
        );
    }

    #[test]
    fn an_empty_string_device_id_is_kept_not_defaulted() {
        // `??` does not fire on `''` either, so legacy logs `device_id=` for an
        // empty string. This port keeps it, which is the faithful arm.
        let resp = EnrollmentResponse::enrolled("TD-TEST-30", Some(""));
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::Enrolled {
                token: "TD-TEST-30".into(),
                device_id: Some(String::new()),
            }
        );
    }

    // --- response_body_token (:174-180) -------------------------------------

    #[test]
    fn response_body_token_accepts_only_a_non_empty_string() {
        assert_eq!(
            response_body_token(&json!({ "device_token": "TD-TEST-21" })).as_deref(),
            Some("TD-TEST-21")
        );
        for body in [
            json!({}),
            Value::Null,
            json!({ "device_token": "" }),
            json!({ "device_token": 5 }),
            json!("TD-TEST-22"),
        ] {
            assert_eq!(response_body_token(&body), None, "{body:?}");
        }
    }

    #[test]
    fn response_body_token_reads_only_the_wire_name() {
        // The body field is `device_token` (`:146`/`:174`); the storage key is
        // `trustedDeviceToken` (`:51`/`:190`). They are different strings and
        // conflating them is how a port starts accepting a shape the server never
        // sends.
        assert_eq!(
            response_body_token(&json!({ TRUSTED_DEVICE_STORAGE_KEY: "TD-TEST-23" })),
            None,
            "a storage-keyed body is not a valid enrollment response"
        );
    }

    // --- display name (:150) ------------------------------------------------

    #[test]
    fn display_name_has_the_legacy_separator() {
        // `Claude Code on ${hostname()} · ${process.platform}` — U+00B7 with
        // single spaces. The character is not a hyphen and not an em-dash.
        assert_eq!(
            enrollment_display_name("darwin", "TD-TEST-host"),
            "Claude Code on TD-TEST-host · darwin"
        );
        assert_eq!(
            enrollment_display_name("win32", "TD-TEST-host")
                .chars()
                .nth(28),
            Some('·'),
            "separator is the middle dot, at index 28 (27 is the space before it)"
        );
    }

    #[test]
    fn rust_os_spelling_is_mapped_to_node_spelling() {
        assert_eq!(node_platform_for("windows"), "win32");
        assert_eq!(node_platform_for("macos"), "darwin");
        assert_eq!(node_platform_for("linux"), "linux");
        assert_eq!(node_platform_for("freebsd"), "freebsd");
    }

    // --- round-trip: enroll persists exactly what a later request sends -----

    #[test]
    fn an_enrolled_token_round_trips_into_the_request_header_value() {
        // The only round-trip legacy actually performs: `:190` writes the body's
        // `device_token` under the storage key, and `:51` reads that key back out.
        let wire = "TD-TEST-24-opaque-body";
        let mut stored = json!({ "claudeAiOauth": { "keep": true } });
        let resp = EnrollmentResponse {
            body: body_of(Some(wire), Some("TD-TEST-device-c")),
            storage: StorageRead::Value(Some(stored.clone())),
            ..response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::Enrolled {
                token: wire.into(),
                device_id: Some("TD-TEST-device-c".into())
            }
        );

        // The arm hands the host the token it must write at `:190`; pinning that
        // it equals the wire value is the only "round trip" this module offers.
        stored
            .as_object_mut()
            .unwrap()
            .insert(TRUSTED_DEVICE_STORAGE_KEY.into(), json!(wire));
        let read_back = stored[TRUSTED_DEVICE_STORAGE_KEY]
            .as_str()
            .map(str::to_owned);

        let mut cache = MemoizedToken::new();
        let sent = cache.get(&|| read_stored_token(&no_env(), read_back.as_deref()));
        assert_eq!(sent.as_deref(), Some(wire));
        assert_eq!(
            token_for_request(true, &no_env(), Some(wire)).as_deref(),
            Some(wire)
        );
    }

    #[test]
    fn forgetting_a_token_empties_the_request_header_and_the_cache_together() {
        let mut cache = MemoizedToken::new();
        cache.get(&|| Some("TD-TEST-25".to_string()));
        let doc = StorageRead::Value(Some(json!({ TRUSTED_DEVICE_STORAGE_KEY: "TD-TEST-25" })));
        let out = forget_credential(true, doc);
        assert!(out.cache_cleared);
        clear_token_cache(&mut cache);
        assert_eq!(
            cache.get(&|| read_stored_token(&no_env(), None)),
            None,
            "nothing to send after logout"
        );
        assert!(out.storage_write.is_some());
    }

    #[test]
    fn gate_flipping_off_hides_a_token_the_cache_still_holds() {
        // The gate is read live (`:43-44`) while the token is memoized, so a
        // revocation takes effect on the next request without a cache clear.
        let mut cache = MemoizedToken::new();
        let held = cache.get(&|| Some("TD-TEST-26".to_string()));
        assert_eq!(held.as_deref(), Some("TD-TEST-26"));
        assert_eq!(token_for_request(false, &no_env(), held.as_deref()), None);
        assert!(
            cache.is_populated(),
            "the cache was not touched by the gate"
        );
    }
}
