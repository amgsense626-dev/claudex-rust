# Claudex Architecture

## Overview

Claudex is a Rust CLI for Anthropic Messages and OpenAI-compatible Chat Completions endpoints. This document describes the architecture of the Rust implementation, which is migrating functionality from the original TypeScript codebase.

## System Architecture

### High-Level Components

```
┌─────────────────────────────────────────────────────────┐
│                     CLI Layer                           │
│  (bootstrap, cli_args, commands, slash commands)        │
└──────────────────┬──────────────────────────────────────┘
                   │
┌──────────────────▼──────────────────────────────────────┐
│                  Request Layer                          │
│  (api, providers, auth, model_runtime)                  │
└──────────────────┬──────────────────────────────────────┘
                   │
┌──────────────────▼──────────────────────────────────────┐
│                  Session Layer                          │
│  (session, session_jsonl, messages, context)            │
└──────────────────┬──────────────────────────────────────┘
                   │
┌──────────────────▼──────────────────────────────────────┐
│                   Tool Layer                            │
│  (tools/*, mcp, hooks, permissions)                     │
└──────────────────┬──────────────────────────────────────┘
                   │
┌──────────────────▼──────────────────────────────────────┐
│                 Output Layer                            │
│  (output, tty, print_io, structured_io)                 │
└─────────────────────────────────────────────────────────┘
```

## Core Modules

### Bootstrap & Entry (`bootstrap.rs`, `main.rs`)

**Purpose**: Entry point classification, early option parsing, and dispatch.

- **Bootstrap Classification**: Determines if the invocation is a fast path (version, help) or requires full initialization
- **Main**: Orchestrates the full request lifecycle
- **Platform**: Windows-only by design (compile-time guard at `main.rs:1-2`)

### Configuration (`config.rs`, `doge_config.rs`)

**Purpose**: Settings resolution from environment, files, and CLI arguments.

**Resolution Order** (highest to lowest precedence):
1. CLI arguments (`--model`, `--base-url`, etc.)
2. `CLAUDEX_*` environment variables
3. Explicit config file (`--settings`)
4. Default config (`~/.claudex/config.json`)
5. Legacy Doge config (read-through only, `~/.doge/.claude.json`)

**Key Types**:
- `Config`: Merged runtime configuration
- `Provider`: API endpoint configuration (format, base URL, model, tokens)

### API Layer (`api.rs`, `providers.rs`, `auth.rs`)

**Purpose**: Provider-agnostic HTTP request handling.

**Components**:
- **Provider Abstraction**: Unified interface for Anthropic Messages API and OpenAI Chat Completions
- **Authentication**: API keys, bearer tokens (OAuth), refresh tokens
- **Retry Logic**: Exponential backoff with jitter, 529 overload handling
- **Request Building**: Messages format, system prompts, tool definitions

**Supported Providers**:
- Anthropic (Messages API v1)
- OpenAI-compatible endpoints (Chat Completions)

**OAuth refresh single-flight.** `auth::refresh_stored_oauth` keys an in-process refresh mutex by config directory. The first caller performs the token exchange after re-reading `oauth.json`; concurrent callers queue on the same mutex, re-read the file, and adopt the winning token instead of posting a second refresh. The write is guarded by a compare-before-commit check. A cross-process lock file is not implemented: another process can still write between the final read and the rename, which the storage re-read and the 401 retry path narrow and recover. `api::ApiClient` refreshes at most once per request run. `apiKeyHelper` execution has a separate single-flight (`API_KEY_HELPER_RUN`) so concurrent cold reads run the helper once.

### Model Catalog and Capability Tiers (`model_catalog.rs`, `model_tiers.rs`)

**Purpose**: Provider-neutral model metadata and the agent/tool capability selector.

**ModelCatalog**:
- A provider-scoped table of `ModelDescriptor` values: capability bits, context window, default/upper output limits, thinking-budget ceiling, optional pricing, and display name.
- `lookup_known` matches a raw ID by prefix plus a recognised version/provider suffix; an unknown ID never inherits a family from a substring. `lookup` falls back to the provider's conservative default descriptor.
- `catalog()` returns the installed override when present, otherwise the built-in table. `install` is the single replacement seam; `main.rs` does not need to call it.
- Consumers: request beta/feature gates call `lookup_known` and keep their legacy branch for unknown IDs; compact/context calculations use `lookup` for context, output, and thinking limits; provider request building reads the same capability bits.

