
//! ToolSearch: fetch full schemas for deferred tools so they can be called.
//!
//! Ported from `src/tools/ToolSearchTool/ToolSearchTool.ts` (472 lines) plus
//! `src/tools/ToolSearchTool/prompt.ts` and `constants.ts`. The schema and both
//! prompt/description strings below were **measured**, not translated by eye:
//! `bun .tmp-vim-probe/small-tools-probe.ts` printed this tool's real
//! `zodToJsonSchema(tool.inputSchema)` and `await tool.prompt(...)` on this
//! machine (bun 1.4.0, zod 4.3.6). The captured JSON is copied into
//! [`input_schema`] and [`TOOL_SEARCH_PROMPT`] verbatim.
//!
//! ## What the tool does
//!
//! MCP tools and anything flagged `shouldDefer` are advertised to the model by
//! *name only* — no parameter schema, so they cannot be invoked until this tool
//! hands the schema back (`prompt.ts:27-51`, and the deferral predicate
//! `isDeferredTool` at `prompt.ts:62-108`). A call is therefore a lookup over
//! the session's own tool pool, which this module cannot reach by itself: the
//! pool, each tool's description text and the pending-MCP-server list all come
//! in as parameters. That keeps the module self-contained and lets the caller
//! pass exactly the arrays legacy reads from `options.tools` / `getAppState()`.
//!
//! ## Schema/text fidelity notes
//!
//! * `max_results` appears in the advertised `required` list even though it is
//!   `.optional().default(5)` (`ToolSearchTool.ts:28-32`). That is not a bug in
//!   this port: zod v4's `toJSONSchema` marks a defaulted key required because
//!   the *output* always carries it. The probe printed
//!   `"required": ["query","max_results"]`, so [`input_schema`] keeps both. At
//!   runtime an omitted `max_results` is still legal, so [`input_fields`]
//!   reports only `query` required — otherwise Rust would reject a call legacy
//!   accepts. The split is deliberate and both sides carry a citation.
//! * The `$schema` key the probe prints is dropped, matching the convention
//!   documented at [`crate::tools::agent_tool::input_schema`] and
//!   `rust/tools/task_store.rs:854`; `src/utils/api.ts:157-177` does copy it
//!   onto the wire, so this is a pre-existing repo-wide choice, not a new one.
//! * Result *ordering* is the caller's problem in one respect: legacy scores
//!   `deferredTools` in pool order and `Array.prototype.sort` is
//!   specification-stable, so equal-scoring tools come back in pool order. The
//!   sort here is likewise input-order-preserving, so passing the pool in the
//!   order [`crate::tools`] advertises it reproduces legacy exactly. Nothing
//!   here assumes a particular declaration order.
//! * `mapToolResultToToolResultBlockParam` (`ToolSearchTool.ts:444-470`) returns
//!   an array of `tool_reference` content blocks when there are matches, and a
//!   plain string when there are none. That is a *block-level* shape, so it
//!   cannot travel through the string-returning executor;
//!   [`map_tool_result_to_block`] is the seam for whoever wires the result
//!   blocks.
use serde_json::{Value, json};

/// `TOOL_SEARCH_TOOL_NAME` (`src/tools/ToolSearchTool/constants.ts:1`).
pub const TOOL_SEARCH_TOOL_NAME: &str = "ToolSearch";

/// `maxResultSizeChars: 100_000` (`ToolSearchTool.ts:315`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TOOL_SEARCH_MAX_RESULT_SIZE_CHARS: usize = 100_000;
/// Upper bound on a single search query. The provider-facing schema has no
/// length limit, so a malformed model call could otherwise force lowercasing,
/// tokenization, and repeated substring scans over an arbitrarily large string.
pub const TOOL_SEARCH_MAX_QUERY_CHARS: usize = 8_192;

/// `PROMPT_HEAD` (`prompt.ts:27-29`) — includes the blank line that follows it.
pub const PROMPT_HEAD: &str =
    "Fetches full schema definitions for deferred tools so they can be called.\n\n";

/// The `'tst'`-delta branch of `getToolLocationHint` (`prompt.ts:35-42`), used
/// when the deferred list is announced through system-reminder attachments.
pub const TOOL_LOCATION_HINT_DELTA: &str =
    "Deferred tools appear by name in <system-reminder> messages.";

/// The default branch of `getToolLocationHint` (`prompt.ts:41`) — the
/// pre-gate behaviour, with a `<available-deferred-tools>` block prepended.
/// This is the one the probe printed on this machine, because
/// `isDeferredToolsDeltaEnabled` needs `USER_TYPE === 'ant'` or growthbook
/// `tengu_glacier_2xr`, which defaults false (`prompt.ts:36-39`).
pub const TOOL_LOCATION_HINT_PREPENDED: &str =
    "Deferred tools appear by name in <available-deferred-tools> messages.";

/// `PROMPT_TAIL` (`prompt.ts:44-51`). Verbatim, em-dashes and all; it starts
/// with the space that follows the location hint.
pub const PROMPT_TAIL: &str = " Until fetched, only the name is known — there is no parameter schema, so the tool cannot be invoked. This tool takes a query, matches it against the deferred tool list, and returns the matched tools' complete JSONSchema definitions inside a <functions> block. Once a tool's schema appears in that result, it is callable exactly like any tool defined at the top of the prompt.\n\nResult format: each matched tool appears as one <function>{\"description\": \"...\", \"name\": \"...\", \"parameters\": {...}}</function> line inside the <functions> block — the same encoding as the tool list at the top of this prompt.\n\nQuery forms:\n- \"select:Read,Edit,Grep\" — fetch these exact tools by name\n- \"notebook jupyter\" — keyword search, up to max_results best matches\n- \"+slack send\" — require \"slack\" in the name, rank by remaining terms";

/// `getPrompt()` (`prompt.ts:119-121`) for a chosen announcement style.
///
/// The argument mirrors `isDeferredToolsDeltaEnabled()`: `true` when deferred
/// tools are announced by name in `<system-reminder>` messages, `false` for the
/// `<available-deferred-tools>` block. The caller passes the gate; this module
/// does not read feature flags.
pub fn prompt(delta_announce: bool) -> String {
    let hint = if delta_announce {
        TOOL_LOCATION_HINT_DELTA
    } else {
        TOOL_LOCATION_HINT_PREPENDED
    };
    format!("{PROMPT_HEAD}{hint}{PROMPT_TAIL}")
}

/// The measured prompt with the default (non-delta) hint. `description()` and
/// `prompt()` return the same string (`ToolSearchTool.ts:316-321`), so this is
/// both fields on the wire.
pub const TOOL_SEARCH_PROMPT: &str = "Fetches full schema definitions for deferred tools so they can be called.\n\nDeferred tools appear by name in <available-deferred-tools> messages. Until fetched, only the name is known — there is no parameter schema, so the tool cannot be invoked. This tool takes a query, matches it against the deferred tool list, and returns the matched tools' complete JSONSchema definitions inside a <functions> block. Once a tool's schema appears in that result, it is callable exactly like any tool defined at the top of the prompt.\n\nResult format: each matched tool appears as one <function>{\"description\": \"...\", \"name\": \"...\", \"parameters\": {...}}</function> line inside the <functions> block — the same encoding as the tool list at the top of this prompt.\n\nQuery forms:\n- \"select:Read,Edit,Grep\" — fetch these exact tools by name\n- \"notebook jupyter\" — keyword search, up to max_results best matches\n- \"+slack send\" — require \"slack\" in the name, rank by remaining terms";

/// The advertised `input_schema`, copied from the probe output of
/// `zodToJsonSchema(ToolSearchTool.inputSchema)` minus the `$schema` key.
/// Description texts are verbatim from `ToolSearchTool.ts:23-32`.
pub fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "Query to find deferred tools. Use \"select:<tool_name>\" for direct selection, or keywords to search."
            },
            "max_results": {
                "default": 5,
                "description": "Maximum number of results to return (default: 5)",
                "type": "number"
            }
        },
        "required": ["query", "max_results"],
        "additionalProperties": false
    })
}

