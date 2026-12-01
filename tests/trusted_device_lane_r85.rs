//! Named-scope verification fixture — FEATURE_INVENTORY.md §6 row
//! `bridge/trustedDevice.ts` (197 L) → `rust/trusted_device.rs`, status
//! IN_PROGRESS. Round 85, lane `bridge`.
//!
//! ## The debt this settles
//!
//! The §6 row's Verified cell says the module's 41-test count is "lane L's
//! measurement, NOT isolated by me — treat 41 as lane-reported". This file is
//! that missing named scope: `cargo test --test trusted_device_lane_r85`
//! runs, under ONE isolated target, both the module's own inline tests
//! (mounted below, so they execute here too) and an independently re-derived
//! contract. The count this prints is measured, not lane-reported.
//!
//! ## Mounting
//!
//! `#[path]` mounts the SAME translation unit the binary compiles
//! (`rust/trusted_device.rs`), so any change to the real module fails these
//! tests — the convention of `command_queue_e2e.rs` and
//! `api_stream_lane_r80.rs`. `rust/trusted_device.rs` was NOT edited to make
//! this work. Its one out-of-module `#[cfg(test)]` reference —
//! `crate::lifecycle::decode_jwt_payload` (`trusted_device.rs:501`) —
//! resolves in the bin target against the real decoder; in THIS test crate
//! it resolves against the `lifecycle` module below, a structural copy of
//! `rust/lifecycle.rs:2669-2688` (`decode_base64url`) and
//! `rust/lifecycle.rs:2868-2881` (`decode_jwt_payload`), itself pinned by
//! the two `mounted_lifecycle_shim_*` tests so the inline probe cannot go
//! vacuous in this mounting.
//!
//! ## Oracle
//!
//! `src/bridge/trustedDevice.ts` (210 L), read in full during this lane.
//! Every test cites the legacy line it pins. Every token and id in this file
//! is a synthetic `TD-TEST-*`; no credential from any real store appears.
//!
//! ## Defect this verification found and fixed
//!
//! Re-deriving the enrollment cascade exposed one unfaithful arm:
//! `decide_enrollment` returned `StorageWriteFailed` for an ARRAY storage
//! document, on the claim that a strict-mode property assignment throws on
//! any non-object. Measured under bun AND node
//! (`.lane-probe/strict-assign-probe.mjs`):
//! `{"string":"throw","number":"throw","boolean":"throw","array":"no-throw","object":"no-throw"}`
//! — arrays are objects, `[1,2].trustedDeviceToken = t` succeeds, so legacy
//! (`trustedDevice.ts:190-198`) proceeds to `secureStorage.update` and can
//! enroll. The arm now rejects primitives only; `an_array_document_...`
//! pins the corrected behavior, and the module's inline loop no longer
//! lists `json!([1, 2])` as a thrower.

#[path = "../rust/trusted_device.rs"]
mod trusted_device;

/// Structural copy of the real JWT decoder, present ONLY so the mounted
/// module's own `#[cfg(test)]` probe (`trusted_device.rs:501`) compiles and
/// runs against the same structural contract it meets in the bin target.
/// Lifted from `rust/lifecycle.rs:2669-2688` and `:2868-2881` this lane; the
/// two `mounted_lifecycle_shim_*` tests hold it to that source.
mod lifecycle {
    use serde_json::Value;

    /// `SESSION_INGRESS_PREFIX` (`rust/lifecycle.rs:2690`).
    pub const SESSION_INGRESS_SECRET_PREFIX: &str = "sk-ant-si-";

    /// Tolerant base64url decode (`rust/lifecycle.rs:2669-2688`): Node's
    /// `Buffer.from(x, 'base64url')` accepts unpadded input and the standard
    /// alphabet, so both are normalised before decoding.
    fn decode_base64url(value: &str) -> Option<Vec<u8>> {
        use base64::Engine;
        let normalized: String = value
            .trim()
            .chars()
            .map(|character| match character {
                '-' => '+',
                '_' => '/',
                other => other,
            })
            .collect();
        let stripped = normalized.trim_end_matches('=');
        let padding = (4 - stripped.len() % 4) % 4;
        let mut padded = stripped.to_owned();
        padded.push_str(&"=".repeat(padding));
        base64::engine::general_purpose::STANDARD
            .decode(padded.as_bytes())
            .ok()
    }