**Capability tiers**:
- `ModelTier::{Fast, Balance, Quality}` with case-insensitive parsing.
- `AgentModelRoutes::select` resolves either an opaque `model` reference or a `modelTier`; supplying both is an error.
- `modelSelection.<tier>` binds a capability to a deployment. An unmapped tier or `inherit` resolves to the parent; a mapping bound to a different or unverified provider is refused.
- `modelAliases` is interpreted only for explicit entries. A string value may name a capability or an exact deployment; the object form `{ "model": ..., "tier": ... }` attaches a capability to an opaque ID.
- The selected model is checked against the session's model policy before it is returned.

### Session Management (`session.rs`, `session_jsonl.rs`)

**Purpose**: Conversation state persistence and retrieval.

**Rust-Native Format**:
- Versioned JSON store (not JSONL)
- Messages with role, content, tool calls, tool results
- Session metadata: ID, title, parent, fork lineage, working directory
- File locking (`fs4`) for concurrent access safety

**Operations**:
- Create new session
- Resume by ID
- Fork with history preservation
- Rewind to message checkpoint
- Export (without credentials)

**Migration**: Legacy JSONL sessions can be imported via `--migrate-session` (one-way, with validation).

**Session index.** `SessionStore` keeps a hidden `.sessions-index.json` sidecar beside the session files. It is a cache, never the source of truth:

- `SessionIndex` carries a whole-file schema version; each `SessionIndexEntry` also carries its own version and a list-relevant projection of one session.
- `refresh_index` scans `*.json` files while skipping the sidecar, validates each entry by version, file size, and mtime, and recomputes an FNV-1a content hash when the stamp moved. A changed body triggers a full read and rebuild; a moved mtime with the same hash updates only the stamp.
- Entries for files no longer present are dropped. The rebuilt index is committed atomically; a failed index write is reported but does not fail the listing.
- `list`, `latest`, and `search` read the index; a warm index can list a thousand sessions without parsing session bodies. `save` updates the entry for the saved session.
- Damaged session files are recorded as read errors and skipped without renaming them.

**Atomic persistence (`fs_atomic.rs`).** One writer backs settings, plugin state, and task-store documents. It creates a temporary file in the destination's own directory, writes and optionally fsyncs the bytes, preserves the existing permissions, optionally applies an ACL callback, and commits with `tempfile::persist`. On Windows, `persist` uses `MOVEFILE_REPLACE_EXISTING`; a failed commit drops the temp file and leaves the previous destination untouched. Callers must create the parent directory; the writer deliberately does not resolve symlinks. `auth.rs`, `model_runtime.rs`, and `doge_config.rs` still carry their own writers and are migration candidates.

### Tool System (`tools/mod.rs`, `tools/*.rs`)

**Purpose**: Extensible tool execution with permission control.

**Built-in Tools**:
- **File Operations**: `Read`, `Write`, `Edit`, `Glob`
- **Search**: `Grep` (content search)
- **Process**: `Bash` (shell command execution)
- **Agent**: Subagent spawning
- **Plan Mode**: `EnterPlanMode`, `ExitPlanMode`
- **Background Tasks**: `Monitor`, `CronCreate`
- **MCP**: Dynamic tool discovery from MCP servers

**Permission System** (`permissions.rs`, `permission_prompt.rs`):
- Permission modes: `default`, `acceptEdits`, `bypassPermissions`, `dontAsk`, `plan`
- Path validation: Sandbox enforcement, working directory boundaries
- Security gates: Bash command analysis, destructive operation detection

### MCP Integration (`mcp.rs`, `child_mcp.rs`)

**Purpose**: Model Context Protocol server lifecycle and tool discovery.

**Supported Transports**:
- **stdio**: Child process communication
- **HTTP / SSE / WebSocket**: Remote MCP servers (`rust/mcp/legacy.rs` parses and
  labels all three; the same registry drives every transport)

**Operations**:
- Server discovery from `.mcp.json`, plugin manifests, explicit config
- Tool list fetching
- Tool invocation with JSON-RPC 2.0
- Prompt and resource discovery

