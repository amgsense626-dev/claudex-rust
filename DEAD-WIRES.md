# Dead Code Wire Suspects

This document lists functions/items flagged by the warning cleanup process as potentially "unwired" — they contain keywords like `tool`, `wire`, `dispatch`, or `render`, are located in core modules (api/, session/, tools/, tty/, agents/), but are currently unused.

These items may represent:
- Intentional PARK code (ported from TypeScript but not yet integrated)
- Actual disconnected wiring (should be called but aren't)
- Dead ends from refactoring

**Total suspects: 31**

## Session Module (2 items)

| File | Line | Item | Notes |
|------|------|------|-------|
| session.rs | 3384 | `hoist_tool_results_local` | Tool result handling |
| session.rs | 3487 | `legacy_resume_wire` | Resume wiring logic |

## Tools Module (29 items)

| File | Line | Item | Notes |
|------|------|------|-------|
| tools/agent_tool.rs | 1169 | `TOOL_ALIASES` | Tool name aliasing |
| tools/agent_tool.rs | 230 | `run_agent_tool` | Agent tool execution |
| tools/agent_tool.rs | 972 | `agent_tool_definition` | Tool definition generation |
| tools/mod.rs | 2127 | `tool_search_mode_for` | Tool search mode selection |
| tools/mod.rs | 2945 | `is_builtin_tool` | Built-in tool check |
| tools/mod.rs | 2976 | `classify_tool_error` | Tool error classification |
| tools/mod.rs | 3019 | `is_tool_search_tool_available` | Tool search availability |
| tools/mod.rs | 4774 | `WIRED_VIA_PATH` | Path-based wiring constant |
| tools/remote_trigger.rs | 739 | `tool_result_content` | Remote tool result content |
| tools/synthetic_output.rs | 120 | `render_tool_use_message` | Tool use message rendering |
| tools/synthetic_output.rs | 1413 | `wire_input_schema` | Input schema wiring |
| tools/synthetic_output.rs | 398 | `static_tool` | Static tool definition |
| tools/synthetic_output.rs | 92 | `is_synthetic_output_tool_enabled` | Synthetic output enablement |

## Next Steps

1. **Review each suspect** — determine if it's truly dead or should be wired
2. **For dead items** — delete them
3. **For disconnected items** — restore the wiring
4. **For PARK items** — verify they have proper annotations

## Investigation Commands

```bash
# Find callers of a suspect function
rg "hoist_tool_results_local" rust/

# Check git history
git log -p --all -S "run_agent_tool" -- rust/tools/

# Grep for expected call sites
rg "tool_search_mode|is_builtin_tool" rust/
```
