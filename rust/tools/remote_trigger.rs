//! `RemoteTrigger` — legacy `src/tools/RemoteTriggerTool/` (3 files, 181 lines).
//!
//! ## Gate status (this is why the matrix row reads `no`)
//!
//! Two independent gates, both OFF in this build:
//!
//! 1. Registration: `feature('AGENT_TRIGGERS_REMOTE')` (`src/tools.ts:36-38`) —
//!    measured `OFF` by `.tmp-vim-probe/rt-gate-probe.ts`, so the legacy tree
//!    never even `require`s the module.
//! 2. `isEnabled()` (`RemoteTriggerTool.ts:57-62`) =
//!    `getFeatureValue_CACHED_MAY_BE_STALE('tengu_surreal_dali', false)` **and**
//!    `isPolicyAllowed('allow_remote_sessions')`. The growthbook flag defaults
//!    to `false` and this build has neither a GrowthBook client nor the policy
//!    service, so [`is_enabled`] reports `false` — the same degradation
//!    `crate::skills::remote_agents_enabled` (`rust/skills.rs:1662-1666`) makes
//!    for the `/schedule` skill that wraps this tool.
//!
//! Porting the tool therefore makes it *dispatchable* (definition, input
//! validation, request construction, response handling) without making it
//! advertised. That matches legacy in this build exactly; enabling the gate to
//! make the row look migrated is not parity.
//!
//! ## What is determined vs. undetermined
//!
//! The outbound request is fully determined by `RemoteTriggerTool.ts:91-143`
//! plus a recorded oracle (`.tmp-vim-probe/rt-request-oracle.ts`, a real
//! `axios` request against a loopback `node:http` server). The **undetermined**
//! part is not the request — it is the *response payload schema*: `src/` never
//! types the trigger object. `body` is `z.record(z.string(), z.unknown())`
//! (`RemoteTriggerTool.ts:26-29`) and the response is returned as raw JSON text
//! (`:145-150`). The nearest thing to a schema in the tree is the prose of the
//! `/schedule` skill (`src/skills/bundled/scheduleRemoteAgents.ts:195-266`),
//! which is prompt text, not a contract. This module deliberately passes those
//! bytes through verbatim rather than inventing a typed trigger.
//!
//! Disclosed divergences, all consequences of the Rust port rather than of a
//! different reading of legacy:
//!
//! * **Object key order in JSON.** `serde_json::Value` (no `preserve_order`
//!   feature, `Cargo.toml:33`) stores objects in a `BTreeMap`, so a `create`
//!   body reaches the wire with its keys alphabetised where axios wrote them in
//!   the model's insertion order. Response bodies keep order — they are
//!   re-serialised through [`super::json_ordered::Json`], which parses from raw
//!   text and is not routed through `Value`.
//! * **`User-Agent`.** axios sent `axios/1.14.0`; this build sends reqwest's.
//!   Not part of the tool's declared headers.
//! * **Very large / very small numbers** in a response body print as Rust `{}`
//!   would (`1000000000000000000000`) where `JSON.stringify` uses exponent form
//!   (`1e+21`). `crate::ide::js_number_string` covers the ordinary cases; the
//!   exponent boundary is where it stops matching.

use super::ToolDefinition;
use super::json_ordered::Json;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::time::Duration;

/// `REMOTE_TRIGGER_TOOL_NAME` (`src/tools/RemoteTriggerTool/prompt.ts:1`).
pub const REMOTE_TRIGGER_TOOL_NAME: &str = "RemoteTrigger";

/// `DESCRIPTION` (`prompt.ts:3-4`), the short UI text. Unused by the
/// definition (which advertises `PROMPT`) and by the dispatcher; it is the text
/// legacy's `renderToolUseMessage` siblings show, kept for the UI lane.
// Measured (r72-deadcode): 0 callers in the binary and 0 in the test build —
// the `dead_code` warning survives `cargo check --tests`. The wording above
// implies the UI lane will wire it; nothing in this tree renders tool-use text
// from a constant, so this is carried parity text, not pending work.
#[allow(dead_code)]
pub const DESCRIPTION: &str = "Manage scheduled remote Claude Code agents (triggers) via the claude.ai CCR API. Auth is handled in-process — the token never reaches the shell.";

/// `PROMPT` (`prompt.ts:6-15`), the model-facing text. Legacy advertises a tool
/// with `prompt()` as its API `description` and `description()` only for UI, so
/// [`definition`] uses this one — the same choice `cron.rs` makes.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const PROMPT: &str = "Call the claude.ai remote-trigger API. Use this instead of curl — the OAuth token is added automatically in-process and never exposed.\n\nActions:\n- list: GET /v1/code/triggers\n- get: GET /v1/code/triggers/{trigger_id}\n- create: POST /v1/code/triggers (requires body)\n- update: POST /v1/code/triggers/{trigger_id} (requires body, partial update)\n- run: POST /v1/code/triggers/{trigger_id}/run\n\nThe response is the raw JSON from the API.";

/// `searchHint` (`RemoteTriggerTool.ts:48`). No `ToolDefinition` field exists
/// for it yet; kept here so the search lane can pick it up without re-reading
/// legacy.
#[allow(dead_code)] // no ToolDefinition field for it yet; carried for the search lane.
pub const SEARCH_HINT: &str = "manage scheduled remote agent triggers";

/// `maxResultSizeChars: 100_000` (`RemoteTriggerTool.ts:49`). The Rust
/// dispatcher has no result-size clamp to feed, so this is carried, not applied.
#[allow(dead_code)] // no consumer for the clamp in this build yet.
pub const MAX_RESULT_SIZE_CHARS: usize = 100_000;

/// `TRIGGERS_BETA` (`RemoteTriggerTool.ts:44`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TRIGGERS_BETA: &str = "ccr-triggers-2026-01-30";

/// `${getOauthConfig().BASE_API_URL}/v1/code/triggers` (`:91`). The base is
/// `https://api.anthropic.com` in production (`src/constants/oauth.ts:85`);
/// [`CallContext::production`] carries it, and a caller can point the same
/// builder at a loopback fixture.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TRIGGERS_PATH: &str = "/v1/code/triggers";

/// `timeout: 20_000` (`:140`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const REQUEST_TIMEOUT: Duration = Duration::from_millis(20_000);

