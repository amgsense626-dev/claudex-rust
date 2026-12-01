//! Per-subagent MCP ownership. No client is borrowed from the parent registry.
use crate::{
    api::CancellationToken,
    mcp::{self, McpRegistry, McpServerEntry},
    tools::{ToolCall, ToolDefinition, ToolResult},
};
use anyhow::{Result, bail};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// Bridges the existing cancellation probe into in-flight provider/MCP work.
/// Drop wakes/joins the monitor; no monitor survives its owning agent run.
pub struct RunCancellation {
    pub flag: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    monitor: Option<thread::JoinHandle<()>>,
}
impl RunCancellation {
    pub fn new(
        probe: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        token: Option<CancellationToken>,
    ) -> Self {
        let flag = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let monitor = probe.map(|probe| {
            let flag = flag.clone();
            let done = done.clone();
            thread::spawn(move || {
                while !done.load(Ordering::Acquire) {
                    if probe() {
                        flag.store(true, Ordering::Release);
                        if let Some(token) = &token {
                            token.cancel();
                        }
                        break;
                    }
                    thread::park_timeout(Duration::from_millis(20));
                }
            })
        });
        Self {
            flag,
            done,
            monitor,
        }
    }

    pub fn watch_token(token: &CancellationToken) -> Self {
        let token = token.clone();
        Self::new(Some(Arc::new(move || token.is_cancelled())), None)
    }
}
impl Drop for RunCancellation {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(thread) = self.monitor.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

pub struct ChildMcp {
    registry: McpRegistry,
    pub definitions: Vec<ToolDefinition>,
    pub deferred: HashSet<String>,
}
impl ChildMcp {
    pub fn connect(
        entries: &[McpServerEntry],
        allowed: &[String],
        cancelled: &AtomicBool,
        headers_helper: crate::mcp::HeadersHelperContext,
    ) -> Result<Self> {
        let mut child = Self {
            registry: McpRegistry::new(),
            definitions: Vec::new(),
            deferred: HashSet::new(),
        };
        for entry in entries {
            // Resource-family-only agents need the servers too. Otherwise open
            // only a server for which the resolved child tool set has a name.
            //
            // The comparison is against the server's NORMALIZED name, not its
            // raw config key. A child's tool names are built by
            // `buildMcpToolName` (`src/services/mcp/mcpStringUtils.ts:50-52`),
            // whose prefix is `mcp__${normalizeNameForMCP(serverName)}__`, so a
            // server configured as `my.srv` advertises `mcp__my_srv__tool`. A
            // raw `entry.name()` comparison never matched those, so the child
            // silently dropped the server AND its tools (legacy connects the
            // server: `runAgent.ts:135-192` looks the config up by the agent's
            // own spec and connects it regardless of the shape of its name).
            let relevant = allowed.iter().any(|name| {
                mcp::mcp_info_from_string(name)
                    .is_some_and(|(server, _)| server == mcp::normalize_name_for_mcp(entry.name()))
                    || matches!(
                        name.as_str(),
                        mcp::LIST_MCP_RESOURCES_TOOL_NAME | mcp::READ_MCP_RESOURCE_TOOL_NAME
                    )
            });
            if !relevant {
                continue;
            }
            if cancelled.load(Ordering::Acquire) {
                bail!("subagent MCP discovery cancelled");
            }
            let discovered = child.registry.register_cancelable(
                entry.name().to_owned(),
                entry.connect(headers_helper)?,
                cancelled,
            )?;
            for tool in discovered {
                if !allowed.contains(&tool.name) {
                    continue;
                }
                if mcp::is_deferred_mcp_tool(&tool) {
                    child.deferred.insert(tool.name.clone());
                }
                // The child host advertises the same model-facing description the
                // parent does — legacy's truncated `prompt()`
                // (`client.ts:1784-1789`), not the raw `description()`.
                let description = tool.prompt_description();
                let mut definition = ToolDefinition::new(tool.name, description, tool.input_schema);
                if let Some(hint) = tool.search_hint.filter(|hint| !hint.trim().is_empty()) {
                    definition = definition.with_search_hint(hint);
                }
                child.definitions.push(definition);
            }
        }
        for tool in child.registry.family_tool_definitions() {
            if allowed.contains(&tool.name) {
                if mcp::family_tool_should_defer(&tool.name) {
                    child.deferred.insert(tool.name.clone());
                }
                child.definitions.push(tool);
            }
        }
        Ok(child)
    }
    pub fn execute(&mut self, call: &ToolCall, cancelled: &AtomicBool) -> Option<ToolResult> {
        if !self.definitions.iter().any(|tool| tool.name == call.name) {
            return None;
        }
        if cancelled.load(Ordering::Acquire) {
            return Some(ToolResult::failure(&call.id, "subagent MCP call cancelled"));
        }
        if let Some(result) = self
            .registry
            .call_family_tool(&call.name, call.input.clone())
        {
            return Some(match result {
                Ok(content) => ToolResult::success(&call.id, content),
                Err(error) => ToolResult::failure(&call.id, error),
            });
        }
        Some(
            match self
                .registry
                .call_cancelable(&call.id, &call.name, call.input.clone(), cancelled)
            {
                // Same rule as the parent MCP path (`main.rs`): the array a
                // server's `content` produces must reach the wire as an array —
                // see `ToolResult::mcp`.
                Ok(result) => ToolResult::mcp(call.id.clone(), &result.content, result.is_error),
                Err(error) => ToolResult::failure(&call.id, error),
            },
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn entries(root: &std::path::Path, mode: &str) -> Vec<McpServerEntry> {
        let script =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_stdio_fixture.py");
        mcp::parse_server_configs(&json!({"mcpServers":{"one":{"command":"python","args":[script,mode,"one",root.join("calls.jsonl")]}}})).unwrap()
    }
    #[test]
    fn irrelevant_servers_do_not_spawn_and_cancelled_discovery_stops_before_connect() {
        let entries = mcp::parse_server_configs(
            &json!({"mcpServers":{"unused":{"command":"definitely-missing-child-mcp"}}}),
        )
        .unwrap();
        let context = crate::mcp::HeadersHelperContext::non_interactive();
        let child = ChildMcp::connect(&entries, &["Read".into()], &AtomicBool::new(false), context)
            .unwrap();
        assert!(child.definitions.is_empty());
        let result = ChildMcp::connect(
            &entries,
            &["mcp__unused__read".into()],
            &AtomicBool::new(true),
            context,
        );
        assert!(result.is_err());
    }
    #[test]
    fn a_server_name_that_normalizes_is_still_connected_to_its_resolved_tool() {
        // A config key outside `[a-zA-Z0-9_-]` (here a dot) normalizes through
        // `normalizeNameForMCP` before it appears in the public tool name, so
        // the server `my.srv` advertises `mcp__my_srv__fixture_echo`. The
        // child's relevance check must match the same normalization it used to
        // build that name, or the server is dropped and its tool disappears
        // even though the resolved child tool set names it.
        let dir = tempfile::tempdir().unwrap();
        let script =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_stdio_fixture.py");
        let entries = mcp::parse_server_configs(&json!({"mcpServers":{"my.srv":{"command":"python","args":[script,"normal","my.srv",dir.path().join("calls.jsonl")]}}})).unwrap();
        let allowed = vec!["mcp__my_srv__fixture_echo".to_owned()];
        let cancel = AtomicBool::new(false);
        let mut child = ChildMcp::connect(
            &entries,
            &allowed,
            &cancel,
            crate::mcp::HeadersHelperContext::non_interactive(),
        )
        .unwrap();
        assert_eq!(child.definitions.len(), 1);
        let result = child
            .execute(
                &ToolCall {
                    id: "c1".into(),
                    name: allowed[0].clone(),
                    input: json!({"value":"actual"}),
                },
                &cancel,
            )
            .unwrap();
        assert!(
            result.content.contains("my.srv:actual"),
            "{}",
            result.content
        );
    }

    /// `_meta["anthropic/searchHint"]` is legacy `Tool.searchHint`, and the
    /// child host's ToolSearch pool is built from these definitions. Dropping
    /// it here cost a subagent the same +4 hint score the parent keeps
    /// (`client.ts:1774-1781`, `ToolSearchTool.ts:282-285`).
    #[test]
    fn a_child_definition_carries_the_mcp_search_hint() {
        let dir = tempfile::tempdir().unwrap();
        let entries = entries(dir.path(), "search_hint");
        let allowed = vec!["mcp__one__fixture_echo".to_owned()];
        let child = ChildMcp::connect(
            &entries,
            &allowed,
            &AtomicBool::new(false),
            crate::mcp::HeadersHelperContext::non_interactive(),
        )
        .unwrap();
        let definition = child
            .definitions
            .iter()
            .find(|definition| definition.name == allowed[0])
            .expect("the fixture tool reaches the child set");
        assert_eq!(definition.search_hint.as_deref(), Some("whisper zephyr"));
        assert!(child.deferred.contains(&allowed[0]));
    }
    #[test]
    fn independent_connections_enforce_resolved_names_and_close_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let entries = entries(dir.path(), "normal");
        let allowed = vec!["mcp__one__fixture_echo".to_owned()];
        let cancel = AtomicBool::new(false);
        for _ in 0..2 {
            let mut child = ChildMcp::connect(
                &entries,
                &allowed,
                &cancel,
                crate::mcp::HeadersHelperContext::non_interactive(),
            )
            .unwrap();
            assert_eq!(child.definitions.len(), 1);
            let call = ToolCall {
                id: "c1".into(),
                name: allowed[0].clone(),
                input: json!({"value":"actual"}),
            };
            assert!(
                child
                    .execute(&call, &cancel)
                    .unwrap()
                    .content
                    .contains("one:actual")
            );
            let denied = ToolCall {
                name: "mcp__one__not-selected".into(),
                ..call.clone()
            };
            assert!(child.execute(&denied, &cancel).is_none());
            assert!(
                child
                    .execute(&call, &AtomicBool::new(true))
                    .unwrap()
                    .is_error
            );
        }
        let rows: Vec<Value> = std::fs::read_to_string(dir.path().join("calls.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            rows.iter()
                .filter(|row| row["method"] == "initialize")
                .count(),
            2
        );
        assert_eq!(
            rows.iter()
                .filter(|row| row["method"] == "tools/call")
                .count(),
            2
        );
        let initialize_ids: Vec<u64> = rows
            .iter()
            .filter(|row| row["method"] == "initialize")
            .map(|row| row["id"].as_u64().unwrap())
            .collect();
        assert_eq!(initialize_ids, [0, 0]);
        // PROTO-019: legacy's SDK closes the transport without a JSON-RPC
        // `shutdown` request, so the fixture must see none from either client.
        assert_eq!(
            rows.iter()
                .filter(|row| row["method"] == "shutdown")
                .count(),
            0
        );
    }
    #[test]
    fn tool_errors_remain_errors_and_cancel_monitor_signals_both_consumers() {
        let dir = tempfile::tempdir().unwrap();
        let entries = entries(dir.path(), "tool_error");
        let name = "mcp__one__fixture_echo".to_owned();
        let mut child = ChildMcp::connect(
            &entries,
            &[name.clone()],
            &AtomicBool::new(false),
            crate::mcp::HeadersHelperContext::non_interactive(),
        )
        .unwrap();
        assert!(
            child
                .execute(
                    &ToolCall {
                        id: "e1".into(),
                        name,
                        input: json!({"value":"bad"})
                    },
                    &AtomicBool::new(false)
                )
                .unwrap()
                .is_error
        );
        let requested = Arc::new(AtomicBool::new(false));
        let probe = requested.clone();
        let token = CancellationToken::new();
        let monitor = RunCancellation::new(
            Some(Arc::new(move || probe.load(Ordering::Acquire))),
            Some(token.clone()),
        );
        requested.store(true, Ordering::Release);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !monitor.flag.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            thread::yield_now();
        }
        assert!(monitor.flag.load(Ordering::Acquire));
        // The monitor writes flag immediately before cancelling the provider.
        while token.check().is_ok() && std::time::Instant::now() < deadline {
            thread::yield_now();
        }
        assert!(token.check().is_err());
    }
}

impl Drop for ChildMcp {
    fn drop(&mut self) {
        let _ = self.registry.close();
    }
}
