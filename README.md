# CodeNess

[![CI](https://github.com/amgsense626-dev/claudex-rust/workflows/CI/badge.svg)](https://github.com/amgsense626-dev/claudex-rust/actions/workflows/ci.yml)
[![Security Scanning](https://github.com/amgsense626-dev/claudex-rust/workflows/Security%20Scanning/badge.svg)](https://github.com/amgsense626-dev/claudex-rust/actions/workflows/security.yml)
[![Code Quality](https://github.com/amgsense626-dev/claudex-rust/workflows/Code%20Quality/badge.svg)](https://github.com/amgsense626-dev/claudex-rust/actions/workflows/quality.yml)
[![codecov](https://codecov.io/gh/amgsense626-dev/claudex-rust/branch/main/graph/badge.svg)](https://codecov.io/gh/amgsense626-dev/claudex-rust)

A Rust CLI for Anthropic Messages and OpenAI-compatible Chat Completions endpoints.

> **CodeNess is the current name and `codeness` is the executable.** New
> configuration uses `CODENESS_*` and `~/.codeness`. Existing `CLAUDEX_*`
> variables and `~/.claudex` data are adopted automatically when no modern
> setting is present, so upgrading does not require re-login or a session
> migration. The GitHub repository keeps its historical `claudex-rust` slug.

> This is an independent research fork, not an official Anthropic product. The retained TypeScript sources include restored upstream code; see [LICENSE](LICENSE) for the existing notice.
>
> The repository currently carries the existing `LICENSE` notice as its license file. Review that notice before redistributing the package.

## Documentation

- **[Architecture](ARCHITECTURE.md)** - System design, module structure, and data flow
- **[Contributing](CONTRIBUTING.md)** - Development setup, coding standards, and contribution workflow
- **[Changelog](CHANGELOG.md)** - Version history and release notes
- **[Improvement plan](docs/improvement-plan.md)** - Engineering roadmap and priorities
- **[Themes](docs/themes.md)** - TUI theme system and layout contract
- **[Accessibility](docs/accessibility.md)** - Keyboard and terminal accessibility behavior
- **[Internationalization](docs/i18n.md)** - Translation tables and locale handling
- **[Benchmarks](docs/benchmarks.md)** - Performance benchmarking system
- **[Release notes (v0.2.0)](docs/releases/v0.2.0.md)** - v0.2.0 release notes
- **Local rustdoc** - Build with `cargo doc --all-features --no-deps`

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
- Plugin system (commands, skills, hooks and MCP declarations from local/remote sources)
- Slash commands for common workflows

**Migration Status**: The Rust migration is in progress. The executable in this checkout is the Rust CLI; the remaining TypeScript files under `src/` are historical reference material, not a runnable fallback. See [CHANGELOG.md](CHANGELOG.md) for detailed feature status.

## Quick Start (Windows)

To open the TUI from a source checkout, run the following command in PowerShell. On first launch, confirm the project directory. You can enter the editor with an empty provider configuration and use `/login` when you are ready to send a model request.

```powershell
cargo run --locked --bin codeness
```

For a one-off model request from PowerShell, replace the example URL and deployment ID with values from your provider. Use `openai` for Chat Completions or `anthropic` for Messages, including private gateways. Enter the endpoint key at the masked prompt.

```powershell
$apiFormat = 'openai'
$baseUrl = 'https://gateway.example/v1'
$deployment = 'Lab/Chat.v2'
$env:CODENESS_API_KEY = [System.Net.NetworkCredential]::new('', (Read-Host 'Endpoint API key' -AsSecureString)).Password
cargo run --locked -- --api-format $apiFormat --base-url $baseUrl --model $deployment -p 'Explain Rust ownership'
```

To start the TUI, omit `-p` in the same interactive PowerShell window:

```powershell
cargo run --locked -- --api-format $apiFormat --base-url $baseUrl --model $deployment
```

**TUI behavior.** The TUI starts only when both stdin and stdout are terminals; set `CODENESS_PLAIN_REPL=1` for the line-oriented interface. At the prompt, `Enter` sends and queues a message while a reply is streaming; `F6` opens multiline editing; `Shift+Tab` (or `Alt+M`) cycles the permission mode without interrupting the reply; `?` opens shortcut help; `Ctrl+O` opens the read-only transcript; and `PgUp` holds a snapshot of the answer that is still arriving. While a turn is live, `Esc` or `Ctrl+C` cancels the request without discarding the draft or queued prompts; a request parked in a blocking socket read stops at its next cancellation check. Account catalogs and some remaining interactive pickers are still migration work and are not claimed as complete.

- **Write a draft:** Press `F6` before typing or pasting. `Enter` inserts a line; `Tab` inserts four spaces and `Shift+Tab` removes up to four leading spaces. Press `Esc` or `F6` to return to the prompt without sending. Drafts also work while a reply is streaming. If your terminal intercepts `F6`, rebind `chat:toggleMultiline` in the `Chat` context; `?` and `/help` show the active binding.
- **Keep typing after sending:** On Windows, start your next message as soon as you press `Enter`. During a reply, `Enter` queues the message; unsubmitted text and its cursor stay in the editor when the next reply starts or finishes.
- **Change permissions while a reply streams:** At the ordinary prompt, `Shift+Tab` cycles through `default`, `acceptEdits`, `plan` and `bypass` without interrupting the reply or sending your draft. `Alt+M` is an alternative. In a local interactive session, bypass is available from the keyboard so routine prompts do not interrupt the turn; `codeness --allow-dangerously-skip-permissions` starts with the bypass grant already in place, and `/bypass on`, `/bypass off`, or `/bypass` enter, revoke, or report it explicitly. Bypass is session-only; it can allow file changes and commands without prompting. Policy restrictions (`disableBypassPermissionsMode`), remote sessions, and explicit deny rules still apply.
- **Change effort while a reply streams:** Type `/effort low`, `/effort medium`, `/effort high`, `/effort max`, `/effort none` or `/effort auto` at the ordinary prompt. The change is local, not sent as chat text. The next model request uses it, including a follow-up after a tool call. A request already in flight is not restarted.
- **Shortcut help:** Press `?` at an empty prompt, or `F1` with a draft. `Esc` closes help without sending. To hide the footer hint, turn off **Show shortcut hint** in `/config`; the keys still work.
- **Complete a file path:** Type `@` followed by part of a path. Keep typing while `Finding files…` is shown; `Tab` accepts a visible match. `Esc` dismisses candidates without changing the draft. To send an unfinished reference literally, dismiss the list first, then press `Enter`.
- **Read while a reply is arriving:** At the ordinary busy prompt, `PgUp` holds a snapshot of the recent reply so you can page back without pausing generation. `PgDn` advances through it and returns to live output at the end. The preview keeps up to the latest 8 KiB of the current answer. Fenced code keeps its indentation and literal characters even when the opening fence has scrolled out of that buffer. The complete reply is available in the transcript after the turn. These keys do not edit or send your draft. Finish `F6` multiline editing before paging.
- **Read a conversation:** `❯` marks your input and `●` marks a reply. Tool calls have their own `Tool:` label (`◇` below 48 columns when there is room), with the result indented underneath. Color distinguishes pending, successful and failed calls without making the role depend on color. Press `Ctrl+O` to read, then `Ctrl+O` again to return to your draft. `↑`/`↓` scroll one line; `PgUp`/`PgDn` scroll farther. Typing, pasting, and `Enter` do not edit or send the hidden draft.
- **Find a phrase in a reply:** In the reading view, press `/`, type a phrase, and press `Enter`. The first match is at or after your current view, wrapping to the beginning if needed. `n` goes to the next match; `N` goes to the previous one. `Esc` cancels query entry. Find is case-sensitive, works across automatic line wraps, and searches the current session in its current compact or expanded form. It does not search other sessions, project files, or fallback prompt history. A `+` after the total means there are more matches than the 4,096 listed; narrow the phrase to reach later ones. Use `Ctrl+End` to follow the latest messages again.
- **Expand a long prompt:** The compact view shows its beginning and end. Press `Ctrl+E` in the reading view to see the omitted text, or press it again to fold. When only prompt history is available, expanding restores saved text pastes; images and missing pastes keep their placeholders.
- **Copy a reply:** By default your terminal handles mouse selection. For CodeNess's drag-to-copy, set `$env:CLAUDE_CODE_NO_FLICKER = "1"` before starting the TUI and leave mouse tracking and clicks enabled. Drag across a wrapped code block to copy its indentation and original line breaks, without the breaks added to fit the screen.
- **Read usage statistics:** In `/stats`, `Tab` switches between the overview and models, `r` changes the date range, and `s` switches between Rust sessions and legacy logs. `Ctrl+S` copies a plain-text summary for the selected source and date range, including models outside the visible rows. At the normal prompt, `Ctrl+S` still stashes a draft.
- **Change the colors:** Open `/theme` and move through the options to preview them. `Enter` applies and saves the choice; `Esc` keeps your previous theme. See [custom theme colors](docs/themes.md#interactive-tui) to override individual roles.

**Permission modes and bypass.** In a local interactive session, `Shift+Tab` (or `Alt+M`) advances `default → acceptEdits → plan → bypass → default`; the cycle skips `bypass` when `permissions.disableBypassPermissionsMode` disables it or when the session is remote. Bypass is session-only and can let file changes and commands run without prompting, but explicit deny rules and policy restrictions still apply. `codeness --allow-dangerously-skip-permissions` starts with the grant already in place, and `/bypass on`, `/bypass off`, or `/bypass` enters, revokes, or reports it explicitly.

For a one-off print request, `-p --no-session-persistence` skips the resumable transcript. Setting `"cleanupPeriodDays": 0` in `settings.json` also disables new native and mirrored session transcripts; in the TUI, prompt and local-command history stay in memory. Foreground and background agents can still continue and return task output within the live session. Their transcripts, task output, and automatic copies of oversized MCP results use a private temporary directory. Tools can read those copies during the session; normal exit removes them, but a crash or forced termination can leave temporary files. Neither setting deletes existing history, undoes files explicitly created by tools, or disables a provider's own logging. Structured output still has a session ID so SDK clients can associate frames from the same run.

Choose a model your provider supports. Pass `--continue` to resume the newest Rust-native session. In `/resume`, highlight a session and press `Ctrl+V` to preview its messages without opening it. `Esc` returns to the list; `Enter` resumes the selected session. Inside the TUI, use `/model`, `/clear`, `/diff`, `/export`, and `/help`. Open `/status` for the Rust build version shown on the welcome screen and the CLI compatibility version reported by `--version`.

Install the Rust CLI from the repository root with `cargo install --locked --path .`. With Cargo's bin directory on your `PATH`, `codeness` starts the installed TUI from the project directory you want to work in.

```powershell
codeness --help
codeness auth login                       # Sign in with OAuth
codeness doctor --details                 # Show diagnostics
codeness session list                     # List sessions
codeness --background -p "Summarize this project"
codeness ps                               # List background jobs
codeness mcp list path\to\mcp.json        # Use an existing MCP configuration
```

## Build

Rust 1.98+ is required (the minimum version declared by `Cargo.toml`). `rust/main.rs` has a compile-time guard against non-Windows targets. From the repository root on Windows:

```powershell
cargo build --locked --release --bin codeness
cargo run --locked --release --bin codeness -- --help
cargo test --locked
cargo fmt -- --check
```

**Test prerequisites.** The test suite spawns fixture processes by name:

- `python` (Python 3.8+) must be on `PATH`. The Windows PTY acceptance suite in `tests\tui_pty_acceptance.rs` (including prompt/transcript editor handoff and terminal copy/clipboard cases), permission-prompt tests, and many MCP fixtures declare `"command": "python"`. The Windows `py` launcher alone does not satisfy that declaration. CI installs Python 3.12 before every Windows test lane and checks the version first.
- Node 24+ must be on `PATH`. `cargo test --locked` runs `tests\package_launcher_fixture.rs`, which invokes Node, and the launcher-only suite is `node --test tests\package_launcher.test.cjs`. CI installs Node 24 before both.

**Clean-environment tests.** Tests that resolve model names, effort, fast mode, or credentials read the process environment. A desktop shell that injects `CLAUDE_*`, `ANTHROPIC_*`, `CODENESS_*`, `OPENAI_*`, or `DOGE_*` values can make unrelated tests fail before product code runs. Remove those variables for a representative run; on Windows PowerShell use `Remove-Item Env:NAME -ErrorAction SilentlyContinue` rather than `env -i`. Use `scripts\test.bat serial` for the process-global, loopback, and timing-sensitive groups. See [CONTRIBUTING.md](CONTRIBUTING.md#clean-windows-test-environment) for the full cleanup and group list.

**Nextest groups and slow-timeouts.** [cargo-nextest](https://nexte.st/) reads the checked-in `.config/nextest.toml`. It never retries, warns on tests slower than 60 seconds, and pins the background-shell, plan, worktree, voice, and MCP-loopback suites to one thread instead of relying on luck under full parallelism.

```powershell
cargo install cargo-nextest --locked
cargo nextest run --locked --all-features                          # all targets
cargo nextest run --locked --all-features -E 'binary(codeness)'     # binary unit tests
scripts\nextest.bat unit                                           # clear host env, then the unit groups
```

`scripts\nextest.bat clean` removes ConPTY capture scratch (`target\fast100-tui` and `%TEMP%\fast100-tui-*`). The wrapper mirrors the CI environment cleanup and prints no credential values. The serial cargo filters live in `scripts\serial-groups.txt`; `scripts\test.bat serial-groups` runs the same list locally, and `scripts\check-serial-groups.ps1` fails if any filter matches zero tests.

**TUI golden frames.** The fast100 snapshots in `tests\golden\fast100` are captured through a real Windows ConPTY (one child at a time) and compared by their final screen grid:

```powershell
cargo build --locked --release --bin codeness
scripts\tui_snapshots.bat check                                     # capture and compare with the goldens
scripts\tui_snapshots.bat generate target\release\codeness.exe       # recapture after an intended render change
```

`check` ignores the per-capture header (binary path, exit code, byte count) and compares everything after the `---` separator, so the goldens are machine-independent. A mismatch prints a unified diff and leaves the fresh capture in `target\fast100-tui\actual\`. The harness is Windows-only, needs an interactive-capable binary, and is not part of the blocking CI gate; run it locally before changing TUI layout. The Python driver is `tests\fast100_tui_snapshots.py` (`--check`, `--screen`, `--cols`).

For the release TUI, run `cargo run --locked --release --bin codeness` from an interactive terminal without `-p`. Set `$env:CODENESS_PLAIN_REPL = "1"` to request the line-oriented interface instead.

Cargo reports its configured output root as `target_directory` in `cargo metadata --format-version 1 --no-deps`. A native build normally puts the binary under `release\codeness.exe` inside that root; a configured target triple adds a target-specific directory. The release helper below prints the actual executable reported by Cargo.

### Native launcher and target directory

`bin/codeness.cjs` is the tracked Node launcher. It is Windows-only and resolves `CODENESS_BINARY`, then `CODENESS_NATIVE_BINARY`, then `<package root>\target\release\codeness.exe`. It does not search `PATH` or `PATHEXT`, and it forwards arguments, stdio, signals, and the child exit status. The launcher's default path is fixed at `target\release`, so if Cargo uses `CARGO_TARGET_DIR`, `--target-dir`, or a target-triple subdirectory, set `CODENESS_BINARY` to the reported executable before launching. The same rule applies to `scripts\tui_snapshots.bat`, which otherwise looks under `target\release` and then `target\debug`; pass the binary explicitly when those are not the active Cargo output.

The release helper does not create `bin\codeness.exe` or modify the tracked launcher. It runs the built executable's `--version` as a smoke test before reporting success.

### Local release and npm package

```powershell
.\scripts\release.bat --print-target-dir  # Metadata only; does not build
.\scripts\release.bat                    # Confirm Y to build; prints Built: <path>
```

Run the printed executable with `--help`, or install with Cargo as shown above. The helper neither installs the executable nor publishes a package.

The npm manifest is a Windows-only native package, not the TypeScript runtime. `package.json` exposes the standard `codeness` command through `bin\codeness.cjs` and packages exactly one native artifact: `target\release\codeness.exe`. The whole `target\` tree, target-triple build products, legacy `src\` files, shims, and Bun dependencies are excluded.

```powershell
node scripts\prepare-package.cjs               # build release, stage the launcher, run package smoke tests
node scripts\prepare-package.cjs --verify-only # verify an already staged package
node --test tests\package_launcher.test.cjs    # launcher-only suite (Node 24+)
```

`prepare-package.cjs` reads Cargo's actual `target_directory`, so it also works with `CARGO_TARGET_DIR` or a configured Cargo target directory: it copies the freshly built `release\codeness.exe` to the package's fixed `target\release` layout, then runs the launcher and the native binary with identical `--version`, `--help`, and invalid-option arguments. `npm pack` and `npm publish` run the same helper through `prepack`, so a missing, empty, stale, or wrong-platform binary fails before a tarball is produced.

## CI/CD Pipeline

The [CI](.github/workflows/ci.yml), [security](.github/workflows/security.yml), and [quality](.github/workflows/quality.yml) workflows are configured for pushes and pull requests targeting `main`. The separate [release workflow](.github/workflows/release.yml) is configured for `v*.*.*` tags or manual dispatch; the tag or dispatched version must equal both `Cargo.toml` and `package.json`, and the asset name is derived from that verified version. Jobs that build or run CodeNess use Windows; host-independent checks and summaries can run on Linux. The release workflow packages only the Windows x64 MSVC executable and its SHA-256 checksum.

Every Windows test lane sets `CARGO_TARGET_DIR=target`, installs Python and Node 24, and verifies both before testing. The release workflow cannot publish until its Windows test gate passes; that gate builds the debug binary, runs the Node launcher suite, the parallel Cargo suite, and every filter in `scripts\serial-groups.txt`.

### Security Checks

**Workflow**: `.github/workflows/security.yml`

- **cargo-audit**: Scans dependencies for known security vulnerabilities from the RustSec Advisory Database. Runs on every PR/push and weekly on schedule.
- **cargo-deny**: Enforces dependency policies (licenses, sources, duplicates, advisories).
- **Security-focused clippy**: Runs `suspicious`, `perf`, and `correctness` lints on Windows with `-D clippy::unwrap_used -D clippy::expect_used`. This step is advisory today (`continue-on-error: true`) because of pre-existing debt; `cargo-audit` and `cargo-deny` remain blocking.
- **Unsafe block monitoring**: Tracks usage of unsafe code blocks.

### Quality Gates

**Workflow**: `.github/workflows/quality.yml`

- **Code formatting**: `cargo fmt -- --check` still reports the pre-existing full-tree debt as advisory, but `scripts\check-changed-rustfmt.py` blocks formatting regressions in Rust files changed by the PR/push.
- **Clippy lints**: Runs the all-feature/all-target configuration shown in `.github/workflows/quality.yml`, including pedantic and nursery warning groups. It is advisory for the same reason.
- **Code coverage**: The workflow generates `cargo-llvm-cov` reports and checks the configured 70% threshold.
- **Code metrics**: Tracks lines of code, complexity, and binary bloat with `tokei` and `cargo-bloat`.

### Main CI Pipeline

**Workflow**: `.github/workflows/ci.yml`

- The Windows runner installs and verifies Python 3.12 and Node 24, builds the release executable, and runs unit and integration tests.
- A Node 24 step runs `node --test tests/package_launcher.test.cjs`; the Rust suite separately runs `tests/package_launcher_fixture.rs`, so both the launcher-only and compiled-binary paths are covered.
- The release build is followed by `prepare-package.cjs --verify-only`, which checks the exact npm payload and launches the staged release binary through the shipped launcher.
- A serial lane reruns the process-global, loopback-socket, and timing-sensitive groups with `--test-threads=1`; the source of truth is `scripts\serial-groups.txt`, mirrored in [CONTRIBUTING.md](CONTRIBUTING.md#clean-windows-test-environment). It fails before running if any filter matches zero tests. The default parallel job skips the three background-shell tests and the status cwd lookup by name so the serial lane owns them.
- A nextest lane runs the binary unit tests under `.config/nextest.toml`, which supplies slow-timeouts and the serial shell/plan/worktree/voice/MCP-loopback groups. It uploads `junit.xml` and has no retries.
- Jobs clear host-injected `CLAUDE_*`, `ANTHROPIC_*`, `CODENESS_*`, `OPENAI_*`, and `DOGE_*` variables before running tests, so a developer shell or runner image cannot change model/effort/credential resolution.
- The documentation job runs `cargo doc --locked --all-features --no-deps --document-private-items` on Windows with `RUSTDOCFLAGS=-D rustdoc::broken_intra_doc_links`. The package has no library doctests; `cargo test --all-features` includes eligible doctests automatically if a library is added.

### Running Checks Locally

```sh
# Format code
cargo fmt

# Check formatting
cargo fmt -- --check

# Run clippy with warnings as errors
cargo clippy --all-features --all-targets -- -D warnings

# Run the grouped suite with slow-timeouts (install once)
cargo install cargo-nextest --locked
cargo nextest run --locked --all-features -E 'binary(codeness)'

# Run the Node launcher suite (Node 24+)
node --test tests/package_launcher.test.cjs

# Build and verify the exact npm package payload
node scripts/prepare-package.cjs

# Compare the TUI goldens (Windows ConPTY; build the binary first)
scripts\tui_snapshots.bat check

# Install and run cargo-audit
cargo install cargo-audit
cargo audit

# Run tests with coverage on Windows
cargo install cargo-llvm-cov --locked
cargo llvm-cov --all-features --workspace
cargo llvm-cov report --fail-under-lines 70

# Build documentation
cargo doc --all-features --no-deps
```

### Installing Required Tools

```sh
# Security scanning
cargo install cargo-audit cargo-deny

# Code coverage
cargo install cargo-llvm-cov

# Code metrics (optional)
cargo install tokei cargo-bloat
```

## Use

With `codeness` installed, use the endpoint's exact model or deployment ID, including case and punctuation. This example uses a private Anthropic Messages endpoint; change the format to `openai` for a Chat Completions endpoint. For a first-party deployment, use its published endpoint and model ID. Never put a real key in a command, script or repository.

```powershell
$apiFormat = 'anthropic'
$baseUrl = 'https://gateway.example/v1'
$deployment = 'Lab/Chat.v2'
$env:CODENESS_API_KEY = [System.Net.NetworkCredential]::new('', (Read-Host 'Endpoint API key' -AsSecureString)).Password
codeness --api-format $apiFormat --base-url $baseUrl --model $deployment -p 'Hello'
```

With stdin piped, include `-p` to request a non-interactive response:

```powershell
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)  # Preserve Unicode in Windows PowerShell 5.1 pipes
Get-Content -Raw -Encoding UTF8 .\prompt.txt | codeness --api-format $apiFormat --base-url $baseUrl --model $deployment -p
```

For interactive use, run `codeness --api-format $apiFormat --base-url $baseUrl --model $deployment` in the same Windows terminal. Without `-p`, the CLI selects its TUI only when stdin and stdout are terminals. Use `/clear` for a new conversation and `/exit` to quit.

**Thinking effort and precedence.** Use `--effort low|medium|high|max|none|auto` at startup or `/effort` during a session. The startup flag is per-run and does not change saved settings. `none` requests thinking off; `auto` leaves the level to the provider. `/effort` persists explicit named choices, including `max`, while validation remains the provider's responsibility. For the next request, resolution runs highest to lowest:

1. `CLAUDE_CODE_EFFORT_LEVEL`: values ignore surrounding whitespace, names ignore case, and `auto`/`unset` omit the level even after a session edit (and mask the session preference). Invalid or empty values fall through.
2. The current in-process choice: an explicit `/effort` (including `auto`) overrides the startup `--effort` (including `none`/`auto`), which overrides the selected agent definition's `effort` and `--thinking enabled` (which implies `high`).
3. The saved fallback used at startup when nothing above is set: `effortLevel` or the `codenessEffortDisabled` flag. `/effort` writes or clears these keys; `--effort` does not.
4. The provider/model default.

A signed decimal integer for `CLAUDE_CODE_EFFORT_LEVEL` selects `high` on the OpenAI protocols. Anthropic Messages uses `output_config.effort` on supported models and `thinking.budget_tokens` for a manual thinking budget.

`/effort status` shows the session preference, the setting CodeNess will send, and the reasoning and output tokens the provider reported for its latest response. If a prompt took several main-model calls, the command also shows their combined usage. A final confirmation can report zero reasoning tokens after a tool call that used thousands. When some responses omit usage, the combined figure includes the number that reported it.

**OpenAI and compatible gateways.** Standard Chat uses `reasoning_effort` and Responses uses `reasoning.effort`. On `api.openai.com`, `max` uses the highest recognized level for the model and endpoint, including `xhigh` or native `max` where supported. Other standard-compatible routes use `high` for `max`. With `auto`, the provider chooses the level.

`CODENESS_CHAT_EFFORT_MODE=auto` selects standard fields on `api.openai.com`. Other Chat hosts receive `enable_thinking` and, when selected, `reasoning_effort`. Set `standard` for a standard-compatible proxy or `toggle-only` for one that accepts just the switch. Gateway Chat can also receive `thinking_budget` from `--max-thinking-tokens N` or `MAX_THINKING_TOKENS`. An explicit rejection lets CodeNess negotiate a supported setting for subsequent requests to that model.

Reasoning, tool arguments and the final text all consume the request's output allowance. An unknown OpenAI-compatible deployment starts with 8,192 output tokens. If the gateway explicitly reports spending the entire allowance on reasoning, CodeNess can consult that deployment's `/v1/models` entry and retry before any output or tool call has begun. For a custom model advertising 128,000 output tokens, the learned default is 64,000 at `high` or `max` and 32,000 at lower or automatic effort. An explicit `--max-tokens` takes precedence over these defaults.

**Agent model and effort.** Agent configuration takes three selectors:

- `model`: an opaque deployment ID, `inherit` for the parent, or a key in `modelAliases`.
- `modelTier` (`model_tier` in tool calls): `fast`, `balance`, or `quality`.
- `modelAliases`: a name mapped to a capability or an exact deployment. The object form is `{"model": "Org/Deployment", "tier": "fast"}`.

Deployment IDs preserve case and punctuation. Supply one of `model` and the tier field. When a child call omits both selectors, it uses the run override, then the agent definition, then `CLAUDE_CODE_SUBAGENT_MODEL`, then the parent. An unmapped tier inherits the parent. Provider-bound tiers require a matching active provider. A child inherits the parent's effort unless overridden. A main agent selected with `--agent` uses the same deployment and tier rules. Explicit global `--model` and `--effort` take precedence for that run. Disabling thinking on the parent also disables it for the child.

**Migrating an agent that used a family name.** The bare names `haiku`, `sonnet`, `opus` and `fable` are reserved. For a capability, set `modelTier: fast` in the definition or use `codeness agents edit <agent-name> --model-tier fast`, then bind it with `/model-selection tier fast Lab/Mini.v2`. Tool calls use `"model_tier": "fast"`. To keep an existing name, configure an alias such as `"modelAliases": {"sonnet": {"model": "Lab/Review.v2"}}`. To reach a deployment literally named `opus`, set the alias target to `{"model": "opus"}`. Configured aliases take precedence. Setting `CODENESS_LEGACY_MODEL_MIGRATION=1` also translates unconfigured family names in agent definitions and tool arguments to their legacy tiers. IDs such as `Lab/sonnet-v2` work directly. On Bedrock, an unregistered foundation model without a region inherits its parent's region. A registered exact deployment keeps its ID.

If your provider has a second deployment, pass `--model Lab/Primary --fallback-model Lab/Backup` to opt in to switching on overload. When the retry budget permits, three overloads before a reply trigger one switch on the same provider; no family alias or special environment flag is required. For plain `-p` output, the switch notice goes to stderr so stdout remains the answer.

On OpenAI Chat, if the provider hits its output limit halfway through a tool's JSON arguments, no tool from that response is run. CodeNess asks for complete calls in smaller pieces and allows at most three output-limit continuations per query. Work completed in earlier responses is kept.

For an OpenAI-compatible endpoint:

```sh
codeness --api-format openai --base-url https://provider.example/v1 --model YOUR_MODEL -p "Hello"
```

Set `OPENAI_API_KEY` for OpenAI-compatible mode, or `CODENESS_API_KEY` for either mode. A base URL ending in `/v1` is accepted; otherwise CodeNess appends `/v1`. HTTP is accepted only for localhost, so remote API keys are not sent over plaintext connections.

## Configuration

The optional `~/.codeness/config.json` (or `%USERPROFILE%\.codeness\config.json` on Windows) supports:

```json
{
  "api_format": "anthropic",
  "base_url": "https://api.anthropic.com",
  "model": "YOUR_MODEL",
  "max_tokens": 4096
}
```

`CODENESS_CONFIG_DIR` changes the configuration directory. Command-line options override an explicit `--settings` file or settings directory, then CodeNess environment variables (`CODENESS_API_FORMAT`, `CODENESS_BASE_URL`, `CODENESS_MODEL`), provider base URLs, and provider defaults. API keys are read from `CODENESS_API_KEY`, `ANTHROPIC_API_KEY`, or `OPENAI_API_KEY`, with Doge compatibility described below; Anthropic bearer tokens from `CLAUDE_CODE_OAUTH_TOKEN` or `ANTHROPIC_AUTH_TOKEN` are also accepted for headless requests.

On Windows and Linux, when no explicit Rust configuration, CLI option or
environment variable selects a provider route, Rust can read the selected Doge
provider from `~/.doge/.claude.json` and `~/.doge/.credentials.json`.
`CLAUDE_CONFIG_DIR` overrides that legacy root. An explicitly isolated
`CODENESS_CONFIG_DIR` does not implicitly read the default Doge home; set both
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

Cargo's `codeness` binary is the Rust-native primary entry point. Its core
chain is bootstrap classification, clap parsing, provider-independent
validation, settings resolution, Anthropic/OpenAI requests, Rust-native
session state, local tools, MCP discovery/execution across stdio, HTTP, SSE and
WebSocket transports, hooks, and result
output. Rust also owns local prompt-plugin and marketplace lifecycle
operations, background jobs, Git worktrees, direct-connect `open`, and a
headless SSH prompt path. The Windows interactive terminal UI is implemented in Rust. Start it from a terminal, without `-p` or a redirected stdin/stdout. Set `CODENESS_PLAIN_REPL=1` if you prefer the line-oriented interface.

`--settings` accepts either a JSON object or an existing file path. Explicit settings files are read exactly as named; neither a file nor inline JSON changes the Rust session data root (`<CODENESS_CONFIG_DIR>/data`, or `~/.codeness/data`). Older Windows builds could instead put sessions started with `--settings` in `%LOCALAPPDATA%\.codeness\sessions`. Existing files there are not moved or deleted. To recover one, close the CLI and copy its `<id>.json` to the new `data\sessions` directory without overwriting an existing ID. Rust configuration and session writes remain under the documented `~/.codeness`/`CODENESS_*` contract; legacy provider reads follow the explicit compatibility boundary above. Session IDs are restricted to safe filenames, and Rust sessions use the Rust-native versioned JSON store rather than legacy JSONL transcripts.

The Rust TUI now connects external prompt editing to the real editor process
and terminal handoff. Paste references, history, stash and undo carry their input
metadata through that workflow. Verification uses fixture editor processes and
recorded terminal effects, not real GUI applications or a full physical-terminal
comparison. Alt+P and `/model` now use a production model-picker host with
source-measured provider/effort selection and duplicate-key navigation.
Account catalogs and a few remaining interactive surfaces still require
migration.

Ordinary Rust requests now assemble the external default system-prompt
chapters, environment, language, supported output styles, memory guidance and
MCP instructions. `--dump-system-prompt` runs offline; custom replacements and
append/resume metadata are separate from generated request-only context.
Auto-memory defaults use the native home, read legacy indexes without changing
them, and honor valid explicit non-legacy directory overrides. Full memory
permissions/extraction, conditional attachments and API framing/cache metadata
remain unfinished. The detailed migration acceptance ledger is not present in
this checkout.

Rust session operations are explicit and local: `--continue` selects the newest valid Rust session, `--resume ID` loads a Rust session by ID, `--fork-session --resume ID --session-id NEW_ID` copies its messages into a new lineage, and `--rewind-to N --resume ID` truncates to a message checkpoint before the next request. Damaged newest Rust files are skipped read-only while searching; discovery never renames or writes legacy files. Legacy JSONL is not an implicit fallback. Use `--migrate-session PATH` (and, when the transcript has no session ID, `--session-id NEW_ID`) to request a one-way, collision-checked import. Text user/assistant entries are converted; tool blocks, progress, hooks, sidechains, and other entries without a lossless Rust representation are reported as migration warnings or abort the import, never silently flattened. The source JSONL remains unchanged.

`text` output is plain text. `json` and `stream-json` emit a stable Rust result envelope. `stream-json` is final-result NDJSON plus opt-in tool/partial events; it is not a byte-for-byte legacy event stream. Provider HTTP status, provider error body/type, connection, timeout, empty-text, and unsupported tool-only/reasoning-only responses are surfaced as diagnostics. Browser OAuth login is available through `codeness auth login`, which runs the PKCE authorize URL and captures the redirect on a loopback listener; legacy's post-login bookkeeping (profile/roles fetch, Console API-key creation, `oauthAccount`) is not ported, so a Console-account sign-in yields a bearer token rather than an API key; other unported services such as interactive SSH/auth proxy flows, full interactive remote-control transport, update/install/rollback service parity, tmux, Chrome/computer-use CLI integration, and unsupported plugin component types return an unavailable error and a non-zero exit status. `doctor`, `config`, MCP transports, local tools, prompt/command plugins, local marketplace lifecycle, GitHub/Git/npm/pip plugin sources, background jobs, worktrees, headless SSH, and direct-connect server sessions are available.

Background requests are available in print mode through `codeness --background -p
"prompt"`. Use `codeness ps`, `codeness logs ID`, `codeness logs ID --follow`,
`codeness attach ID`, and `codeness kill ID` to inspect, follow, attach to, or
stop a Rust background request. `attach` is a headless log-following attach:
it replays existing output and exits after the worker reaches a terminal state.
`codeness remote endpoint URL` validates and normalizes a remote destination
without starting a transport. `codeness remote-control connect WS_URL PROMPT`
provides the headless authenticated WebSocket subset; remote session creation
and interactive permission UI remain separate migrations.
`codeness server connect WS_URL PROMPT` opens a direct-connect WebSocket,
sends one user prompt, streams server messages, and safely denies tool approval
requests by default. Add `--dangerously-skip-permissions` only in a trusted
headless environment to allow requested tool inputs without an interactive
approval engine. Bearer-authenticated remote sessions require HTTPS/WSS;
plaintext HTTP/WS is accepted only for loopback development endpoints.
`codeness worktree create NAME [REPOSITORY]` and `codeness worktree remove PATH`
manage Git-owned worktrees without deleting arbitrary directories; the
`--worktree NAME` request flag enters a validated worktree before starting a
Rust request. tmux attachment remains a separate migration.

The Rust-native command surface also includes `codeness doctor --details` for
non-secret environment/provider diagnostics and `codeness config show` or
`codeness config path` for inspecting the active Rust configuration location.
Shell completion scripts are available through
`codeness completion bash|zsh|fish|powershell`.
`codeness auth status` reports credential sources without exposing secrets,
`codeness auth login --refresh-token` exchanges a refresh token from the flag or
`CLAUDE_CODE_OAUTH_REFRESH_TOKEN` and stores the resulting Rust bearer
credentials under the CodeNess config directory. `codeness auth logout` clears
that Rust-managed file (environment variables remain owned by the parent shell),
and CLI-managed `oauth.json`/`github_token.json` files are protected with
current-user DPAPI and a hardened Windows ACL. The separate MCP OAuth/IDP JSON
store is not yet covered by that writer.
`codeness provider set INDEX|ID` edits a provider's non-secret API format, base
URL, default model, token limit, or API-key environment variable; raw API keys
are rejected and must remain in the named environment variable. `/model NAME` switches the active model
for the current Rust process. `/compact [instructions]` asks the configured
provider for a loss-aware handoff summary, replaces the older session prefix,
and preserves the latest turn plus replayable rich/tool history; a failed
summary leaves the session unchanged. `codeness skills` and `/skills` list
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
`/insights` runs the Rust report path in `rust/insights.rs`; `/commit` and
`/commit-push-pr` expand to prompt templates and leave the git/PR work to the
model and tools rather than running `gh` locally. `/cost` reports the live
process accounting and per-model usage. `/stats` aggregates the Rust session
store plus legacy stats files, with the interactive panel handling tabs, date
ranges, source switching, and copy. `/usage` requires a claude.ai subscription;
it renders `usage.json`/`limits.json` when present and otherwise says that plan
limits are not queried by the Rust CLI.
`--add-dir PATH` adds an additional validated
workspace root for local tools without widening access outside the declared
roots. `/resume SESSION_ID` restores a Rust-native session by explicit ID;
interactive session picking remains a separate migration. `--bare` skips the
default Rust configuration file while still honoring explicit CLI flags,
environment variables, and explicitly supplied roots or MCP/plugin paths.
Interactive `/doctor` now reports the same safe runtime/provider capability
diagnostics as `codeness doctor --details`; `/agents` lists the configured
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
is available (`CODENESS_CHANGELOG_PATH`, project `CHANGELOG.md`, or
`$CODENESS_CONFIG_DIR/cache/changelog.md`) and otherwise preserves the upstream
changelog link; Rust does not fetch or write release-note data implicitly.
`codeness session list [--dir PATH] [--limit N] [--offset N]` and
`codeness session search QUERY` return session metadata only; use
`codeness session show ID` or `codeness export` when message content is
explicitly requested. Interactive `/branch [NAME]` forks the active
Rust session, preserves its replayable history, and switches the process to
the new lineage. Interactive `/files` lists the unique files that entered the
current session through `Read`, `Edit`, or `Write` tool calls; an empty context
is reported explicitly. Expired stored OAuth credentials are ignored
until a fresh login or refresh succeeds. `/init` is a prompt-only migration of
the legacy static codebase-analysis prompt: the model may create or improve
`CLAUDE.md`, while Rust does not claim to have written the file itself. The
new interactive NEW_INIT questionnaire and optional skills/hooks setup remain
unavailable. These commands never print API key values. MCP discovery and local plugin
metadata discovery are available, including stdio, SSE, HTTP and WebSocket MCP
servers declared by a plugin manifest or `.mcp.json`; MCP OAuth/IDP
authentication and health checks use the same transport layer. Local
command/HTTP hooks from `hooks/hooks.json` and GitHub/Git/npm/pip plugin
sources are also available. Prompt and agent hooks run through the production
model-hook transport. The LSP tool is advertised only when `ENABLE_LSP_TOOL` is
truthy and a configured LSP server is connected. Arbitrary archive-URL plugin
sources and native component activation remain unavailable.
Interactive `/plan` switches the active process to a conservative read-only
tool policy (reads remain allowed; writes, process tools, and MCP tools are
denied). Rust text mode does not yet persist or open the legacy plan file, and
it does not auto-submit a follow-up planning request; `/plan open` reports that
boundary explicitly.
The standard MCP verbs manage transport-aware server configuration:
`codeness mcp add --transport stdio|sse|http NAME ...`,
`codeness mcp add-json`, `codeness mcp list`, `codeness mcp get`, and
`codeness mcp remove` operate on the user, local, or project scopes. Runtime
startup discovery and connections additionally support WebSocket, IDE SSE/WS,
and claude.ai proxy entries, with OAuth/IDP flows for remote servers.
The Rust-only explicit-config helpers are stdio-oriented:
`codeness mcp add CONFIG NAME -- COMMAND [ARGS...]`,
`codeness mcp get CONFIG NAME`, `codeness mcp remove CONFIG NAME`,
`codeness mcp list CONFIG`, `codeness mcp prompts CONFIG`,
`codeness mcp resources CONFIG`, `codeness mcp prompt CONFIG SERVER NAME
[ARGS_JSON]`, and `codeness mcp resource CONFIG SERVER URI`.
Prompt/resource discovery and reads are read-only; `mcp get` reports only
metadata and environment/header names, never secret values.

For development and installation, use the [Cargo instructions](#build). The manifest's `dev` and `start` scripts delegate to Cargo; its historical `legacy:*` scripts do not provide a second runnable TUI.

The Rust CLI uses `~/.codeness` and also supports `codeness export [OUTPUT]`, `codeness export SESSION_ID OUTPUT`, `codeness export --stdout`, and `codeness export --json` for exporting a Rust-native conversation without provider credentials. Interactive `/export [filename]`, `/rename [name]`, `/tag <tag-name>`, `/rewind <MESSAGE_COUNT>`, and `/copy [N]` are available; `/copy` uses full-response OSC-52 plus a temp-file fallback, while the legacy code-block picker and persistent `copyFullResponse` setting remain separate migrations. `codeness session search QUERY` searches sessions by id, title, tag, or working directory. `codeness session messages SESSION_ID` returns paginated Rust-native role/content messages as JSON, omitting system messages unless `--include-system` is supplied.

Historical TypeScript behavior may differ from the Rust implementation. Use the Rust CLI's `--help` and its TUI `/help` for current commands; the missing Bun entry cannot be used as a fallback.