    /// `decodeJwtPayload` (`rust/lifecycle.rs:2868-2881`): the middle segment
    /// of a `header.payload.signature` token, ingress prefix stripped, JSON
    /// payload, `null` rejected as the unparseable sentinel.
    pub fn decode_jwt_payload(token: &str) -> Option<Value> {
        let jwt = token
            .strip_prefix(SESSION_INGRESS_SECRET_PREFIX)
            .unwrap_or(token);
        let mut parts = jwt.split('.');
        let (Some(_header), Some(payload), Some(_signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        let bytes = decode_base64url(payload)?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        (!value.is_null()).then_some(value)
    }
}

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use trusted_device::{
    EnrollmentResponse, EnrollmentStep, MemoizedToken, StorageRead, TRUSTED_DEVICE_GATE,
    TRUSTED_DEVICE_STORAGE_KEY, TRUSTED_DEVICE_TOKEN_ENV_VAR, accept_enrollment_status, body_of,
    clear_token_cache, decide_enrollment, enrollment_display_name, forget_credential,
    node_platform_for, read_stored_token, response_body_token, token_for_request,
};

// --- constants (:33, :47, :51) ----------------------------------------------

#[test]
fn the_three_constants_match_the_legacy_spellings() {
    // trustedDevice.ts:33 / :47 / :51. The storage key is camelCase; the WIRE
    // field is snake_case `device_token` (:146) — pinned separately below.
    assert_eq!(
        TRUSTED_DEVICE_GATE,
        "tengu_sessions_elevated_auth_enforcement"
    );
    assert_eq!(TRUSTED_DEVICE_TOKEN_ENV_VAR, "CLAUDE_TRUSTED_DEVICE_TOKEN");
    assert_eq!(TRUSTED_DEVICE_STORAGE_KEY, "trustedDeviceToken");
}

// --- readStoredToken precedence (:45-52) --------------------------------------

fn no_env() -> impl Fn(&str) -> Option<String> {
    |_| None
}

fn env_with(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let owned: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    move |key: &str| owned.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
}

#[test]
fn env_token_precedes_the_stored_token() {
    // :47-50 — "Env var takes precedence for testing/canary."
    let env = env_with(&[(TRUSTED_DEVICE_TOKEN_ENV_VAR, "TD-TEST-1-env")]);
    assert_eq!(
        read_stored_token(&env, Some("TD-TEST-2-stored")).as_deref(),
        Some("TD-TEST-1-env")
    );
}

#[test]
fn an_empty_env_var_is_falsy_not_unset() {
    // :48 is `if (envToken)` — truthiness, so an enterprise wrapper exporting
    // `CLAUDE_TRUSTED_DEVICE_TOKEN=""` does NOT shadow the stored token.
    let env = env_with(&[(TRUSTED_DEVICE_TOKEN_ENV_VAR, "")]);
    assert_eq!(
        read_stored_token(&env, Some("TD-TEST-3-stored")).as_deref(),
        Some("TD-TEST-3-stored")
    );
}

#[test]
fn with_no_env_and_no_storage_the_read_is_none() {
    // :51 — `getSecureStorage().read()?.trustedDeviceToken` with a falsy read
    // and a falsy env is `undefined`.
    assert_eq!(read_stored_token(&no_env(), None), None);
}

// --- getTrustedDeviceToken (:54-59) -------------------------------------------

#[test]
fn the_gate_decides_before_any_token_is_considered() {
    // :55-57 — gate off returns `undefined` "unconditionally"; :43-44 say only
    // the STORAGE read is memoized, the gate is read live per request.
    let env = env_with(&[(TRUSTED_DEVICE_TOKEN_ENV_VAR, "TD-TEST-4-env")]);
    assert_eq!(token_for_request(false, &env, Some("TD-TEST-5")), None);
    assert_eq!(
        token_for_request(true, &env, Some("TD-TEST-5")).as_deref(),
        Some("TD-TEST-4-env")
    );
}

#[test]
fn the_token_travels_verbatim_and_no_decoder_applies() {
    // The step-0 premise of the whole port: the token is `string | undefined`
    // end to end (:45-59 read, :190 write, bridgeApi.ts:86 header copy). A
    // dotless token is returned byte-for-byte, and the JWT-shaped decoder the
    // tree already has (`lifecycle.rs:2868`) rejects it — feeding one through
    // would be invented parity.
    let token = "TD-TEST-6-not-a-jwt";
    assert_eq!(
        token_for_request(true, &no_env(), Some(token)).as_deref(),
        Some(token)
    );
    assert!(lifecycle::decode_jwt_payload(token).is_none());
}

// --- the memoization contract (:39-45 + lodash memoize) -----------------------

#[test]
fn the_first_read_sticks_until_something_clears_it() {
    // `memoize` with no resolver caches the FIRST result, including a miss
    // (`cache.has` answers presence, not value) — which is why enrollment
    // completion (:198) and logout (:61-63, :86) must clear it. The env var is
    // read INSIDE the memo (:47), so a token that arrives later stays invisible
    // for the cache's lifetime: the ~40ms `security` subprocess (:39) must not
    // re-run per poll/heartbeat/ack (:40).
    let mut cache = MemoizedToken::new();
    let calls = std::cell::Cell::new(0u32);
    let first = cache.get(&|| {
        calls.set(calls.get() + 1);
        None
    });
    let late_env = env_with(&[(TRUSTED_DEVICE_TOKEN_ENV_VAR, "TD-TEST-7-late")]);
    let second = cache.get(&|| {
        calls.set(calls.get() + 1);
        read_stored_token(&late_env, Some("TD-TEST-8-late-stored"))
    });
    assert_eq!(first, None);
    assert_eq!(second, None, "late arrivals stay invisible until a clear");
    assert_eq!(calls.get(), 1, "the storage read ran exactly once");
    assert!(
        cache.is_populated(),
        "a miss is a cached value, not an empty slot"
    );

    clear_token_cache(&mut cache);
    assert!(!cache.is_populated());
    let third = cache.get(&|| Some("TD-TEST-9".to_string()));
    assert_eq!(
        third.as_deref(),
        Some("TD-TEST-9"),
        "a clear forces a recompute"
    );
}

#[test]
fn the_gate_is_evaluated_live_while_the_token_stays_memoized() {
    // :43-44 — "Only the storage read is memoized — the GrowthBook gate is
    // checked live so that a gate flip after GrowthBook refresh takes effect
    // without a restart." A cached token disappears the moment the gate turns
    // off, and the cache itself is untouched by the flip.
    let mut cache = MemoizedToken::new();
    let held = cache.get(&|| Some("TD-TEST-10".to_string()));
    assert_eq!(held.as_deref(), Some("TD-TEST-10"));
    assert_eq!(token_for_request(false, &no_env(), held.as_deref()), None);
    assert!(
        cache.is_populated(),
        "the gate flip must not touch the memo"
    );
}

// --- clearTrustedDeviceToken (:72-87) ------------------------------------------

#[test]
fn gate_off_logout_skips_the_delete_and_the_cache_clear() {
    // :73-75 `return` precedes :86 — contrast clearTrustedDeviceTokenCache
    // (:61-63), which has no gate check at all.
    let doc = StorageRead::Value(Some(json!({ TRUSTED_DEVICE_STORAGE_KEY: "TD-TEST-11" })));
    let out = forget_credential(false, doc);
    assert!(out.storage_write.is_none());
    assert!(!out.cache_cleared, ":86 sits after the :74 return");
    assert!(!out.read_failed);
}

#[test]
fn a_truthy_token_is_deleted_and_sibling_keys_survive() {
    // :78-81 — read, truthiness test, `delete`, `update(doc)` with the rest of
    // the document intact.
    let doc = StorageRead::Value(Some(json!({
        TRUSTED_DEVICE_STORAGE_KEY: "TD-TEST-12",
        "claudeAiOauth": { "accessToken": "TD-TEST-not-a-real-token" },
    })));
    let out = forget_credential(true, doc);
    let written = out.storage_write.expect(":81 update() must be called");
    assert!(written.get(TRUSTED_DEVICE_STORAGE_KEY).is_none());
    assert!(written.get("claudeAiOauth").is_some(), "sibling keys kept");
    assert!(out.cache_cleared, ":86 runs");
    assert!(!out.read_failed);
}

#[test]
fn an_empty_stored_token_survives_logout() {
    // :79 `if (data?.trustedDeviceToken)` is truthiness: `""` is never deleted
    // and never written, but the cache clear still runs (:86).
    let doc = StorageRead::Value(Some(json!({ TRUSTED_DEVICE_STORAGE_KEY: "" })));
    let out = forget_credential(true, doc);
    assert!(out.storage_write.is_none());
    assert!(out.cache_cleared);
}

#[test]
fn truthiness_not_key_existence_decides_the_delete() {
    // :79 again, over corrupt documents: JS truthiness over the VALUE. Arrays
    // are truthy (js_truthy_value), and the delete only needs the key gone
    // from the written-back document.
    for (value, deleted) in [
        (json!("TD-TEST-13"), true),
        (json!(123), true),
        (json!(true), true),
        (json!({}), true),
        (json!(["TD-TEST-14"]), true),
        (json!(""), false),
        (json!(0), false),
        (json!(false), false),
        (json!(null), false),
    ] {
        let doc = StorageRead::Value(Some(json!({ TRUSTED_DEVICE_STORAGE_KEY: value.clone() })));
        let out = forget_credential(true, doc);
        assert_eq!(
            out.storage_write.is_some(),
            deleted,
            "stored value {value:?}: deleted={deleted}"
        );
        if let Some(written) = &out.storage_write {
            assert!(written.get(TRUSTED_DEVICE_STORAGE_KEY).is_none());
        }
        assert!(out.cache_cleared);
    }
}

#[test]
fn a_thrown_read_still_clears_the_cache() {
    // :83 catch swallows the read failure; :86 sits OUTSIDE the try, so the
    // cache is cleared even when storage is inaccessible.
    let out = forget_credential(true, StorageRead::Threw);
    assert!(out.read_failed);
    assert!(out.storage_write.is_none());
    assert!(out.cache_cleared);
}

#[test]
fn an_absent_document_writes_nothing_but_clears_the_cache() {
    // :78-79 — `read()` returning nothing makes `data?.trustedDeviceToken`
    // undefined; no write, cache still cleared.
    let out = forget_credential(true, StorageRead::Value(None));
    assert!(out.storage_write.is_none());
    assert!(!out.read_failed);
    assert!(out.cache_cleared);
}

// --- the enrollment cascade (:98-210), in legacy evaluation order --------------

fn enrolled_response() -> EnrollmentResponse<'static> {
    EnrollmentResponse::enrolled("TD-TEST-15", Some("TD-TEST-device-a"))
}

#[test]
fn the_enrollment_cascade_runs_in_legacy_evaluation_order() {
    // Each arm cites its legacy `return` site; each step keeps every LATER
    // condition also true, so only the ordering being pinned can produce the
    // expected arm.
    //
    // :103-108 gate.
    let resp = EnrollmentResponse {
        oauth_access_token: None,
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(false, &no_env(), true, &resp),
        EnrollmentStep::GateOff
    );

    // :112-117 env token — an enrolled token would be shadowed anyway (:110-111).
    let env = env_with(&[(TRUSTED_DEVICE_TOKEN_ENV_VAR, "TD-TEST-16")]);
    assert_eq!(
        decide_enrollment(true, &env, true, &resp),
        EnrollmentStep::EnvTokenAlreadySet
    );

    // :126-129 no OAuth token — precedes :135, so an account with no token AND
    // essential-traffic-only reports "No OAuth token".
    assert_eq!(
        decide_enrollment(true, &no_env(), true, &resp),
        EnrollmentStep::NoOauthToken
    );

    // :135-140 essential traffic only.
    assert_eq!(
        decide_enrollment(true, &no_env(), true, &enrolled_response()),
        EnrollmentStep::EssentialTrafficOnly
    );

    // :160-165 the POST threw (timeout 10s :156, DNS, or >=500 via
    // `validateStatus: s => s < 500` :157).
    let failed = EnrollmentResponse {
        request_failed: true,
        status: 500,
        body: Value::Null,
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &failed),
        EnrollmentStep::RequestFailed
    );