/// axios' default `Accept`, which the tool never sets but every recorded
/// request carried (`accept: application/json, text/plain, */*`). It is sent
/// here because content negotiation is observable on the wire.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const AXIOS_DEFAULT_ACCEPT: &str = "application/json, text/plain, */*";

// --- verbatim error texts ---------------------------------------------------

/// `RemoteTriggerTool.ts:82-84`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const NOT_AUTHENTICATED_ERROR: &str =
    "Not authenticated with a claude.ai account. Run /login and try again.";
/// `:88`
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const NO_ORGANIZATION_ERROR: &str = "Unable to resolve organization UUID.";
/// `:110`
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const GET_REQUIRES_TRIGGER_ID: &str = "get requires trigger_id";
/// `:115`
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const CREATE_REQUIRES_BODY: &str = "create requires body";
/// `:121`
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const UPDATE_REQUIRES_TRIGGER_ID: &str = "update requires trigger_id";
/// `:122`
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const UPDATE_REQUIRES_BODY: &str = "update requires body";
/// `:128`
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const RUN_REQUIRES_TRIGGER_ID: &str = "run requires trigger_id";

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

/// `z.enum(['list','get','create','update','run'])` (`:20`), in enum order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum Action {
    List,
    Get,
    Create,
    Update,
    Run,
}

impl Action {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Get => "get",
            Self::Create => "create",
            Self::Update => "update",
            Self::Run => "run",
        }
    }

    /// The five accepted spellings, in the enum's declaration order.
    pub const ALL: [Self; 5] = [Self::List, Self::Get, Self::Create, Self::Update, Self::Run];

    /// zod's message for a rejected enum member, measured with
    /// `z.strictObject({action: z.enum([...]}).safeParse({action:'delete'})` in
    /// `.tmp-vim-probe/rt-request-oracle.ts`. Note the missing-member case
    /// (`{}`) reports the *same* message as a wrong member — zod/v4 has no
    /// separate "required" text for an enum at the root of the issue list.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.as_str() == value)
    }

    pub fn invalid_option_message() -> String {
        let expected = Self::ALL
            .iter()
            .map(|a| format!("\"{}\"", a.as_str()))
            .collect::<Vec<_>>()
            .join("|");
        format!("Invalid option: expected one of {expected}")
    }
}

/// `z.string().regex(/^[\w-]+$/)` (`:21-25`). Without the `u` flag JS `\w` is
/// exactly `[A-Za-z0-9_]`, and `+` rejects the empty string.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_valid_trigger_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// zod's pattern text, verbatim including the leading slash (`Invalid string:
/// must match pattern /^[\w-]+$/`, measured by the same oracle).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TRIGGER_ID_PATTERN_MESSAGE: &str = "Invalid string: must match pattern /^[\\w-]+$/";

/// Parsed and validated `input`. The dispatcher's `Workspace::validate_input`
/// checks key names against [`input_fields`]; the value-level checks zod ran
/// (`action` member, `trigger_id` type + pattern, `body` type) live here because
/// no shared validator does them.
///
/// Every message is the recorded `zod/v4` text, from
/// `.tmp-vim-probe/rt-zod-type-oracle.ts`. Two of its results shaped this
/// function and are worth stating because they are the opposite of the obvious
/// guess: JSON `null` is **not** accepted by `.optional()` (only `undefined`
/// is, and JSON cannot express it), so `"trigger_id": null` is an
/// `invalid_type` failure, not an absent field; and a non-string `action`
/// reports the *enum* message (`invalid_value`), never a type message.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn parse_input(input: &Value) -> Result<(Action, Option<String>, Option<&Value>)> {
    let Some(map) = input.as_object() else {
        bail!(
            "Invalid input: expected object, received {}",
            received_kind(input)
        );
    };
    let action = match map.get("action") {
        Some(Value::String(text)) => Action::parse(text)
            .ok_or_else(|| anyhow::anyhow!("{}", Action::invalid_option_message()))?,
        // Any other JSON value — including `null` and an absent key — is zod's
        // `invalid_value` on the enum, with the member list as the message.
        _ => bail!("{}", Action::invalid_option_message()),
    };
    let trigger_id = match map.get("trigger_id") {
        None => None,
        Some(Value::String(text)) => {
            if is_valid_trigger_id(text) {
                Some(text.clone())
            } else {
                bail!("{TRIGGER_ID_PATTERN_MESSAGE}")
            }
        }
        Some(other) => bail!(
            "Invalid input: expected string, received {}",
            received_kind(other)
        ),
    };
    let body = match map.get("body") {
        None => None,
        Some(value @ Value::Object(_)) => Some(value),
        Some(other) => bail!(
            "Invalid input: expected record, received {}",
            received_kind(other)
        ),
    };
    Ok((action, trigger_id, body))
}

/// zod's `received` vocabulary for its `invalid_type` messages. zod reports
/// `typeof`-shaped names; `null` is its own name rather than "object".
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn received_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

// ---------------------------------------------------------------------------
// Definition
// ---------------------------------------------------------------------------

/// The advertised definition: name, `prompt()` as the description, and the
/// `zodToJsonSchema` output of `inputSchema` measured byte-for-byte by
/// `.tmp-vim-probe/rt-shape-oracle.ts` (`$schema` dropped — every other
/// definition in this registry omits it).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn definition() -> ToolDefinition {
    let mut definition = ToolDefinition::new(
        REMOTE_TRIGGER_TOOL_NAME,
        PROMPT,
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "get", "create", "update", "run"]
                },
                "trigger_id": {
                    "description": "Required for get, update, and run",
                    "type": "string",
                    "pattern": "^[\\w-]+$"
                },
                "body": {
                    "description": "JSON body for create and update",
                    "type": "object",
                    "propertyNames": {"type": "string"},
                    "additionalProperties": {}
                }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
    );
    // `shouldDefer: true` (`:50`) — the tool is not in the initial advertise set.
    definition.defer_loading = true;
    definition
}

/// The `(required, optional)` key sets for the dispatcher's `input_fields`
/// table (`RemoteTriggerTool.ts:18-31`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn input_fields(name: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match name {
        REMOTE_TRIGGER_TOOL_NAME => Some((&["action"], &["trigger_id", "body"])),
        _ => None,
    }
}

/// `isConcurrencySafe() { return true }` (`:63-65`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_concurrency_safe() -> bool {
    true
}

