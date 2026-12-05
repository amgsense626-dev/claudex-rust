# Audit Backlog — 2026-12-04

Source: 8-dimension read-only audit (683 tool calls, 7/8 dimensions completed;
`effort-thinking` dimension failed with a transport error and must be re-run).

Status legend: `[ ]` pending · `[~]` in progress · `[x]` done

## High severity

- [ ] **Bash path-validation bypass through `env` / unknown base commands**
  `rust/tools/path_validation.rs` `strip_wrapper_patterns` (~:1047) only strips
  timeout/time/nice/stdbuf/nohup. `env` is handled only in `strip_wrappers_from_argv`,
  reachable only when an AST is supplied — production passes `None, None`
  (`rust/tools/mod.rs:1171`). Result: `env rm -rf /x` bypasses path extraction,
  dangerous-removal ask, and working-directory validation; `Bash(env:*)` grants
  auto-allow it. Fix: add `env` stripping (with its own flag skipping) to the
  string path, or tokenize and route through `strip_wrappers_from_argv`.

- [ ] **`ensure_limits_and_health` raises untyped `bail!` errors**
  `rust/agent_diagnostics.rs:882-911`. Untyped strings make `limit_exceeded()`
  (`rust/subagent_runner.rs:1713-1734`) return `None`, aborting the whole run and
  abandoning remaining tool calls without synthetic results — violating the
  every-`tool_use`-has-`tool_result` invariant. Fix: return
  `limit_reached_many(&limits.critical_violations)` like `agent_execution.rs:475`.

- [ ] **`ToolTimeout` cancellation flag races with a tool error result**
  `rust/subagent_runner.rs:1972-2003`. If the deadline expires while the tool
  returns its own error, the shared flag stays set and the next tool in the batch
  is falsely aborted with `timed_out_run()`. Fix: capture `was_expired` before
  `drop(timeout)` and require it in the abort guard.

- [ ] **`stored_access_token` hands out tokens that expire mid-request**
  `rust/auth.rs:2832-2894` uses `oauth_expired` (zero margin) instead of
  `oauth_expired_with_buffer` (5 min, used by every refresh path at :3226).
  Fix: use the buffered predicate.

- [ ] **`count_tokens_async` over-retries**
  `rust/api.rs:7415-7445`: the status branch increments a local `attempt` that is
  never fed back into the outer `attempts` iterator, so `max_retries = 1` can issue
  three requests. Fix: single counter checked before each sleep-and-continue.

- [ ] **Token estimate ignores `ToolResult::content_blocks`**
  `rust/compact.rs:2140-2142` counts only the summary string; block-array results
  (image/file reads) are undercounted, so the content budget never fires for them.
  Mirror `tool_result_budget.rs:233-258`. Same bug in the time-based microcompact
  path (`:2194-2203`) for both clearing and `tokens_saved`.

- [ ] **`rewind_to` leaves stale content-replacement records**
  `rust/session.rs:1512-1551`: `ContentReplacement` entries survive transcript
  truncation, so after rewind the budget treats fresh results as already replaced
  (FROZEN). Fix: drop replacement entries whose tool_use ids no longer exist.

- [~] **MCP startup aborts the whole session on a tool-name collision**
  `rust/mcp/legacy.rs:17344`, `rust/main.rs:14193`, `:14006` `bail!` where the IDE
  loop (`legacy.rs:17310`) and `McpRegistry::install` both drop the loser. A single
  colliding server currently kills all MCP loading. Fix: log + continue.
  *Partially fixed*: the registry-level collision is now `log + continue` and the
  default `--mcp-tool-prefix auto` qualifies colliding tools so nothing is
  dropped, but the `bail!` sites in `main.rs`'s startup loops still abort on a
  name that collides with a BUILT-IN tool (a different collision than the
  cross-server one this item is about); that remains open.

- [ ] **`perf_diagnostics` test target does not compile**
  `tests/perf_diagnostics.rs` mounts `rust/perf/mod.rs`; 9 unresolved-import errors
  (`crate::tools`, `crate::compact`, ...), so `cargo test --tests` is non-zero.

- [ ] **CI clippy/rustfmt gates are advisory**
  `.github/workflows/ci.yml:127-136`, `quality.yml:46-47,90` carry
  `continue-on-error: true`, so warning regressions never block a merge.

## Medium severity

