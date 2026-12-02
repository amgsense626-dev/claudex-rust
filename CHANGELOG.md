# Changelog

All notable changes to Claudex Rust will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Capability-tier model selection (`fast` / `balance` / `quality`) through `modelSelection`, `modelTier` (`model_tier`), and explicit `modelAliases`; agent `model` values are opaque deployment IDs, `inherit`, or configured aliases.
- Model metadata catalog (`model_catalog.rs`) with provider-scoped capabilities, context/output/thinking limits, pricing, conservative unknown-model defaults, and an optional replaceable table. Known IDs use prefix plus recognised version/provider suffix matching; unknown IDs never inherit a family from a substring.
- Shared atomic writer (`fs_atomic.rs`) for settings, plugin state, and task-store documents. It writes a sibling temp file, fsyncs, optionally applies an ACL, and commits with `tempfile::persist`, so a failed commit leaves the previous document intact.
- Session index sidecar (`.sessions-index.json`) for `list`, `latest`, and `search`. Entries are validated by schema version, size, mtime, and content hash; a warm index lists many sessions without reading their bodies.
- In-process OAuth refresh single-flight keyed by config directory. Concurrent 401 refreshes queue, re-read storage, adopt another caller's token, and otherwise perform exactly one token POST.
- Error-log sink groundwork: a 100-entry in-memory ring, a bounded pre-sink event queue with eviction count, a turn-scoped watermark, and an append-only JSONL file sink at the config directory's `error.log`.
- Keyboard-accessible bypass mode in the `Shift+Tab` permission cycle for local sessions, still subject to policy and remote-session restrictions.
- Semantic diff colouring, surface contrast separation, and an extended theme resolver in the TUI.
- Agent resource limits (turns, tokens, duration, tool timeout) and bounded diagnostics retention.

### Changed
- Agent `model` values are opaque deployment references; `modelTier` is the capability selector. Legacy family names are no longer rewritten for agent definitions. Child selection is: call selectors → run override → agent definition → `CLAUDE_CODE_SUBAGENT_MODEL` → parent; an unmapped tier inherits the parent and a cross-provider mapping is refused.
- Effort resolves in one documented order: `CLAUDE_CODE_EFFORT_LEVEL` → the current in-process choice (`/effort` over `--effort`, then agent `effort`, then `--thinking enabled` implied `high`) → saved `effortLevel`/disabled setting → provider default. `auto`/`unset` in the environment masks the session preference.
- TUI first pass: the same prompt marker and bottom rule during a busy turn, permission cycling without interrupting a reply, `/effort` and `/model` pickers, transcript/read/find/expand flows, and extended theme handling. The second TUI pass is not complete; account catalogs, live cancellation, and some remaining interactive pickers are still migration work.
- Busy-turn composer uses the same prompt marker and keeps its bottom rule while a draft is present.
- Thinking/effort resolution now respects provider capabilities, advertises ignored budgets, and degrades safely at budget boundaries.
- Windows credential files for custom API keys and OAuth sidecars inherit the hardened DACL used by `oauth.json`.
- File-history backups and factory reset now clean snapshots and backups; snapshot eviction is bounded and reference-safe.
- Remote transport reads and retries observe idle timeouts, cancellation, and frame-size limits.

### Fixed
- Thinking effort now resolves through one budget-selection rule shared by the adapter and `EffortReport`: explicit request budgets outrank `MAX_THINKING_TOKENS` (including `=0`), adaptive mode cannot resurrect a discarded budget, and report labels are derived from the final wire fields.
- `max_tokens` context-overflow retries rebuild generated thinking budgets against the lowered ceiling instead of treating the previous wire clamp as fixed.
- Effort settings are kept honest across model capability gates: unsupported levels are omitted and reported as unavailable rather than shown as sent. Gateway rejection cache clearing is now scoped so a model swap only invalidates the previous model's entry.
- Same-process subagent resume after completion (terminal state is released while diagnostics are retained).
- Post-run hook or worktree-cleanup failures no longer discard a completed subagent report.
- Session checkpoint IDs are unique across rewinds.
- MCP `resources/list` omits an empty `params` object, matching the legacy wire.
- `--effort max` / thinking budgets and provider-specific effort fields stay consistent between the status line and the request body.

### Security
- Persistent documents (settings, plugin state, task store) share one atomic commit path; a failed commit never deletes the previous file.
- OAuth refresh callers in one process collapse to a single exchange and adopt the winning credential; the remaining cross-process window is narrowed by re-reading storage before the write and recovered by the 401 retry path.
- Credential files keep the hardened Windows DACL, and diagnostics continue to report credential sources without printing secret values.