/// Runtime key sets: `query` is the only key an omitted call can be missing,
/// because `max_results` carries a zod default. See the module doc for why this
/// differs from [`input_schema`]'s advertised `required`.
pub const REQUIRED_FIELDS: &[&str] = &["query"];
/// Optional runtime keys.
pub const OPTIONAL_FIELDS: &[&str] = &["max_results"];

/// The output object legacy builds in `buildSearchResult`
/// (`ToolSearchTool.ts:110-126`) and validates against `outputSchema`
/// (`:37-44`). `pending_mcp_servers` is omitted unless non-empty, matching the
/// conditional spread at `:121-123`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolSearchOutput {
    pub matches: Vec<String>,
    pub query: String,
    pub total_deferred_tools: usize,
    pub pending_mcp_servers: Vec<String>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl ToolSearchOutput {
    /// The `{ data: ... }` payload as JSON, in the shape `outputSchema`
    /// describes.
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "matches": self.matches,
            "query": self.query,
            "total_deferred_tools": self.total_deferred_tools,
        });
        if !self.pending_mcp_servers.is_empty() {
            value["pending_mcp_servers"] = json!(self.pending_mcp_servers);
        }
        value
    }

    /// `mapToolResultToToolResultBlockParam` (`ToolSearchTool.ts:444-470`).
    ///
    /// With no matches the content is a plain string — `No matching deferred
    /// tools found`, plus the still-connecting-servers sentence when the caller
    /// reported pending servers (`:448-460`). With matches it is an array of
    /// `tool_reference` blocks, which the provider expands into real schemas
    /// (`:462-469`).
    pub fn tool_result_content(&self) -> Value {
        if self.matches.is_empty() {
            let mut text = "No matching deferred tools found".to_owned();
            if !self.pending_mcp_servers.is_empty() {
                text.push_str(&format!(
                    ". Some MCP servers are still connecting: {}. Their tools will become available shortly — try searching again.",
                    self.pending_mcp_servers.join(", ")
                ));
            }
            return Value::String(text);
        }
        Value::Array(
            self.matches
                .iter()
                .map(|name| json!({"type": "tool_reference", "tool_name": name}))
                .collect(),
        )
    }

    /// The whole `tool_result` block for `tool_use_id`.
    pub fn map_tool_result_to_block(&self, tool_use_id: &str) -> Value {
        json!({
            "type": "tool_result",
            "tool_use_id": tool_use_id,
            "content": self.tool_result_content(),
        })
    }
}

/// One entry of the searchable pool.
///
/// The caller builds these from the session's tools: `name` and `aliases` are
/// the tool's advertised name plus its legacy `aliases`, `deferred` is
/// `isDeferredTool(tool)` (`prompt.ts:62-108`), `description` is the text
/// `tool.prompt()` returns (which is what legacy memoizes and scores against,
/// `ToolSearchTool.ts:66-86`), and `search_hint` is `tool.searchHint`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchableTool {
    pub name: String,
    pub description: String,
    pub search_hint: Option<String>,
    pub deferred: bool,
    pub aliases: Vec<String>,
}

impl SearchableTool {
    /// Convenience for a tool with no hints or aliases.
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            search_hint: None,
            deferred: true,
            aliases: Vec::new(),
        }
    }

    pub fn with_deferred(mut self, deferred: bool) -> Self {
        self.deferred = deferred;
        self
    }

    pub fn with_search_hint(mut self, hint: impl Into<String>) -> Self {
        self.search_hint = Some(hint.into());
        self
    }

    pub fn with_aliases(mut self, aliases: &[&str]) -> Self {
        self.aliases = aliases.iter().map(|alias| (*alias).to_owned()).collect();
        self
    }

    /// `toolMatchesName` (`src/Tool.ts`): a name matches the tool itself or any
    /// alias, **case-sensitively** — legacy compares with `===` and
    /// `Array#includes`, no lowercasing. Only the keyword fast path in
    /// [`search_tools_with_keywords`] is case-insensitive.
    fn matches_name(&self, name: &str) -> bool {
        self.name == name || self.aliases.iter().any(|alias| alias == name)
    }
}

/// `parseToolName` (`ToolSearchTool.ts:132-161`).
///
/// MCP names lose the `mcp__` prefix and split on `__` then `_`; regular names
/// split on camel-case boundaries and underscores. `full` is the joined,
/// space-separated form used only as a scoring fallback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedToolName {
    pub parts: Vec<String>,
    pub full: String,
    pub is_mcp: bool,
}

/// The character class JS calls `\w` (without the `u` flag): ASCII alphanumerics
/// and `_`. Everything else, including non-ASCII letters, is a word boundary.
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `new RegExp('\\b' + escapeRegExp(term) + '\\b').test(text)`
/// (`ToolSearchTool.ts:167-175`, `escapeRegExp` at
/// `src/utils/stringUtils.ts`, and the `.test` calls at `:248-250`, `:283-289`).
///
/// Implemented as a literal substring scan plus boundary checks rather than a
/// compiled regex, so no query term can be interpreted as pattern syntax —
/// `escapeRegExp` exists for exactly that reason, and dropping the escape step
/// is what makes this equivalent. Both sides of each `\b` are decided from the
/// text: a boundary exists where a word character meets a non-word character,
/// with the start/end of the string counting as non-word.
fn term_matches_with_boundaries(term: &str, text: &str) -> bool {
    if term.is_empty() {
        // `queryTerms` filters empty strings out before this is reached
        // (`ToolSearchTool.ts:218`), so an empty term can only arrive from a
        // hand-built call. `\b\b` against any text matches at a boundary only;
        // treat it as no match, which is what the empty pattern would score.
        return false;
    }
    let first_word = is_word_char(term.chars().next().unwrap_or(' '));
    let last_word = is_word_char(term.chars().last().unwrap_or(' '));
    for (offset, _) in text.match_indices(term) {
        let before_word = text[..offset].chars().next_back().is_some_and(is_word_char);
        let after_word = text[offset + term.len()..]
            .chars()
            .next()
            .is_some_and(is_word_char);
        if before_word != first_word && after_word != last_word {
            return true;
        }
    }
    false
}

fn parse_tool_name(name: &str) -> ParsedToolName {
    if let Some(stripped) = name.strip_prefix("mcp__") {
        let without_prefix = stripped.to_lowercase();
        let parts: Vec<String> = without_prefix
            .split("__")
            .flat_map(|segment| segment.split('_'))
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect();
        let full = without_prefix.replace("__", " ").replace("_", " ");
        return ParsedToolName {
            parts,
            full,
            is_mcp: true,
        };
    }

    // CamelCase -> spaces, then underscores -> spaces, then split on whitespace.
    // `/([a-z])([A-Z])/g` is ASCII-lowercase-to-ASCII-uppercase only: a digit
    // before an uppercase letter does *not* split, so "EditV2Cell" yields
    // ["edit","v2cell"], not ["edit","v2","cell"].
    let mut spaced = String::with_capacity(name.len() + 8);
    let mut previous_was_lower = false;
    for c in name.chars() {
        if c.is_ascii_uppercase() && previous_was_lower {
            spaced.push(' ');
        }
        previous_was_lower = c.is_ascii_lowercase();
        spaced.push(c);
    }
    let parts: Vec<String> = spaced
        .replace('_', " ")
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let full = parts.join(" ");
    ParsedToolName {
        parts,
        full,
        is_mcp: false,
    }
}

/// Legacy's description cache (`ToolSearchTool.ts:66-100`) is a lodash memoize
/// keyed by tool name plus an invalidation check on the deferred-name set. The
/// Rust port takes descriptions from the caller's [`SearchableTool`] instead of
/// calling a live `prompt()`, so the cache has nothing to memoize: it would
/// store strings the caller already holds, keyed by a name that is right there.
/// Dropping it changes no observable behaviour — `clearToolSearchDescriptionCache`
/// exists only to keep that cache honest.
fn description_for(pool: &[SearchableTool], name: &str) -> String {
    pool.iter()
        .find(|tool| tool.name == name)
        .map(|tool| tool.description.to_lowercase())
        .unwrap_or_default()
}

fn search_hint_for(pool: &[SearchableTool], name: &str) -> String {
    pool.iter()
        .find(|tool| tool.name == name)
        .and_then(|tool| tool.search_hint.as_deref())
        .map(|hint| hint.to_lowercase())
        .unwrap_or_default()
}

