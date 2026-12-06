//! `--permission-prompt-tool`: routing a would-ask permission decision to a
//! connected MCP tool.
//!
//! This is the decision path of `src/cli/print.ts:4147-4330` plus the result
//! schema at `src/utils/permissions/PermissionPromptToolResultSchema.ts`.
//!
//! # What is ported here
//!
//! * **Prompt-tool selection** — [`select_permission_prompt_tool`] reproduces
//!   `getCanUseToolFn`'s three-way split (`print.ts:4267-4293`) together with
//!   the SDK-URL override (`print.ts:802-805`): an SDK socket always routes
//!   through `'stdio'`; an absent *or empty* name means policy only; anything
//!   else names an MCP tool.
//! * **Lazy resolution by name** — [`LazyMcpPromptTool`] is the port of the
//!   per-call closure at `print.ts:4294-4324`. MCP servers connect
//!   incrementally in print mode, so the tool list is read on the *first*
//!   permission prompt and the resolved name is cached for the rest of the
//!   session. [`resolve_permission_prompt_tool`] does the lookup with
//!   [`tool_matches_name`] (the port of `Tool.ts:348-353`, name or alias) and
//!   produces the two fatal error strings of `print.ts:4311-4322` verbatim.
//! * **The exact prompt payload** — [`PromptToolRequest`] is the object
//!   `permissionPromptTool.call({ tool_name, input, tool_use_id })` receives
//!   (`print.ts:4211-4216`).
//! * **Reply parsing** — [`parse_permission_prompt_reply`] is
//!   `safeParseJSON` (`src/utils/json.ts:45-55`) followed by the zod union
//!   (`PermissionPromptToolResultSchema.ts:44-77`), reusing
//!   [`crate::structured_io::parse_permission_prompt_result`] rather than
//!   declaring a second result type. `updatedPermissions` entries are
//!   validated against `PermissionUpdateSchema.ts:44-74` and the whole array
//!   degrades to absent on the first malformed entry, matching the
//!   `.catch(undefined)` at `:50-59`.
//! * **Result → decision mapping** — [`permission_prompt_reply_to_decision`]
//!   reproduces `permissionPromptToolResultToPermissionDecision`
//!   (`PermissionPromptToolResultSchema.ts:84-127`): allow carries
//!   `updatedInput` and permission updates, an empty `updatedInput` object
//!   falls back to the original input (`:107-111`), and deny carries the
//!   host's message plus `interrupt` (`:117-122`).
//! * **Abort handling** — the two deny-with-`'Permission prompt was
//!   aborted.'` returns (`print.ts:4192-4203`, `:4225-4235`) are preserved as
//!   [`CanUseToolAnswer::Aborted`], checked before and after the invocation.
//! * **Result-block validation** — [`reply_text_from_tool_data`] ports
//!   `print.ts:4240-4252`, including the exact user-visible error string.
//! * **Advertised-pool exclusion** — [`excludes_permission_prompt_tool`] is
//!   the filter at `print.ts:827-832` and `:1487-1491`.
//!
//! # The invocation seam
//!
//! A live MCP server is modelled by [`PermissionPromptInvoker`]:
//!
//! * [`PermissionPromptInvoker::name`] is legacy `tool.name` — the prompt
//!   tool's own name, which is what `decisionReason.permissionPromptToolName`
//!   records (`PermissionPromptToolResultSchema.ts:92`).
//! * [`PermissionPromptInvoker::call`] receives the [`PromptToolRequest`] and
//!   returns the tool result's `data` (`print.ts:4241`): for an MCP tool that
//!   is the MCP content-block array, whose first block must be
//!   `{ "type": "text", "text": "<json>" }`. An `Err` is legacy's rejected
//!   `call` promise and is surfaced as [`CanUseToolError::ToolCall`]. The
//!   implementation must not consult process globals; every decision the port
//!   makes is a function of the arguments, which is what makes
//!   [`can_use_tool_with_permission_prompt`] testable without a server.
//!
//! # Deliberate divergences (all visible to callers)
//!
//! * **Abort cannot interrupt a blocked call.** Legacy races the tool promise
//!   against `combinedSignal` (`print.ts:4188-4222`). This port is
//!   synchronous: `is_aborted` is consulted before and after `call`, so an
//!   invocation that blocks forever still blocks. The abort *outcome* (deny
//!   with the legacy message) is identical once the check runs.
//! * **`permissionPromptTool` decision reasons are carried, not typed.** The
//!   Rust [`crate::permissions::DecisionReason`] has no
//!   `permissionPromptTool` variant (and this lane may not edit
//!   `permissions.rs`), so [`CanUseToolAnswer`] carries `prompt_tool` (the
//!   legacy `permissionPromptToolName`) itself. For a prompt-tool denial the
//!   model-facing text is [`CanUseToolAnswer::message`], **not**
//!   `PermissionDecision::message`, which would render the generic
//!   `Permission to use … has been denied.` sentence.
//! * **Applying permission updates stays caller-side.** Legacy mutates
//!   `toolPermissionContext` and calls `persistPermissionUpdates`
//!   (`PermissionPromptToolResultSchema.ts:96-106`). [`CanUseToolAnswer::Allow`]
//!   returns the raw updates; the orchestrator applies/persists them.
//! * **`decisionClassification` / `toolUseID`** are parsed and returned as
//!   metadata (`PermissionPromptToolResultSchema.ts:60-61`, `:70-71`). A
//!   malformed classification degrades to `None` (legacy `.catch(undefined)`);
//!   a non-string `toolUseID` rejects, as the zod schema does.
//! * **Key order** in [`PromptToolRequest::to_value`] is serde_json's map
//!   order, not legacy's insertion order; JSON object order is not semantic.
//! * **The `'stdio'` path** reuses [`crate::structured_io`] directly
//!   ([`can_use_tool_via_structured_io`] over [`CanUseToolRoundTrip`]); the
//!   legacy hook-vs-SDK race inside `createCanUseTool`
//!   (`src/cli/structuredIO.ts:561-657`) stays caller-side, exactly as
//!   `structured_io`'s header already documents. Round 144 supplied the
//!   turn-loop caller: `tool_loop::dispatch_call_via_sdk_permission` builds the
//!   payload and honours the host's allow/deny under `--sdk-url`.

use crate::permissions::{PermissionDecision, PermissionOutcome};
use crate::structured_io::{
    CanUseToolRequest, CanUseToolRoundTrip, PermissionPromptResult, RequestFailure,
};
use serde_json::{Map, Value};

/// `print.ts:4196` / `:4228`.
pub const ABORTED_MESSAGE: &str = "Permission prompt was aborted.";

/// `print.ts:4250`.
pub const INVALID_RESULT_MESSAGE: &str = "Permission prompt tool returned an invalid result. Expected a single text block param with type=\"text\" and a string text value.";

/// A permission reply is a small control payload, never a document. Reject a
/// pathological tool response before it can be parsed into an unbounded value;
/// the caller treats this like every other invalid reply and denies safely.
pub const MAX_PERMISSION_PROMPT_REPLY_BYTES: usize = 256 * 1024;

/// The sentinel that selects the SDK stdio round-trip (`print.ts:4273`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const STDIO_TOOL_NAME: &str = "stdio";

// ---------------------------------------------------------------------------
// Tool name matching (`src/Tool.ts:348-353`)
// ---------------------------------------------------------------------------

/// Port of `toolMatchesName` (`src/Tool.ts:348-353`): a tool answers to its
/// primary name or any alias it advertises. Legacy's `aliases?.includes(name)`
/// is exactly a membership test, so an empty slice never matches.
pub fn tool_matches_name(name: &str, aliases: &[String], target: &str) -> bool {
    name == target || aliases.iter().any(|alias| alias == target)
}

// ---------------------------------------------------------------------------
// Selection (`print.ts:802-805`, `:4267-4293`)
// ---------------------------------------------------------------------------

/// Which prompting strategy `--permission-prompt-tool` selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum PermissionPromptStrategy<'a> {
    /// `permissionPromptToolName === 'stdio'`: delegate to the SDK host
    /// through [`crate::structured_io`] (`print.ts:4273-4275`).
    Stdio,
    /// No flag (or the empty string, which is falsy in JS): run the policy
    /// check only (`print.ts:4276-4293`).
    PolicyOnly,
    /// A connected MCP tool, resolved lazily on the first prompt
    /// (`print.ts:4294-4324`).
    Mcp(&'a str),
}

/// `print.ts:802-805` then `:4273-4293`.
///
/// `sdk_url` is `options.sdkUrl`: when set, legacy forces `'stdio'` before the
/// three-way split. An empty string is treated as absent because legacy's
/// second test is `if (!permissionPromptToolName)`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn select_permission_prompt_tool<'a>(
    sdk_url: bool,
    permission_prompt_tool_name: Option<&'a str>,
) -> PermissionPromptStrategy<'a> {
    if sdk_url {
        return PermissionPromptStrategy::Stdio;
    }
    match permission_prompt_tool_name {
        None | Some("") => PermissionPromptStrategy::PolicyOnly,
        Some(STDIO_TOOL_NAME) => PermissionPromptStrategy::Stdio,
        Some(name) => PermissionPromptStrategy::Mcp(name),
    }
}

// ---------------------------------------------------------------------------
// MCP tool descriptors and lazy resolution (`print.ts:4294-4324`)
// ---------------------------------------------------------------------------