**Command Interface**:
```bash
claudex mcp add CONFIG NAME -- COMMAND [ARGS...]
claudex mcp list CONFIG
claudex mcp prompts CONFIG
claudex mcp resource CONFIG SERVER URI
```

### Terminal UI (`tty.rs`, `tty_modules/`)

**Purpose**: Interactive REPL with editor integration.

**Features**:
- Multi-line input with external editor support
- History navigation
- Model picker (Alt+P)
- Slash command expansion
- Progress rendering
- OSC-52 clipboard integration

**Modularization** (in progress):
- `tty_modules/`: Breaking monolithic `tty.rs` into focused modules

### Output System (`output.rs`, `print_io.rs`, `structured_io.rs`)

**Purpose**: Format-agnostic response rendering.

**Formats**:
- **text**: Plain text (default)
- **json**: Structured result envelope
- **stream-json**: NDJSON stream with events

**Destinations**:
- stdout (foreground requests)
- Background logs (`~/.claudex/background/`)
- Remote transport (WebSocket, CCR v2)

**Error log sink (`error_log.rs`)**:
- A process-global `ErrorLogState` holds a 100-entry in-memory ring, a bounded 1024-event pre-sink queue, the attached sink, an eviction counter, and the last API request marker.
- `log_error` appends to the ring and either forwards to the attached sink or queues the event. Sink callbacks run after the state lock is released, so a sink that logs again cannot deadlock.
- `attach_error_log_sink` is idempotent: the first sink wins, and queued events are replayed outside the lock. `attach_default_file_sink` installs the append-only JSONL `FileErrorLogSink` at `<config>/error.log`; the sink has its own write lock so concurrent callbacks cannot interleave lines.
- `ErrorLogWatermark` plus `errors_since` scope `error_during_execution.errors[]`-style reads to the current turn. `main` attaches the default file sink as early as possible and logs the final run error; a missing or unwritable config directory is non-fatal.

### Hooks System (`hooks.rs`)

**Purpose**: User-defined command/HTTP hooks triggered at lifecycle events.

**Hook Types**:
- **Command hooks**: Shell commands with environment variables
- **HTTP hooks**: POST requests with JSON payloads
- **Agent hooks**: Model-driven hooks (declared but not fully wired)

**Events**:
- `before_request`, `after_response`
- `tool_call`, `tool_result`
- Session lifecycle events

### Background Jobs (`tools/background_tasks.rs`, `tools/cron.rs`)

**Purpose**: Detached request execution with process management.

**Commands**:
```bash
claudex --background -p "prompt"  # Start background job
claudex ps                        # List running jobs
claudex logs ID                   # View job output
claudex attach ID                 # Attach to job (headless)
claudex kill ID                   # Stop job
```

**Cron-style Scheduling**:
- `CronCreate`: Schedule recurring requests
- Persistent across process restarts

### Git Integration (`git_state.rs`, `git_operation.rs`, `git_diff.rs`)

**Purpose**: Repository state inspection and worktree management.

**Operations**:
- Branch/remote/HEAD detection
- Diff generation
- Worktree creation/removal
- Safe Git boundaries (no arbitrary directory deletion)

**Worktree Commands**:
```bash
claudex worktree create NAME [REPOSITORY]
claudex worktree remove PATH
```

### Plugins (`plugins.rs`, `plugin_grammar.rs`)

**Purpose**: Prompt-only plugin loading from local/remote sources.

**Supported Sources**:
- Local directories
- GitHub repositories
- Git repositories
- npm packages
- pip packages

**Bundle Format**: `.mcpb` / `.dxt` (DEFLATE-compressed)

**Discovery**:
- Project `.claude/` directories
- User plugin directory (`~/.claudex/plugins/`)
- Marketplace manifests

### Remote Connectivity (`direct_connect.rs`, `remote_transport.rs`)

**Purpose**: WebSocket-based remote session execution.

**Modes**:
- **Direct Connect**: Unauthenticated WebSocket (loopback only without `--dangerously-skip-permissions`)
- **Remote Control**: Authenticated WebSocket with bearer token
- **SDK Remote**: Managed Agents backend

**Security**:
- TLS required for non-loopback
- Bearer token validation
- Tool approval flow

## Data Flow