    // :167-172 status rejected — 4xx RESOLVES under :157's validateStatus and
    // reaches :167 (a 403 stale_session is a rejection, not a throw).
    let rejected = EnrollmentResponse {
        status: 403,
        body: json!({ "error": "stale_session" }),
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &rejected),
        EnrollmentStep::Rejected { status: 403 }
    );

    // :174-180 body without a usable device_token.
    let missing = EnrollmentResponse {
        body: json!({}),
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &missing),
        EnrollmentStep::MissingDeviceToken
    );

    // :183-189 storage read falsy — an ABSENT doc and a JSON `null` doc are
    // both caught by :184's `if (!storageData)` (null is falsy in JS).
    let unreadable = EnrollmentResponse {
        storage: StorageRead::Value(None),
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &unreadable),
        EnrollmentStep::StorageUnreadable
    );
    let null_doc = EnrollmentResponse {
        storage: StorageRead::Value(Some(Value::Null)),
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &null_doc),
        EnrollmentStep::StorageUnreadable
    );
    let threw = EnrollmentResponse {
        storage: StorageRead::Threw,
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &threw),
        EnrollmentStep::StorageReadThrew,
        ":202 catch — legacy logs 'Storage write failed' for this too"
    );

    // :192-197 update() reported failure — before :198, so no Enrolled.
    let write_failed = EnrollmentResponse {
        write_success: false,
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &write_failed),
        EnrollmentStep::StorageWriteFailed
    );

    // :198-201 happy path.
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &enrolled_response()),
        EnrollmentStep::Enrolled {
            token: "TD-TEST-15".into(),
            device_id: Some("TD-TEST-device-a".into())
        }
    );
}