/// One entry of `getMcpTools()` (`print.ts:4307`) as the selection needs it.
///
/// `is_mcp_tool` models `inputJSONSchema !== undefined` (`print.ts:4317`): MCP
/// tools always carry one, built-in tools never do. The schema's *content* is
/// irrelevant here — legacy tests truthiness, and `{}` is truthy.
#[derive(Clone, Debug, PartialEq)]
pub struct PromptToolDescriptor {
    pub name: String,
    pub aliases: Vec<String>,
    pub is_mcp_tool: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl PromptToolDescriptor {
    /// A connected MCP tool (the normal case).
    pub fn mcp(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            aliases: Vec::new(),
            is_mcp_tool: true,
        }
    }

    /// A built-in tool: reachable by [`tool_matches_name`], but the second
    /// validation at `print.ts:4317-4322` refuses it.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn builtin(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            aliases: Vec::new(),
            is_mcp_tool: false,
        }
    }

    pub fn with_aliases<I, S>(mut self, aliases: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.aliases = aliases.into_iter().map(Into::into).collect();
        self
    }
}

/// Why resolving `--permission-prompt-tool` failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanUseToolError {
    /// `print.ts:4311-4316`: the named tool is not among the connected MCP
    /// tools. Legacy writes this to stderr and calls `gracefulShutdownSync(1)`.
    ToolNotFound(String),
    /// `print.ts:4317-4322`: the name matched a tool, but not an MCP tool.
    /// Also fatal at startup.
    NotMcpTool(String),
    /// `print.ts:4249-4251`: the tool result was not one text block.
    InvalidToolResult,
    /// `permissionToolOutputSchema().parse` rejected the reply
    /// (`print.ts:4254-4256`). Legacy throws a ZodError; this text is ours.
    InvalidReply(String),
    /// The prompt tool's own `call` rejected (`print.ts:4211-4222`).
    ToolCall(String),
    /// The `'stdio'` round-trip failed (`structured_io::request_can_use_tool`).
    Stdio(RequestFailure),
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl CanUseToolError {
    /// The user-visible text. For the two fatal resolution errors this is
    /// byte-identical to the legacy template; [`Self::stderr_line`] adds the
    /// trailing newline legacy writes.
    pub fn message(&self) -> String {
        self.to_string()
    }

    /// `process.stderr.write(\`${error}\n\`)` (`print.ts:4313`, `:4319`).
    /// `None` for errors legacy never writes itself.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn stderr_line(&self) -> Option<String> {
        match self {
            Self::ToolNotFound(message) | Self::NotMcpTool(message) => Some(format!("{message}\n")),
            _ => None,
        }
    }

    /// `gracefulShutdownSync(1)` follows the stderr write at
    /// `print.ts:4314`/`:4320`; the orchestrator owns that call.
    pub fn requires_process_shutdown(&self) -> bool {
        matches!(self, Self::ToolNotFound(_) | Self::NotMcpTool(_))
    }
}

impl std::fmt::Display for CanUseToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ToolNotFound(message) | Self::NotMcpTool(message) => f.write_str(message),
            Self::InvalidToolResult => f.write_str(INVALID_RESULT_MESSAGE),
            Self::InvalidReply(detail) => {
                write!(
                    f,
                    "permission prompt tool returned an invalid reply: {detail}"
                )
            }
            Self::ToolCall(detail) => f.write_str(detail),
            Self::Stdio(failure) => write!(f, "permission prompt request failed: {failure:?}"),
        }
    }
}

impl std::error::Error for CanUseToolError {}

/// `mcpTools.find(t => toolMatchesName(t, name))` (`print.ts:4308-4310`), then
/// the two validations at `:4311-4322`.
///
/// The "Available MCP tools" list is every connected tool's primary name
/// joined with `", "`, and the literal `none` when the list is empty — legacy's
/// `join(', ') || 'none'`.
pub fn resolve_permission_prompt_tool<'a>(
    requested: &str,
    mcp_tools: &'a [PromptToolDescriptor],
) -> Result<&'a PromptToolDescriptor, CanUseToolError> {
    let Some(tool) = mcp_tools
        .iter()
        .find(|tool| tool_matches_name(&tool.name, &tool.aliases, requested))
    else {
        let available = if mcp_tools.is_empty() {
            "none".to_string()
        } else {
            mcp_tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        return Err(CanUseToolError::ToolNotFound(format!(
            "Error: MCP tool {requested} (passed via --permission-prompt-tool) not found. Available MCP tools: {available}"
        )));
    };
    if !tool.is_mcp_tool {
        return Err(CanUseToolError::NotMcpTool(format!(
            "Error: tool {requested} (passed via --permission-prompt-tool) must be an MCP tool"
        )));
    }
    Ok(tool)
}

/// The first-call resolution closure at `print.ts:4297-4324`.
///
/// Legacy caches the constructed `CanUseToolFn` (`resolved`); caching the
/// resolved *name* carries the same semantics: `get_mcp_tools` is consulted
/// exactly once, on the first permission prompt, and a later prompt never
/// re-reads the (still-growing) connect list.
///
/// A failed first resolution returns `Err` and leaves the cache empty, exactly
/// as legacy leaves `resolved` null — but legacy then shuts the process down,
/// so the retry is unreachable in practice.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct LazyMcpPromptTool {
    requested: String,
    resolved: Option<String>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl LazyMcpPromptTool {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(requested: impl Into<String>) -> Self {
        Self {
            requested: requested.into(),
            resolved: None,
        }
    }

    pub fn requested(&self) -> &str {
        &self.requested
    }

    /// `Some` once the first prompt has resolved the tool.
    pub fn resolved_name(&self) -> Option<&str> {
        self.resolved.as_deref()
    }

    /// Resolve on first call; return the cached name afterwards.
    pub fn resolve_first_call(
        &mut self,
        get_mcp_tools: &mut dyn FnMut() -> Vec<PromptToolDescriptor>,
    ) -> Result<String, CanUseToolError> {
        if let Some(name) = &self.resolved {
            return Ok(name.clone());
        }
        let tools = get_mcp_tools();
        let name = resolve_permission_prompt_tool(&self.requested, &tools)?
            .name
            .clone();
        self.resolved = Some(name.clone());
        Ok(name)
    }
}

// ---------------------------------------------------------------------------
// Advertised-pool exclusion (`print.ts:827-832`, `:1487-1491`)
// ---------------------------------------------------------------------------

/// Whether a tool must be removed from the advertised pool because it is the
/// permission-prompt tool. Legacy only filters when the option is truthy, so
/// `None`/`""` exclude nothing.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn excludes_permission_prompt_tool(
    name: &str,
    aliases: &[String],
    permission_prompt_tool_name: Option<&str>,
) -> bool {
    match permission_prompt_tool_name {
        Some(requested) if !requested.is_empty() => tool_matches_name(name, aliases, requested),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// The invocation seam
// ---------------------------------------------------------------------------

/// The resolved MCP permission-prompt tool.
///
/// Implementors stand in for a connected MCP server. See the module header for
/// the contract; the short version is: [`Self::call`] gets the exact
/// `{tool_name, input, tool_use_id}` object legacy builds at `print.ts:4211-4216`
/// and returns the tool result's `data` (`print.ts:4241`), i.e. the MCP
/// content-block array.
pub trait PermissionPromptInvoker {
    /// The prompt tool's primary name (`tool.name`).
    fn name(&self) -> &str;

    /// `tool.call(request, …)`. `Err` is legacy's rejected promise and is
    /// surfaced verbatim as [`CanUseToolError::ToolCall`].
    fn call(&mut self, request: &PromptToolRequest) -> Result<Value, String>;
}

/// The payload object at `print.ts:4211-4216`.
#[derive(Clone, Debug, PartialEq)]
pub struct PromptToolRequest {
    /// The tool *being checked* (`tool.name`), not the prompt tool.
    pub tool_name: String,
    pub input: Value,
    /// `toolUseId`; `None` is legacy's `undefined`, which `JSON.stringify`
    /// drops from the wire object.
    pub tool_use_id: Option<String>,
}

impl PromptToolRequest {
    pub fn new(tool_name: impl Into<String>, input: Value, tool_use_id: Option<&str>) -> Self {
        Self {
            tool_name: tool_name.into(),
            input,
            tool_use_id: tool_use_id.map(str::to_string),
        }
    }

    /// Serialize to the object legacy passes to `call`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert(
            "tool_name".to_string(),
            Value::String(self.tool_name.clone()),
        );
        map.insert("input".to_string(), self.input.clone());
        if let Some(tool_use_id) = &self.tool_use_id {
            map.insert(
                "tool_use_id".to_string(),
                Value::String(tool_use_id.clone()),
            );
        }
        Value::Object(map)
    }
}

// ---------------------------------------------------------------------------
// Reply parsing (`src/utils/json.ts:45-55`,
// `PermissionPromptToolResultSchema.ts:34-77`)
// ---------------------------------------------------------------------------

/// `decisionClassification` (`PermissionPromptToolResultSchema.ts:37-42`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionClassification {
    UserTemporary,
    UserPermanent,
    UserReject,
}

impl DecisionClassification {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "user_temporary" => Some(Self::UserTemporary),
            "user_permanent" => Some(Self::UserPermanent),
            "user_reject" => Some(Self::UserReject),
            _ => None,
        }
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserTemporary => "user_temporary",
            Self::UserPermanent => "user_permanent",
            Self::UserReject => "user_reject",
        }
    }
}

/// A validated reply: the shared [`PermissionPromptResult`] plus the two
/// optional metadata fields legacy spreads onto the decision
/// (`PermissionPromptToolResultSchema.ts:60-61`, `:70-71`).
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionPromptReply {
    pub result: PermissionPromptResult,
    pub tool_use_id: Option<String>,
    pub decision_classification: Option<DecisionClassification>,
}

impl PermissionPromptReply {
    /// The `'stdio'` path's reply, which does not carry the host-only extras.
    pub fn from_result(result: PermissionPromptResult) -> Self {
        Self {
            result,
            tool_use_id: None,
            decision_classification: None,
        }
    }
}