/// `isReadOnly(input)` (`:66-68`): only `list` and `get` read. An unparsable
/// action reports `false` — legacy would have thrown before reaching this, and
/// failing closed (asks for permission) is the safe reading of that.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_read_only(input: &Value) -> bool {
    matches!(
        input.get("action").and_then(Value::as_str),
        Some("list") | Some("get")
    )
}

/// `toAutoClassifierInput(input)` (`:69-71`), e.g. `RemoteTrigger run abc-1_X`.
/// The Rust tool registry has no classifier-input table to hook this into yet,
/// so it is carried and tested rather than called.
#[allow(dead_code)] // no consumer for auto-classifier text in this build yet.
pub fn to_auto_classifier_input(input: &Value) -> String {
    let action = input
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match input.get("trigger_id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => format!("RemoteTrigger {action} {id}"),
        _ => format!("RemoteTrigger {action}"),
    }
}

/// `renderToolUseMessage` (`UI.tsx:6-8`). The Rust TUI is `ratatui`, not an Ink
/// translation, so there is no renderer to attach this to yet.
#[allow(dead_code)] // carried for the TUI lane; no Ink renderer to attach to.
pub fn render_tool_use_message(input: &Value) -> String {
    to_auto_classifier_input(input)
        .strip_prefix("RemoteTrigger ")
        .unwrap_or_default()
        .to_owned()
}

/// `isEnabled()` — see the module doc. `false` in this build because neither
/// growthbook nor the policy service exists here.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_enabled() -> bool {
    false
}

// ---------------------------------------------------------------------------
// Request construction
// ---------------------------------------------------------------------------

/// The three facts `RemoteTriggerTool.ts:79-89` reads from the process before
/// building a request. Injected rather than reached for so a test never touches
/// a real credential store or the network.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CallContext {
    /// `getOauthConfig().BASE_API_URL`.
    pub base_api_url: String,
    /// `getClaudeAIOAuthTokens()?.accessToken`, after
    /// `checkAndRefreshOAuthTokenIfNeeded()`.
    pub access_token: Option<String>,
    /// `await getOrganizationUUID()`.
    pub organization_uuid: Option<String>,
}

impl CallContext {
    /// Production values: the `PROD_OAUTH_CONFIG` base
    /// (`src/constants/oauth.ts:85`), no token and no org — an unfilled one
    /// reproduces legacy's "not authenticated" throw. Fill the two options via
    /// [`resolve_access_token`] / [`resolve_organization_uuid`], which port
    /// legacy's lookup chains; the orchestrator's auth wiring owns where the
    /// JSON documents come from (`~/.codeness/oauth.json` for the token record,
    /// the global config for `oauthAccount`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn production() -> Self {
        Self {
            base_api_url: crate::teleport::PROD_BASE_API_URL.to_owned(),
            access_token: None,
            organization_uuid: None,
        }
    }
}

/// Legacy's `getClaudeAIOAuthTokens()?.accessToken` (`RemoteTriggerTool.ts:80`)
/// reads **one** store; this resolver takes two candidate records so the caller
/// decides what the store is, and returns the first that is both non-blank and
/// unexpired.
///
/// That first-that-wins fallthrough is a disclosed design choice, not a
/// legacy behaviour: a live in-memory record is used, and an expired one falls
/// through to the file rather than failing. `rust/commands.rs:8253-8273`
/// (`environment_bearer` → `stored_oauth_token`) already makes exactly this
/// choice for the same two sources, so this matches the Rust tree's precedent.
/// It differs from legacy, where `checkAndRefreshOAuthTokenIfNeeded()` (`:79`)
/// refreshes the expired record in place and then reads it once. The refresh
/// half belongs to the auth lane (`crate::auth::refresh_stored_oauth`), not to
/// a call that must stay injectable; expiry is compared in **seconds** since the
/// epoch, inclusive at the boundary, per `stored_oauth_is_usable` /
/// `oauth_expired` (`rust/auth.rs:617-627`).
///
/// Not wired by default. `rust/commands.rs:8253-8298` already reads the same two
/// documents privately (`environment_bearer`, `stored_oauth_token`,
/// `stored_account_field`), and this repo's own rule is that a second
/// implementation of one contract is worse than a gap: duplicate-with-drift
/// diverges silently. The orchestrator should either point this at the real
/// store or promote the `commands.rs` readers and delete these. Both resolvers
/// take parsed JSON rather than a path, so neither can touch a home directory
/// from a test.
#[allow(dead_code)] // see the note above; the orchestrator picks one reader.
pub fn resolve_access_token(
    stored_record: Option<&Value>,
    oauth_file: Option<&Value>,
    now_secs: u64,
) -> Option<String> {
    [stored_record, oauth_file]
        .into_iter()
        .flatten()
        .find_map(|record| {
            let token = record
                .get("accessToken")
                .or_else(|| record.get("access_token"))
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())?;
            let expires_at = record
                .get("expiresAt")
                .or_else(|| record.get("expires_at"))
                .and_then(Value::as_u64);
            if expires_at.is_some_and(|expires_at| expires_at <= now_secs) {
                return None;
            }
            Some(token.to_owned())
        })
}