#[test]
fn a_primitive_storage_document_throws_but_an_array_does_not() {
    // :190 assigns onto whatever :183 returned. Strict mode throws on
    // PRIMITIVE receivers (string/number/boolean) → :202 catch →
    // StorageWriteFailed. Arrays are objects: the expando assignment
    // succeeds and legacy proceeds to :191's update() — measured under bun
    // AND node (.lane-probe/strict-assign-probe.mjs). This is the arm the
    // first draft got wrong for arrays.
    for doc in [json!("TD-TEST-17"), json!(7), json!(true)] {
        let resp = EnrollmentResponse {
            storage: StorageRead::Value(Some(doc.clone())),
            ..enrolled_response()
        };
        assert_eq!(
            decide_enrollment(true, &no_env(), false, &resp),
            EnrollmentStep::StorageWriteFailed,
            "primitive document {doc:?} must be a write failure"
        );
    }
    let array = EnrollmentResponse {
        storage: StorageRead::Value(Some(json!(["TD-TEST-18"]))),
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &array),
        EnrollmentStep::Enrolled {
            token: "TD-TEST-15".into(),
            device_id: Some("TD-TEST-device-a".into())
        },
        "an array is an object in JS: :190 succeeds, flow reaches :191/:198"
    );
}

// --- response_body_token (:174-180) --------------------------------------------

