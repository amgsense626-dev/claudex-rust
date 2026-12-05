//! Request-time ToolSearch selection. Anthropic uses native reference blocks;
//! OpenAI adapters explicitly encode them as JSON text like the restored fork.
//! Other providers retain inline schemas until their wire paths are verified.
use crate::{
    api::{ApiClient, ContentBlock, ProviderKind, RichMessage},
    mcp,
    permissions::Permissions,
    tools::ToolDefinition,
};
use std::collections::HashSet;

/// Chat templates commonly extract an initial system message. Other adapters
/// lift system instructions into a separate field during serialization.
pub fn insert_catalog(
    history: &mut Vec<RichMessage>,
    pool: &[crate::tools::tool_search::SearchableTool],
    provider: ProviderKind,
) {
    let mut names: Vec<_> = pool
        .iter()
        .filter(|tool| tool.deferred)
        .map(|tool| tool.name.as_str())
        .collect();
    names.sort_unstable();
    let index = if provider == ProviderKind::OpenAiChat {
        history.iter().take_while(|m| m.role == "system").count()
    } else {
        0
    };
    let list = names.join("\n");
    history.insert(
        index,
        RichMessage::meta_user(format!(
            "<available-deferred-tools>\n{list}\n</available-deferred-tools>"
        )),
    );
}

pub fn discovered(messages: &[RichMessage]) -> HashSet<String> {
    messages
        .iter()
        .filter(|message| message.role == "user")
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::ToolReferences { names, .. } => Some(names),
            _ => None,
        })
        .flatten()
        .cloned()
        .collect()
}

pub fn session_discovered(session: &crate::session::Session) -> HashSet<String> {
    let mut names = discovered(&session.rich_history);
    for entry in &session.transcript {
        if entry.subtype.as_deref() == Some("compact_boundary") {
            if let Some(tools) = entry
                .compact_metadata
                .as_ref()
                .and_then(|meta| meta.get("preCompactDiscoveredTools"))
                .and_then(serde_json::Value::as_array)
            {
                names.extend(
                    tools
                        .iter()
                        .filter_map(|name| name.as_str().map(str::to_owned)),
                );
            }
        }
    }
    names
}

pub fn enabled(
    client: &ApiClient,
    definitions: &[ToolDefinition],
    deferred: &HashSet<String>,
    permissions: &Permissions,
) -> bool {
    enabled_with_mode(
        client,
        definitions,
        deferred,
        permissions,
        std::env::var("ENABLE_TOOL_SEARCH").ok().as_deref(),
        mcp::tool_search_mode_from_env(),
    )
}

/// Request gate with its two environment inputs explicit, so the built-in-only
/// case is testable without process-global environment mutation.
fn enabled_with_mode(
    client: &ApiClient,
    definitions: &[ToolDefinition],
    deferred: &HashSet<String>,
    permissions: &Permissions,
    enable_tool_search: Option<&str>,
    mode: mcp::ToolSearchMode,
) -> bool {
    if !matches!(
        client.provider(),
        ProviderKind::Anthropic
            | ProviderKind::OpenAiChat
            | ProviderKind::OpenAiResponses
            | ProviderKind::Gemini
            | ProviderKind::Vertex
            | ProviderKind::Bedrock
    ) || !model_supports_tool_search(&client.model(), client.provider())
    {
        return false;
    }
    if !definitions.iter().any(|tool| tool.name == "ToolSearch")
        || permissions.is_blanket_denied("ToolSearch")
    {
        return false;
    }
    // Legacy's set is `isDeferredTool` over the whole table
    // (`claude.ts:1134-1140`), not the caller's runtime accumulator, so a
    // built-in `shouldDefer` tool counts even when `deferred` names only
    // MCP/LSP/Cron. Reading the accumulator alone made this `eligible` empty on
    // a `-p` run and disabled tool search (F-09).
    let eligible: Vec<_> = definitions
        .iter()
        .filter(|tool| is_deferred(&tool.name, deferred))
        .filter(|tool| !permissions.is_blanket_denied(&tool.name))
        .collect();
    if eligible.is_empty() {
        return false;
    }
    let value = enable_tool_search;
    if value.as_deref().is_none_or(str::is_empty)
        && !matches!(
            client.provider(),
            ProviderKind::Vertex | ProviderKind::Bedrock
        )
        && !client.is_first_party_endpoint()
    {
        return false;
    }
    match mode {
        mcp::ToolSearchMode::Standard => false,
        mcp::ToolSearchMode::Tst => true,
        mcp::ToolSearchMode::TstAuto => {
            // Source fallback: name+prompt+schema UTF-16 chars, 2.5 chars/token.
            // No token-count API is implemented here, so use its documented
            // fallback rather than making an external paid counting request.
            let percent = value
                .as_deref()
                .and_then(mcp::parse_auto_percentage)
                .unwrap_or(10) as u64;
            let chars: usize = eligible
                .iter()
                .map(|tool| {
                    tool.name.encode_utf16().count()
                        + tool.description.encode_utf16().count()
                        + tool.input_schema.to_string().encode_utf16().count()
                })
                .sum();
            chars as u64 >= context_window(&client.model()).saturating_mul(percent) / 100 * 5 / 2
        }
    }
}