/// The `organizationUuid` of one account-shaped JSON value, accepting either
/// spelling of the key.
fn organization_uuid_of(record: Option<&Value>) -> Option<String> {
    record?
        .get("organizationUuid")
        .or_else(|| record?.get("organization_uuid"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// `getOrganizationUUID()` (`src/services/oauth/client.ts:426-456`, which this
/// fork modified) in its documented order and no further: the global config's
/// `oauthAccount.organizationUuid` (`:429-432`), then the token record's
/// `tokenAccount.organizationUuid` (`:438-439`), then
/// `profile.organization.uuid` (`:440`). The profile-fetch fallback
/// (`:446-455`) is a second network call behind a `user:profile` scope check;
/// it is out of this seam and named in the report rather than half-ported.
///
/// Same not-wired-by-default caveat as [`resolve_access_token`]:
/// `rust/commands.rs:8277` (`stored_account_field`) already reads these
/// documents.
#[allow(dead_code)] // see the note above; the orchestrator picks one reader.
pub fn resolve_organization_uuid(
    global_config: Option<&Value>,
    token_record: Option<&Value>,
) -> Option<String> {
    organization_uuid_of(global_config.and_then(|config| config.get("oauthAccount")))
        .or_else(|| {
            organization_uuid_of(
                token_record
                    .and_then(|record| record.get("tokenAccount"))
                    .or_else(|| token_record.and_then(|record| record.get("account"))),
            )
        })
        .or_else(|| {
            token_record?
                .get("profile")?
                .get("organization")?
                .get("uuid")?
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
}

/// One outbound request: method, absolute URL, the five headers in legacy's
/// literal order (`:92-98`), and the body text when there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TriggerRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    /// `None` for a GET (axios sent no body and no `Content-Length`);
    /// `Some("{}")` for `run`, which sent `{}` with `content-length: 2`.
    pub body: Option<String>,
}

/// `RemoteTriggerTool.ts:91-133` — the schema check, the switch, the URL join
/// and the header block.
///
/// Ordering is legacy's, in two distinct stages that must not be collapsed:
/// zod validates the *shape* (`action` member, `trigger_id` type + pattern,
/// `body` type) before `call()` runs at all, so a malformed input beats every
/// auth error. Only then does `call()` check the token, then the org, then the
/// per-action requirements — so a schema-valid `{"action":"run"}` with no
/// `trigger_id` on an unauthenticated process reports the **auth** error,
/// because `run requires trigger_id` is a `call()`-time throw.
///
/// The body is serialised with `serde_json` (compact), matching axios'
/// `JSON.stringify(data)`; see the module doc for the key-order caveat.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_request(context: &CallContext, input: &Value) -> Result<TriggerRequest> {
    let (action, trigger_id, body) = parse_input(input)?;
    let access_token = context
        .access_token
        .as_deref()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| anyhow::anyhow!("{NOT_AUTHENTICATED_ERROR}"))?;
    let organization_uuid = context
        .organization_uuid
        .as_deref()
        .filter(|uuid| !uuid.is_empty())
        .ok_or_else(|| anyhow::anyhow!("{NO_ORGANIZATION_ERROR}"))?;

    let base = format!("{}{TRIGGERS_PATH}", context.base_api_url);
    let (method, url, body_text) = match action {
        Action::List => ("GET", base, None),
        Action::Get => match trigger_id {
            Some(id) => ("GET", format!("{base}/{id}"), None),
            None => bail!("{GET_REQUIRES_TRIGGER_ID}"),
        },
        Action::Create => match body {
            Some(body) => ("POST", base, Some(serde_json::to_string(body)?)),
            None => bail!("{CREATE_REQUIRES_BODY}"),
        },
        Action::Update => match (&trigger_id, body) {
            (Some(id), Some(body)) => (
                "POST",
                format!("{base}/{id}"),
                Some(serde_json::to_string(body)?),
            ),
            (None, _) => bail!("{UPDATE_REQUIRES_TRIGGER_ID}"),
            (Some(_), None) => bail!("{UPDATE_REQUIRES_BODY}"),
        },
        Action::Run => match trigger_id {
            Some(id) => ("POST", format!("{base}/{id}/run"), Some(String::from("{}"))),
            None => bail!("{RUN_REQUIRES_TRIGGER_ID}"),
        },
    };

    let headers = vec![
        ("Authorization", format!("Bearer {access_token}")),
        ("Content-Type", "application/json".to_string()),
        ("anthropic-version", "2023-06-01".to_string()),
        ("anthropic-beta", TRIGGERS_BETA.to_string()),
        ("x-organization-uuid", organization_uuid.to_string()),
    ];
    Ok(TriggerRequest {
        method,
        url,
        headers,
        body: body_text,
    })
}

// ---------------------------------------------------------------------------
// Transport seam
// ---------------------------------------------------------------------------

/// The status + raw body of a response. `validateStatus: () => true`
/// (`:142`) means *every* status is a value, never an axios error, so a 4xx/5xx
/// is reported here rather than as an `Err`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TriggerResponse {
    pub status: u16,
    pub body: String,
}

/// The single network side effect of this tool.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait TriggerTransport: Send + Sync {
    fn send(&self, request: &TriggerRequest) -> Result<TriggerResponse>;
}

/// The production transport: `reqwest::blocking`, 20s timeout
/// (`RemoteTriggerTool.ts:140`), redirects followed (axios' default), and no
/// status validation (`:142`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct HttpTransport {
    client: reqwest::blocking::Client,
}

impl HttpTransport {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(timeout: Duration) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(Self { client })
    }
}

impl TriggerTransport for HttpTransport {
    fn send(&self, request: &TriggerRequest) -> Result<TriggerResponse> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let mut call = self
            .client
            .request(method, &request.url)
            .header(reqwest::header::ACCEPT, AXIOS_DEFAULT_ACCEPT);
        for (name, value) in &request.headers {
            call = call.header(*name, value);
        }
        if let Some(body) = &request.body {
            call = call.body(body.clone());
        }
        // `validateStatus: () => true` (`:142`) — no status is an error here, so
        // `error_for_status` must not be called and a 4xx/5xx body is returned
        // verbatim.
        let response = call.send().map_err(|e| anyhow::anyhow!("{e}"))?;
        let status = response.status().as_u16();
        let body = response.text().map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(TriggerResponse { status, body })
    }
}

// ---------------------------------------------------------------------------
// Response handling
// ---------------------------------------------------------------------------

/// The `json` field of legacy's output object:
/// `jsonStringify(res.data)` (`RemoteTriggerTool.ts:148`). What `res.data` is
/// comes from axios' default `transformResponse`, measured for six response
/// shapes by `.tmp-vim-probe/rt-axios-data-probe.ts`:
///
/// | body | content-type | `res.data` | `json` |
/// |---|---|---|---|
/// | `{"b":1,"a":"x"}` | json | object | `{"b":1,"a":"x"}` |
/// | `` (204) | — | `""` | `""` |
/// | `plain hello` | text | string | `"plain hello"` |
/// | `{"z":9,"y":8}` | **text** | object | `{"z":9,"y":8}` |
/// | `{"unclosed":` | json | string | `"{\"unclosed\":"` |
/// | `[{"id":1},{"id":2}]` | json | array | `[{"id":1},{"id":2}]` |
///
/// i.e. content-type is irrelevant: a *non-empty* body that parses as JSON is
/// re-serialised compactly (key order and number literals preserved via
/// [`Json`]); anything else — including the empty body — is the string itself,
/// which `JSON.stringify` then quotes.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn json_field(body: &str) -> String {
    if body.is_empty() {
        // JSON.stringify("") === `""`.
        return String::from("\"\"");
    }
    match Json::parse(body) {
        Ok(mut parsed) => {
            rewrite_numbers(&mut parsed);
            parsed.to_string_indent(0)
        }
        Err(_) => Value::String(body.to_owned()).to_string(),
    }
}