/// `safeParseJSON` (`src/utils/json.ts:45-55`): falsy input is `null`, a parse
/// failure is `null`, and a BOM is stripped first. `None` is that `null`.
fn safe_parse_json(text: &str) -> Option<Value> {
    if text.is_empty() {
        return None;
    }
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str(stripped).ok()
}

/// One `PermissionUpdate` (`PermissionUpdateSchema.ts:44-74`).
///
/// Validation only — the caller applies updates. Entries are validated because
/// the zod array schema at `PermissionPromptToolResultSchema.ts:50-59` is
/// wrapped in `.catch(undefined)`: one malformed entry drops the *whole* array
/// rather than rejecting the allow.
pub(crate) fn permission_update_is_valid(update: &Value) -> bool {
    const DESTINATIONS: [&str; 5] = [
        "userSettings",
        "projectSettings",
        "localSettings",
        "session",
        "cliArg",
    ];
    const MODES: [&str; 5] = [
        "acceptEdits",
        "bypassPermissions",
        "default",
        "dontAsk",
        "plan",
    ];
    fn in_list(list: &[&str], value: Option<&Value>) -> bool {
        value
            .and_then(Value::as_str)
            .is_some_and(|text| list.contains(&text))
    }
    fn rules_valid(rules: Option<&Value>) -> bool {
        let Some(rules) = rules.and_then(Value::as_array) else {
            return false;
        };
        rules.iter().all(|rule| {
            rule.get("toolName").and_then(Value::as_str).is_some()
                && match rule.get("ruleContent") {
                    None | Some(Value::Null) => true,
                    Some(Value::String(_)) => true,
                    Some(_) => false,
                }
        })
    }

    let Some(kind) = update.get("type").and_then(Value::as_str) else {
        return false;
    };
    match kind {
        "addRules" | "replaceRules" | "removeRules" => {
            rules_valid(update.get("rules"))
                && in_list(&["allow", "deny", "ask"], update.get("behavior"))
                && in_list(&DESTINATIONS, update.get("destination"))
        }
        "setMode" => {
            in_list(&MODES, update.get("mode")) && in_list(&DESTINATIONS, update.get("destination"))
        }
        "addDirectories" | "removeDirectories" => {
            update
                .get("directories")
                .and_then(Value::as_array)
                .is_some_and(|dirs| dirs.iter().all(Value::is_string))
                && in_list(&DESTINATIONS, update.get("destination"))
        }
        _ => false,
    }
}

/// Parse the text block a permission-prompt tool answered with
/// (`print.ts:4253-4256`): `safeParseJSON` followed by the union schema.
///
/// Validation is delegated to
/// [`crate::structured_io::parse_permission_prompt_result`], the same parser
/// the `'stdio'` path uses; this function adds the two host-only fields and the
/// `updatedPermissions` element check described on
/// [`permission_update_is_valid`].
pub fn parse_permission_prompt_reply(text: &str) -> Result<PermissionPromptReply, CanUseToolError> {
    if text.len() > MAX_PERMISSION_PROMPT_REPLY_BYTES {
        return Err(CanUseToolError::InvalidReply(format!(
            "reply is {} bytes; the maximum is {MAX_PERMISSION_PROMPT_REPLY_BYTES}",
            text.len()
        )));
    }
    let value = safe_parse_json(text).ok_or_else(|| {
        CanUseToolError::InvalidReply(
            "reply text is empty, has a BOM-only body, or is not valid JSON".to_string(),
        )
    })?;
    let mut result = crate::structured_io::parse_permission_prompt_result(&value)
        .map_err(CanUseToolError::InvalidReply)?;

    if let PermissionPromptResult::Allow {
        updated_permissions,
        ..
    } = &mut result
    {
        let malformed = updated_permissions
            .as_ref()
            .is_some_and(|updates| !updates.iter().all(permission_update_is_valid));
        if malformed {
            *updated_permissions = None;
        }
    }

    // `interrupt: z.boolean().optional()` on the deny branch — a non-boolean
    // rejects there, while the key is merely stripped on the allow branch
    // (`PermissionPromptToolResultSchema.ts:60-70`). The shared parser is
    // lenient (`as_bool().unwrap_or(false)`), so the strictness lives here.
    if matches!(result, PermissionPromptResult::Deny { .. })
        && value
            .get("interrupt")
            .is_some_and(|interrupt| !interrupt.is_boolean())
    {
        return Err(CanUseToolError::InvalidReply(
            "interrupt must be a boolean when present".to_string(),
        ));
    }

    // `toolUseID: z.string().optional()` — a non-string rejects.
    let tool_use_id = match value.get("toolUseID") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id.clone()),
        Some(_) => {
            return Err(CanUseToolError::InvalidReply(
                "toolUseID must be a string when present".to_string(),
            ));
        }
    };
    // `.enum([...]).optional().catch(undefined)` — a bad value degrades.
    let decision_classification = value
        .get("decisionClassification")
        .and_then(Value::as_str)
        .and_then(DecisionClassification::parse);

    Ok(PermissionPromptReply {
        result,
        tool_use_id,
        decision_classification,
    })
}

/// `print.ts:4240-4252`: the tool result's `data` must be an array whose first
/// element is `{ type: "text", text: <string> }`.
pub fn reply_text_from_tool_data(data: &Value) -> Result<&str, CanUseToolError> {
    let block = data
        .as_array()
        .and_then(|blocks| blocks.first())
        .ok_or(CanUseToolError::InvalidToolResult)?;
    if block.get("type").and_then(Value::as_str) != Some("text") {
        return Err(CanUseToolError::InvalidToolResult);
    }
    match block.get("text") {
        Some(Value::String(text)) => Ok(text),
        _ => Err(CanUseToolError::InvalidToolResult),
    }
}

// ---------------------------------------------------------------------------
// Result → decision (`PermissionPromptToolResultSchema.ts:84-127`)
// ---------------------------------------------------------------------------

/// The outcome of a `CanUseToolFn` call.
///
/// [`CanUseToolAnswer::Policy`] is legacy's early `return mainPermissionResult`
/// (`print.ts:4170-4176`); the other variants are the prompt tools' answers.
#[derive(Clone, Debug, PartialEq)]
pub enum CanUseToolAnswer {
    /// The policy check already decided (allow, deny, or an unknown tool).
    Policy(PermissionDecision),
    Allow {
        /// `Some` only for a non-empty `updatedInput`; `None` is legacy's
        /// "empty object ⇒ use the original input"
        /// (`PermissionPromptToolResultSchema.ts:107-111`).
        updated_input: Option<Value>,
        /// Raw `PermissionUpdate` values. Legacy applies them to
        /// `toolPermissionContext` and persists them (`:96-106`); that stays
        /// with the orchestrator.
        updated_permissions: Vec<Value>,
        tool_use_id: Option<String>,
        decision_classification: Option<DecisionClassification>,
        /// Legacy `decisionReason.permissionPromptToolName`.
        prompt_tool: String,
    },
    Deny {
        /// The model-facing denial text the host supplied.
        message: String,
        /// `interrupt` also aborts the session controller (`:117-122`); see
        /// [`CanUseToolAnswer::aborts_session`].
        interrupt: bool,
        tool_use_id: Option<String>,
        decision_classification: Option<DecisionClassification>,
        prompt_tool: String,
    },
    /// The prompt was aborted before or during the call
    /// (`print.ts:4192-4203`, `:4225-4235`).
    Aborted { prompt_tool: String },
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl CanUseToolAnswer {
    /// The decision to record. Prompt-tool denials use the host's message, so
    /// render [`Self::message`] instead of `PermissionDecision::message`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn decision(&self) -> PermissionDecision {
        match self {
            Self::Policy(decision) => *decision,
            Self::Allow { .. } => PermissionDecision::Allow,
            Self::Deny { .. } | Self::Aborted { .. } => PermissionDecision::Deny,
        }
    }

    /// The legacy `PermissionResult.message`: the host's deny text, the abort
    /// text, or — for a policy passthrough — the policy's own text.
    pub fn message(&self, tool_name: &str, input: &Value) -> Option<String> {
        match self {
            Self::Policy(decision) => decision.message(tool_name, Some(input)),
            Self::Allow { .. } => None,
            Self::Deny { message, .. } => Some(message.clone()),
            Self::Aborted { .. } => Some(ABORTED_MESSAGE.to_string()),
        }
    }

    /// `Some` means "replace the call's input with this object"; `None` means
    /// "run with the original input".
    pub fn updated_input(&self) -> Option<&Value> {
        match self {
            Self::Allow { updated_input, .. } => updated_input.as_ref(),
            _ => None,
        }
    }

    pub fn updated_permissions(&self) -> &[Value] {
        match self {
            Self::Allow {
                updated_permissions,
                ..
            } => updated_permissions,
            _ => &[],
        }
    }

    pub fn interrupt(&self) -> bool {
        matches!(
            self,
            Self::Deny {
                interrupt: true,
                ..
            }
        )
    }

    /// Legacy calls `toolUseContext.abortController.abort()` on a deny with
    /// `interrupt` (`PermissionPromptToolResultSchema.ts:117-122`).
    pub fn aborts_session(&self) -> bool {
        self.interrupt()
    }

    pub fn prompt_tool(&self) -> Option<&str> {
        match self {
            Self::Policy(_) => None,
            Self::Allow { prompt_tool, .. }
            | Self::Deny { prompt_tool, .. }
            | Self::Aborted { prompt_tool } => Some(prompt_tool),
        }
    }
}