### Single-Request Flow

```
User Input
  ↓
Bootstrap Classification
  ↓
CLI Argument Parsing (clap)
  ↓
Config Resolution
  ↓
Auth Credential Lookup
  ↓
Session Load/Create
  ↓
System Prompt Assembly
  ↓
MCP Server Discovery
  ↓
API Request (with tool definitions)
  ↓
← Streaming Response
  ↓
Tool Execution (with permission checks)
  ↓
Tool Results → API (tool use loop)
  ↓
Session Persist
  ↓
Output Rendering
```

### Model and Effort Resolution Flow

```
Model selection                          Effort selection
  CLI --model / env / settings             CLI --effort / /effort / agent effort
        ↓                                        ↓
  ModelRuntime.selected_model               ModelRuntime.app_effort
        ↓                                        ↓
  AgentModelRoutes.select                   EffortEnv.resolve(env, app)
  (tier or opaque ID, policy check)         (env auto/unset masks app)
        ↓                                        ↓
  Provider deployment                       RichOptions.effort
        ↓                                        ↓
  ApiClient request                         Thinking/effort intent
                                            (off | auto | level | budget)
                                                 |
                                            request_options
                                            (operator off, capability,
                                             zero/conflict errors)
                                                 |
                                            provider adapter
                                            (output_config.effort,
                                             reasoning/effort,
                                             thinking/budget_tokens)
                                                 |
                                            final wire clamp
                                                 |
                                            EffortReport from wire
```

**Precedence.** Environment `CLAUDE_CODE_EFFORT_LEVEL` is highest: a concrete level overrides the in-process choice, while `auto`/`unset` explicitly masks it and leaves the level unset. Otherwise the in-process choice wins, in this order: `/effort` over `--effort`, then the selected agent's `effort`, then `--thinking enabled` implied `high`. If none is present, saved `effortLevel` (or the Rust-only disabled marker) applies; otherwise effort is auto. `none` is a hard off signal. `max` is sent unchanged.

**Thinking budget.** `--max-thinking-tokens`, settings, and `MAX_THINKING_TOKENS` resolve to at most one budget. An explicit request budget outranks the environment fallback, including `MAX_THINKING_TOKENS=0`; a zero budget is rejected at the request boundary rather than silently disabling a positive caller budget. Explicit `adaptive` carries no numeric budget (legacy discards it). `CLAUDE_CODE_DISABLE_THINKING` is a final hard off; when it is set, the level, thinking mode, and budget are removed before the adapter runs.

**Provider mapping.** Anthropic Messages uses `output_config.effort` for a named level and `thinking.budget_tokens` for manual thinking. OpenAI Chat standard uses `max_completion_tokens` plus `reasoning_effort`; Responses uses `max_output_tokens` plus `reasoning.effort`. Gateway Chat uses `enable_thinking` and may carry `thinking_budget`. Numeric effort retains legacy compatibility: Responses maps it to `high`, Gemini maps it to 8192, and Anthropic rejects it with an actionable budget hint. A budget is clamped below the actual output cap; the Anthropic 1024 floor is applied only when the cap can carry it. When the cap cannot hold a valid budget, the wire degrades to adaptive/off and the report follows that wire result.

**Retry behavior.** A `max_tokens` context-overflow retry lowers the output ceiling. The next attempt rebuilds the provider body, so a budget generated or clamped from the old ceiling is recomputed against the new one. A cached Chat effort rejection is scoped to the gateway origin and model; `/effort`, a model swap, or a provider rebuild clears it before the next request. An in-flight request is never restarted by `/effort` or `/model`.

Known model IDs consult `ModelCatalog` for capabilities and limits; unknown IDs use the conservative descriptor or the owning module's legacy fallback. Effort availability is checked with the same provider/model tuple used by the adapter. If a model does not support effort, the request omits the field and the report says unavailable instead of claiming agreement; no silently cached downgrade is kept.

### Session Listing Flow (Index)

```
list / latest / search
        ↓
  refresh_index
        ├─ load .sessions-index.json (version check)
        ├─ scan *.json except the sidecar
        ├─ validate entry: version, size, mtime
        ├─ if stamp moved: FNV-1a content hash
        │     ├─ same hash → update stamp only
        │     └─ changed   → full read, rebuild entry
        ├─ drop entries for missing files
        └─ write index atomically on change
        ↓
  SessionSummary rows / latest session
        ↓
  full Session read only when the caller asks for content
```