### Known Limitations
- Three timing-sensitive tests are known to be flaky when the whole suite runs with default parallelism: the session-index warm-list timing check, the MCP `headersHelper` deadline check, and the MCP loopback OAuth flow/reconnect check. They pass with `--test-threads=1` or in their module's serial lock; see [CONTRIBUTING.md](CONTRIBUTING.md#clean-windows-test-environment).
- The TUI second pass is incomplete (account catalogs, live cancellation, some interactive pickers).
- OAuth refresh is single-flight within one process only; a cross-process refresh lock file is not implemented. Concurrent processes rely on the storage re-read, CAS before write, and the 401 retry path.
- The model catalog is built-in; unknown IDs use conservative provider defaults or the owning module's legacy fallback rather than being inferred from their spelling.

### Documentation
- Added ARCHITECTURE.md with system design documentation
- Added CONTRIBUTING.md with development guidelines
- Added comprehensive CHANGELOG.md
- Updated README with capability-tier models, effort precedence, bypass/TUI behavior, and clean-environment testing.

## [0.1.0] - 2024-11-28

Initial Rust implementation of Claudex CLI. This release represents the migration foundation with core functionality ported from the TypeScript codebase.

### Added

#### Core Features
- Rust-native CLI with clap argument parsing
- Support for Anthropic Messages API and OpenAI-compatible endpoints
- Interactive REPL with multi-turn conversations
- Single-request mode (`-p` flag) with stdin support
- Session management (create, resume, fork, rewind, export)
- Configuration resolution from files, environment variables, and CLI arguments
- Bearer token authentication (OAuth PKCE flow)
- API key authentication (Anthropic, OpenAI)

#### Session Management
- Versioned JSON session format (non-JSONL)
- Session operations: `--continue`, `--resume`, `--fork-session`, `--rewind-to`
- One-way migration from legacy JSONL sessions (`--migrate-session`)
- File locking for concurrent access safety
- Session metadata: ID, title, parent lineage, working directory
- Commands: `claudex session list`, `claudex session search`, `claudex session show`

#### Tools
- File operations: `Read`, `Write`, `Edit`, `Glob`
- Content search: `Grep` with regex support
- Process execution: `Bash` with security analysis
- Subagent spawning: `Agent` tool
- Plan mode: `EnterPlanMode`, `ExitPlanMode`
- Background tasks: `Monitor`, `CronCreate`, `CronDelete`, `CronList`
- User interaction: `AskUserQuestion`

#### MCP Integration
- stdio transport for MCP servers (child processes)
- Server discovery from `.mcp.json`, plugin manifests, explicit config
- Tool list fetching and invocation (JSON-RPC 2.0)
- Prompt and resource discovery
- Commands: `claudex mcp add/list/get/remove/prompts/resources`

#### Permission System
- Permission modes: `default`, `acceptEdits`, `bypassPermissions`, `dontAsk`, `plan`
- Path validation with working directory sandboxing
- Bash command security analysis
- Destructive operation detection
- PowerShell security analysis (Windows-specific)

#### Terminal UI
- Interactive REPL with multi-line input
- External editor integration (EDITOR environment variable)
- History navigation
- Model picker (Alt+P)
- Progress rendering during streaming responses
- OSC-52 clipboard integration (`/copy`)

#### Background Jobs
- Detached request execution
- Commands: `claudex ps`, `claudex logs`, `claudex attach`, `claudex kill`
- Persistent job tracking
- Log file management

#### Git Integration
- Repository state detection (branch, HEAD, remotes)
- Worktree management: `claudex worktree create/remove`
- Safe Git boundaries (no arbitrary directory deletion)
- Interactive `/diff` command for working tree status

#### Slash Commands
- `/clear` - Start new conversation
- `/exit` - Quit REPL
- `/model` - Switch active model
- `/compact` - Compress session history
- `/skills` - List available prompt skills
- `/init` - Generate/improve CLAUDE.md
- `/review` - Pull request review prompt
- `/security-review` - Security-focused review
- `/plan` - Enter read-only planning mode
- `/branch` - Fork session to new lineage
- `/files` - List files in session context
- `/memory` - List instruction files
- `/hooks` - List configured hooks
- `/diff` - Show Git working tree status
- `/export` - Export session
- `/rename` - Rename session
- `/tag` - Tag session
- `/rewind` - Rewind message history
- `/copy` - Copy response to clipboard
- `/doctor` - Runtime diagnostics
- `/agents` - List agent definitions
- `/release-notes` - View changelog

#### Plugins
- Local plugin discovery (project and user directories)
- Remote plugin sources: GitHub, Git, npm, pip
- Prompt-only plugin loading
- Bundle format: `.mcpb` / `.dxt` (DEFLATE-compressed)
- Marketplace manifests
- Commands: `claudex plugin list/add/remove/update`