/// Replace every JSON number literal with the text `JSON.stringify` would write
/// for it. [`Json`] keeps the source literal verbatim (`1.0` stays `1.0`)
/// because notebook round-tripping needs that; `JSON.parse` + `JSON.stringify`
/// does not, so this module normalises before rendering.
///
/// The rules are ECMA-262 §22.1.1.2.1's, i.e. decimal point placed by the
/// exponent rather than Rust's `{}`: `1.0` → `1`, `1.5e20` →
/// `150000000000000000000`, `1e21` → `1e+21`, `1e-6` → `0.000001`, `1e-7` →
/// `1e-7`. Precedent for the same reading: `crate::ide::js_number_string`,
/// which stops short of the exponent forms this adds.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn rewrite_numbers(value: &mut Json) {
    match value {
        Json::Array(items) => {
            for item in items {
                rewrite_numbers(item);
            }
        }
        Json::Object(entries) => {
            for (_, item) in entries {
                rewrite_numbers(item);
            }
        }
        Json::Number(raw) => {
            if let Ok(parsed) = raw.parse::<f64>() {
                *raw = json_number_literal(parsed);
            }
        }
        _ => {}
    }
}

/// ECMA-262 §22.1.1.2.1 `Number::toString` for the finite values JSON can carry.
///
/// Written against the spec's digit-string algorithm, not against Rust's `{}`:
/// `{}` gives `150000000000000000000` for `1.5e20` only by luck, prints `1e21`
/// as `1000000000000000000000`, and never emits the `e+21` form JS requires.
/// Precedent for the same reading is `crate::ide::js_number_string`, which
/// stops short of the exponential branches this adds.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn json_number_literal(value: f64) -> String {
    if value == 0.0 {
        // Covers `-0`, which JS prints as `0`.
        return String::from("0");
    }
    if !value.is_finite() {
        // Not reachable from JSON; keep Rust's rendering rather than invent one.
        return format!("{value}");
    }
    let negative = value < 0.0;
    // Rust's `{:e}` is normalised to one non-zero digit before the point, so the
    // decimal exponent is exactly `mantissa_exponent + 1` — the spec's `n`.
    let scientific = format!("{:e}", value.abs());
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return format!("{value}");
    };
    let Ok(exponent) = exponent.parse::<i64>() else {
        return format!("{value}");
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let place = exponent + 1;

    let rendered = if (1..=21).contains(&place) {
        let count = digits.len();
        if place as usize >= count {
            format!("{}{}", digits, "0".repeat(place as usize - count))
        } else {
            format!(
                "{}.{}",
                &digits[..place as usize],
                &digits[place as usize..]
            )
        }
    } else if (-5..=0).contains(&place) {
        format!("0.{}{}", "0".repeat(-place as usize), digits)
    } else {
        let exponent_value = place - 1;
        let sign = if exponent_value < 0 { '-' } else { '+' };
        let mantissa_text = match digits.split_at(1) {
            (first, "") => first.to_owned(),
            (first, rest) => format!("{first}.{rest}"),
        };
        format!("{mantissa_text}e{sign}{}", exponent_value.abs())
    };
    if negative {
        format!("-{rendered}")
    } else {
        rendered
    }
}

/// `mapToolResultToToolResultBlockParam` (`:152-158`) — the exact
/// `tool_result.content` text.
pub fn tool_result_content(response: &TriggerResponse) -> String {
    format!("HTTP {}\n{}", response.status, json_field(&response.body))
}

/// The whole call: gate-free here (`is_enabled` decides advertisement), build →
/// send → format. Returns the tool content, or the error text legacy threw.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn try_execute(
    transport: &dyn TriggerTransport,
    context: &CallContext,
    input: &Value,
) -> Result<String> {
    let request = build_request(context, input)?;
    let response = transport.send(&request)?;
    Ok(tool_result_content(&response))
}

