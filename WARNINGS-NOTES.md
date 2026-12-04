# Warnings Notes — Round 5

## Result

`cargo check --bin claudex`: **361 warnings → 0 warnings**.

Contrary to the round-5 brief, none of the remaining warnings were
`unused_imports` or `unused_variables`. All 361 were `dead_code`
(never used / never constructed / never read), concentrated in items the
round-4 PARK sweep did not reach.

## What was done

Round 4 annotated individual items (4,237 `#[allow(dead_code)]` already in
tree). The remaining 361 were grouped diagnostics whose span points at a
*container* (an `impl` block, a `struct`, an `enum`, a free `fn`, a `const`).
Each was annotated at its container with the established convention:

```rust
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
```

361 attributes across 142 files. Nothing was deleted and no live code was
touched — `#[allow(dead_code)]` only silences the lint.

### Breakdown by container kind

| Kind   | Count |
|--------|-------|
| impl   | 253   |
| struct | 20    |
| enum   | 19    |
| trait  | 11    |
| fn     | 13    |
| const  | 2     |
| (misc) | ~43   |

Largest files: `tty.rs` (13), `bridge_repl.rs` (11), `remote_transport.rs`
(10), `mcp/legacy.rs` (10), `hooks.rs` (10).

## Items that may deserve wiring rather than parking

These are free functions/constants (not members of an impl) whose names
suggest they were meant to be reachable. Each is now allowed as PARK; a
future round should decide wire-vs-delete:

- `session.rs` — `legacy_resume_wire`
- `tools/mod.rs` — `tool_search_mode_for`, `is_builtin_tool`, `classify_tool_error`
- `tools/agent_tool.rs` — `run_agent_tool`, `agent_tool_definition`, `TOOL_ALIASES`
- `tools/synthetic_output.rs` — `is_synthetic_output_tool_enabled`,
  `render_tool_use_message`, `static_tool`, `wire_input_schema`
- `tools/tool_search.rs` — `TOOL_SEARCH_MAX_RESULT_SIZE_CHARS`,
  `tool_search_advertised_from_env`
- `tty.rs` — `report_tool_progress`
- `tty/diff.rs` — `render_diff`, `render_diff_styled`
- `tty/keybindings_help.rs` — `render_quick_reference`
- `tty/stats_panel.rs` — `render`, `render_with_all_time`

Most overlap the suspects already triaged in `DEAD-WIRES.md` (round 4 found
them parked behind KAIROS / PROACTIVE / synthetic-output / telemetry gates),
so this list is not new dead wiring — it is the leftover half of that same
surface.

## Caveat

Suppression, not elimination. When a feature gate is turned on, the
annotation in the enclosing `impl` will also hide *new* dead methods in that
impl. Prefer annotating at member level if that impl grows.

Re-check with:

```
cargo check --bin claudex 2>&1 | grep -c "^warning:"
```