#[test]
fn response_body_token_accepts_only_a_non_empty_string_device_token() {
    // :174-175 — `!token || typeof token !== 'string'`.
    for body in [
        Value::Null,
        json!({}),
        json!({ "device_token": "" }),
        json!({ "device_token": null }),
        json!({ "device_token": 7 }),
        json!({ "device_token": { "v": "TD-TEST-19" } }),
        json!("TD-TEST-20"),
    ] {
        assert_eq!(response_body_token(&body), None, "{body:?}");
    }
    assert_eq!(
        response_body_token(&json!({ "device_token": "TD-TEST-21" })).as_deref(),
        Some("TD-TEST-21")
    );
}

#[test]
fn the_wire_field_and_the_storage_key_are_different_strings() {
    // :146 names the wire field `device_token`; :51/:190 name the storage key
    // `trustedDeviceToken`. A body keyed the storage way is not a response
    // the server sends, and reading it would be a ported-in bug.
    assert_eq!(
        response_body_token(&json!({ TRUSTED_DEVICE_STORAGE_KEY: "TD-TEST-22" })),
        None
    );
    // body_of (:145-148) synthesizes the wire shape only.
    let body = body_of(Some("TD-TEST-23"), None);
    assert!(body.get("device_token").is_some());
    assert!(body.get(TRUSTED_DEVICE_STORAGE_KEY).is_none());
}