/// Catalog-first tool-search model gate. Legacy disabled ToolSearch for any
/// model id containing `haiku`; the catalogue encodes that as `tool_search`.
/// An unknown id keeps the legacy lowercase-substring branch.
fn model_supports_tool_search(model: &str, provider: ProviderKind) -> bool {
    crate::model_catalog::capability_or_else(
        model,
        provider,
        crate::model_catalog::ModelCapability::ToolSearch,
        || legacy_model_supports_tool_search(model),
    )
}

/// Pre-catalog gate: `!model.to_ascii_lowercase().contains("haiku")`.
/// Retained as the unknown-id fallback and the differential-test oracle.
fn legacy_model_supports_tool_search(model: &str) -> bool {
    !model.to_ascii_lowercase().contains("haiku")
}

fn context_window(model: &str) -> u64 {
    // Explicit user declaration of the real window; honoured for every user,
    // not only `USER_TYPE=ant` (see `compact::model_context_window`).
    {
        if let Some(tokens) = std::env::var("CLAUDE_CODE_MAX_CONTEXT_TOKENS")
            .ok()
            .and_then(|value| {
                value
                    .trim_start()
                    .trim_start_matches('+')
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u64>()
                    .ok()
            })
            .filter(|tokens| *tokens > 0)
        {
            return tokens;
        }
    }
    let disabled = std::env::var("CLAUDE_CODE_DISABLE_1M_CONTEXT")
        .ok()
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        });
    if !disabled {
        if let Some(tokens) = crate::model_tiers::context_suffix_tokens(model) {
            return tokens;
        }
    }
    // Dynamic model-capability and experiment overrides remain unported; the
    // catalog's window is the best static answer we have. Provider-agnostic,
    // so an OpenAI id reads its own entry rather than the Anthropic default.
    crate::model_catalog::catalog().lookup_any(model).context_window
}

/// The effective `isDeferredTool` verdict: the caller's runtime set (MCP, LSP,
/// Cron, and any always-load-filtered exceptions it already applied) OR the
/// built-in `shouldDefer` classification. `enabled` and `request_tools` use
/// this; the search pool combines the same built-in predicate with its caller
/// verdict through `tools::is_deferred_tool`.
fn is_deferred(name: &str, deferred: &HashSet<String>) -> bool {
    deferred.contains(name) || crate::tools::is_deferred_tool_name(name)
}

pub fn request_tools(
    definitions: &[ToolDefinition],
    deferred: &HashSet<String>,
    history: &[RichMessage],
    carried: &HashSet<String>,
    enabled: bool,
    permissions: &Permissions,
) -> Vec<ToolDefinition> {
    let mut found = discovered(history);
    found.extend(carried.iter().cloned());
    definitions
        .iter()
        .filter(|tool| !permissions.is_blanket_denied(&tool.name))
        .filter(|tool| {
            if enabled {
                !is_deferred(&tool.name, deferred) || found.contains(&tool.name)
            } else {
                tool.name != "ToolSearch"
            }
        })
        .map(|tool| {
            let mut tool = tool.clone();
            tool.defer_loading = enabled && is_deferred(&tool.name, deferred);
            tool
        })
        .collect()
}