/// `searchToolsWithKeywords` (`ToolSearchTool.ts:186-302`).
#[allow(clippy::too_many_arguments)]
pub fn search_tools_with_keywords(
    query: &str,
    deferred: &[&SearchableTool],
    pool: &[SearchableTool],
    max_results: usize,
) -> Vec<String> {
    let query_lower = query.to_lowercase();
    let query_lower = query_lower.trim();

    // Fast path: a bare tool name is a direct hit, checked against the deferred
    // set first and then the whole pool (`:199-204`).
    if let Some(hit) = deferred
        .iter()
        .find(|tool| tool.name.to_lowercase() == query_lower)
        .copied()
        .or_else(|| {
            pool.iter()
                .find(|tool| tool.name.to_lowercase() == query_lower)
        })
    {
        return vec![hit.name.clone()];
    }

    // A query that is itself an MCP prefix selects by prefix (`:208-216`).
    if query_lower.starts_with("mcp__") && query_lower.chars().count() > 5 {
        let prefix_matches: Vec<String> = deferred
            .iter()
            .filter(|tool| tool.name.to_lowercase().starts_with(query_lower))
            .take(max_results)
            .map(|tool| tool.name.clone())
            .collect();
        if !prefix_matches.is_empty() {
            return prefix_matches;
        }
    }

    let query_terms: Vec<String> = query_lower
        .split_whitespace()
        .map(str::to_owned)
        .filter(|term| !term.is_empty())
        .collect();

    // `+term` pins a term; everything else only scores (`:220-229`).
    let mut required_terms: Vec<String> = Vec::new();
    let mut optional_terms: Vec<String> = Vec::new();
    for term in &query_terms {
        if term.len() > 1 && term.as_bytes()[0] == b'+' {
            required_terms.push(term[1..].to_owned());
        } else {
            optional_terms.push(term.clone());
        }
    }

    let all_scoring_terms: Vec<String> = if required_terms.is_empty() {
        query_terms.clone()
    } else {
        required_terms
            .iter()
            .chain(optional_terms.iter())
            .cloned()
            .collect()
    };

    let mut candidates: Vec<&SearchableTool> = Vec::new();
    if required_terms.is_empty() {
        candidates.extend(deferred.iter().copied());
    } else {
        for tool in deferred.iter().copied() {
            let parsed = parse_tool_name(&tool.name);
            let description = description_for(pool, &tool.name);
            let hint = search_hint_for(pool, &tool.name);
            let matches_all = required_terms.iter().all(|term| {
                parsed.parts.iter().any(|part| part == term)
                    || parsed.parts.iter().any(|part| part.contains(term.as_str()))
                    || term_matches_with_boundaries(term, &description)
                    || (!hint.is_empty() && term_matches_with_boundaries(term, &hint))
            });
            if matches_all {
                candidates.push(tool);
            }
        }
    }

    let mut scored: Vec<(String, i64)> = Vec::new();
    for tool in candidates {
        let parsed = parse_tool_name(&tool.name);
        let description = description_for(pool, &tool.name);
        let hint = search_hint_for(pool, &tool.name);
        let mut score = 0i64;
        for term in &all_scoring_terms {
            if parsed.parts.iter().any(|part| part == term) {
                score += if parsed.is_mcp { 12 } else { 10 };
            } else if parsed.parts.iter().any(|part| part.contains(term.as_str())) {
                score += if parsed.is_mcp { 6 } else { 5 };
            }
            if score == 0 && parsed.full.contains(term.as_str()) {
                score += 3;
            }
            if !hint.is_empty() && term_matches_with_boundaries(term, &hint) {
                score += 4;
            }
            if term_matches_with_boundaries(term, &description) {
                score += 2;
            }
        }
        scored.push((tool.name.clone(), score));
    }

    scored.retain(|(_, score)| *score > 0);
    // Stable descending sort: equal scores keep pool order, as V8's
    // specification-stable `Array#sort` does (`:297-301`).
    scored.sort_by(|a, b| b.1.cmp(&a.1));
    scored
        .into_iter()
        .take(max_results)
        .map(|(name, _)| name)
        .collect()
}

/// The `select:` branch of `call` (`ToolSearchTool.ts:358-406`).
///
/// Comma-separated, trimmed, and matched **case-sensitively** against each
/// tool's own name or its `aliases`, because `findToolByName` goes through
/// `toolMatchesName`, which compares with `===` and `Array#includes`. Only the
/// keyword fast path in [`search_tools_with_keywords`] lowercases.
///
/// Returns the found names (de-duplicated, in request order) and the missing
/// ones. A request with nothing found is not an error: legacy returns an empty
/// match list plus any pending servers (`:383-395`).
///
/// A name absent from the deferred set but present in the full pool is still
/// returned — the tool is already loaded, so selecting it is the harmless no-op
/// the comment at `:360-362` describes.
pub fn select_tools(
    requested_raw: &str,
    deferred: &[&SearchableTool],
    pool: &[SearchableTool],
) -> (Vec<String>, Vec<String>) {
    let mut found: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for requested in requested_raw
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let hit = deferred
            .iter()
            .find(|tool| tool.matches_name(requested))
            .copied()
            .or_else(|| pool.iter().find(|tool| tool.matches_name(requested)));
        match hit {
            // `if (!found.includes(tool.name)) found.push(tool.name)` — the
            // dedupe keeps the first occurrence only.
            Some(tool) if !found.iter().any(|name| name == &tool.name) => {
                found.push(tool.name.clone());
            }
            Some(_) => {}
            None => missing.push(requested.to_owned()),
        }
    }
    (found, missing)
}

/// True when `query` opens with `select:` (case-insensitive), and the remainder
/// if so. `/^select:(.+)$/i` (`ToolSearchTool.ts:363`) requires at least one
/// character after the colon, so a bare `"select:"` is *not* a select query and
/// falls through to keyword search.
///
/// The regex also has no `s` or `m` flag, so `.` cannot cross a line
/// terminator and `$` means end-of-input only: `"select:Read\n"` and
/// `"select:A\nB"` **do not** match and legacy runs them through keyword
/// search instead. That is observable for a model that trailing-newlines its
/// argument, so it is reproduced rather than trimmed away.
pub fn parse_select_query(query: &str) -> Option<&str> {
    const PREFIX: &[u8; 7] = b"select:";
    if query.len() < PREFIX.len() {
        return None;
    }
    // Panic guard for `split_at`: offset 7 may land inside a multi-byte code
    // point. Such a query cannot carry the 7-byte ASCII prefix, so bailing here
    // and bailing on the prefix comparison decide the same thing.
    if !query.is_char_boundary(PREFIX.len()) {
        return None;
    }
    let (prefix, rest) = query.split_at(PREFIX.len());
    if !prefix
        .as_bytes()
        .iter()
        .zip(PREFIX)
        .all(|(byte, want)| byte.eq_ignore_ascii_case(want))
    {
        return None;
    }
    let crosses_line = rest
        .chars()
        .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'));
    (!rest.is_empty() && !crosses_line).then_some(rest)
}

/// The whole `call` body (`ToolSearchTool.ts:328-434`).
///
/// `deferred` is the subset of `pool` for which `isDeferredTool` holds, kept as
/// a separate slice because legacy builds it by filtering the pool and every
/// later step depends on that order. `pending_mcp_servers` is the caller's
/// `appState.mcp.clients.filter(c => c.type === 'pending').map(s => s.name)`
/// (`:335-339`), used only when nothing matched.
pub fn run(
    query: &str,
    max_results: usize,
    pool: &[SearchableTool],
    deferred: &[&SearchableTool],
    pending_mcp_servers: &[String],
) -> ToolSearchOutput {
    let total_deferred_tools = deferred.len();
    let pending = |matches: &[String]| -> Vec<String> {
        if matches.is_empty() {
            pending_mcp_servers.to_vec()
        } else {
            Vec::new()
        }
    };

    if let Some(requested) = parse_select_query(query) {
        let (found, _missing) = select_tools(requested, deferred, pool);
        return ToolSearchOutput {
            matches: found.clone(),
            query: query.to_owned(),
            total_deferred_tools,
            pending_mcp_servers: pending(&found),
        };
    }

    let matches = search_tools_with_keywords(query, deferred, pool, max_results);
    ToolSearchOutput {
        pending_mcp_servers: pending(&matches),
        matches,
        query: query.to_owned(),
        total_deferred_tools,
    }
}