// --- accept_enrollment_status (:167) --------------------------------------------

#[test]
fn accept_enrollment_status_is_exactly_200_and_201() {
    assert!(accept_enrollment_status(200));
    assert!(accept_enrollment_status(201));
    for status in [0, 199, 202, 204, 300, 400, 403, 500] {
        assert!(
            !accept_enrollment_status(status),
            "{status} must be rejected"
        );
    }
}

// --- device_id log semantics (:200) ----------------------------------------------

#[test]
fn device_id_nullish_collapses_but_empty_string_is_kept() {
    // :200 `response.data.device_id ?? 'unknown'` fires only on null/undefined.
    // The port models the nullish pair as None (the host substitutes the log
    // text 'unknown'); `''` is KEPT because ?? does not fire on it. A NUMERIC
    // id is a pinned divergence: legacy would log `7` verbatim, the port
    // reports None — enrollment still succeeds either way, and the field is
    // typed `device_id?: string` (:147), so only corrupt responses differ.
    let absent = EnrollmentResponse::enrolled("TD-TEST-24", None);
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &absent),
        EnrollmentStep::Enrolled {
            token: "TD-TEST-24".into(),
            device_id: None
        }
    );
    let null_id = EnrollmentResponse {
        body: json!({ "device_token": "TD-TEST-24", "device_id": null }),
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &null_id),
        EnrollmentStep::Enrolled {
            token: "TD-TEST-24".into(),
            device_id: None
        }
    );
    let empty = EnrollmentResponse::enrolled("TD-TEST-25", Some(""));
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &empty),
        EnrollmentStep::Enrolled {
            token: "TD-TEST-25".into(),
            device_id: Some(String::new())
        }
    );
    let numeric = EnrollmentResponse {
        body: json!({ "device_token": "TD-TEST-26", "device_id": 7 }),
        ..enrolled_response()
    };
    assert_eq!(
        decide_enrollment(true, &no_env(), false, &numeric),
        EnrollmentStep::Enrolled {
            token: "TD-TEST-26".into(),
            device_id: None
        },
        "the pinned divergence: legacy logs 7, the port logs 'unknown' — enrollment succeeds either way"
    );
}

// --- the round trip that actually exists (:190 + :51 + :86) ---------------------