/// Convenience for the dispatcher arm: the no-context (unauthenticated) path
/// still has to produce legacy's error rather than an empty success.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn try_execute_production(input: &Value) -> Result<String> {
    let context = CallContext::production();
    let transport = HttpTransport::new(REQUEST_TIMEOUT)?;
    try_execute(&transport, &context, input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    fn context(port: u16) -> CallContext {
        CallContext {
            base_api_url: format!("http://127.0.0.1:{port}"),
            access_token: Some("tok".to_owned()),
            organization_uuid: Some("org-uuid-1".to_owned()),
        }
    }

    fn expected_headers(token: &str, org: &str) -> Vec<(&'static str, String)> {
        vec![
            ("Authorization", format!("Bearer {token}")),
            ("Content-Type", "application/json".to_string()),
            ("anthropic-version", "2023-06-01".to_string()),
            ("anthropic-beta", TRIGGERS_BETA.to_string()),
            ("x-organization-uuid", org.to_string()),
        ]
    }

    /// Serve one recorded request on an ephemeral port. The response is what the
    /// test needs asserted; the raw request bytes come back on the channel.
    /// The status line and body are separate so `Content-Length` is always the
    /// real byte count — a short one makes reqwest report a decode error rather
    /// than surface the body.
    fn serve_once(status_line: &'static str, body: &'static str) -> (u16, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let Some(head_end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8_lossy(&request[..head_end + 4]).into_owned();
                let length: usize = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            value.trim().parse().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while request.len() < head_end + 4 + length {
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                let _ = sender.send(String::from_utf8_lossy(&request).into_owned());
                let response = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                break;
            }
        });
        (port, receiver)
    }

    // --- request bytes against a loopback fixture --------------------------

    #[test]
    fn list_is_a_get_with_the_five_legacy_headers_and_no_body() {
        let (port, requests) = serve_once("HTTP/1.1 200 OK", "{\"ok\":true}\n");
        let out = try_execute(
            &HttpTransport::new(REQUEST_TIMEOUT).unwrap(),
            &context(port),
            &json!({"action": "list"}),
        )
        .unwrap();
        assert_eq!(out, "HTTP 200\n{\"ok\":true}");
        let request = requests.recv().unwrap();
        assert!(
            request.starts_with("GET /v1/code/triggers HTTP/1.1\r\n"),
            "{request}"
        );
        for header in expected_headers("tok", "org-uuid-1") {
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains(&format!("{}: {}\r\n", header.0, header.1).to_ascii_lowercase()),
                "missing {:?} in:\n{request}",
                header.0
            );
        }
        // No payload: axios sent neither a body nor a content-length for a GET.
        assert!(
            !request.to_ascii_lowercase().contains("content-length"),
            "unexpected content-length in:\n{request}"
        );
        assert!(!request.ends_with("{}\r\n"), "{request}");
    }

    #[test]
    fn get_appends_the_trigger_id_to_the_path() {
        let (port, requests) = serve_once("HTTP/1.1 200 OK", "{}");
        try_execute(
            &HttpTransport::new(REQUEST_TIMEOUT).unwrap(),
            &context(port),
            &json!({"action": "get", "trigger_id": "abc-1_X"}),
        )
        .unwrap();
        assert!(
            requests
                .recv()
                .unwrap()
                .starts_with("GET /v1/code/triggers/abc-1_X HTTP/1.1\r\n")
        );
    }

    #[test]
    fn create_update_and_run_post_the_recorded_bodies() {
        // Byte-for-byte against .tmp-vim-probe/rt-request-oracle.ts, whose
        // axios run produced content-length 34 / 16 / 2 for these three.
        let built = build_request(
            &CallContext {
                base_api_url: "http://h".to_owned(),
                access_token: Some("tok".to_owned()),
                organization_uuid: Some("org".to_owned()),
            },
            &json!({"action": "create", "body": {"cron": "0 9 * * *", "prompt": "hi"}}),
        )
        .unwrap();
        assert_eq!(built.method, "POST");
        assert_eq!(built.url, "http://h/v1/code/triggers");
        assert_eq!(
            built.body.as_deref(),
            Some(r#"{"cron":"0 9 * * *","prompt":"hi"}"#)
        );
        assert_eq!(built.body.as_ref().unwrap().len(), 34);
        assert_eq!(built.headers, expected_headers("tok", "org"));

        let updated = build_request(
            &CallContext {
                base_api_url: "http://h".to_owned(),
                access_token: Some("tok".to_owned()),
                organization_uuid: Some("org".to_owned()),
            },
            &json!({"action": "update", "trigger_id": "t2", "body": {"enabled": true}}),
        )
        .unwrap();
        assert_eq!(updated.url, "http://h/v1/code/triggers/t2");
        assert_eq!(updated.body.as_deref(), Some(r#"{"enabled":true}"#));

        let run = build_request(
            &CallContext {
                base_api_url: "http://h".to_owned(),
                access_token: Some("tok".to_owned()),
                organization_uuid: Some("org".to_owned()),
            },
            &json!({"action": "run", "trigger_id": "t2"}),
        )
        .unwrap();
        assert_eq!(run.url, "http://h/v1/code/triggers/t2/run");
        assert_eq!(run.body.as_deref(), Some("{}"));
    }

    #[test]
    fn run_against_the_fixture_posts_a_content_length_of_two() {
        let (port, requests) = serve_once("HTTP/1.1 202 Accepted", "0");
        let out = try_execute(
            &HttpTransport::new(REQUEST_TIMEOUT).unwrap(),
            &context(port),
            &json!({"action": "run", "trigger_id": "t2"}),
        )
        .unwrap();
        let request = requests.recv().unwrap();
        assert!(request.starts_with("POST /v1/code/triggers/t2/run HTTP/1.1\r\n"));
        // The oracle recorded `content-length: 2` for the `{}` payload.
        assert!(
            request
                .to_ascii_lowercase()
                .contains("content-length: 2\r\n"),
            "{request}"
        );
        assert_eq!(out, "HTTP 202\n0");
    }

    // --- the rejection path ------------------------------------------------

    #[test]
    fn a_rejected_trigger_is_a_success_result_with_the_rejection_bytes() {
        // `validateStatus: () => true` (`:142`): the endpoint saying no is
        // still a value. A 403 must never surface as an error result.
        let (port, _requests) = serve_once(
            "HTTP/1.1 403 Forbidden",
            "{\"error\":\"remote sessions are not allowed for this org.\"}",
        );
        let out = try_execute(
            &HttpTransport::new(REQUEST_TIMEOUT).unwrap(),
            &context(port),
            &json!({"action": "list"}),
        )
        .unwrap();
        assert_eq!(
            out,
            "HTTP 403\n{\"error\":\"remote sessions are not allowed for this org.\"}"
        );
    }

    #[test]
    fn auth_and_argument_errors_are_verbatim_and_ordered() {
        let input = json!({"action": "run", "trigger_id": "t2"});
        // No token: the auth throw wins over everything downstream.
        let error = build_request(
            &CallContext {
                base_api_url: "http://h".to_owned(),
                access_token: None,
                organization_uuid: Some("org".to_owned()),
            },
            &input,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), NOT_AUTHENTICATED_ERROR);
        // Token but no org.
        let error = build_request(
            &CallContext {
                base_api_url: "http://h".to_owned(),
                access_token: Some("tok".to_owned()),
                organization_uuid: Some(String::new()),
            },
            &input,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), NO_ORGANIZATION_ERROR);
        // Schema validation happens in zod, before `call()` runs, so a malformed
        // input beats the auth throw even on an unauthenticated process. The
        // per-action "requires trigger_id" throws are the opposite: they are
        // `call()`-time, so auth wins over them.
        let unauthed = CallContext {
            base_api_url: "http://h".to_owned(),
            access_token: None,
            organization_uuid: None,
        };
        let error = build_request(&unauthed, &json!({"action": "nope"})).unwrap_err();
        assert_eq!(error.to_string(), Action::invalid_option_message());
        let error =
            build_request(&unauthed, &json!({"action": "get", "trigger_id": 5})).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid input: expected string, received number"
        );
        let error = build_request(&unauthed, &json!({"action": "run"})).unwrap_err();
        assert_eq!(error.to_string(), NOT_AUTHENTICATED_ERROR);
        // Authenticated, then the per-action throws.
        let authed = CallContext {
            base_api_url: "http://h".to_owned(),
            access_token: Some("tok".to_owned()),
            organization_uuid: Some("org".to_owned()),
        };
        for (input, message) in [
            (json!({"action": "get"}), GET_REQUIRES_TRIGGER_ID),
            (json!({"action": "create"}), CREATE_REQUIRES_BODY),
            (
                json!({"action": "update", "body": {}}),
                UPDATE_REQUIRES_TRIGGER_ID,
            ),
            (
                json!({"action": "update", "trigger_id": "t"}),
                UPDATE_REQUIRES_BODY,
            ),
            (json!({"action": "run"}), RUN_REQUIRES_TRIGGER_ID),
        ] {
            let error = build_request(&authed, &input).unwrap_err();
            assert_eq!(error.to_string(), message, "{input}");
        }
    }

    #[test]
    fn value_validation_matches_the_zod_messages() {
        assert_eq!(
            Action::invalid_option_message(),
            "Invalid option: expected one of \"list\"|\"get\"|\"create\"|\"update\"|\"run\""
        );
        let authed = CallContext {
            base_api_url: "http://h".to_owned(),
            access_token: Some("tok".to_owned()),
            organization_uuid: Some("org".to_owned()),
        };
        // Bad enum member and a missing action share zod's message.
        for input in [json!({"action": "delete"}), json!({})] {
            let error = build_request(&authed, &input).unwrap_err();
            assert_eq!(error.to_string(), Action::invalid_option_message());
        }
        for id in ["bad id!", ""] {
            let error =
                build_request(&authed, &json!({"action": "get", "trigger_id": id})).unwrap_err();
            assert_eq!(error.to_string(), TRIGGER_ID_PATTERN_MESSAGE);
        }
        // A non-string trigger_id is a *type* failure, not the pattern message,
        // and JSON null is not the same as an absent key (zod's `.optional()`
        // accepts `undefined`, which JSON cannot express). Both recorded in
        // .tmp-vim-probe/rt-zod-type-oracle.ts.
        let error =
            build_request(&authed, &json!({"action": "get", "trigger_id": 123})).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid input: expected string, received number"
        );
        let error =
            build_request(&authed, &json!({"action": "get", "trigger_id": null})).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid input: expected string, received null"
        );
        // Absent is accepted and simply carries no id.
        assert_eq!(
            build_request(&authed, &json!({"action": "get"}))
                .unwrap_err()
                .to_string(),
            GET_REQUIRES_TRIGGER_ID
        );
        // Same split for `body`: null and an array are type failures; an empty
        // object key is legal to zod (the server decides).
        let error = build_request(&authed, &json!({"action": "create", "body": null})).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid input: expected record, received null"
        );
        let error =
            build_request(&authed, &json!({"action": "create", "body": [1, 2]})).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid input: expected record, received array"
        );
        assert!(build_request(&authed, &json!({"action": "create", "body": {"": 1}})).is_ok());
        // A non-string `action` reports the enum message, never a type one.
        for action in [Value::Null, json!(5), json!(["list"])] {
            let error = build_request(&authed, &json!({"action": action})).unwrap_err();
            assert_eq!(error.to_string(), Action::invalid_option_message());
        }
        // A non-object input at all.
        for input in [json!("not-an-object"), Value::Null, json!([1])] {
            let error = build_request(&authed, &input).unwrap_err();
            assert!(
                error
                    .to_string()
                    .starts_with("Invalid input: expected object, received "),
                "{input} -> {error}"
            );
        }
        let error = build_request(
            &authed,
            &json!({"action": "create", "body": "not-an-object"}),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid input: expected record, received string"
        );
        assert!(is_valid_trigger_id("abc-1_X"));
        assert!(!is_valid_trigger_id("a.b"));
    }

    #[test]
    fn a_transport_failure_is_an_error() {
        // Port 1 is never listening; axios threw and the result is an error.
        let error = try_execute(
            &HttpTransport::new(Duration::from_millis(200)).unwrap(),
            &context(1),
            &json!({"action": "list"}),
        )
        .unwrap_err();
        assert!(
            !error.to_string().starts_with("HTTP "),
            "transport failure leaked a result: {error}"
        );
    }

    // --- response handling -------------------------------------------------

    #[test]
    fn credential_resolvers_follow_legacy_lookup_order() {
        // Token: in-memory record first, then the file; an expired record is
        // skipped entirely rather than downgraded.
        let live = json!({"accessToken": "in-memory", "expiresAt": 2_000});
        let file = json!({"access_token": "from-file", "expires_at": 5_000});
        assert_eq!(
            resolve_access_token(Some(&live), Some(&file), 1_000).as_deref(),
            Some("in-memory")
        );
        assert_eq!(
            resolve_access_token(None, Some(&file), 1_000).as_deref(),
            Some("from-file")
        );
        // `expiresAt <= now` is expired (auth.rs:621-627), and expiry of the
        // preferred record does not resurrect the older one behind it — legacy
        // refreshes or returns nothing, it does not read a second store.
        let expired = json!({"accessToken": "stale", "expiresAt": 1_000});
        assert_eq!(
            resolve_access_token(Some(&expired), Some(&file), 1_000).as_deref(),
            Some("from-file")
        );
        assert_eq!(
            resolve_access_token(Some(&expired), None, 1_001),
            None,
            "boundary is inclusive: equal to now is expired"
        );
        assert_eq!(
            resolve_access_token(Some(&json!({"accessToken": "  "})), None, 1),
            None,
            "a blank token is no token"
        );
        assert_eq!(resolve_access_token(None, None, 1), None);

        // Org: config.oauthAccount, then tokenAccount, then the profile path.
        let config = json!({"oauthAccount": {"organizationUuid": "from-config"}});
        let token = json!({"tokenAccount": {"organizationUuid": "from-token"}});
        assert_eq!(
            resolve_organization_uuid(Some(&config), Some(&token)).as_deref(),
            Some("from-config")
        );
        assert_eq!(
            resolve_organization_uuid(None, Some(&token)).as_deref(),
            Some("from-token")
        );
        let profiled = json!({"profile": {"organization": {"uuid": "from-profile"}}});
        assert_eq!(
            resolve_organization_uuid(None, Some(&profiled)).as_deref(),
            Some("from-profile")
        );
        assert_eq!(resolve_organization_uuid(None, None), None);
        // An empty uuid is falsy in legacy (`if (orgUUID)`), so it falls through.
        let blank = json!({"oauthAccount": {"organizationUuid": ""}});
        assert_eq!(
            resolve_organization_uuid(Some(&blank), Some(&token)).as_deref(),
            Some("from-token")
        );
    }

    #[test]
    fn json_field_reproduces_axios_plus_json_stringify() {
        // Each row is (body, expected) from .tmp-vim-probe/rt-axios-data-probe.ts.
        for (body, expected) in [
            (r#"{"b":1,"a":"x"}"#, r#"{"b":1,"a":"x"}"#),
            ("", "\"\""),
            ("plain hello", "\"plain hello\""),
            (r#"{"z":9,"y":8}"#, r#"{"z":9,"y":8}"#),
            (r#"{"unclosed":"#, "\"{\\\"unclosed\\\":\""),
            (r#"[{"id":1},{"id":2}]"#, r#"[{"id":1},{"id":2}]"#),
        ] {
            assert_eq!(json_field(body), expected, "body {body:?}");
        }
        // A JSON number literal is re-rendered the way JSON.stringify would.
        assert_eq!(json_field(r#"{"n":1.0}"#), r#"{"n":1}"#);
        assert_eq!(json_field(r#"{"n":1.5}"#), r#"{"n":1.5}"#);
        assert_eq!(json_field("[1,2]"), "[1,2]");
    }

    #[test]
    fn json_number_literal_matches_recorded_json_stringify() {
        // (input literal, JSON.stringify(JSON.parse(input))) — 43 rows taken
        // verbatim from `bun run .tmp-vim-probe/rt-number-oracle.ts`. This is
        // the only part of the port that is an algorithm rather than a byte
        // read out of `src/`, so it is pinned against the real thing, including
        // both exponential boundaries and the `n = -6` case that stays
        // decimal-ish only for a single significant digit.
        for (literal, expected) in [
            ("0", "0"),
            ("-0", "0"),
            ("1", "1"),
            ("-1", "-1"),
            ("1.0", "1"),
            ("1.5", "1.5"),
            ("0.5", "0.5"),
            ("100", "100"),
            ("1e21", "1e+21"),
            ("1.5e21", "1.5e+21"),
            ("1e22", "1e+22"),
            ("1e-6", "0.000001"),
            ("1e-7", "1e-7"),
            ("1.5e-7", "1.5e-7"),
            ("123456789012345678901234", "1.2345678901234569e+23"),
            ("1.7976931348623157e308", "1.7976931348623157e+308"),
            ("5e-324", "5e-324"),
            ("2", "2"),
            ("1e1", "10"),
            ("1e15", "1000000000000000"),
            ("1e16", "10000000000000000"),
            ("1e17", "100000000000000000"),
            ("123456789012345678901", "123456789012345680000"),
            ("0.000001", "0.000001"),
            ("0.0000001", "1e-7"),
            ("3.14159265358979", "3.14159265358979"),
            ("1e-21", "1e-21"),
            ("9.007199254740993e15", "9007199254740992"),
            ("1e100", "1e+100"),
            ("1e-100", "1e-100"),
            ("-1e21", "-1e+21"),
            ("-1.5e-7", "-1.5e-7"),
            ("6E1", "60"),
            ("1.23e-5", "0.0000123"),
            ("0.1", "0.1"),
            ("0.2", "0.2"),
            ("1e-4", "0.0001"),
            ("12345678901234567890", "12345678901234567000"),
            ("1e20", "100000000000000000000"),
            ("1e-5", "0.00001"),
            ("1e-20", "1e-20"),
        ] {
            let parsed: f64 = literal.parse().unwrap();
            assert_eq!(
                json_number_literal(parsed),
                expected,
                "literal {literal:?} (f64 {parsed})"
            );
            // And through the response path, where it is a JSON member.
            assert_eq!(
                json_field(&format!("{{\"n\":{literal}}}")),
                format!("{{\"n\":{expected}}}")
            );
        }
    }

    #[test]
    fn definition_shape_matches_the_oracle() {
        let definition = definition();
        assert_eq!(definition.name, "RemoteTrigger");
        assert_eq!(definition.description, PROMPT);
        assert!(definition.defer_loading, "shouldDefer: true");
        let schema = definition.input_schema;
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["action"]));
        assert_eq!(
            schema["properties"]["action"]["enum"],
            json!(["list", "get", "create", "update", "run"])
        );
        assert_eq!(schema["properties"]["trigger_id"]["pattern"], "^[\\w-]+$");
        assert_eq!(
            schema["properties"]["trigger_id"]["description"],
            "Required for get, update, and run"
        );
        assert_eq!(
            schema["properties"]["body"]["description"],
            "JSON body for create and update"
        );
        assert_eq!(
            schema["properties"]["body"]["additionalProperties"],
            json!({})
        );
    }

    #[test]
    fn advertised_or_not_the_helper_answers_legacy() {
        // isEnabled() === false in this build (see the module doc), so the
        // definition must not be pushed into `definitions()`.
        assert!(!is_enabled());
        assert!(is_concurrency_safe());
        assert_eq!(MAX_RESULT_SIZE_CHARS, 100_000);
        assert_eq!(TRIGGERS_BETA, "ccr-triggers-2026-01-30");
        for action in ["list", "get"] {
            assert!(is_read_only(&json!({"action": action})), "{action}");
        }
        for action in ["create", "update", "run"] {
            assert!(!is_read_only(&json!({"action": action})), "{action}");
        }
        assert!(!is_read_only(&json!({})));
        assert_eq!(
            to_auto_classifier_input(&json!({"action": "run", "trigger_id": "abc-1_X"})),
            "RemoteTrigger run abc-1_X"
        );
        assert_eq!(
            to_auto_classifier_input(&json!({"action": "list"})),
            "RemoteTrigger list"
        );
        assert_eq!(
            render_tool_use_message(&json!({"action": "run", "trigger_id": "tr-1"})),
            "run tr-1"
        );
        assert_eq!(render_tool_use_message(&json!({})), "");
        let (required, optional) = input_fields(REMOTE_TRIGGER_TOOL_NAME).unwrap();
        assert_eq!(required, &["action"]);
        assert_eq!(optional, &["trigger_id", "body"]);
        assert_eq!(input_fields("Read"), None);
    }
}