#### Hooks
- Command hooks (shell commands)
- HTTP hooks (POST requests)
- Events: `before_request`, `after_response`, `tool_call`, `tool_result`
- Configuration via `hooks/hooks.json`

#### Remote Connectivity
- WebSocket direct connect (`claudex server connect`)
- Remote control client (`claudex remote-control connect`)
- Bearer token authentication for remote sessions
- TLS enforcement for non-loopback endpoints

#### Output Formats
- `text` - Plain text (default)
- `json` - Structured result envelope
- `stream-json` - NDJSON event stream

#### Configuration
- Config directory: `~/.claudex/` (Windows: `%USERPROFILE%\.claudex\`)
- Config file: `config.json` with API format, base URL, model, max tokens
- Environment variables: `CLAUDEX_*`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`
- Legacy Doge config read-through (read-only, `~/.doge/`)
- Commands: `claudex config show`, `claudex config path`

#### Developer Tools
- `claudex doctor --details` - Environment diagnostics
- `claudex auth status` - Credential source inspection
- `claudex completion bash|zsh|fish|powershell` - Shell completion scripts
- `--dump-system-prompt` - Offline system prompt preview

#### Authentication
- API keys from environment variables
- Bearer tokens from OAuth PKCE flow (`claudex auth login`)
- Refresh token exchange (`claudex auth login --refresh-token`)
- Token storage in credential file (separate from config)
- Commands: `claudex auth status`, `claudex auth login`, `claudex auth logout`

### Changed
- **Breaking**: Windows-only build (enforced at compile time)
- **Breaking**: Rust-native session format (not compatible with legacy JSONL without migration)
- **Breaking**: Separate config directory (`~/.claudex/` vs `~/.doge/`)
- Default package scripts now use Rust binary (`bun run dev`, `bun run start`)

### Fixed
- Session corruption on SIGINT during write (atomic file operations)
- Race conditions in concurrent session access (file locking)
- Path traversal vulnerabilities in file tools (validation)

### Security
- TLS enforcement for remote API endpoints (HTTP allowed for localhost only)
- Credential isolation (never logged or included in diagnostics)
- Sandbox enforcement for file operations
- Bash command injection prevention
- PowerShell constrained language mode validation

### Performance
- HTTP/2 connection pooling via reqwest
- Rustls for TLS (no OpenSSL dependency)
- Streaming SSE parsing (no full response buffering)
- Lazy session loading (messages loaded on-demand)
- Atomic writes with tempfile → rename

### Known Limitations
- **Platform**: Windows only (macOS/Linux builds fail at compile time)
- **TUI**: Some interactive pickers not yet ported (model picker uses production implementation)
- **Plugins**: Prompt-only (native components not supported)
- **Hooks**: Command/HTTP only (agent hooks declared but not wired)
- **MCP**: stdio only (HTTP/SSE transport declared but incomplete)
- **Remote Control**: Headless WebSocket only (full bidirectional not ported)
- **Legacy Sessions**: Read-only migration available (`--migrate-session`), no auto-fallback
- **Slash Commands**: Some remain unavailable (`/insights`, `/commit`, `/commit-push-pr`, `/cost`, `/stats`, `/usage`)

### Migration Notes

#### From Legacy TypeScript
- **Config Directory**: `~/.doge/` → `~/.claudex/`
- **Session Format**: JSONL → versioned JSON (use `--migrate-session` for one-way import)
- **API Keys**: Now read from `CLAUDEX_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`
- **Legacy Compatibility**: Rust can read legacy Doge config (read-only, no writes)
- **Legacy Runtime**: Still available via `bun run legacy:dev` for unported features

#### Coexistence
- Rust binary and TypeScript runtime can coexist
- Separate data directories (no conflicts)
- Legacy config read-through enabled by default
- Use `CLAUDEX_CONFIG_DIR` to fully isolate Rust configuration

### Dependencies
- Rust 1.98+ required
- Core: `clap`, `serde`, `serde_json`, `anyhow`, `tokio`
- HTTP: `reqwest`, `tungstenite`, `eventsource-stream`
- TUI: `ratatui`, `crossterm`
- Tools: `walkdir`, `glob`, `regex`, `globset`
- Security: `sha2`, `base64`, `jsonschema`
- Concurrency: `fs4` (file locking), `tempfile` (atomic writes)

### Documentation
- README.md updated with Rust usage
- Build instructions for Windows
- Configuration guide
- Command reference
- Migration guide

---

## Version History

### [0.1.0] - 2024-11-28
Initial Rust implementation

---

**Note**: Version 0.1.0 represents the migration foundation. Many features from the TypeScript codebase are ported, but some remain in TypeScript. See "Known Limitations" for the current boundary between Rust-native and TypeScript-retained functionality.
