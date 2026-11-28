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
- **stdio**: Child process communication (fully supported)
- **HTTP/SSE**: Remote MCP servers (declared but not fully implemented)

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
 │   └─ doge_config (legacy compatibility)
 ├─ auth
 ├─ session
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
 │   └─ print_io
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
- TUI (interactive mode works, some pickers remain)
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

**Last Updated**: 2024-11-28  
**Version**: 0.1.0