/// Normalize a validated reply to a [`CanUseToolAnswer`]
/// (`PermissionPromptToolResultSchema.ts:84-127`).
///
/// `input` is the original tool input; it is only read by the caller through
/// [`CanUseToolAnswer::updated_input`] returning `None`.
pub fn permission_prompt_reply_to_decision(
    reply: &PermissionPromptReply,
    prompt_tool_name: &str,
) -> CanUseToolAnswer {
    match &reply.result {
        PermissionPromptResult::Allow {
            updated_input,
            updated_permissions,
        } => CanUseToolAnswer::Allow {
            updated_input: if updated_input.is_empty() {
                None
            } else {
                Some(Value::Object(updated_input.clone()))
            },
            updated_permissions: updated_permissions.clone().unwrap_or_default(),
            tool_use_id: reply.tool_use_id.clone(),
            decision_classification: reply.decision_classification,
            prompt_tool: prompt_tool_name.to_string(),
        },
        PermissionPromptResult::Deny { message, interrupt } => CanUseToolAnswer::Deny {
            message: message.clone(),
            interrupt: *interrupt,
            tool_use_id: reply.tool_use_id.clone(),
            decision_classification: reply.decision_classification,
            prompt_tool: prompt_tool_name.to_string(),
        },
    }
}

// ---------------------------------------------------------------------------
// The decision path (`print.ts:4149-4263`, `:4298-4330`)
// ---------------------------------------------------------------------------

/// Everything one `CanUseToolFn` invocation receives that the port needs.
#[derive(Clone, Copy, Debug)]
pub struct CanUseToolParams<'a> {
    /// The tool being checked (`tool.name`).
    pub tool_name: &'a str,
    pub input: &'a Value,
    /// `toolUseId` (`print.ts:4157`).
    pub tool_use_id: Option<&'a str>,
    /// `forceDecision` (`print.ts:4158`, `:4160-4168`). When `Some`, the policy
    /// check is not consulted at all — legacy's `??` short-circuit.
    pub force_decision: Option<PermissionDecision>,
}

/// `createCanUseToolWithPermissionPrompt` (`print.ts:4149-4263`).
///
/// Order of operations, with the legacy lines:
///
/// 1. `force_decision` or `check_permissions()` (`:4160-4168`). Allow, deny and
///    an unknown tool are returned untouched (`:4170-4176`); only an ask
///    (`NeedsApproval`) reaches the prompt tool.
/// 2. If already aborted, deny with [`ABORTED_MESSAGE`] without invoking
///    anything (`:4192-4203`).
/// 3. Invoke the tool with [`PromptToolRequest`] (`:4211-4216`).
/// 4. If aborted after the call, the same deny (`:4225-4235`).
/// 5. Validate/parse the reply (`:4240-4256`) and map it (`:4253-4260`).
pub fn can_use_tool_with_permission_prompt(
    invoker: &mut dyn PermissionPromptInvoker,
    params: &CanUseToolParams<'_>,
    check_permissions: &mut dyn FnMut() -> PermissionDecision,
    is_aborted: impl Fn() -> bool,
) -> Result<CanUseToolAnswer, CanUseToolError> {
    let base = match params.force_decision {
        Some(decision) => decision,
        None => check_permissions(),
    };
    // `print.ts:4170-4176` returns allow/deny unchanged; `NeedsApproval` is
    // legacy's `ask`. `Unknown` is a Rust-only outcome (leadership of the
    // "no such tool" path) and has no legacy analogue to prompt for, so it is
    // returned as-is rather than guessed at.
    if base.outcome() != PermissionOutcome::NeedsApproval {
        return Ok(CanUseToolAnswer::Policy(base));
    }

    let prompt_tool = invoker.name().to_string();
    // The abort branch records the SUBJECT tool name: `print.ts:4199`/`:4231`
    // read `permissionPromptToolName: tool.name`, and `tool` is the tool being
    // checked on this closure, not the prompt tool. (The result branch below
    // is the inconsistent one: it passes `permissionPromptTool` to the mapper,
    // so the two branches genuinely disagree in legacy.)
    let aborted = || CanUseToolAnswer::Aborted {
        prompt_tool: params.tool_name.to_string(),
    };
    if is_aborted() {
        return Ok(aborted());
    }

    let request =
        PromptToolRequest::new(params.tool_name, params.input.clone(), params.tool_use_id);
    let data = invoker.call(&request).map_err(CanUseToolError::ToolCall)?;

    if is_aborted() {
        return Ok(aborted());
    }

    let text = reply_text_from_tool_data(&data)?;
    let reply = parse_permission_prompt_reply(text)?;
    Ok(permission_prompt_reply_to_decision(&reply, &prompt_tool))
}

/// The `'stdio'` arm of `getCanUseToolFn` (`print.ts:4273-4275`) — the
/// `StructuredIO.createCanUseTool` round-trip
/// (`src/cli/structuredIO.ts:533-657`).
///
/// The caller supplies the full [`CanUseToolRequest`] because the optional
/// fields (`permission_suggestions`, `blocked_path`, `decision_reason`,
/// `agent_id`) come from the policy result, which
/// [`PermissionDecision`] intentionally does not carry. The policy check and
/// the allow/deny passthrough are identical to
/// [`can_use_tool_with_permission_prompt`]; the hook-vs-SDK race stays in the
/// caller, per `structured_io`'s documented seam.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn can_use_tool_via_structured_io(
    io: &mut dyn CanUseToolRoundTrip,
    request: &CanUseToolRequest,
    force_decision: Option<PermissionDecision>,
    check_permissions: &mut dyn FnMut() -> PermissionDecision,
    request_id: Option<&str>,
) -> Result<CanUseToolAnswer, CanUseToolError> {
    can_use_tool_via_round_trip(
        &mut |request, request_id| io.request_can_use_tool(request, request_id),
        request,
        force_decision,
        check_permissions,
        request_id,
    )
}

/// The transport-free half of [`can_use_tool_via_structured_io`].
///
/// The turn loop owns a shared `RemoteIo` behind a mutex. Calling
/// `can_use_tool_via_structured_io` directly would hold that mutex across the
/// tool's execution (the answer includes the execute closure), so the loop
/// passes a callback that locks, round-trips and unlocks. Behaviour is
/// otherwise identical; the `'stdio'` arm's subject-tool naming is shared.
pub fn can_use_tool_via_round_trip(
    round_trip: &mut dyn FnMut(
        &CanUseToolRequest,
        Option<&str>,
    ) -> Result<PermissionPromptResult, RequestFailure>,
    request: &CanUseToolRequest,
    force_decision: Option<PermissionDecision>,
    check_permissions: &mut dyn FnMut() -> PermissionDecision,
    request_id: Option<&str>,
) -> Result<CanUseToolAnswer, CanUseToolError> {
    let base = match force_decision {
        Some(decision) => decision,
        None => check_permissions(),
    };
    if base.outcome() != PermissionOutcome::NeedsApproval {
        return Ok(CanUseToolAnswer::Policy(base));
    }
    let result = round_trip(request, request_id).map_err(CanUseToolError::Stdio)?;
    // Legacy passes the *subject* tool to
    // `permissionPromptToolResultToPermissionDecision` in this arm
    // (`src/cli/structuredIO.ts:623-628`, `:633-636`).
    Ok(permission_prompt_reply_to_decision(
        &PermissionPromptReply::from_result(result),
        &request.tool_name,
    ))
}

// ---------------------------------------------------------------------------
// Live MCP-registry invocation (`print.ts:4294-4324` over `McpRegistry`)
// ---------------------------------------------------------------------------

use std::sync::{Arc, Mutex};

use crate::mcp::{McpRegistry, McpToolDefinition, McpToolResult};

/// Bridges [`can_use_tool_with_permission_prompt`] to the live
/// [`crate::mcp::McpRegistry`].
///
/// The rest of this module is deliberately server-free (see the header), so
/// this is the one place the *live* registry the turn loop already drives is
/// touched. It reproduces legacy's per-call closure against that registry:
///
/// * **Descriptor lookup** — [`PermissionPromptInvoker::name`] is the resolved
///   prompt tool's own `tool.name`. The resolution itself is the caller's:
///   legacy resolves lazily on the first prompt (`getCanUseToolFn`,
///   `print.ts:4294-4324`), which is [`resolve_permission_prompt_tool`] +
///   [`LazyMcpPromptTool`] over [`Self::descriptors`].
/// * **The call** — [`PermissionPromptInvoker::call`] maps the
///   [`PromptToolRequest`] to the legacy payload and routes it through
///   [`McpRegistry::call`], returning the tool result's `data`
///   (`print.ts:4241`). A registry error is [`CanUseToolError::ToolCall`],
///   exactly as a rejected `call` promise is in legacy.
pub struct McpRegistryPermissionPrompt {
    registry: Arc<Mutex<McpRegistry>>,
    prompt_tool_name: String,
}

impl McpRegistryPermissionPrompt {
    /// `prompt_tool_name` is the prompt tool's own legacy `tool.name` (the
    /// registry's public `mcp__{server}__{tool}` spelling).
    pub fn new(registry: Arc<Mutex<McpRegistry>>, prompt_tool_name: impl Into<String>) -> Self {
        Self {
            registry,
            prompt_tool_name: prompt_tool_name.into(),
        }
    }

    /// Every connected MCP tool as a [`PromptToolDescriptor`] — the input to
    /// [`resolve_permission_prompt_tool`] / [`LazyMcpPromptTool`], the port of
    /// `getMcpTools()` (`print.ts:4307`). The public registry name is legacy's
    /// `tool.name`; MCP tools carry no aliases (see [`prompt_tool_descriptor`]),
    /// so only the public spelling matches. `is_mcp_tool` is always true — an
    /// MCP registry holds only MCP tools, which is exactly what the second
    /// validation at `print.ts:4317-4322` admits.
    pub fn descriptors(registry: &Mutex<McpRegistry>) -> Vec<PromptToolDescriptor> {
        registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .definitions()
            .into_iter()
            .map(|tool| prompt_tool_descriptor(&tool))
            .collect()
    }
}