### OAuth Refresh Flow (Single-Flight)

```
provider returns 401
        ↓
  ApiClient refresh (at most once per request run)
        ↓
  refresh_stored_oauth(config_dir, failed_token)
        ↓
  acquire per-config-dir in-process flight mutex
        ↓
  re-read oauth.json
        ├─ another caller stored a different token → adopt it
        ├─ locally fresh / no refresh token / wrong scopes → stop
        └─ otherwise → one token POST
                          ↓
                    compare-before-commit write
                          ↓
                    release mutex; queued callers re-read/adopt
```

### Error Logging Flow

```
log_error / log_mcp_error / log_mcp_debug
        ↓
  process-global state lock
        ├─ append to 100-entry ring
        └─ sink attached?
             ├─ yes → clone sink, unlock, forward
             └─ no  → bounded 1024-event queue (count evictions)
        ↓
  FileErrorLogSink: append one JSONL line to <config>/error.log
        ↑
  main attaches the file sink at startup and replays queued events
```

### Interactive REPL Flow

```
TUI Initialize
  ↓
┌─────────────────────┐
│  User Input         │
│  (editor/inline)    │
└──────┬──────────────┘
       ↓
  Parse Slash Command?
    ├─ Yes → Command Expansion
    └─ No → User Message
       ↓
  Append to Session
       ↓
  → Single-Request Flow
       ↓
  Display Response
       ↓
  Wait for Next Input ──┘
```

### MCP Tool Discovery

```
Session Start
  ↓
Discover MCP Configs
  ├─ Project .mcp.json
  ├─ Plugin manifests
  └─ Explicit config file
  ↓
For Each Server:
  ├─ Spawn stdio Process
  ├─ Initialize Handshake
  ├─ List Tools
  └─ Build Tool Definitions
  ↓
Merge with Built-in Tools
  ↓
Include in API Request
```

## Module Dependencies

### Core Dependencies

```
main
 ├─ bootstrap
 ├─ cli_args
 ├─ config
 │   ├─ fs_atomic (atomic document commits)
 │   └─ doge_config (legacy compatibility)
 ├─ auth (OAuth single-flight, API-key helper cache)
 ├─ model_catalog
 ├─ model_tiers
 │   └─ routes (agent model/tier resolution)
 ├─ session
 │   ├─ index (.sessions-index.json)
 │   ├─ session_jsonl
 │   └─ messages
 ├─ api
 │   └─ providers
 ├─ tools
 │   ├─ file_tools
 │   ├─ bash_security
 │   └─ permissions
 ├─ mcp
 │   └─ child_mcp
 ├─ output
 │   ├─ tty
 │   ├─ print_io
 │   └─ error_log (ring, queue, JSONL sink)
 └─ hooks
```

### Circular Dependency Avoidance

- **Context Objects**: Shared state passed down rather than global
- **Trait Abstractions**: `ToolExecutor`, `OutputWriter`, `PermissionGate`
- **Message Passing**: Async channels for tool → main communication

## Migration Strategy

### TypeScript → Rust Boundaries

**Fully Ported** (Rust-native):
- Core request loop
- API communication
- Session persistence (Rust format)
- Local tool execution
- MCP stdio
- Background jobs
- Git worktrees
- Auth (OAuth PKCE flow)

**Partially Ported**:
- TUI (most surfaces are wired; `rust/tty.rs` is still one ~42k-line file whose
  contents are being moved into `rust/tty/*`; several dialogs live in `tty.rs`
  rather than their own module)
- Plugins (prompt-only, no native components)
- Hooks (command/HTTP, agent hooks declared)

**Not Yet Ported** (TypeScript retained):
- Chrome/computer-use integrations
- Update/install/rollback services
- Remote-control transport (full bidirectional)
- OAuth profile management (Console API key creation)
- Legacy JSONL session format (read-only migration available)

### Coexistence Model