/// The wire definition: `name`, and a description that is the prompt string
/// (`ToolSearchTool.ts:316-321` — both return `getPrompt()`).
pub fn definition(delta_announce: bool) -> crate::tools::ToolDefinition {
    crate::tools::ToolDefinition::new(
        TOOL_SEARCH_TOOL_NAME,
        prompt(delta_announce),
        input_schema(),
    )
}

// ---------------------------------------------------------------------------
// The advertisement gate
// ---------------------------------------------------------------------------
//
// Legacy appends `ToolSearchTool` to `getAllBaseTools()` behind
// `isToolSearchEnabledOptimistic()` (`src/tools.ts:249`). That predicate is the
// *conjunction* of two halves and lives here as one function so the insertion
// site cannot use only half of it:
//
//   * the **mode** half — `getToolSearchMode() != 'standard'`
//     (`src/utils/toolSearch.ts:270-280`), which covers the
//     `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS` kill switch and the
//     `ENABLE_TOOL_SEARCH` / `auto:N` cascade; and
//   * the **proxy** half — `!ENABLE_TOOL_SEARCH && getAPIProvider() ==
//     'firstParty' && !isFirstPartyAnthropicBaseUrl()` (`:282-295`), which drops
//     the tool on a first-party provider whose `ANTHROPIC_BASE_URL` points at a
//     third-party proxy that would 400 the `tool_reference` blocks.
//
// The measured proof that BOTH halves decide the advertised count is
// `.tmp-vim-probe/tools-oracle.ts` run under bun: 23 base / 21 preset in a shell
// that exports `ANTHROPIC_BASE_URL` (the proxy half is false), 24 / 22 with it
// unset (the proxy half is true). The repo measured this backwards for two
// rounds — leaving `ToolSearch` out of the CLI is correct **only** in the
// proxy-exported cell, and only when `ENABLE_TOOL_SEARCH` is also unset.
//
// This is the one definition of the gate. `tools::mod` re-exports the free
// `tool_search_enabled_optimistic_for` as a thin wrapper so its existing caller
// surface is unchanged; nothing should re-implement the cascade.

/// `ENABLE_TOOL_SEARCH` — the explicit override/assertion variable
/// (`src/utils/toolSearch.ts:174`, `:288`).
pub const ENABLE_TOOL_SEARCH_ENV: &str = "ENABLE_TOOL_SEARCH";
/// `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS` — the beta kill switch
/// (`src/utils/toolSearch.ts:181`).
pub const DISABLE_EXPERIMENTAL_BETAS_ENV: &str = "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS";

/// Legacy `ToolSearchMode` (`src/utils/toolSearch.ts:161`). Defined here rather
/// than reusing [`crate::mcp::ToolSearchMode`] because `mcp` is a heavy module
/// and this leaf owns the cascade; the two are the same three variants and both
/// are pinned by the same legacy matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolSearchMode {
    /// `'tst'`: deferred tools are discovered via `ToolSearchTool`.
    Tst,
    /// `'tst-auto'`: defer only when the deferred pool exceeds a threshold.
    TstAuto,
    /// `'standard'`: tool search disabled, every tool exposed inline.
    Standard,
}

/// `isEnvTruthy` (`src/utils/envUtils.ts:32-37`): `1|true|yes|on` after
/// lowercase + trim.
fn is_env_truthy(raw: Option<&str>) -> bool {
    raw.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// `isEnvDefinedFalsy` (`src/utils/envUtils.ts:39-47`): `0|false|no|off` after
/// lowercase + trim; undefined and the empty string are *not* falsy.
fn is_env_defined_falsy(raw: Option<&str>) -> bool {
    raw.is_some_and(|value| {
        !value.is_empty()
            && matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
    })
}

/// `parseAutoPercentage` (`src/utils/toolSearch.ts:55-70`): parse `auto:N` and
/// clamp N to 0-100. `parseInt` semantics: leading whitespace and an explicit
/// sign are accepted, a digitless tail is `None`.
fn parse_auto_percentage(value: &str) -> Option<i64> {
    let rest = value.strip_prefix("auto:")?;
    let rest = rest.trim_start();
    let (negative, digits) = match rest.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, rest.strip_prefix('+').unwrap_or(rest)),
    };
    let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let magnitude = digits.parse::<i64>().unwrap_or(i64::MAX);
    let parsed = if negative { -magnitude } else { magnitude };
    Some(parsed.clamp(0, 100))
}

/// `getToolSearchMode()` (`src/utils/toolSearch.ts:170-198`) as a pure function
/// over the two environment values it reads. Read the legacy cascade: the kill
/// switch wins over everything; `auto:0` → `tst`, `auto:100` → `standard`; any
/// other `auto`/`auto:N` prefix → `tst-auto`; truthy → `tst`; defined-falsy →
/// `standard`; unset/empty → `tst` (the "always defer MCP" default).
pub fn tool_search_mode(
    disable_experimental_betas: Option<&str>,
    enable_tool_search: Option<&str>,
) -> ToolSearchMode {
    if is_env_truthy(disable_experimental_betas) {
        return ToolSearchMode::Standard;
    }
    let auto_percent = enable_tool_search
        .filter(|value| !value.is_empty())
        .and_then(parse_auto_percentage);
    if auto_percent == Some(0) {
        return ToolSearchMode::Tst;
    }
    if auto_percent == Some(100) {
        return ToolSearchMode::Standard;
    }
    if matches!(enable_tool_search, Some(value) if value == "auto" || value.starts_with("auto:")) {
        return ToolSearchMode::TstAuto;
    }
    if is_env_truthy(enable_tool_search) {
        return ToolSearchMode::Tst;
    }
    if is_env_defined_falsy(enable_tool_search) {
        return ToolSearchMode::Standard;
    }
    ToolSearchMode::Tst
}

/// Host half of `isFirstPartyAnthropicBaseUrl` (`src/utils/model/providers.ts:25-40`).
///
/// Legacy: `new URL(baseUrl).host`, then `allowedHosts.includes(host)` with
/// `['api.anthropic.com']` (plus `api-staging.anthropic.com` when `USER_TYPE ===
/// 'ant'`). `base_url` here is the *resolved* `ANTHROPIC_BASE_URL` (`None` or
/// `Some("")` is legacy's unset → first-party). A URL that does not parse is
/// legacy's `catch { return false }`.
///
/// The host is taken with the real URL parser, matching `THROW`-vs-host
/// semantics measured from `new URL` (`.tmp-vim-probe/host-oracle.ts`). A naive
/// `split(':')`/`split('/')` scanner is wrong on two measured inputs:
/// `https://api.anthropic.com/v1` (path segment, not host) and
/// `https://USER:PASS@api.anthropic.com/x` (the userinfo is not the host) — both
/// mis-called first-party by the previous hand-rolled split. The `.host` includes
/// the port, so `https://api.anthropic.com:443/v1` is first-party and
/// `http://127.0.0.1:15721` (a port after the host) is not.
pub fn is_first_party_anthropic_base_url(
    base_url: Option<&str>,
    user_type_env: Option<&str>,
) -> bool {
    let Some(raw) = base_url else {
        return true;
    };
    if raw.is_empty() {
        return true;
    }
    let Ok(parsed) = reqwest::Url::parse(raw) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    // `new URL(baseUrl).host` carries the port when the URL spells one;
    // `api.anthropic.com:443` is still the first-party host. Rebuild the
    // authority string the way JS `.host` does.
    let authority = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    if authority == "api.anthropic.com:443" || authority == "api.anthropic.com" {
        return true;
    }
    if user_type_env == Some("ant")
        && (authority == "api-staging.anthropic.com"
            || authority == "api-staging.anthropic.com:443")
    {
        return true;
    }
    false
}