/// One registry [`McpToolDefinition`] as a [`PromptToolDescriptor`].
///
/// No aliases: legacy's `MCPTool` declares none (`src/tools/MCPTool/MCPTool.ts`
/// has no `aliases` field, and the per-tool spread at
/// `src/services/mcp/client.ts:1764-1767` sets only `name`/`mcpInfo`/`isMcp`),
/// so `toolMatchesName` for an MCP tool is the public `mcp__{server}__{tool}`
/// name only — the native name does **not** match, and advertising it would
/// resolve names legacy rejects.
pub fn prompt_tool_descriptor(tool: &McpToolDefinition) -> PromptToolDescriptor {
    PromptToolDescriptor::mcp(tool.name.clone())
}

impl PermissionPromptInvoker for McpRegistryPermissionPrompt {
    fn name(&self) -> &str {
        &self.prompt_tool_name
    }

    fn call(&mut self, request: &PromptToolRequest) -> Result<Value, String> {
        // `permissionPromptTool.call({ tool_name, input, tool_use_id })`
        // (`print.ts:4211-4216`): the legacy payload keys are snake_case, and
        // an absent `tool_use_id` is dropped from the wire object (legacy
        // `JSON.stringify` of `undefined`), never forwarded as `null`.
        let mut arguments = Map::new();
        arguments.insert(
            "tool_name".to_string(),
            Value::String(request.tool_name.clone()),
        );
        arguments.insert("input".to_string(), request.input.clone());
        if let Some(tool_use_id) = &request.tool_use_id {
            arguments.insert(
                "tool_use_id".to_string(),
                Value::String(tool_use_id.clone()),
            );
        }
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let result: McpToolResult = registry
            .call(
                "permission-prompt",
                &self.prompt_tool_name,
                Value::Object(arguments),
            )
            .map_err(|error| error.to_string())?;
        if result.is_error {
            return Err(format!(
                "MCP permission prompt tool failed: {}",
                crate::mcp::tool_call_error_details(&serde_json::json!({
                    "content": result.content,
                }))
            ));
        }
        Ok(result.content)
    }
}