- [ ] `rust/tty/live_band_layout.rs:303-326` — streaming placeholder truncation can
  leave a one-cell gap when the row ends on a 2-cell emoji.
- [ ] `rust/tty/stats_panel.rs:435,439` — `label.len()` (bytes) instead of
  `Span::width()` for compact control labels.
- [ ] `rust/tty/logo_full.rs:169` — padding math can underflow when the billing
  string contains wide glyphs.
- [ ] `rust/tty/ui.rs:579` — `wrap_dialog_lines` emits a phantom trailing row when
  input ends with a full-width glyph exactly at `room`.
- [ ] `rust/tty/diff.rs:413-427` — styled single-span rows lose background on the
  right edge of continuation rows.
- [ ] `rust/agent_execution.rs:430-433,669-678` — `max_memory_mb` measures whole-
  process working set, so concurrent agents trip each other's limit.
- [ ] `rust/agent_lifecycle.rs:356-377` — `manager.transition(Running)` bypasses
  `PauseToken` validation that `resume()` enforces.
- [ ] `rust/subagent_runner.rs:2601-2628` — notifications flatten limit stops,
  timeouts and panics into a plain `failed` status.
- [ ] `rust/permissions.rs:4218-4220,4434` — identical rule text from project and
  user settings is always re-rooted to the user config dir, weakening project deny.
- [ ] `rust/permissions.rs:5043,5281` — shell validators get
  `additional_working_directories: Vec::new()`, so their own `addDirectories`
  suggestion never takes effect.
- [ ] `rust/api.rs:6396-6411` — cloud-credential retry continues past `max_retries`
  on the last attempt.
- [ ] `rust/api.rs:9800-9810` — SSE 1 MiB frame cap can be bypassed by padding the
  body with newlines between fields.
- [ ] `rust/auth.rs:3632-3665` — OAuth refresh lock file is created without the
  tightened Windows ACL.
- [ ] `rust/compact.rs:2563,2583` — non-saturating `text_block_message_count`.
- [ ] `rust/context_analysis.rs` — entire module unwired; context token breakdown
  never reaches analytics. Wire into the auto-compact path in `main.rs`.
- [ ] `rust/mcp/legacy.rs:12763` — same-server collision dropped with no log;
  `validate_tool_definitions` hard-rejects a refresh, freezing that server's tools.
- [ ] `rust/mcp/legacy.rs` — closed SSE/WS servers are only detected on
  `refresh_mcp_definitions`; add an independent sweep.
- [ ] `rust/mcp/legacy.rs:14893,14563` — a reconnect worker in flight at shutdown
  can install a client into a closed registry.
- [ ] `rust/tty/theme.rs:1564`, `theme_picker.rs:1874` — module-local mutexes instead
  of the binary-wide `process_env_guard`.
- [ ] `scripts/serial-groups.txt` vs `.config/nextest.toml` — two serial groups exist
  in only one runner (`upstream_proxy::`, `error_log::`).

## Low severity

- [ ] `rust/tools/tool_result_offload.rs:206` — offload and per-message budget
  fail open when the tool-results directory cannot be resolved.
- [ ] `rust/tools/shell_tools.rs:2878` — raw stdout (up to 64 KiB) still enters the
  `tool_use_result` transcript frame after content was offloaded.
- [ ] `rust/api.rs:3513,3641` — `retry_after` / `get_retry_after_ms` disagree on
  HTTP-date `Retry-After`, splitting fast-mode cooldown behavior.
- [ ] `rust/plugins.rs:3277` — MCPB manifest name used as a server name without a
  charset or collision check.
- [ ] `rust/plugins.rs:2555` — plugin skill directory lists differ between the
  `/skills` panel and the command registry.
- [ ] `rust/session.rs:6746` — index `stamp_matches` ignores `content_hash`, so a
  same-size rewrite inside one mtime tick can serve a stale projection.
- [ ] `tests/*pty_fixture.rs` (8 files) — `#[allow(dead_code)]` missing before the
  `rust/pty.rs` `#[path]` mount, producing ~20 warnings per target.
- [ ] `.github/workflows/benchmarks.yml:109-113` — regression check is a no-op
  placeholder; `scripts/check_regression.py` is never invoked.

## Re-run needed

- [ ] `effort-thinking` audit dimension (transport error mid-run). Focus:
  `chat_effort.rs` + `providers.rs` `thinking_parameters` / `thinking_intent` /
  `effective_thinking_budget`, and TUI effort chip vs actual wire fields.