/// `isToolSearchEnabledOptimistic()` (`src/utils/toolSearch.ts:270-323`), pure
/// over every input it reads.
///
/// * `disable_betas_env` / `enable_tool_search_env` are the two variables behind
///   [`tool_search_mode`].
/// * `api_provider` is `getAPIProvider()` (`src/utils/model/providers.ts:6-14`):
///   `"firstParty"`, `"bedrock"`, `"vertex"` or `"foundry"`.
/// * `anthropic_base_url` is the process `ANTHROPIC_BASE_URL` (`None` = unset).
/// * `user_type_env` is `USER_TYPE`.
pub fn tool_search_enabled_optimistic(
    disable_betas_env: Option<&str>,
    enable_tool_search_env: Option<&str>,
    api_provider: &str,
    anthropic_base_url: Option<&str>,
    user_type_env: Option<&str>,
) -> bool {
    if tool_search_mode(disable_betas_env, enable_tool_search_env) == ToolSearchMode::Standard {
        return false;
    }
    // The proxy half: a non-empty `ENABLE_TOOL_SEARCH` is the user asserting
    // their proxy forwards `tool_reference`, so it bypasses the guard.
    let explicitly_configured = enable_tool_search_env.is_some_and(|value| !value.is_empty());
    if explicitly_configured {
        return true;
    }
    // Vertex/Bedrock/Foundry keep their own endpoints and beta headers.
    if api_provider != "firstParty" {
        return true;
    }
    is_first_party_anthropic_base_url(anthropic_base_url, user_type_env)
}

/// [`tool_search_enabled_optimistic`] bound to the live process environment.
///
/// A leaf here in `tool_search` so both `main.rs` (via the `tools` re-exports)
/// and `mcp.rs` can call it; it is an env read, so it must never run inside the
/// pure `definitions_with_swarms` table builder.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn tool_search_advertised_from_env() -> bool {
    tool_search_enabled_optimistic(
        std::env::var(DISABLE_EXPERIMENTAL_BETAS_ENV)
            .ok()
            .as_deref(),
        std::env::var(ENABLE_TOOL_SEARCH_ENV).ok().as_deref(),
        &api_provider_from_env(),
        std::env::var("ANTHROPIC_BASE_URL").ok().as_deref(),
        std::env::var("USER_TYPE").ok().as_deref(),
    )
}

/// `getAPIProvider()` (`src/utils/model/providers.ts:6-14`): the three cloud
/// switches in order, anything else `firstParty`. Inlined here (rather than
/// calling `config::`'s resolution, which is settings-aware) because the legacy
/// predicate is a pure `process.env` read with no settings input.
pub(crate) fn api_provider_from_env() -> String {
    if is_env_truthy(std::env::var("CLAUDE_CODE_USE_BEDROCK").ok().as_deref()) {
        "bedrock".to_owned()
    } else if is_env_truthy(std::env::var("CLAUDE_CODE_USE_VERTEX").ok().as_deref()) {
        "vertex".to_owned()
    } else if is_env_truthy(std::env::var("CLAUDE_CODE_USE_FOUNDRY").ok().as_deref()) {
        "foundry".to_owned()
    } else {
        "firstParty".to_owned()
    }
}

/// Parse `max_results` the way `z.number().optional().default(5)` plus
/// `Array#slice` behaves: a fractional limit truncates toward zero and a
/// negative one yields an empty slice (`ToolSearchTool.ts:329`, `:212`, `:300`).
fn max_results_from(input: &Value) -> Result<usize, String> {
    match input.get("max_results") {
        None => Ok(5),
        Some(value) => match value.as_f64() {
            Some(number) if number.is_finite() => Ok(number.max(0.0).floor() as usize),
            Some(_) => Err("max_results must be a finite number".to_owned()),
            None => Err("max_results must be a number".to_owned()),
        },
    }
}