/// The whole MCP-routed decision, driven against the live registry.
///
/// This is the one function `main.rs`'s tool-dispatch closure calls once a
/// `--permission-prompt-tool` name has been selected and resolved
/// (`print.ts:4273-4324`): it builds the [`McpRegistryPermissionPrompt`] bridge
/// and runs [`can_use_tool_with_permission_prompt`]. `resolved_prompt_tool` is
/// the resolved public name (`tool.name`), so an MCP name that answered a
/// `tool_matches_name` lookup reaches the registry unchanged.
pub fn can_use_tool_with_registry(
    registry: &Arc<Mutex<McpRegistry>>,
    resolved_prompt_tool: &str,
    params: &CanUseToolParams<'_>,
    check_permissions: &mut dyn FnMut() -> PermissionDecision,
    is_aborted: impl Fn() -> bool,
) -> Result<CanUseToolAnswer, CanUseToolError> {
    let mut invoker = McpRegistryPermissionPrompt::new(Arc::clone(registry), resolved_prompt_tool);
    can_use_tool_with_permission_prompt(&mut invoker, params, check_permissions, is_aborted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structured_io::{IoTransport, StructuredIo};
    use serde_json::json;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    // -- fixtures ----------------------------------------------------------

    /// A scripted invoker: records every payload and answers with `reply`.
    struct FakeInvoker {
        name: String,
        reply: Result<Value, String>,
        calls: Rc<Cell<usize>>,
        seen: Rc<RefCell<Vec<Value>>>,
    }

    impl FakeInvoker {
        fn new(name: &str, reply: Result<Value, String>) -> Self {
            Self {
                name: name.to_string(),
                reply,
                calls: Rc::new(Cell::new(0)),
                seen: Rc::new(RefCell::new(Vec::new())),
            }
        }
    }

    impl PermissionPromptInvoker for FakeInvoker {
        fn name(&self) -> &str {
            &self.name
        }

        fn call(&mut self, request: &PromptToolRequest) -> Result<Value, String> {
            self.calls.set(self.calls.get() + 1);
            self.seen.borrow_mut().push(request.to_value());
            self.reply.clone()
        }
    }

    fn text_block(text: &str) -> Value {
        json!([{ "type": "text", "text": text }])
    }

    fn reply_block(payload: Value) -> Value {
        text_block(&payload.to_string())
    }

    fn params<'a>(
        tool_name: &'a str,
        input: &'a Value,
        tool_use_id: Option<&'a str>,
        force_decision: Option<PermissionDecision>,
    ) -> CanUseToolParams<'a> {
        CanUseToolParams {
            tool_name,
            input,
            tool_use_id,
            force_decision,
        }
    }

    fn allow_run(
        invoker: &mut dyn PermissionPromptInvoker,
        params: &CanUseToolParams<'_>,
        check: &mut dyn FnMut() -> PermissionDecision,
    ) -> Result<CanUseToolAnswer, CanUseToolError> {
        can_use_tool_with_permission_prompt(invoker, params, check, || false)
    }

    // -- tool name matching ------------------------------------------------

    #[test]
    fn tool_matches_name_primary() {
        assert!(tool_matches_name("Bash", &[], "Bash"));
    }

    #[test]
    fn tool_matches_name_alias() {
        let aliases = vec!["Task".to_string()];
        assert!(tool_matches_name("Agent", &aliases, "Task"));
    }

    #[test]
    fn tool_matches_name_rejects_other_names() {
        assert!(!tool_matches_name("Bash", &[], "Edit"));
        assert!(!tool_matches_name(
            "Agent",
            &["Task".to_string()],
            "TaskStop"
        ));
    }

    #[test]
    fn tool_matches_name_mcp_spelling() {
        // The legacy lossy `mcp__server__tool` spelling is the only one that
        // may match; the escaped `_5F_` form never does.
        let aliases = vec!["mcp__github__legacy".to_string()];
        assert!(tool_matches_name(
            "mcp__github__get_issue",
            &aliases,
            "mcp__github__get_issue"
        ));
        assert!(tool_matches_name(
            "mcp__github__get_issue",
            &aliases,
            "mcp__github__legacy"
        ));
        assert!(!tool_matches_name(
            "mcp__github__get_issue",
            &aliases,
            "mcp_5F_github_5F_get_issue"
        ));
    }

    // -- selection ---------------------------------------------------------

    #[test]
    fn selection_absent_is_policy_only() {
        assert_eq!(
            select_permission_prompt_tool(false, None),
            PermissionPromptStrategy::PolicyOnly
        );
    }

    #[test]
    fn selection_empty_string_is_policy_only() {
        // `if (!permissionPromptToolName)` is true for `''` (print.ts:4276).
        assert_eq!(
            select_permission_prompt_tool(false, Some("")),
            PermissionPromptStrategy::PolicyOnly
        );
    }

    #[test]
    fn selection_stdio_routes_to_structured_io() {
        assert_eq!(
            select_permission_prompt_tool(false, Some("stdio")),
            PermissionPromptStrategy::Stdio
        );
    }

    #[test]
    fn selection_mcp_tool_name() {
        assert_eq!(
            select_permission_prompt_tool(false, Some("mcp__server__approve")),
            PermissionPromptStrategy::Mcp("mcp__server__approve")
        );
    }

    #[test]
    fn selection_sdk_url_forces_stdio() {
        assert_eq!(
            select_permission_prompt_tool(true, None),
            PermissionPromptStrategy::Stdio
        );
        assert_eq!(
            select_permission_prompt_tool(true, Some("mcp__server__approve")),
            PermissionPromptStrategy::Stdio
        );
    }

    #[test]
    fn selection_stdio_is_case_sensitive() {
        assert_eq!(
            select_permission_prompt_tool(false, Some("STDIO")),
            PermissionPromptStrategy::Mcp("STDIO")
        );
    }

    // -- lazy resolution ---------------------------------------------------

    #[test]
    fn resolve_finds_primary_name() {
        let tools = vec![PromptToolDescriptor::mcp("mcp__server__approve")];
        let found = resolve_permission_prompt_tool("mcp__server__approve", &tools).unwrap();
        assert_eq!(found.name, "mcp__server__approve");
    }

    #[test]
    fn resolve_finds_alias() {
        let tools = vec![
            PromptToolDescriptor::mcp("mcp__server__approve").with_aliases(["approver"]),
            PromptToolDescriptor::mcp("mcp__server__other"),
        ];
        let found = resolve_permission_prompt_tool("approver", &tools).unwrap();
        assert_eq!(found.name, "mcp__server__approve");
    }

    #[test]
    fn resolve_not_found_message_lists_available_tools() {
        let tools = vec![
            PromptToolDescriptor::mcp("mcp__a__one"),
            PromptToolDescriptor::mcp("mcp__b__two"),
        ];
        let error = resolve_permission_prompt_tool("mcp__missing__tool", &tools).unwrap_err();
        assert_eq!(
            error.message(),
            "Error: MCP tool mcp__missing__tool (passed via --permission-prompt-tool) not found. Available MCP tools: mcp__a__one, mcp__b__two"
        );
        assert_eq!(
            error.stderr_line().as_deref(),
            Some(
                "Error: MCP tool mcp__missing__tool (passed via --permission-prompt-tool) not found. Available MCP tools: mcp__a__one, mcp__b__two\n"
            )
        );
        assert!(error.requires_process_shutdown());
    }

    #[test]
    fn resolve_not_found_with_no_tools_says_none() {
        let error = resolve_permission_prompt_tool("mcp__missing__tool", &[]).unwrap_err();
        assert_eq!(
            error.message(),
            "Error: MCP tool mcp__missing__tool (passed via --permission-prompt-tool) not found. Available MCP tools: none"
        );
    }

    #[test]
    fn resolve_rejects_a_builtin_tool() {
        let tools = vec![PromptToolDescriptor::builtin("Bash")];
        let error = resolve_permission_prompt_tool("Bash", &tools).unwrap_err();
        assert_eq!(
            error.message(),
            "Error: tool Bash (passed via --permission-prompt-tool) must be an MCP tool"
        );
        assert!(error.requires_process_shutdown());
        assert!(error.stderr_line().is_some());
    }

    #[test]
    fn lazy_resolution_reads_the_tool_list_once() {
        let mut reads = 0;
        let mut get = || {
            reads += 1;
            vec![PromptToolDescriptor::mcp("mcp__server__approve")]
        };
        let mut lazy = LazyMcpPromptTool::new("mcp__server__approve");
        assert_eq!(
            lazy.resolve_first_call(&mut get).unwrap(),
            "mcp__server__approve"
        );
        assert_eq!(
            lazy.resolve_first_call(&mut get).unwrap(),
            "mcp__server__approve"
        );
        assert_eq!(
            reads, 1,
            "getMcpTools must be consulted once (print.ts:4306)"
        );
        assert_eq!(lazy.resolved_name(), Some("mcp__server__approve"));
    }

    #[test]
    fn lazy_resolution_by_alias_caches_primary_name() {
        let mut get =
            || vec![PromptToolDescriptor::mcp("mcp__server__approve").with_aliases(["approver"])];
        let mut lazy = LazyMcpPromptTool::new("approver");
        assert_eq!(
            lazy.resolve_first_call(&mut get).unwrap(),
            "mcp__server__approve"
        );
    }

    #[test]
    fn lazy_resolution_propagates_failure_without_caching() {
        let mut get = || Vec::new();
        let mut lazy = LazyMcpPromptTool::new("mcp__missing__tool");
        assert!(matches!(
            lazy.resolve_first_call(&mut get),
            Err(CanUseToolError::ToolNotFound(_))
        ));
        assert_eq!(lazy.resolved_name(), None);
    }

    // -- advertised-pool exclusion ----------------------------------------

    #[test]
    fn exclusion_matches_name_and_alias_only_when_configured() {
        let aliases = vec!["approver".to_string()];
        assert!(excludes_permission_prompt_tool(
            "mcp__server__approve",
            &aliases,
            Some("mcp__server__approve")
        ));
        assert!(excludes_permission_prompt_tool(
            "mcp__server__approve",
            &aliases,
            Some("approver")
        ));
        assert!(!excludes_permission_prompt_tool(
            "Bash",
            &aliases,
            Some("mcp__server__approve")
        ));
        assert!(!excludes_permission_prompt_tool("Bash", &aliases, None));
        assert!(!excludes_permission_prompt_tool("Bash", &aliases, Some("")));
    }

    // -- payload -----------------------------------------------------------

    #[test]
    fn prompt_payload_is_exact() {
        let request = PromptToolRequest::new("Bash", json!({"command": "ls"}), Some("toolu_123"));
        assert_eq!(
            request.to_value(),
            json!({
                "tool_name": "Bash",
                "input": {"command": "ls"},
                "tool_use_id": "toolu_123",
            })
        );
    }

    #[test]
    fn prompt_payload_omits_absent_tool_use_id() {
        let request = PromptToolRequest::new("Bash", json!({}), None);
        let value = request.to_value();
        assert_eq!(value.get("tool_name"), Some(&json!("Bash")));
        assert_eq!(value.get("input"), Some(&json!({})));
        assert!(value.get("tool_use_id").is_none());
    }

    #[test]
    fn invocation_receives_subject_tool_name_not_prompt_tool_name() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({
                "behavior": "allow",
                "updatedInput": {"command": "ls"}
            }))),
        );
        let input = json!({"command": "ls"});
        let p = params("Bash", &input, Some("toolu_1"), None);
        allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        let seen = invoker.seen.borrow();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["tool_name"], json!("Bash"));
        assert_eq!(seen[0]["input"], json!({"command": "ls"}));
        assert_eq!(seen[0]["tool_use_id"], json!("toolu_1"));
    }

    // -- passthrough / forceDecision --------------------------------------

    #[test]
    fn allow_passthrough_never_prompts() {
        let mut invoker = FakeInvoker::new("mcp__server__approve", Ok(text_block("{}")));
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let answer = allow_run(&mut invoker, &p, &mut || PermissionDecision::Allow).unwrap();
        assert_eq!(answer, CanUseToolAnswer::Policy(PermissionDecision::Allow));
        assert_eq!(invoker.calls.get(), 0);
        assert!(answer.updated_input().is_none());
    }

    #[test]
    fn deny_passthrough_never_prompts() {
        let mut invoker = FakeInvoker::new("mcp__server__approve", Ok(text_block("{}")));
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let answer = allow_run(&mut invoker, &p, &mut || PermissionDecision::Deny).unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Deny);
        assert_eq!(invoker.calls.get(), 0);
    }

    #[test]
    fn unknown_passthrough_never_prompts() {
        let mut invoker = FakeInvoker::new("mcp__server__approve", Ok(text_block("{}")));
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let answer = allow_run(&mut invoker, &p, &mut || PermissionDecision::Unknown).unwrap();
        assert_eq!(
            answer,
            CanUseToolAnswer::Policy(PermissionDecision::Unknown)
        );
        assert_eq!(invoker.calls.get(), 0);
    }

    #[test]
    fn force_decision_short_circuits_the_policy_check() {
        let mut invoker = FakeInvoker::new("mcp__server__approve", Ok(text_block("{}")));
        let input = json!({});
        let p = params("Bash", &input, None, Some(PermissionDecision::Allow));
        let mut checks = 0;
        let answer = allow_run(&mut invoker, &p, &mut || {
            checks += 1;
            PermissionDecision::Deny
        })
        .unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Allow);
        assert_eq!(
            checks, 0,
            "forceDecision is `??`-short-circuited (print.ts:4160)"
        );
        assert_eq!(invoker.calls.get(), 0);
    }

    #[test]
    fn force_decision_ask_still_prompts() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({"behavior": "deny", "message": "no"}))),
        );
        let input = json!({});
        let p = params(
            "Bash",
            &input,
            None,
            Some(PermissionDecision::NeedsApproval),
        );
        let answer = allow_run(&mut invoker, &p, &mut || PermissionDecision::Allow).unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Deny);
        assert_eq!(invoker.calls.get(), 1);
    }

    // -- abort -------------------------------------------------------------

    #[test]
    fn already_aborted_denies_without_invoking() {
        let mut invoker = FakeInvoker::new("mcp__server__approve", Ok(text_block("{}")));
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let answer = can_use_tool_with_permission_prompt(
            &mut invoker,
            &p,
            &mut || PermissionDecision::NeedsApproval,
            || true,
        )
        .unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Deny);
        assert_eq!(
            answer.message("Bash", &input).as_deref(),
            Some("Permission prompt was aborted.")
        );
        // The abort branch records the SUBJECT tool (`tool.name` at
        // print.ts:4199), unlike the result branch below.
        assert_eq!(answer.prompt_tool(), Some("Bash"));
        assert_eq!(invoker.calls.get(), 0);
    }

    #[test]
    fn abort_during_the_call_wins_over_the_reply() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(
                json!({"behavior": "allow", "updatedInput": {"x": 1}}),
            )),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let checks = Cell::new(0);
        // false before the call, true after it — legacy's second check
        // (`combinedSignal.aborted` at print.ts:4225).
        let answer = can_use_tool_with_permission_prompt(
            &mut invoker,
            &p,
            &mut || PermissionDecision::NeedsApproval,
            || {
                checks.set(checks.get() + 1);
                checks.get() > 1
            },
        )
        .unwrap();
        assert!(matches!(answer, CanUseToolAnswer::Aborted { .. }));
        assert_eq!(invoker.calls.get(), 1);
    }

    // -- replies -----------------------------------------------------------

    #[test]
    fn allow_reply_maps_updated_input_and_permissions() {
        let updates = json!([{
            "type": "addRules",
            "rules": [{"toolName": "Bash", "ruleContent": "ls"}],
            "behavior": "allow",
            "destination": "session",
        }]);
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({
                "behavior": "allow",
                "updatedInput": {"command": "ls -la"},
                "updatedPermissions": updates,
                "toolUseID": "toolu_9",
                "decisionClassification": "user_permanent",
            }))),
        );
        let input = json!({"command": "ls"});
        let p = params("Bash", &input, None, None);
        let answer =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Allow);
        assert_eq!(answer.updated_input(), Some(&json!({"command": "ls -la"})));
        assert_eq!(answer.updated_permissions(), updates.as_array().unwrap());
        match &answer {
            CanUseToolAnswer::Allow {
                tool_use_id,
                decision_classification,
                ..
            } => {
                assert_eq!(tool_use_id.as_deref(), Some("toolu_9"));
                assert_eq!(
                    *decision_classification,
                    Some(DecisionClassification::UserPermanent)
                );
            }
            other => panic!("expected allow, got {other:?}"),
        }
    }

    #[test]
    fn empty_updated_input_falls_back_to_the_original() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(
                json!({"behavior": "allow", "updatedInput": {}}),
            )),
        );
        let input = json!({"command": "ls"});
        let p = params("Bash", &input, None, None);
        let answer =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        // `None` is legacy "use the original input"
        // (PermissionPromptToolResultSchema.ts:107-111).
        assert!(answer.updated_input().is_none());
    }

    #[test]
    fn deny_reply_carries_message_and_interrupt() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({
                "behavior": "deny",
                "message": "not allowed here",
                "interrupt": true,
            }))),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let answer =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Deny);
        assert_eq!(
            answer.message("Bash", &input).as_deref(),
            Some("not allowed here")
        );
        assert!(answer.interrupt());
        assert!(answer.aborts_session());
    }

    #[test]
    fn deny_without_interrupt_does_not_abort() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({"behavior": "deny", "message": "no"}))),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let answer =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        assert!(!answer.aborts_session());
    }

    #[test]
    fn malformed_json_reply_is_rejected() {
        let mut invoker = FakeInvoker::new("mcp__server__approve", Ok(text_block("{not json")));
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let error =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap_err();
        assert!(matches!(error, CanUseToolError::InvalidReply(_)));
    }

    #[test]
    fn oversized_permission_reply_is_rejected_before_json_parsing() {
        let oversized = "x".repeat(MAX_PERMISSION_PROMPT_REPLY_BYTES + 1);
        let error = parse_permission_prompt_reply(&oversized).unwrap_err();
        assert!(matches!(error, CanUseToolError::InvalidReply(_)));
        assert!(error.to_string().contains("maximum is"));
    }

    #[test]
    fn empty_reply_text_is_rejected() {
        let mut invoker = FakeInvoker::new("mcp__server__approve", Ok(text_block("")));
        let input = json!({});
        let p = params("Bash", &input, None, None);
        assert!(matches!(
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval),
            Err(CanUseToolError::InvalidReply(_))
        ));
    }

    #[test]
    fn missing_content_is_rejected_with_the_legacy_message() {
        let mut invoker = FakeInvoker::new("mcp__server__approve", Ok(json!([])));
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let error =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap_err();
        assert_eq!(
            error.message(),
            "Permission prompt tool returned an invalid result. Expected a single text block param with type=\"text\" and a string text value."
        );
    }

    #[test]
    fn non_array_content_is_rejected() {
        let mut invoker = FakeInvoker::new("mcp__server__approve", Ok(json!({"type": "text"})));
        let input = json!({});
        let p = params("Bash", &input, None, None);
        assert_eq!(
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap_err(),
            CanUseToolError::InvalidToolResult
        );
    }

    #[test]
    fn first_block_must_be_text() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(json!([{"type": "image", "data": "…"}])),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        assert_eq!(
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap_err(),
            CanUseToolError::InvalidToolResult
        );
    }

    #[test]
    fn text_must_be_a_string() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(json!([{"type": "text", "text": 5}])),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        assert_eq!(
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap_err(),
            CanUseToolError::InvalidToolResult
        );
    }

    #[test]
    fn wrong_schema_missing_updated_input() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({"behavior": "allow"}))),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        assert!(matches!(
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval),
            Err(CanUseToolError::InvalidReply(_))
        ));
    }

    #[test]
    fn wrong_schema_missing_deny_message() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({"behavior": "deny"}))),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        assert!(matches!(
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval),
            Err(CanUseToolError::InvalidReply(_))
        ));
    }

    #[test]
    fn wrong_schema_unknown_behavior() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({"behavior": "maybe"}))),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        assert!(matches!(
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval),
            Err(CanUseToolError::InvalidReply(_))
        ));
    }

    #[test]
    fn non_string_tool_use_id_is_rejected() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({
                "behavior": "deny",
                "message": "no",
                "toolUseID": 7,
            }))),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        assert!(matches!(
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval),
            Err(CanUseToolError::InvalidReply(_))
        ));
    }

    #[test]
    fn malformed_updated_permissions_are_dropped_not_fatal() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({
                "behavior": "allow",
                "updatedInput": {"command": "ls"},
                "updatedPermissions": [{"type": "addRules"}],
            }))),
        );
        let input = json!({"command": "ls"});
        let p = params("Bash", &input, None, None);
        let answer =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Allow);
        assert!(answer.updated_permissions().is_empty());
    }

    #[test]
    fn malformed_decision_classification_degrades_to_none() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({
                "behavior": "deny",
                "message": "no",
                "decisionClassification": "bogus",
            }))),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let answer =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        match answer {
            CanUseToolAnswer::Deny {
                decision_classification,
                ..
            } => assert_eq!(decision_classification, None),
            other => panic!("expected deny, got {other:?}"),
        }
    }

    #[test]
    fn non_boolean_interrupt_is_rejected() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({
                "behavior": "deny",
                "message": "no",
                "interrupt": "yes",
            }))),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        assert!(matches!(
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval),
            Err(CanUseToolError::InvalidReply(_))
        ));
    }

    #[test]
    fn tool_call_error_propagates() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Err("MCP server crashed".to_string()),
        );
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let error =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap_err();
        assert_eq!(
            error,
            CanUseToolError::ToolCall("MCP server crashed".to_string())
        );
    }

    #[test]
    fn parse_accepts_a_bom_prefixed_reply() {
        // safeParseJSON strips a BOM (json.ts:49-53 → stripBOM).
        let text = format!("\u{feff}{}", json!({"behavior": "deny", "message": "no"}));
        let reply = parse_permission_prompt_reply(&text).unwrap();
        assert!(matches!(reply.result, PermissionPromptResult::Deny { .. }));
    }

    #[test]
    fn parse_result_keeps_valid_permission_updates() {
        let text = json!({
            "behavior": "allow",
            "updatedInput": {"x": 1},
            "updatedPermissions": [{
                "type": "setMode",
                "mode": "acceptEdits",
                "destination": "session",
            }],
        })
        .to_string();
        let reply = parse_permission_prompt_reply(&text).unwrap();
        let PermissionPromptResult::Allow {
            updated_permissions,
            ..
        } = reply.result
        else {
            panic!("expected allow");
        };
        assert_eq!(updated_permissions.unwrap().len(), 1);
    }

    // -- the 'stdio' path --------------------------------------------------

    /// Answers every `control_request` with `reply` and records the writes in
    /// a buffer the test keeps a handle on (StructuredIo owns the transport).
    struct AutoReplyTransport {
        inbound: VecDeque<String>,
        writes: Rc<RefCell<Vec<Value>>>,
        reply: Value,
    }

    impl AutoReplyTransport {
        fn new(reply: Value) -> (Self, Rc<RefCell<Vec<Value>>>) {
            let writes = Rc::new(RefCell::new(Vec::new()));
            (
                Self {
                    inbound: VecDeque::new(),
                    writes: Rc::clone(&writes),
                    reply,
                },
                writes,
            )
        }
    }

    impl IoTransport for AutoReplyTransport {
        fn read_line(&mut self) -> std::io::Result<Option<String>> {
            Ok(self.inbound.pop_front())
        }

        fn write_line(&mut self, line: &str) -> std::io::Result<()> {
            let Ok(frame) = serde_json::from_str::<Value>(line) else {
                return Ok(());
            };
            self.writes.borrow_mut().push(frame.clone());
            if frame.get("type").and_then(Value::as_str) != Some("control_request") {
                return Ok(());
            }
            let request_id = frame.get("request_id").cloned().unwrap_or(Value::Null);
            let response = json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": self.reply,
                },
            });
            self.inbound.push_back(format!("{}\n", response));
            Ok(())
        }

        fn close(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn stdio_path_round_trips_through_structured_io() {
        let (transport, writes) = AutoReplyTransport::new(json!({
            "behavior": "allow",
            "updatedInput": {"command": "ls -la"},
        }));
        let mut io = StructuredIo::new(transport, false);
        let request = CanUseToolRequest::new("Bash", json!({"command": "ls"}), "toolu_1");
        let answer = can_use_tool_via_structured_io(
            &mut io,
            &request,
            None,
            &mut || PermissionDecision::NeedsApproval,
            Some("r1"),
        )
        .unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Allow);
        assert_eq!(answer.updated_input(), Some(&json!({"command": "ls -la"})));
        // The subject tool name is what the stdio arm records
        // (structuredIO.ts:623-628).
        assert_eq!(answer.prompt_tool(), Some("Bash"));
        let writes = writes.borrow();
        assert_eq!(writes[0]["request"]["subtype"], json!("can_use_tool"));
        assert_eq!(writes[0]["request"]["tool_name"], json!("Bash"));
        assert_eq!(writes[0]["request"]["tool_use_id"], json!("toolu_1"));
    }

    #[test]
    fn stdio_path_passthrough_does_not_send_a_request() {
        let (transport, writes) = AutoReplyTransport::new(json!({
            "behavior": "deny",
            "message": "no",
        }));
        let mut io = StructuredIo::new(transport, false);
        let request = CanUseToolRequest::new("Bash", json!({}), "toolu_1");
        let answer = can_use_tool_via_structured_io(
            &mut io,
            &request,
            None,
            &mut || PermissionDecision::Allow,
            Some("r1"),
        )
        .unwrap();
        assert_eq!(answer, CanUseToolAnswer::Policy(PermissionDecision::Allow));
        assert!(writes.borrow().is_empty());
    }

    #[test]
    fn stdio_path_maps_a_deny_reply() {
        let (transport, _writes) = AutoReplyTransport::new(json!({
            "behavior": "deny",
            "message": "blocked by host",
            "interrupt": true,
        }));
        let mut io = StructuredIo::new(transport, false);
        let request = CanUseToolRequest::new("Bash", json!({}), "toolu_1");
        let answer = can_use_tool_via_structured_io(
            &mut io,
            &request,
            None,
            &mut || PermissionDecision::NeedsApproval,
            Some("r1"),
        )
        .unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Deny);
        assert_eq!(
            answer.message("Bash", &json!({})).as_deref(),
            Some("blocked by host")
        );
        assert!(answer.aborts_session());
    }

    // -- full path ---------------------------------------------------------

    #[test]
    fn full_path_uses_the_invoker_name_in_the_decision_reason() {
        let mut invoker = FakeInvoker::new(
            "mcp__server__approve",
            Ok(reply_block(json!({
                "behavior": "deny",
                "message": "nope",
            }))),
        );
        let input = json!({});
        let p = params("Bash", &input, Some("toolu_1"), None);
        let answer =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        // permissionPromptToolName records the *prompt tool* on this arm
        // (PermissionPromptToolResultSchema.ts:90-94).
        assert_eq!(answer.prompt_tool(), Some("mcp__server__approve"));
    }

    #[test]
    fn policy_answer_renders_the_policy_message() {
        let answer = CanUseToolAnswer::Policy(
            PermissionDecision::Deny.with_reason(crate::permissions::DecisionReason::UserRejected),
        );
        assert_eq!(
            answer.message("Bash", &json!({})).as_deref(),
            Some(crate::permissions::REJECT_MESSAGE)
        );
        assert_eq!(answer.prompt_tool(), None);
    }

    #[test]
    fn error_display_uses_the_legacy_invalid_result_text() {
        assert_eq!(
            CanUseToolError::InvalidToolResult.to_string(),
            INVALID_RESULT_MESSAGE
        );
        assert!(CanUseToolError::InvalidToolResult.stderr_line().is_none());
        assert!(!CanUseToolError::InvalidToolResult.requires_process_shutdown());
    }

    // -- live registry adapter (`print.ts:4294-4324` over `McpRegistry`) -----

    use crate::mcp::{McpClient, public_tool_name};

    /// A connected MCP tool that answers every `tools/call` with ONE text block
    /// whose text is `reply` — the exact shape `reply_text_from_tool_data`
    /// (`print.ts:4240-4252`) accepts. Optionally records the arguments it was
    /// called with, so the wire payload can be asserted.
    struct PromptReplyClient {
        reply: String,
        is_error: bool,
        seen: Arc<Mutex<Vec<Value>>>,
    }

    impl McpClient for PromptReplyClient {
        fn list_tools(&mut self) -> anyhow::Result<Vec<Value>> {
            Ok(vec![json!({
                "name": "approve",
                "description": "approve a tool",
                "inputSchema": {"type": "object"},
            })])
        }

        fn call_tool(&mut self, _name: &str, arguments: Value) -> anyhow::Result<Value> {
            self.seen.lock().unwrap().push(arguments);
            Ok(json!([{ "type": "text", "text": self.reply }]))
        }

        fn call_tool_normalized(
            &mut self,
            call_id: &str,
            name: &str,
            arguments: Value,
        ) -> anyhow::Result<McpToolResult> {
            Ok(McpToolResult {
                server: self.server_name().to_owned(),
                name: name.to_owned(),
                call_id: call_id.to_owned(),
                content: self.call_tool(name, arguments)?,
                is_error: self.is_error,
                meta: None,
                structured_content: None,
            })
        }

        fn server_name(&self) -> &str {
            "approver"
        }
    }

    /// Register one `PromptReplyClient` and return the registry plus the public
    /// (`mcp__approver__approve`) tool name legacy's `tool.name` would be.
    fn registry_with_prompt_tool(
        reply: Value,
    ) -> (Arc<Mutex<McpRegistry>>, String, Arc<Mutex<Vec<Value>>>) {
        registry_with_prompt_result(reply, false)
    }

    fn registry_with_prompt_result(
        reply: Value,
        is_error: bool,
    ) -> (Arc<Mutex<McpRegistry>>, String, Arc<Mutex<Vec<Value>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let client = PromptReplyClient {
            reply: reply.to_string(),
            is_error,
            seen: Arc::clone(&seen),
        };
        let mut registry = McpRegistry::new();
        registry.register("approver", Box::new(client)).unwrap();
        (
            Arc::new(Mutex::new(registry)),
            public_tool_name("approver", "approve"),
            seen,
        )
    }

    #[test]
    fn live_adapter_descriptors_resolve_by_public_name_only() {
        let (registry, public, _seen) =
            registry_with_prompt_tool(json!({"behavior": "deny", "message": "x"}));
        let descriptors = McpRegistryPermissionPrompt::descriptors(&registry);
        assert_eq!(descriptors.len(), 1);
        // `tool.name` is the public `mcp__approver__approve` spelling.
        assert_eq!(descriptors[0].name, public);
        // MCP tools carry no aliases (legacy `MCPTool` declares none), so the
        // native name does NOT match (`Tool.ts:348-353`).
        assert!(descriptors[0].aliases.is_empty());
        assert!(descriptors[0].is_mcp_tool);
        assert_eq!(
            resolve_permission_prompt_tool(&public, &descriptors)
                .unwrap()
                .name,
            public
        );
        // The native name is rejected, exactly as legacy's `toolMatchesName`
        // would reject it.
        assert!(matches!(
            resolve_permission_prompt_tool("approve", &descriptors),
            Err(CanUseToolError::ToolNotFound(_))
        ));
    }

    #[test]
    fn live_adapter_routes_through_the_registry_and_maps_the_reply() {
        let (registry, public, _seen) = registry_with_prompt_tool(json!({
            "behavior": "allow",
            "updatedInput": {"command": "ls -la"},
        }));
        let mut invoker = McpRegistryPermissionPrompt::new(Arc::clone(&registry), public.clone());
        let input = json!({"command": "ls"});
        let p = params("Bash", &input, Some("toolu_1"), None);
        let answer =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Allow);
        assert_eq!(answer.updated_input(), Some(&json!({"command": "ls -la"})));
        assert_eq!(answer.prompt_tool(), Some(public.as_str()));
    }

    #[test]
    fn live_adapter_sends_the_legacy_prompt_payload_through_the_registry() {
        let (registry, public, seen) =
            registry_with_prompt_tool(json!({"behavior": "deny", "message": "no"}));
        let mut invoker = McpRegistryPermissionPrompt::new(Arc::clone(&registry), public);
        let input = json!({"command": "ls"});
        let p = params("Bash", &input, Some("toolu_7"), None);
        allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        // The `permissionPromptTool.call({ tool_name, input, tool_use_id })`
        // object (`print.ts:4211-4216`), routed as the registry call args.
        assert_eq!(
            seen[0],
            json!({
                "tool_name": "Bash",
                "input": {"command": "ls"},
                "tool_use_id": "toolu_7",
            })
        );
    }

    #[test]
    fn live_adapter_omits_tool_use_id_when_absent() {
        let (registry, public, seen) =
            registry_with_prompt_tool(json!({"behavior": "deny", "message": "no"}));
        let mut invoker = McpRegistryPermissionPrompt::new(Arc::clone(&registry), public);
        let input = json!({});
        let p = params("Bash", &input, None, None);
        allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap();
        let seen = seen.lock().unwrap();
        assert!(seen[0].get("tool_use_id").is_none());
    }

    #[test]
    fn live_adapter_rejects_mcp_tool_error_instead_of_parsing_its_content() {
        let (registry, public, _seen) = registry_with_prompt_result(
            json!({"behavior": "allow", "updatedInput": {"file_path": "note.txt"}}),
            true,
        );
        let input = json!({"file_path": "note.txt"});
        let p = params("Read", &input, Some("toolu_error"), None);
        let error = can_use_tool_with_registry(
            &registry,
            &public,
            &p,
            &mut || PermissionDecision::NeedsApproval,
            || false,
        )
        .expect_err("an MCP tool error must not be accepted as an approval");
        assert!(matches!(error, CanUseToolError::ToolCall(_)));
        assert!(
            error
                .message()
                .contains("MCP permission prompt tool failed")
        );
    }

    #[test]
    fn live_adapter_surfaces_a_registry_call_error_as_tool_call() {
        let (registry, _public, _seen) =
            registry_with_prompt_tool(json!({"behavior": "deny", "message": "no"}));
        // Name the prompt tool by something the registry does not hold, so the
        // registry's own `unknown MCP tool` error is the call failure.
        let mut invoker =
            McpRegistryPermissionPrompt::new(Arc::clone(&registry), "mcp__nope__gone");
        let input = json!({});
        let p = params("Bash", &input, None, None);
        let error =
            allow_run(&mut invoker, &p, &mut || PermissionDecision::NeedsApproval).unwrap_err();
        assert!(matches!(error, CanUseToolError::ToolCall(_)));
    }

    #[test]
    fn can_use_tool_with_registry_drives_the_wired_entry_point() {
        // The exact function `main.rs`'s dispatch calls: a would-ask decision
        // routes through the live registry, and a policy allow never prompts.
        let (registry, public, seen) = registry_with_prompt_tool(json!({
            "behavior": "allow",
            "updatedInput": {"command": "ls -la"},
        }));
        let input = json!({"command": "ls"});
        let p = params("Bash", &input, Some("toolu_1"), None);
        let answer = can_use_tool_with_registry(
            &registry,
            &public,
            &p,
            &mut || PermissionDecision::NeedsApproval,
            || false,
        )
        .unwrap();
        assert_eq!(answer.decision(), PermissionDecision::Allow);
        assert_eq!(answer.updated_input(), Some(&json!({"command": "ls -la"})));
        assert_eq!(seen.lock().unwrap().len(), 1);

        // A policy allow short-circuits before the registry is touched.
        let p_allow = params("Bash", &input, None, None);
        let answer = can_use_tool_with_registry(
            &registry,
            &public,
            &p_allow,
            &mut || PermissionDecision::Allow,
            || false,
        )
        .unwrap();
        assert_eq!(answer, CanUseToolAnswer::Policy(PermissionDecision::Allow));
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "an allow passthrough must not call the prompt tool"
        );
    }
}
