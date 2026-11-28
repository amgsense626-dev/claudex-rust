# Claudex

A Rust CLI for Anthropic Messages and OpenAI-compatible Chat Completions endpoints.

> This is an independent research fork, not an official Anthropic product. The retained TypeScript sources include restored upstream code; see [LICENSE](LICENSE) for the existing notice.
>
> The repository currently carries the existing `LICENSE` notice as its license file. Review that notice before redistributing the package.

## Documentation

- **[ARCHITECTURE.md](ARCHITECTURE.md)** - System design, module structure, and data flow
- **[CONTRIBUTING.md](CONTRIBUTING.md)** - Development setup, coding standards, and contribution workflow
- **[CHANGELOG.md](CHANGELOG.md)** - Version history and release notes
- **[API Documentation](https://docs.rs/claudex)** - Generated rustdoc for public APIs

## Features

**Core Capabilities**:
- 🤖 Multi-turn conversations with Anthropic Claude and OpenAI-compatible models
- 💾 Session management (create, resume, fork, rewind, export)
- 🔧 Built-in tools (file operations, search, bash execution)
- 🔌 MCP (Model Context Protocol) server integration
- 🎯 Permission system with multiple security modes
- 📋 Interactive REPL with external editor support
- ⚙️ Background job execution and scheduling

**Advanced Features**:
- Subagent spawning for parallel work
- Git worktree management
- WebSocket remote sessions
- OAuth PKCE authentication flow
- Hooks system (command, HTTP)
- Plugin system (prompt-only, local/remote sources)
- Slash commands for common workflows

**Migration Status**: The Rust migration is in progress. This version provides core functionality with the original TypeScript CLI retained under `src/` for features not yet ported. See [CHANGELOG.md](CHANGELOG.md) for detailed feature status.

## Quick Start

```bash
# Set your API key
export ANTHROPIC_API_KEY="sk-ant-..."

# Single request
cargo run -- --model claude-sonnet-4-20250514 -p "Explain Rust ownership"

# Interactive conversation
cargo run -- --model claude-sonnet-4-20250514

# Use an existing session
cargo run -- --continue

# Background job
cargo run -- --background -p "Analyze this codebase"
```

**Common Commands**:
```bash
claudex --help                          # Show all options
claudex session list                    # List sessions
claudex ps                              # List background jobs
claudex mcp list ~/.claudex/mcp.json    # List MCP servers
claudex auth login                      # OAuth login flow
claudex doctor --details                # Diagnostics
```

**Interactive Slash Commands**:
- `/model` - Switch model
- `/clear` - New conversation
- `/diff` - Show Git status
- `/export` - Export session
- `/help` - Show all commands

## Build

Rust 1.98+ is required (the minimum version declared by `Cargo.toml`). From the repository root:

```sh
cargo build --release --bin claudex
cargo test
cargo fmt --check
cargo run -- --help
```

The binary is `target/release/claudex.exe` (Windows only — see below). You can
also install it locally with `cargo install --path .`.

### Windows-only package entry points

**This tree builds on Windows only.** `rust/main.rs` carries
`compile_error!("Claudex is Windows-only; macOS/Linux builds are unsupported.")`
for any non-Windows target, and `package.json` declares `"os": ["win32"]`. The
launcher is not "platform-neutral": it resolves `target/release/claudex.exe` and
throws on any other platform, which is what the compiler guard makes correct
rather than a narrowing of a cross-platform package.

The launcher forwards arguments, stdio, the child exit status and the signal
code (`128 + signum`, matching `rust/lifecycle.rs`), and `prepack` builds the
release binary before an npm package is created. Use the package scripts to
build or run it on Windows:

```sh
bun run build:release
bun run version
```

For a release artifact, run `cargo build --release --bin claudex` on the target
platform (or use a Rust target toolchain for cross-compilation). The resulting
binary is self-contained with Rustls for HTTPS; credentials remain supplied by
environment variables rather than bundled in the artifact. To verify the
published package locally, run `bun pm pack` and install the generated tarball
in a temporary directory, then invoke the installed `claudex --version` bin.
The package's `prepack` hook performs the release build; `files` includes the
native release artifact and the launcher, while excluding the debug tree and
Cargo sources. The launcher reports a clear missing-artifact error if a package
is invoked before its target-platform release build has completed.

## Use

Choose a model supported by your provider. Set the key in an environment variable, not in a configuration file:

```sh
export ANTHROPIC_API_KEY="..."
cargo run -- --model YOUR_MODEL -p "Hello"
```

PowerShell:

```powershell
$env:ANTHROPIC_API_KEY = "..."
cargo run -- --model YOUR_MODEL -p "Hello"
```

Run `claudex --model YOUR_MODEL` for an interactive multi-turn conversation. Use `/clear` for a new conversation (the previous Rust session remains resumable as the new session's parent) and `/exit` to quit. `claudex -p "prompt"` prints a single response; piped stdin is accepted with `claudex -p`.

For an OpenAI-compatible endpoint:

```sh
claudex --api-format openai --base-url https://provider.example/v1 --model YOUR_MODEL -p "Hello"
```

Set `OPENAI_API_KEY` for OpenAI-compatible mode, or `CLAUDEX_API_KEY` for either mode. A base URL ending in `/v1` is accepted; otherwise Claudex appends `/v1`. HTTP is accepted only for localhost, so remote API keys are not sent over plaintext connections.

## Configuration

The optional `~/.claudex/config.json` (or `%USERPROFILE%\.claudex\config.json` on Windows) supports:

```json
{
  "api_format": "anthropic",
  "base_url": "https://api.anthropic.com",
  "model": "YOUR_MODEL",
  "max_tokens": 4096
}
```

`CLAUDEX_CONFIG_DIR` changes the configuration directory. Command-line options override an explicit `--settings` file or settings directory, then Claudex environment variables (`CLAUDEX_API_FORMAT`, `CLAUDEX_BASE_URL`, `CLAUDEX_MODEL`), provider base URLs, and provider defaults. API keys are read from `CLAUDEX_API_KEY`, `ANTHROPIC_API_KEY`, or `OPENAI_API_KEY`, with Doge compatibility described below; Anthropic bearer tokens from `CLAUDE_CODE_OAUTH_TOKEN` or `ANTHROPIC_AUTH_TOKEN` are also accepted for headless requests.

On Windows and Linux, when no explicit Rust configuration, CLI option or
environment variable selects a provider route, Rust can read the selected Doge
provider from `~/.doge/.claude.json` and `~/.doge/.credentials.json`.
`CLAUDE_CONFIG_DIR` overrides that legacy root. An explicitly isolated
`CLAUDEX_CONFIG_DIR` does not implicitly read the default Doge home; set both
roots explicitly to opt into that combination. This is read-through only:
original files are not changed or copied. Explicit route overrides never borrow
stored Doge keys. `DOGE_API_KEY` is also supported; stored OpenAI/Gemini keys
take precedence over that variable, matching the original request adapters.
Existing Rust-specific key sources retain their higher precedence.

This does not yet migrate Doge provider management, model-associated routing,
or the original dual-store write workflow. Management commands still operate on
Rust-native profiles. macOS legacy-provider read-through explicitly reports the
missing keychain support instead of silently selecting stale plaintext data.

## Rust-native boundary

Cargo's `claudex` binary is the Rust-native primary entry point. Its core
chain is bootstrap classification, clap parsing, provider-independent
validation, settings resolution, Anthropic/OpenAI requests, Rust-native
session state, local tools, MCP stdio discovery/execution, hooks, and result
output. Rust also owns local prompt-plugin and marketplace lifecycle
operations, background jobs, Git worktrees, direct-connect `open`, and a
headless SSH prompt path. The retained TypeScript runtime still owns the full
interactive TUI, OAuth/browser login, remote-control transport,
Chrome/computer-use integrations, update/install/rollback services, and remote
plugin source activation until those surfaces are ported.

`--settings` accepts either a JSON object or an existing file path. Explicit settings files are read exactly as named; they do not change the Rust session data root. Rust configuration and session writes remain under the documented `~/.claudex`/`CLAUDEX_*` contract; legacy provider reads follow the explicit compatibility boundary above. Session IDs are restricted to safe filenames, and Rust sessions use the Rust-native versioned JSON store rather than legacy JSONL transcripts.

The Rust TUI now connects external prompt editing to the real editor process
and terminal handoff. Paste references, history, stash and undo carry their input
metadata through that workflow. Verification uses fixture editor processes and
recorded terminal effects, not real GUI applications or a full physical-terminal
comparison. Alt+P and `/model` now use a production model-picker host with
source-measured provider/effort selection and duplicate-key navigation. Account
catalogs, live cancellation and remaining interactive surfaces still require
migration.

Ordinary Rust requests now assemble the external default system-prompt
chapters, environment, language, supported output styles, memory guidance and
MCP instructions. `--dump-system-prompt` runs offline; custom replacements and
append/resume metadata are separate from generated request-only context.
Auto-memory defaults use the native home, read legacy indexes without changing
them, and honor valid explicit non-legacy directory overrides. Full memory
permissions/extraction, conditional attachments and API framing/cache metadata
remain unfinished. Detailed acceptance is in `docs/rust-rewrite/PROGRESS.md`.

Rust session operations are explicit and local: `--continue` selects the newest valid Rust session, `--resume ID` loads a Rust session by ID, `--fork-session --resume ID --session-id NEW_ID` copies its messages into a new lineage, and `--rewind-to N --resume ID` truncates to a message checkpoint before the next request. Damaged newest Rust files are skipped read-only while searching; discovery never renames or writes legacy files. Legacy JSONL is not an implicit fallback. Use `--migrate-session PATH` (and, when the transcript has no session ID, `--session-id NEW_ID`) to request a one-way, collision-checked import. Text user/assistant entries are converted; tool blocks, progress, hooks, sidechains, and other entries without a lossless Rust representation are reported as migration warnings or abort the import, never silently flattened. The source JSONL remains unchanged.

`text` output is plain text. `json` and `stream-json` emit a stable Rust result envelope. `stream-json` is final-result NDJSON plus opt-in tool/partial events; it is not a byte-for-byte legacy event stream. Provider HTTP status, provider error body/type, connection, timeout, empty-text, and unsupported tool-only/reasoning-only responses are surfaced as diagnostics. Browser OAuth login is available through `claudex auth login`, which runs the PKCE authorize URL and captures the redirect on a loopback listener; legacy's post-login bookkeeping (profile/roles fetch, Console API-key creation, `oauthAccount`) is not ported, so a Console-account sign-in yields a bearer token rather than an API key; other unported services such as interactive SSH/auth proxy flows, remote-control transport, update/install, tmux, Chrome/computer-use, and unsupported plugin component types return an unavailable error and a non-zero exit status. `doctor`, `config`, MCP stdio, local tools, prompt-only plugins, local marketplace lifecycle, GitHub/Git/npm/pip plugin sources, background jobs, worktrees, headless SSH, and direct-connect server sessions are available.

Background requests are available in print mode through `claudex --background -p
"prompt"`. Use `claudex ps`, `claudex logs ID`, `claudex logs ID --follow`,
`claudex attach ID`, and `claudex kill ID` to inspect, follow, attach to, or
stop a Rust background request. `attach` is a headless log-following attach:
it replays existing output and exits after the worker reaches a terminal state.
`claudex remote endpoint URL` validates and normalizes a remote destination
without starting a transport. `claudex remote-control connect WS_URL PROMPT`
provides the headless authenticated WebSocket subset; remote session creation
and interactive permission UI remain separate migrations.
`claudex server connect WS_URL PROMPT` opens a direct-connect WebSocket,
sends one user prompt, streams server messages, and safely denies tool approval
requests by default. Add `--dangerously-skip-permissions` only in a trusted
headless environment to allow requested tool inputs without an interactive
approval engine. Bearer-authenticated remote sessions require HTTPS/WSS;
plaintext HTTP/WS is accepted only for loopback development endpoints.
`claudex worktree create NAME [REPOSITORY]` and `claudex worktree remove PATH`
manage Git-owned worktrees without deleting arbitrary directories; the
`--worktree NAME` request flag enters a validated worktree before starting a
Rust request. tmux attachment remains a separate migration.

The Rust-native command surface also includes `claudex doctor --details` for
non-secret environment/provider diagnostics and `claudex config show` or
`claudex config path` for inspecting the active Rust configuration location.
Shell completion scripts are available through
`claudex completion bash|zsh|fish|powershell`.
`claudex auth status` reports credential sources without exposing secrets,
`claudex auth login --refresh-token` exchanges a refresh token from the flag or
`CLAUDE_CODE_OAUTH_REFRESH_TOKEN` and stores the resulting Rust bearer
credentials under the Claudex config directory. `claudex auth logout` clears
that Rust-managed file (environment variables remain owned by the parent shell),
`claudex provider set INDEX|ID` edits a provider's non-secret API format, base
URL, default model, token limit, or API-key environment variable; raw API keys
are rejected and must remain in the named environment variable. `/model NAME` switches the active model
for the current Rust process. `/compact [instructions]` asks the configured
provider for a loss-aware handoff summary, replaces the older session prefix,
and preserves the latest turn plus replayable rich/tool history; a failed
summary leaves the session unchanged. `claudex skills` and `/skills` list
read-only project/plugin prompt skills without executing their files.
`/init` is also available as a model prompt that analyzes the repository and
asks the model to create or improve `CLAUDE.md`; the newer interactive
questionnaire, skills, and hooks setup flow remains a separate migration.
`/review [PR]` expands to the legacy pull-request review prompt; it remains
model/tool-driven and does not execute `gh` locally on its own.
`/security-review` expands to a focused, read-only security review prompt;
it does not execute shell substitutions or modify files locally.
`/statusline [instructions]` expands to the legacy status-line setup prompt;
the model/agent must perform any settings changes explicitly.
`/init-verifiers` expands to the legacy verifier-skill setup prompt; it does
not install tools or claim files were written locally.
`/insights`, `/commit`, and `/commit-push-pr` remain explicit unavailable
boundaries because their legacy implementations perform complex analytics or
git/PR side effects not yet ported.
`/cost`, `/stats`, and `/usage` also fail explicitly: Rust sessions do not yet
persist the provider usage/cost and account-limit data required for equivalent
reports.
`--add-dir PATH` adds an additional validated
workspace root for local tools without widening access outside the declared
roots. `/resume SESSION_ID` restores a Rust-native session by explicit ID;
interactive session picking remains a separate migration. `--bare` skips the
default Rust configuration file while still honoring explicit CLI flags,
environment variables, and explicitly supplied roots or MCP/plugin paths.
Interactive `/doctor` now reports the same safe runtime/provider capability
diagnostics as `claudex doctor --details`; `/agents` lists the configured
agent definitions without opening the legacy interactive picker. Interactive `/diff` provides a read-only textual view of the current Git
working-tree status and patch; outside a Git worktree it fails explicitly,
while a clean tree reports `Working tree clean.`.
Interactive `/memory` lists discovered project and user instruction files
without reading their contents or opening an editor; editor-based memory
selection remains a separate migration.
Interactive `/hooks` lists local hook events and command names without
executing hooks or printing their arguments; interactive hook editing remains
unavailable.
Interactive `/release-notes` reads a bounded local Markdown changelog when one
is available (`CLAUDEX_CHANGELOG_PATH`, project `CHANGELOG.md`, or
`$CLAUDEX_CONFIG_DIR/cache/changelog.md`) and otherwise preserves the upstream
changelog link; Rust does not fetch or write release-note data implicitly.
`claudex session list [--dir PATH] [--limit N] [--offset N]` and
`claudex session search QUERY` return session metadata only; use
`claudex session show ID` or `claudex export` when message content is
explicitly requested. Interactive `/branch [NAME]` forks the active
Rust session, preserves its replayable history, and switches the process to
the new lineage. Interactive `/files` lists the unique files that entered the
current session through `Read`, `Edit`, or `Write` tool calls; an empty context
is reported explicitly. Expired stored OAuth credentials are ignored
until a fresh login or refresh succeeds. `/init` is a prompt-only migration of
the legacy static codebase-analysis prompt: the model may create or improve
`CLAUDE.md`, while Rust does not claim to have written the file itself. The
new interactive NEW_INIT questionnaire and optional skills/hooks setup remain
unavailable. These commands never print API key values. MCP stdio discovery and local plugin
metadata discovery are available, including local stdio MCP servers declared
by a plugin manifest or `.mcp.json`, local command/HTTP hooks from
`hooks/hooks.json`, and GitHub/Git/npm/pip plugin sources. Prompt/agent hooks,
URL plugin sources, LSP, remote MCP, and native component activation remain
unavailable.
Interactive `/plan` switches the active process to a conservative read-only
tool policy (reads remain allowed; writes, process tools, and MCP tools are
denied). Rust text mode does not yet persist or open the legacy plan file, and
it does not auto-submit a follow-up planning request; `/plan open` reports that
boundary explicitly.
For an explicit stdio config file, `claudex mcp add CONFIG NAME -- COMMAND
[ARGS...]`, `claudex mcp get CONFIG NAME`, `claudex mcp remove CONFIG NAME`,
`claudex mcp list CONFIG`, `claudex mcp prompts CONFIG`,
`claudex mcp resources CONFIG`, `claudex mcp prompt CONFIG SERVER NAME
[ARGS_JSON]`, and `claudex mcp resource CONFIG SERVER URI`
manage and inspect the Rust-supported MCP subset; remote HTTP/SSE and OAuth
scope management remain unavailable. Prompt/resource discovery and reads are
read-only;
`mcp get` reports only metadata and
environment/header names, never secret values.

The package's public `dev`, `start`, `version`, and `claudex` bin now select the Rust binary. The scripts use Cargo so a checkout can run them without a globally installed binary:

```sh
bun run dev -- --help
bun run start -- --version
bun run version
```

`bun install` is not a Rust runtime requirement. Bun remains the compatibility runtime for the retained TypeScript implementation only. Use its explicitly named scripts when you need the legacy TUI and legacy feature set:

```sh
bun install
bun run legacy:dev
bun run legacy:start
bun run legacy:version
```

`claudex-legacy` remains mapped to `src/bootstrap-entry.ts`; that file is the Bun-only legacy boundary and continues to use the historical `~/.doge` data directory. `claudex` is the Rust entry and uses `~/.claudex`. The Rust CLI also supports `claudex export [OUTPUT]`, `claudex export SESSION_ID OUTPUT`, `claudex export --stdout`, and `claudex export --json` for exporting a Rust-native conversation without provider credentials. Interactive `/export [filename]`, `/rename [name]`, `/tag <tag-name>`, `/rewind <MESSAGE_COUNT>`, and `/copy [N]` are available; `/copy` uses full-response OSC-52 plus a temp-file fallback, while the legacy code-block picker and persistent `copyFullResponse` setting remain separate migrations. `claudex session search QUERY` searches sessions by id, title, tag, or working directory. `claudex session messages SESSION_ID` returns paginated Rust-native role/content messages as JSON, omitting system messages unless `--include-system` is supplied. Build the release binary before using the package bin directly:

```sh
cargo build --release
# target/release/claudex (target/release/claudex.exe on Windows)
```

The Rust package switch does not make the two runtimes feature-equivalent: Rust currently exposes the documented text/single-request boundary above, while the legacy TUI, tool loop, MCP, daemon, and legacy JSONL session behavior remain on the Bun entry until each capability has a real Rust implementation and integration test.