/// A model switch or explicit kill switch must not send old beta blocks to a
/// provider that cannot interpret them. Keep persisted originals unchanged.
pub fn request_history(history: &[RichMessage], enabled: bool) -> Vec<RichMessage> {
    let mut messages = history.to_vec();
    if !enabled {
        for message in &mut messages {
            for block in &mut message.content {
                if let ContentBlock::ToolReferences { id, .. } = block {
                    *block = ContentBlock::ToolResult(crate::tools::ToolResult::success(
                        id.clone(),
                        "[Tool references removed - tool search not enabled]",
                    ));
                }
            }
        }
    }
    messages
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The auto-mode threshold divides by the model's window, so it must see
    /// the real one: a suffix wins, a known id reads its catalog entry, and an
    /// unknown id keeps the conservative default.
    #[test]
    fn context_window_reads_the_suffix_then_the_catalog() {
        // `EnvGuard` takes the process-wide test-env lock itself; a second
        // `process_env_guard()` here would deadlock on the non-reentrant mutex.
        let enabled = crate::env_guard::EnvGuard::set_multiple(&[
            ("USER_TYPE", "not-ant"),
            ("CLAUDE_CODE_DISABLE_1M_CONTEXT", "0"),
        ]);
        assert_eq!(context_window("claude-opus-4-6[1m]"), 1_000_000);
        assert_eq!(context_window("deployment[1500k]"), 1_500_000);
        assert_eq!(context_window("claude-opus-4-6"), 200_000);
        assert_eq!(context_window("totally-unknown"), 200_000);
        drop(enabled);
        let _disabled = crate::env_guard::EnvGuard::set("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1");
        assert_eq!(context_window("claude-opus-4-6[1m]"), 200_000);
    }

    #[test]
    fn catalog_tool_search_gate_matches_the_legacy_haiku_rule() {
        let catalog = crate::model_catalog::ModelCatalog::builtin();
        for (id, provider) in catalog.test_known_pairs() {
            assert_eq!(
                model_supports_tool_search(id, provider),
                legacy_model_supports_tool_search(id),
                "{id} {provider:?}"
            );
        }
        for provider in [
            ProviderKind::Anthropic,
            ProviderKind::Bedrock,
            ProviderKind::Vertex,
            ProviderKind::OpenAiChat,
            ProviderKind::OpenAiResponses,
            ProviderKind::Gemini,
        ] {
            for id in [
                "my-opus-4-6-clone",
                "claude-haiku-4-5-preview",
                "haiku",
                "gpt-4o-clone",
            ] {
                assert!(
                    catalog.lookup_known(id, provider).is_none(),
                    "{id} {provider:?}"
                );
                assert_eq!(
                    model_supports_tool_search(id, provider),
                    legacy_model_supports_tool_search(id),
                    "{id} {provider:?}"
                );
            }
        }
    }

    #[test]
    fn compact_boundary_retains_discovered_schema_names() {
        let mut session = crate::session::Session::default();
        let meta = crate::session::CompactMetadata {
            trigger: crate::session::CompactTrigger::Manual,
            pre_tokens: 1,
            user_context: None,
            messages_summarized: Some(2),
            pre_compact_discovered_tools: vec!["mcp__one__read".into()],
        };
        session
            .transcript
            .push(crate::session::boundary_entry(&meta, None));
        let roundtrip: crate::session::Session =
            serde_json::from_str(&serde_json::to_string(&session).unwrap()).unwrap();
        let found = session_discovered(&roundtrip);
        assert!(found.contains("mcp__one__read"));
        let defs = vec![ToolDefinition::new(
            "mcp__one__read",
            "",
            json!({"type":"object"}),
        )];
        let tools = request_tools(&defs, &found, &[], &found, true, &Permissions::default());
        assert_eq!(tools.len(), 1);
        assert!(tools[0].defer_loading);
    }

    #[test]
    fn blanket_denies_remove_search_results_but_input_rules_do_not() {
        let policy =
            Permissions::with_tool_filters(None::<[&str; 0]>, ["mcp__one", "Read(secret.txt)"]);
        assert!(policy.is_blanket_denied("mcp__one__read"));
        assert!(!policy.is_blanket_denied("Read"));
        let tools = vec![
            ToolDefinition::new("mcp__one__read", "", json!({"type":"object"})),
            ToolDefinition::new("Read", "", json!({"type":"object"})),
        ];
        let visible = request_tools(
            &tools,
            &HashSet::new(),
            &[],
            &HashSet::new(),
            false,
            &policy,
        );
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].name, "Read");
    }

    #[test]
    fn references_round_trip_and_load_only_selected_tool() {
        let history = vec![RichMessage {
            is_meta: None,
            role: "user".into(),
            content: vec![ContentBlock::ToolReferences {
                id: "s1".into(),
                names: vec!["mcp__one__read".into()],
            }],
        }];
        let saved = serde_json::to_string(&history).unwrap();
        let restored: Vec<RichMessage> = serde_json::from_str(&saved).unwrap();
        let defs: Vec<_> = ["Read", "ToolSearch", "mcp__one__read", "mcp__one__write"]
            .into_iter()
            .map(|n| ToolDefinition::new(n, "", json!({"type":"object"})))
            .collect();
        let deferred = HashSet::from(["mcp__one__read".into(), "mcp__one__write".into()]);
        let policy = Permissions::default();
        let first = request_tools(&defs, &deferred, &[], &HashSet::new(), true, &policy);
        assert_eq!(first.len(), 2);
        let next = request_tools(&defs, &deferred, &restored, &HashSet::new(), true, &policy);
        assert_eq!(next.len(), 3);
        assert!(next[2].defer_loading);
        assert_eq!(discovered(&restored).len(), 1);
        assert!(matches!(
            request_history(&restored, false)[0].content[0],
            ContentBlock::ToolResult(_)
        ));
        assert!(matches!(
            restored[0].content[0],
            ContentBlock::ToolReferences { .. }
        ));
    }

    // Legacy `src/services/api/claude.ts:1174-1178`: with tool search off only
    // ToolSearch is filtered out; deferred tools ride along whole, and
    // `willDefer` (`claude.ts:1214-1215`) is false so nothing is marked.
    // GAP (not pinned here): the "no deferred tools AND no pending MCP" kill
    // at `claude.ts:1142-1154` keeps ToolSearch alive while MCP servers are
    // connecting; Rust `enabled()` (`tool_discovery.rs:74-76`) has no
    // `hasPendingMcpServers` input, so that exception is unencoded.
    #[test]
    fn disabled_drops_tool_search_and_marks_nothing_deferred() {
        let history = vec![RichMessage {
            is_meta: None,
            role: "user".into(),
            content: vec![ContentBlock::ToolReferences {
                id: "s1".into(),
                names: vec!["mcp__one__read".into()],
            }],
        }];
        let saved = serde_json::to_string(&history).unwrap();
        let restored: Vec<RichMessage> = serde_json::from_str(&saved).unwrap();
        let defs: Vec<_> = ["Read", "ToolSearch", "mcp__one__read", "mcp__one__write"]
            .into_iter()
            .map(|n| ToolDefinition::new(n, "", json!({"type":"object"})))
            .collect();
        let deferred = HashSet::from(["mcp__one__read".into(), "mcp__one__write".into()]);
        let policy = Permissions::default();
        let tools = request_tools(&defs, &deferred, &restored, &HashSet::new(), false, &policy);
        assert_eq!(tools.len(), 3);
        assert!(!tools.iter().any(|tool| tool.name == "ToolSearch"));
        assert!(tools.iter().all(|tool| !tool.defer_loading));
        for name in ["Read", "mcp__one__read", "mcp__one__write"] {
            assert!(tools.iter().any(|tool| tool.name == name), "missing {name}");
        }
    }

    // F-09: legacy builds its deferred set from `isDeferredTool`
    // (`src/tools/ToolSearchTool/prompt.ts:62-108`) over the whole built-in
    // table, so `shouldDefer` tools are deferred even when the caller's set
    // (Rust's MCP/LSP/Cron accumulator, `main.rs:11441-11498`) names none of
    // them. Measured: with `CLAUDE_CODE_ENABLE_TASKS=1` +
    // `ENABLE_TOOL_SEARCH=1`, a legacy `-p` request carries exactly
    // `Agent, Bash, Edit, Glob, Grep, Read, Skill, ToolSearch, Write`; the
    // undiscovered `shouldDefer` built-ins are dropped by `filteredTools`.
    #[test]
    fn builtin_only_pool_enables_tool_search_and_preserves_mcp_names() {
        let definitions: Vec<_> = ["Read", "TaskCreate", "ToolSearch", "WebFetch"]
            .into_iter()
            .map(|name| ToolDefinition::new(name, "", json!({"type":"object"})))
            .collect();
        let no_runtime_deferred = HashSet::new();
        // MCP deferral, including alwaysLoad, is the caller's runtime verdict,
        // never a built-in-name classification. Keep the name byte-for-byte.
        assert!(crate::tools::is_deferred_tool_name("TaskCreate"));
        assert!(!crate::tools::is_deferred_tool_name("mcp__one__read"));
        let visible = request_tools(
            &definitions,
            &no_runtime_deferred,
            &[],
            &no_runtime_deferred,
            true,
            &Permissions::default(),
        );
        assert_eq!(
            visible
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["Read", "ToolSearch"],
        );

        let client = ApiClient::new(crate::config::Settings {
            api_format: crate::config::ApiFormat::Anthropic,
            provider: None,
            base_url: "http://127.0.0.1:9".into(),
            model: "fixture".into(),
            max_tokens: None,
            api_key: "fixture".into(),
            bearer_auth: false,
            headers: Default::default(),
            config_dir: std::env::temp_dir(),
            state_dir: std::env::temp_dir(),
            data_dir: std::env::temp_dir(),
        })
        .unwrap();
        assert!(
            enabled_with_mode(
                &client,
                &definitions,
                &no_runtime_deferred,
                &Permissions::default(),
                Some("1"),
                mcp::ToolSearchMode::Tst,
            ),
            "built-in shouldDefer tools alone make ToolSearch executable on -p"
        );
        assert!(
            !enabled_with_mode(
                &client,
                &definitions,
                &no_runtime_deferred,
                &Permissions::default(),
                Some("1"),
                mcp::ToolSearchMode::Standard,
            ),
            "the explicit standard-mode kill switch still wins"
        );
    }

    #[test]
    fn builtin_should_defer_tools_are_deferred_without_a_caller_set() {
        let names = [
            "Agent",
            "Bash",
            "Edit",
            "Glob",
            "Grep",
            "Read",
            "Skill",
            "TaskCreate",
            "ToolSearch",
            "WebFetch",
            "Write",
        ];
        let defs: Vec<_> = names
            .into_iter()
            .map(|name| ToolDefinition::new(name, "", json!({"type":"object"})))
            .collect();
        let policy = Permissions::default();
        // The caller only knows MCP/LSP/Cron names; the built-ins must classify
        // themselves.
        let caller_deferred = HashSet::new();
        let visible = request_tools(&defs, &caller_deferred, &[], &HashSet::new(), true, &policy);
        let visible_names: Vec<&str> = visible.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(
            visible_names,
            [
                "Agent",
                "Bash",
                "Edit",
                "Glob",
                "Grep",
                "Read",
                "Skill",
                "ToolSearch",
                "Write"
            ],
            "legacy filteredTools drops undiscovered shouldDefer built-ins and force-includes ToolSearch"
        );
        assert!(!visible.iter().any(|tool| tool.defer_loading));
    }

    #[test]
    fn discovered_builtin_should_defer_tool_is_sent_with_defer_loading() {
        let defs: Vec<_> = ["Read", "TaskCreate", "ToolSearch", "WebFetch"]
            .into_iter()
            .map(|name| ToolDefinition::new(name, "", json!({"type":"object"})))
            .collect();
        let policy = Permissions::default();
        let history = vec![RichMessage {
            is_meta: None,
            role: "user".into(),
            content: vec![ContentBlock::ToolReferences {
                id: "s1".into(),
                names: vec!["TaskCreate".into()],
            }],
        }];
        let empty = HashSet::new();
        let visible = request_tools(&defs, &empty, &history, &empty, true, &policy);
        let task = visible
            .iter()
            .find(|tool| tool.name == "TaskCreate")
            .expect("discovered TaskCreate must be advertised");
        assert!(
            task.defer_loading,
            "legacy willDefer marks it defer_loading"
        );
        let search = visible
            .iter()
            .find(|tool| tool.name == "ToolSearch")
            .expect("ToolSearch is force-included");
        assert!(!search.defer_loading, "ToolSearch never defers");
        let read = visible.iter().find(|tool| tool.name == "Read").unwrap();
        assert!(!read.defer_loading, "a non-deferred tool is never marked");
        assert!(
            !visible.iter().any(|tool| tool.name == "WebFetch"),
            "an undiscovered deferred tool is not sent at all"
        );
    }

    // The executor half: a searchable projection built with the caller's `false`
    // verdict must still classify a `shouldDefer` built-in as deferred, or
    // `ToolSearch` returns "No matching deferred tools found". The legacy call
    // bytes (`select:TaskCreate`) are a single `tool_reference` block.
    #[test]
    fn deferred_builtin_is_searchable_and_yields_a_tool_reference() {
        let definitions = [
            ToolDefinition::new("Read", "Read a file", json!({"type":"object"})),
            ToolDefinition::new(
                "TaskCreate",
                "Create a task in the task list",
                json!({"type":"object"}),
            ),
            ToolDefinition::new(
                "ToolSearch",
                "Search deferred tools",
                json!({"type":"object"}),
            ),
        ];
        let pool: Vec<_> = definitions
            .iter()
            .map(|definition| crate::tools::searchable_tool(definition, false))
            .collect();
        assert!(
            pool.iter()
                .find(|tool| tool.name == "TaskCreate")
                .unwrap()
                .deferred,
            "shouldDefer built-in must enter the deferred pool"
        );
        let deferred: Vec<_> = pool.iter().filter(|tool| tool.deferred).collect();
        let raw = crate::tools::tool_search::execute(
            &json!({"query": "select:TaskCreate"}),
            &pool,
            &deferred,
            &[],
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["matches"], json!(["TaskCreate"]));
        assert_eq!(value["total_deferred_tools"], json!(1));
    }

    // Legacy `src/services/api/claude.ts:1166-1173`: with tool search on,
    // ToolSearch is force-included by `claude.ts:1170` even though it is not
    // in `deferred`; deferred tools pass only when discovered (`:1172`), and
    // each survivor is marked `defer_loading` (`willDefer`, applied at
    // `claude.ts:1249`). An undiscovered deferred tool is dropped from
    // `filteredTools` entirely — it is not sent on the wire marked or not.
    #[test]
    fn enabled_force_includes_tool_search_and_defers_only_discovered() {
        let history = vec![RichMessage {
            is_meta: None,
            role: "user".into(),
            content: vec![ContentBlock::ToolReferences {
                id: "s1".into(),
                names: vec!["mcp__one__read".into()],
            }],
        }];
        let saved = serde_json::to_string(&history).unwrap();
        let restored: Vec<RichMessage> = serde_json::from_str(&saved).unwrap();
        let defs: Vec<_> = ["Read", "ToolSearch", "mcp__one__read", "mcp__one__write"]
            .into_iter()
            .map(|n| ToolDefinition::new(n, "", json!({"type":"object"})))
            .collect();
        let deferred = HashSet::from(["mcp__one__read".into(), "mcp__one__write".into()]);
        let policy = Permissions::default();
        let tools = request_tools(&defs, &deferred, &restored, &HashSet::new(), true, &policy);
        assert_eq!(tools.len(), 3);
        assert!(!deferred.contains("ToolSearch"));
        let search = tools.iter().find(|tool| tool.name == "ToolSearch").unwrap();
        assert!(!search.defer_loading);
        let found = tools
            .iter()
            .find(|tool| tool.name == "mcp__one__read")
            .unwrap();
        assert!(found.defer_loading);
        assert!(!tools.iter().any(|tool| tool.name == "mcp__one__write"));
    }
}