#[test]
fn the_enrolled_token_is_exactly_what_the_next_request_sends() {
    // The only round trip legacy performs: :190 writes the body's
    // `device_token` under the storage key, :51 reads that key back, and
    // bridgeApi.ts:86 copies it verbatim into `X-Trusted-Device-Token`.
    let wire = "TD-TEST-27-opaque";
    let mut stored = json!({ "claudeAiOauth": { "keep": true } });
    let resp = EnrollmentResponse {
        body: body_of(Some(wire), Some("TD-TEST-device-b")),
        storage: StorageRead::Value(Some(stored.clone())),
        ..enrolled_response()
    };
    let step = decide_enrollment(true, &no_env(), false, &resp);
    assert_eq!(
        step,
        EnrollmentStep::Enrolled {
            token: wire.into(),
            device_id: Some("TD-TEST-device-b".into())
        }
    );
    // The host performs :190 with the handed-back token.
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

    // Logout (:72-87) then empties the header source and the memo together.
    let doc = StorageRead::Value(Some(stored));
    let out = forget_credential(true, doc);
    assert!(out.storage_write.is_some());
    assert!(out.cache_cleared);
    clear_token_cache(&mut cache);
    assert_eq!(cache.get(&|| read_stored_token(&no_env(), None)), None);
}

// --- display name (:150) ---------------------------------------------------------

#[test]
fn display_name_uses_the_legacy_template_with_the_middle_dot() {
    // :150 — `Claude Code on ${hostname()} · ${process.platform}`: U+00B7
    // MIDDLE DOT with single spaces, not a hyphen, not an em-dash.
    let name = enrollment_display_name("win32", "TD-TEST-host");
    assert_eq!(name, "Claude Code on TD-TEST-host · win32");
    assert_eq!(name.chars().nth(28), Some('·'));
}

#[test]
fn node_platform_spelling_matches_process_platform() {
    // :150 sends `process.platform`, whose spellings are win32/darwin/linux —
    // NOT Rust's std::env::consts::OS (windows/macos/linux). A host that
    // passes the Rust spelling through enrolls every Windows box as
    // "windows".
    assert_eq!(node_platform_for("windows"), "win32");
    assert_eq!(node_platform_for("macos"), "darwin");
    assert_eq!(node_platform_for("linux"), "linux");
    assert_eq!(
        node_platform_for("freebsd"),
        "freebsd",
        "unknown passthrough"
    );
}

// --- shim fidelity (the mounted inline probe must not be vacuous) ----------------

#[test]
fn mounted_lifecycle_shim_decodes_a_real_jwt_payload() {
    // The shim must stand in for `lifecycle.rs:2868-2881` faithfully enough
    // that trusted_device.rs:501's probe means the same thing here as in the
    // bin target. A well-formed 3-part token decodes; the `sk-ant-si-`
    // ingress prefix is stripped first (:2873-2874, prefix at :2690).
    let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"TD-TEST-28"}"#);
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256"}"#);
    let token = format!("{header}.{payload}.sig");
    let decoded = lifecycle::decode_jwt_payload(&token).expect("3-part JWT decodes");
    assert_eq!(decoded["sub"], json!("TD-TEST-28"));

    let prefixed = format!("sk-ant-si-{token}");
    assert_eq!(
        lifecycle::decode_jwt_payload(&prefixed),
        lifecycle::decode_jwt_payload(&token),
        "the ingress prefix is stripped before the dot split"
    );
}

#[test]
fn mounted_lifecycle_shim_rejects_every_malformed_shape() {
    let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"TD-TEST-29"}"#);
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256"}"#);
    // Dotless (a trusted-device token's shape — the inline probe's premise),
    // two parts, four parts, invalid base64, non-JSON payload, JSON-null
    // payload: all None.
    for token in [
        "TD-TEST-30-dotless".to_string(),
        format!("{header}.{payload}"),
        format!("{header}.{payload}.sig.extra"),
        format!("{header}.!!!!.sig"),
        format!("{header}.{}.sig", URL_SAFE_NO_PAD.encode(b"not json")),
        format!("{header}.{}.sig", URL_SAFE_NO_PAD.encode(b"null")),
    ] {
        assert!(
            lifecycle::decode_jwt_payload(&token).is_none(),
            "must reject: {token}"
        );
    }
}