- **Rust Binary**: `target/release/claudex.exe` (Windows-only)
- **TypeScript Runtime**: `bun run legacy:dev` (full legacy features)
- **Separate Data Directories**: `~/.claudex/` (Rust), `~/.doge/` (legacy)
- **Read-Through**: Rust can read legacy Doge config (no writes)
- **Migration Path**: `--migrate-session` for one-way JSONL import

## Testing Strategy

### Unit Tests

- Module-level `#[cfg(test)]` blocks
- Property-based testing for parsers (Bash security, PowerShell AST)
- Fixture-driven tests for complex logic

### Integration Tests

- `tests/` directory (top-level)
- Full CLI invocations
- Session lifecycle verification
- MCP server mocking

### Verification

```bash
cargo test                     # All tests
cargo test --test session      # Specific integration test
cargo fmt --check              # Code formatting
cargo clippy                   # Linting
```

### Clean and serial test runs

Tests that resolve model names, effort, fast mode, or credentials read the process environment. Remove host-injected `CLAUDE_*`, `ANTHROPIC_*`, `CLAUDEX_*`, `OPENAI_*`, and `DOGE_*` variables before a representative run. On Windows PowerShell, use `Remove-Item Env:NAME -ErrorAction SilentlyContinue`; do not print variable values.

Process-global state (current directory, environment, background registry, hook stores, error ring) and loopback sockets need one test thread. Run the groups through `scripts\test.bat serial [filter]`, which is `cargo test --bin claudex -- --test-threads=1` with an optional filter. The timing-sensitive trio called out in the changelog is the session-index warm-list check, the MCP `headersHelper` deadline check, and the MCP loopback OAuth flow/reconnect check; they pass in the serial lane.

## Performance Considerations

### Request Latency

- **Connection Pooling**: `reqwest` maintains HTTP/2 connection pool
- **TLS**: Rustls (pure Rust, no OpenSSL dependency)
- **Streaming**: Incremental SSE parsing with `eventsource-stream`

### Session Storage

- **File Locking**: `fs4` for concurrent safety
- **Atomic Writes**: Write to temp file → rename (via `tempfile` crate)
- **Lazy Loading**: Messages loaded on-demand for large sessions

### Memory Usage

- **Streaming Responses**: Avoid buffering full response in memory
- **Tool Output**: Bounded buffers with backpressure
- **Image Resizing**: `image` crate with limited format support (png, jpeg, gif, webp)

## Security Model

### Sandboxing

- **Path Validation**: All file operations validated against working directory roots
- **Bash Security**: Command parsing with destructive operation detection
- **MCP Isolation**: stdio servers run as child processes (no shared memory)

### Credential Handling

- **Environment Variables Only**: Never persisted to config files
- **OAuth Tokens**: Stored in separate credential file (not in config.json)
- **TLS Enforcement**: HTTP rejected for non-loopback endpoints

### Permission System

- **Explicit Approval**: User confirms destructive operations
- **Mode-Based Control**: `default`, `acceptEdits`, `bypassPermissions`, `plan`
- **Tool Categorization**: Read-only vs. mutating operations

## Extension Points

### Adding a New Tool

1. Define tool schema in `tools/mod.rs`
2. Implement execution logic in dedicated module
3. Add permission classification
4. Register in tool list builder
5. Add tests

### Adding a New Provider

1. Implement request format in `api/providers.rs`
2. Add authentication method in `auth.rs`
3. Update `ProviderKind` enum
4. Add CLI arguments in `cli_args.rs`
5. Document in README

### Adding a New Slash Command

1. Add command definition in `slash.rs`
2. Implement expansion logic
3. Add to command registry
4. Document in `--help` output

## Future Architecture Directions

### Planned Improvements

- **Modularize `tty.rs`**: Complete migration to `tty_modules/`
- **Async Tool Execution**: Parallel tool calls with `tokio`
- **Remote MCP**: Full HTTP/SSE transport support
- **Native Plugins**: Wasm or native .so/.dll components
- **Cross-Platform**: Remove Windows-only restriction

### Open Questions

- **Session Format Evolution**: Versioning strategy for schema changes
- **MCP Tool Conflicts**: Name collision resolution between servers
- **Large Context Handling**: Incremental context windows, smart truncation
- **Multi-Agent Coordination**: Session-to-session communication protocol

---

**Last Updated**: 2026-12-02  
**Version**: 0.2.0 (Unreleased changes)