/// Execute a `ToolSearch` call.
///
/// Returns the search-result JSON (`outputSchema`'s shape) as the tool result
/// text. The provider-facing `tool_reference` blocks are built separately by
/// [`ToolSearchOutput::map_tool_result_to_block`], because they are content
/// blocks rather than a string.
pub fn execute(
    input: &Value,
    pool: &[SearchableTool],
    deferred: &[&SearchableTool],
    pending_mcp_servers: &[String],
) -> Result<String, String> {
    let query = input
        .get("query")
        .and_then(Value::as_str)
        .ok_or_else(|| "query must be a string".to_owned())?;
    if crate::session_memory::utf16_len(query) > TOOL_SEARCH_MAX_QUERY_CHARS {
        return Err(format!(
            "query exceeds the maximum length of {TOOL_SEARCH_MAX_QUERY_CHARS} characters"
        ));
    }
    let max_results = max_results_from(input)?;
    Ok(run(query, max_results, pool, deferred, pending_mcp_servers)
        .to_json()
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool() -> Vec<SearchableTool> {
        vec![
            SearchableTool::new("Read", "Read a file from the filesystem").with_deferred(false),
            SearchableTool::new(
                "mcp__slack__post_message",
                "Post a message to a Slack channel",
            )
            .with_search_hint("send a slack message"),
            SearchableTool::new("NotebookEdit", "Edit a Jupyter notebook cell"),
            SearchableTool::new("TodoWrite", "Write the session todo list"),
        ]
    }

    fn deferred_of(pool: &[SearchableTool]) -> Vec<&SearchableTool> {
        pool.iter().filter(|tool| tool.deferred).collect()
    }

    #[test]
    fn advertised_schema_is_the_measured_probe_output() {
        // Compared structurally against the JSON `small-tools-probe.ts` prints,
        // with the `$schema` key the repo drops.
        let schema = input_schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["query"]["type"], "string");
        assert_eq!(
            schema["properties"]["query"]["description"],
            "Query to find deferred tools. Use \"select:<tool_name>\" for direct selection, or keywords to search."
        );
        assert_eq!(schema["properties"]["max_results"]["type"], "number");
        assert_eq!(schema["properties"]["max_results"]["default"], 5);
        assert_eq!(
            schema["properties"]["max_results"]["description"],
            "Maximum number of results to return (default: 5)"
        );
        assert_eq!(schema["required"], json!(["query", "max_results"]));
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema.get("$schema").is_none());
    }

    #[test]
    fn prompt_is_head_plus_hint_plus_tail_and_matches_the_measured_text() {
        assert_eq!(prompt(false), TOOL_SEARCH_PROMPT);
        assert_eq!(TOOL_SEARCH_PROMPT, prompt(false));
        // The two hints are the only difference between the branches.
        let delta = prompt(true);
        assert!(delta.contains(TOOL_LOCATION_HINT_DELTA), "{delta}");
        assert!(!delta.contains("<available-deferred-tools>"), "{delta}");
        assert!(prompt(false).contains("<available-deferred-tools>"));
        // Head ends in a blank line and tail begins with the joining space.
        assert!(PROMPT_HEAD.ends_with("\n\n"));
        assert!(PROMPT_TAIL.starts_with(' '));
        assert!(prompt(false).starts_with(PROMPT_HEAD));
        assert!(prompt(false).ends_with("rank by remaining terms"));
        for marker in [
            "select:Read,Edit,Grep",
            "notebook jupyter",
            "+slack send",
            "<functions>",
        ] {
            assert!(prompt(false).contains(marker), "missing {marker}");
        }
        assert_eq!(
            definition(false).name,
            TOOL_SEARCH_TOOL_NAME,
            "definition name"
        );
        assert_eq!(definition(false).description, prompt(false));
    }

    #[test]
    fn parse_tool_name_splits_mcp_and_camel_case_the_way_legacy_does() {
        let mcp = parse_tool_name("mcp__slack__post_message");
        assert!(mcp.is_mcp);
        assert_eq!(mcp.parts, ["slack", "post", "message"]);
        assert_eq!(mcp.full, "slack post message");

        let camel = parse_tool_name("NotebookEdit");
        assert!(!camel.is_mcp);
        assert_eq!(camel.parts, ["notebook", "edit"]);
        assert_eq!(camel.full, "notebook edit");

        let snake = parse_tool_name("Task_output_v2");
        assert_eq!(snake.parts, ["task", "output", "v2"]);

        // A single word stays one part; an MCP name with no action part still
        // yields the server alone.
        assert_eq!(parse_tool_name("Read").parts, ["read"]);
        assert_eq!(parse_tool_name("mcp__github__").parts, ["github"]);
        assert!(!parse_tool_name("MCP__x__y").is_mcp);
    }

    #[test]
    fn boundary_matching_follows_js_word_class_not_unicode_words() {
        assert!(term_matches_with_boundaries("read", "please read this"));
        assert!(!term_matches_with_boundaries("read", "readonly mode"));
        assert!(term_matches_with_boundaries("read", "read-only"));
        // `_` is a word character in JS, so a trailing underscore is NOT a
        // boundary.
        assert!(!term_matches_with_boundaries("read", "read_only"));
        // Non-ASCII is not a word character, so it *is* a boundary.
        assert!(term_matches_with_boundaries("read", "读取 read"));
        // Regex metacharacters in a term stay literal (escapeRegExp parity).
        // A term ending in a non-word character needs a *word* character after
        // it, because the trailing `\b` asserts a boundary on that side too:
        // /\bc\+\b/ does not match "the c+ operator" (space follows), and /\b/
        // is not the "ends with punctuation" test a naive reader expects.
        assert!(!term_matches_with_boundaries("c+", "the c+ operator"));
        assert!(term_matches_with_boundaries("c++", "c++a"));
        assert!(!term_matches_with_boundaries("a.b", "axb"));
        assert!(term_matches_with_boundaries("a.b", "an a.b token"));
        // Term at the very start/end of the string still matches.
        assert!(term_matches_with_boundaries("slack", "slack"));
        assert!(term_matches_with_boundaries("slack", "slack send"));
    }

    #[test]
    fn exact_name_query_short_circuits_before_any_scoring() {
        let p = pool();
        let d = deferred_of(&p);
        // Case-insensitive hit in the deferred set.
        assert_eq!(
            search_tools_with_keywords("NOTEBOOKEDIT", &d, &p, 5),
            vec!["NotebookEdit".to_owned()]
        );
        // A loaded (non-deferred) tool is still returned: a harmless no-op.
        assert_eq!(
            search_tools_with_keywords("read", &d, &p, 5),
            vec!["Read".to_owned()]
        );
        // Trimmed first.
        assert_eq!(
            search_tools_with_keywords("  grep  ", &d, &p, 5),
            Vec::<String>::new()
        );
    }

    #[test]
    fn mcp_prefix_query_lists_matching_deferred_tools_up_to_the_limit() {
        let mut p = pool();
        p.push(SearchableTool::new(
            "mcp__slack__list_channels",
            "List Slack channels",
        ));
        let d = deferred_of(&p);
        let hits = search_tools_with_keywords("mcp__slack__", &d, &p, 5);
        assert_eq!(
            hits,
            vec![
                "mcp__slack__post_message".to_owned(),
                "mcp__slack__list_channels".to_owned(),
            ],
            "pool order is preserved"
        );
        assert_eq!(
            search_tools_with_keywords("mcp__slack__", &d, &p, 1),
            vec!["mcp__slack__post_message".to_owned()]
        );
        // A prefix with no deferred hit falls through to keyword scoring.
        assert!(
            search_tools_with_keywords("mcp__Linear__", &d, &p, 5).is_empty(),
            "nothing named linear in the pool"
        );
        // Exactly "mcp__" (length 5) is too short, per the legacy length guard.
        assert!(search_tools_with_keywords("mcp__", &d, &p, 5).is_empty());
    }

    #[test]
    fn keyword_scoring_ranks_name_parts_above_hint_above_description() {
        let p = pool();
        let d = deferred_of(&p);
        // "slack" is an exact name part (MCP -> +12) and also in the hint (+4)
        // and the description (+2).
        let hits = search_tools_with_keywords("slack", &d, &p, 5);
        assert_eq!(hits, vec!["mcp__slack__post_message".to_owned()]);
        // "message" scores 12+4+2 = 18 for the MCP tool.
        assert_eq!(
            search_tools_with_keywords("message", &d, &p, 5),
            vec!["mcp__slack__post_message".to_owned()]
        );
        // A description-only match still surfaces (NotebookEdit's "cell").
        assert_eq!(
            search_tools_with_keywords("jupyter", &d, &p, 5),
            vec!["NotebookEdit".to_owned()],
            "name part beats nothing else"
        );
        // "todo" hits TodoWrite's name part.
        assert_eq!(
            search_tools_with_keywords("todo", &d, &p, 5),
            vec!["TodoWrite".to_owned()]
        );
        // Nothing matches a term absent from names, hints and descriptions.
        assert!(search_tools_with_keywords("kubernetes", &d, &p, 5).is_empty());
    }

    #[test]
    fn plus_terms_filter_and_regular_terms_rank() {
        let mut p = pool();
        p.push(SearchableTool::new(
            "mcp__github__create_issue",
            "Create a GitHub issue",
        ));
        p.push(SearchableTool::new(
            "mcp__linear__send_message",
            "Send a Linear message",
        ));
        let d = deferred_of(&p);
        // "+slack" pins the server, "message" ranks.
        assert_eq!(
            search_tools_with_keywords("+slack message", &d, &p, 5),
            vec!["mcp__slack__post_message".to_owned()]
        );
        // A required term that matches CARRIES the tool even when another term
        // matches nothing: legacy scores across `allScoringTerms` and keeps any
        // tool with score > 0 (`ToolSearchTool.ts:267-298`), so `slack` alone
        // (+12, exact MCP part) is enough. Measured, not inferred --
        // `.tmp-vim-probe/ts-plus-oracle.ts` runs the real `ToolSearchTool.call`
        // over a fabricated pool and prints
        //   "+slack notebook" -> matches: ["mcp__slack__post_message"]
        // The previous assertion here demanded `.is_empty()`, which was a
        // misreading of the loop, not legacy behaviour; the Rust implementation
        // was already correct.
        assert_eq!(
            search_tools_with_keywords("+slack notebook", &d, &p, 5),
            vec!["mcp__slack__post_message".to_owned()],
            "a matching +term carries the tool past a non-matching term"
        );
        // Both slack tools survive a required term they share, ranked by the
        // optional term, pool order breaking the tie.
        p.push(SearchableTool::new(
            "mcp__slack__read_thread",
            "Read a Slack thread",
        ));
        let d = deferred_of(&p);
        let hits = search_tools_with_keywords("+slack", &d, &p, 5);
        assert_eq!(
            hits,
            vec![
                "mcp__slack__post_message".to_owned(),
                "mcp__slack__read_thread".to_owned(),
            ],
            "equal scores keep pool order"
        );
        // A bare "+" is an optional term, not a required one (`:224`).
        assert!(
            search_tools_with_keywords("+ message", &d, &p, 5)
                .contains(&"mcp__slack__post_message".to_owned())
        );
    }

    #[test]
    fn max_results_truncates_and_a_negative_limit_yields_nothing() {
        let p = pool();
        let d = deferred_of(&p);
        assert_eq!(max_results_from(&json!({})).unwrap(), 5);
        assert_eq!(max_results_from(&json!({"max_results": 2})).unwrap(), 2);
        assert_eq!(max_results_from(&json!({"max_results": 2.9})).unwrap(), 2);
        assert_eq!(max_results_from(&json!({"max_results": 0})).unwrap(), 0);
        assert_eq!(max_results_from(&json!({"max_results": -3})).unwrap(), 0);
        assert!(max_results_from(&json!({"max_results": "5"})).is_err());
        assert_eq!(
            search_tools_with_keywords("message", &d, &p, 0),
            Vec::<String>::new()
        );
    }

    #[test]
    fn select_branch_resolves_names_and_reports_missing_ones() {
        let p = pool();
        let d = deferred_of(&p);
        let (found, missing) = select_tools("mcp__slack__post_message, NotebookEdit ,Nope", &d, &p);
        assert_eq!(
            found,
            vec![
                "mcp__slack__post_message".to_owned(),
                // `findToolByName` is case-sensitive, so ` NotebookEdit ` with
                // a capital N matches; the trimmed name is the tool's own.
                "NotebookEdit".to_owned(),
            ]
        );
        assert_eq!(missing, vec!["Nope".to_owned()]);
        // Duplicate requests collapse to one entry.
        let (dupes, _) = select_tools("NotebookEdit,NotebookEdit", &d, &p);
        assert_eq!(dupes, vec!["NotebookEdit".to_owned()]);
        // A loaded tool can be "selected" too — the fall-through to the full
        // pool makes it a no-op rather than a miss.
        let (loaded, _) = select_tools("Read", &d, &p);
        assert_eq!(loaded, vec!["Read".to_owned()]);
        // An alias resolves the same way `toolMatchesName` does.
        let p2 = vec![SearchableTool::new("Agent", "Spawn a subagent").with_aliases(&["Task"])];
        let d2 = deferred_of(&p2);
        let (hit, miss) = select_tools("Task", &d2, &p2);
        assert_eq!(hit, vec!["Agent".to_owned()]);
        assert!(miss.is_empty());
    }

    #[test]
    fn select_prefix_needs_something_after_the_colon() {
        assert_eq!(parse_select_query("select:Read"), Some("Read"));
        assert_eq!(parse_select_query("SELECT:Read"), Some("Read"));
        // `/^select:(.+)$/i` — an empty remainder is not a select query.
        assert_eq!(parse_select_query("select:"), None);
        assert_eq!(parse_select_query("select"), None);
        assert_eq!(parse_select_query("x"), None);
        // Multi-byte remainder must still be byte-safely sliced.
        assert_eq!(parse_select_query("select:选择"), Some("选择"));
    }

    #[test]
    fn run_reports_deferred_count_and_only_adds_pending_servers_on_a_miss() {
        let p = pool();
        let d = deferred_of(&p);
        let pending = vec!["github".to_owned()];

        let hit = run("message", 5, &p, &d, &pending);
        assert_eq!(hit.matches, vec!["mcp__slack__post_message".to_owned()]);
        assert_eq!(hit.query, "message");
        assert_eq!(hit.total_deferred_tools, 3);
        assert!(hit.pending_mcp_servers.is_empty());
        assert!(
            hit.to_json().get("pending_mcp_servers").is_none(),
            "the key is omitted when there is nothing pending"
        );

        let miss = run("kubernetes", 5, &p, &d, &pending);
        assert!(miss.matches.is_empty());
        assert_eq!(miss.pending_mcp_servers, pending);
        assert_eq!(miss.to_json()["pending_mcp_servers"], json!(["github"]));
        assert_eq!(miss.to_json()["total_deferred_tools"], 3);
        assert_eq!(miss.to_json()["query"], "kubernetes");

        // No pending servers means the key stays absent even on a miss.
        let bare = run("kubernetes", 5, &p, &d, &[]);
        assert_eq!(bare.to_json().as_object().unwrap().len(), 3);

        // A failed select behaves like a keyword miss for the server notice.
        let failed = run("select:Nope", 5, &p, &d, &pending);
        assert!(failed.matches.is_empty());
        assert_eq!(failed.pending_mcp_servers, pending);
        // A successful select never reports pending servers (`:405`).
        let good = run("select:Read", 5, &p, &d, &pending);
        assert_eq!(good.matches, vec!["Read".to_owned()]);
        assert!(good.pending_mcp_servers.is_empty());
    }

    #[test]
    fn empty_result_text_warns_about_still_connecting_servers() {
        let empty = ToolSearchOutput {
            matches: vec![],
            query: "x".into(),
            total_deferred_tools: 0,
            pending_mcp_servers: vec![],
        };
        assert_eq!(
            empty.tool_result_content(),
            Value::String("No matching deferred tools found".into())
        );
        let pending = ToolSearchOutput {
            pending_mcp_servers: vec!["github".into(), "linear".into()],
            ..empty
        };
        let Value::String(text) = pending.tool_result_content() else {
            panic!("expected string content");
        };
        assert!(
            text.starts_with("No matching deferred tools found. Some MCP servers are still connecting: github, linear."),
            "{text}"
        );
        assert!(text.contains("try searching again"), "{text}");
    }

    #[test]
    fn non_empty_result_is_a_tool_reference_block_array() {
        let found = ToolSearchOutput {
            matches: vec!["mcp__slack__post_message".into(), "Read".into()],
            query: "slack".into(),
            total_deferred_tools: 3,
            pending_mcp_servers: vec![],
        };
        let block = found.map_tool_result_to_block("toolu_1");
        assert_eq!(block["type"], "tool_result");
        assert_eq!(block["tool_use_id"], "toolu_1");
        assert_eq!(
            block["content"],
            json!([
                {"type": "tool_reference", "tool_name": "mcp__slack__post_message"},
                {"type": "tool_reference", "tool_name": "Read"},
            ])
        );
        // The no-match branch keeps a string content, not an array.
        let none = ToolSearchOutput {
            matches: vec![],
            ..found
        };
        assert_eq!(
            none.map_tool_result_to_block("toolu_2")["content"],
            Value::String("No matching deferred tools found".into())
        );
    }

    #[test]
    fn execute_reads_query_and_limit_from_the_tool_input() {
        let p = pool();
        let d = deferred_of(&p);
        let out = execute(&json!({"query": "message"}), &p, &d, &[]).unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["matches"], json!(["mcp__slack__post_message"]));
        assert_eq!(value["query"], "message");

        let limited = execute(&json!({"query": "mcp__", "max_results": 1}), &p, &d, &[]).unwrap();
        let value: Value = serde_json::from_str(&limited).unwrap();
        assert_eq!(value["matches"], json!([] as [String; 0]));

        assert_eq!(
            execute(&json!({}), &p, &d, &[]).unwrap_err(),
            "query must be a string"
        );
        assert_eq!(
            execute(&json!({"query": "x", "max_results": "5"}), &p, &d, &[]).unwrap_err(),
            "max_results must be a number"
        );
    }

    #[test]
    fn execute_rejects_an_oversized_query_before_scoring() {
        let p = pool();
        let d = deferred_of(&p);
        let oversized = "x".repeat(TOOL_SEARCH_MAX_QUERY_CHARS + 1);
        assert_eq!(
            execute(&json!({"query": oversized}), &p, &d, &[]).unwrap_err(),
            format!("query exceeds the maximum length of {TOOL_SEARCH_MAX_QUERY_CHARS} characters")
        );
        let exact = "x".repeat(TOOL_SEARCH_MAX_QUERY_CHARS);
        assert!(execute(&json!({"query": exact}), &p, &d, &[]).is_ok());
    }

    #[test]
    fn an_empty_pool_is_not_an_error() {
        let empty: Vec<SearchableTool> = vec![];
        let none: Vec<&SearchableTool> = vec![];
        let out = run("anything", 5, &empty, &none, &[]);
        assert_eq!(out.matches, Vec::<String>::new());
        assert_eq!(out.total_deferred_tools, 0);
        assert_eq!(
            out.tool_result_content(),
            Value::String("No matching deferred tools found".into())
        );
    }

    #[test]
    fn description_only_tools_still_score_and_deferred_flag_is_the_callers() {
        // Nothing in this module decides who is deferred; a pool where every
        // tool is loaded yields zero deferred tools and zero matches, and the
        // exact-name fast path still answers from the full pool.
        let p: Vec<SearchableTool> =
            vec![SearchableTool::new("Read", "read files").with_deferred(false)];
        let none: Vec<&SearchableTool> = vec![];
        let out = run("read", 5, &p, &none, &[]);
        assert_eq!(out.matches, vec!["Read".to_owned()]);
        assert_eq!(out.total_deferred_tools, 0);
        // A keyword query with no deferred candidates cannot score anything.
        assert!(run("file", 5, &p, &none, &[]).matches.is_empty());
    }

    // ---- the advertisement gate ------------------------------------------
    //
    // `tool_search_enabled_optimistic` decides whether `ToolSearchTool` is
    // appended to `getAllBaseTools()` (`src/tools.ts:249`). The two booleans
    // asserted first are the measured oracle answers: with `ANTHROPIC_BASE_URL`
    // exported the legacy CLI advertises 23 base / 21 preset tools and no
    // ToolSearch; with it unset, 24 / 22 and ToolSearch present
    // (`.tmp-vim-probe/tools-oracle.ts` under bun). Both halves of the predicate
    // must therefore be present, and this module is where they live.

    /// The `firstParty` provider name legacy's `getAPIProvider()` returns when
    /// none of the cloud switches is set.
    const FIRST_PARTY: &str = "firstParty";
    /// The measured proxy base URL on this host (`~/.claude/settings.json`).
    const PROXY_URL: &str = "http://127.0.0.1:15721/claude-desktop";

    #[test]
    fn proxy_base_url_drops_tool_search_and_its_absence_keeps_it() {
        // The two measured cells. `standard` mode is NOT in play here — the
        // difference is purely the proxy half, so `tool_search_mode` is `tst`
        // in both:
        assert_eq!(
            tool_search_mode(None, None),
            ToolSearchMode::Tst,
            "unset overrides are the always-defer default"
        );
        // 23 base / 21 preset, no ToolSearch (the shipped default env).
        assert!(
            !tool_search_enabled_optimistic(None, None, FIRST_PARTY, Some(PROXY_URL), None),
            "an exported ANTHROPIC_BASE_URL proxy must drop ToolSearch"
        );
        // 24 base / 22 with ToolSearch.
        assert!(
            tool_search_enabled_optimistic(None, None, FIRST_PARTY, None, None),
            "an unset ANTHROPIC_BASE_URL is first-party and must keep ToolSearch"
        );
        // The empty string is legacy's `!baseUrl` — first-party.
        assert!(tool_search_enabled_optimistic(
            None,
            None,
            FIRST_PARTY,
            Some(""),
            None
        ));
        // A first-party host is likewise kept.
        assert!(tool_search_enabled_optimistic(
            None,
            None,
            FIRST_PARTY,
            Some("https://api.anthropic.com/v1"),
            None
        ));
    }

    #[test]
    fn enable_tool_search_overrides_the_proxy_guard_in_both_directions() {
        // A non-empty ENABLE_TOOL_SEARCH is the user asserting the proxy
        // forwards tool_reference, so it bypasses the proxy half even when the
        // base URL is a proxy...
        assert!(
            tool_search_enabled_optimistic(None, Some("true"), FIRST_PARTY, Some(PROXY_URL), None),
            "ENABLE_TOOL_SEARCH=true must re-enable ToolSearch behind a proxy"
        );
        assert!(
            tool_search_enabled_optimistic(None, Some("auto"), FIRST_PARTY, Some(PROXY_URL), None),
            "any non-empty value, incl. `auto`, bypasses the proxy half"
        );
        // ...but a DEFINED-FALSY value selects `standard` mode, which the mode
        // half rejects before the proxy half is even reached.
        assert!(
            !tool_search_enabled_optimistic(None, Some("false"), FIRST_PARTY, None, None),
            "ENABLE_TOOL_SEARCH=false is standard mode and must disable it"
        );
        assert!(
            !tool_search_enabled_optimistic(None, Some("0"), FIRST_PARTY, Some(PROXY_URL), None),
            "defined-falsy disables regardless of the proxy"
        );
        // The kill switch beats even an explicit truthy override.
        assert!(
            !tool_search_enabled_optimistic(Some("1"), Some("true"), FIRST_PARTY, None, None),
            "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS is the kill switch"
        );
    }

    #[test]
    fn auto_n_edges_resolve_through_the_mode_half() {
        // Every `auto:N` value is a NON-EMPTY `ENABLE_TOOL_SEARCH`, so the proxy
        // half is bypassed for all of them and only the mode half can disable
        // the tool. Pinned here so a future edit cannot route `auto:N` through
        // the proxy guard.
        // `auto:0` -> tst: present even behind a proxy (the value bypasses).
        assert_eq!(tool_search_mode(None, Some("auto:0")), ToolSearchMode::Tst);
        assert!(tool_search_enabled_optimistic(
            None,
            Some("auto:0"),
            FIRST_PARTY,
            Some(PROXY_URL),
            None
        ));
        // `auto:100` -> standard: off even with no proxy (the mode rejects).
        assert_eq!(
            tool_search_mode(None, Some("auto:100")),
            ToolSearchMode::Standard
        );
        assert!(!tool_search_enabled_optimistic(
            None,
            Some("auto:100"),
            FIRST_PARTY,
            None,
            None
        ));
        // `auto:1` -> tst-auto: not standard, and the value bypasses the proxy.
        assert_eq!(
            tool_search_mode(None, Some("auto:1")),
            ToolSearchMode::TstAuto
        );
        assert!(tool_search_enabled_optimistic(
            None,
            Some("auto:1"),
            FIRST_PARTY,
            Some(PROXY_URL),
            None
        ));
        // A digitless `auto:` tail is still tst-auto (prefix match).
        assert_eq!(
            tool_search_mode(None, Some("auto:wat")),
            ToolSearchMode::TstAuto
        );
        assert!(tool_search_enabled_optimistic(
            None,
            Some("auto:wat"),
            FIRST_PARTY,
            None,
            None
        ));
    }

    #[test]
    fn non_first_party_providers_keep_tool_search_regardless_of_base_url() {
        for provider in ["bedrock", "vertex", "foundry"] {
            assert!(
                tool_search_enabled_optimistic(None, None, provider, Some(PROXY_URL), None),
                "{provider} has its own endpoint and keeps ToolSearch"
            );
        }
    }

    #[test]
    fn first_party_host_matching_matches_the_measured_url_parser_semantics() {
        // Every expectation is the `.host`/`firstParty` pair measured from
        // `new URL` under bun (`.tmp-vim-probe/host-oracle.ts`).
        let cases: &[(Option<&str>, bool)] = &[
            (None, true),
            (Some(""), true),
            (Some("https://api.anthropic.com"), true),
            // PATH SEGMENT, not host — a naive split(':').last()/split('/')
            // scanner mis-reads the first of these as `v1`.
            (Some("https://api.anthropic.com/v1"), true),
            (Some("https://api.anthropic.com:443/v1"), true),
            (Some("http://api.anthropic.com"), true),
            (Some("https://API.Anthropic.COM/v1"), true), // URL lowercases
            // USERINFO, not host — the previous split-on-'@' scan mis-called
            // this first-party.
            (Some("https://user:pass@api.anthropic.com/x"), true),
            (Some("https://api-staging.anthropic.com/v1"), false),
            (Some("https://api.anthropic.com.evil.com"), false),
            (Some("https://evil.com#api.anthropic.com"), false),
            (Some("not-a-url"), false),
            (Some("api.anthropic.com"), false), // no scheme: `new URL` throws
            (Some(PROXY_URL), false),
        ];
        for (url, expected) in cases {
            assert_eq!(
                is_first_party_anthropic_base_url(*url, None),
                *expected,
                "host(first-party?) for {url:?}"
            );
        }
        // `api-staging.anthropic.com` is first-party ONLY for `USER_TYPE=ant`.
        assert!(is_first_party_anthropic_base_url(
            Some("https://api-staging.anthropic.com/v1"),
            Some("ant")
        ));
        assert!(!is_first_party_anthropic_base_url(
            Some("https://api-staging.anthropic.com/v1"),
            Some("user")
        ));
        // A non-default port keeps the authority distinct from the bare host.
        assert!(!is_first_party_anthropic_base_url(
            Some("https://api.anthropic.com:8443/v1"),
            None
        ));
    }

    #[test]
    fn tool_search_advertised_from_env_agrees_with_the_pure_gate() {
        // The wrapper reads the same five values the pure function takes, so a
        // change to how it reads them cannot silently disconnect it. Read-only:
        // the expected value is recomputed from the SAME `std::env` reads the
        // wrapper performs, so this holds for whatever environment the test
        // binary runs in and races with no other test. (A previous form of this
        // test mutated `ANTHROPIC_BASE_URL`; `std::env::set_var` is process-
        // global and another module's env-pinning test would race it.)
        let expected = tool_search_enabled_optimistic(
            std::env::var(DISABLE_EXPERIMENTAL_BETAS_ENV)
                .ok()
                .as_deref(),
            std::env::var(ENABLE_TOOL_SEARCH_ENV).ok().as_deref(),
            &api_provider_from_env(),
            std::env::var("ANTHROPIC_BASE_URL").ok().as_deref(),
            std::env::var("USER_TYPE").ok().as_deref(),
        );
        assert_eq!(tool_search_advertised_from_env(), expected);
    }
}
