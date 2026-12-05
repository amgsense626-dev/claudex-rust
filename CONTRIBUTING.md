# Contributing to Claudex

This guide covers development setup, coding standards, and the contribution workflow for the Claudex Rust implementation.

## Development Environment

### Prerequisites

- **Rust**: 1.98 or later (see `Cargo.toml` for minimum version)
- **Platform**: Windows only (enforced at compile time)
- **Test fixtures**: Python 3.8+ with a `python` executable on `PATH`, plus Node 24+ for the native launcher tests. The `py` launcher alone does not satisfy fixtures that declare `"command": "python"`.
- **Optional historical**: Bun/Node for the retained TypeScript reference sources and `bin/claudex.cjs`; there is no runnable legacy TUI entry point in this checkout.

### Installation

```bash
# Install Rust via rustup
rustup update stable

# Clone the repository
git clone https://github.com/amgsense626-dev/claudex-rust.git
cd claudex

# Build the project
cargo build --locked

# Run tests
cargo test --locked

# Check formatting
cargo fmt -- --check

# Run linter
cargo clippy --locked --all-targets --all-features -- -D warnings
```

### Development Build

```bash
# Debug build (faster compilation, slower execution)
cargo build

# Run without installing
cargo run -- --help

# Release build (optimized)
cargo build --release

# Install locally
cargo install --path .
```

## Project Structure

```
claudex/
├── rust/                    # Rust source files (flat, no src/ subdirectory)
│   ├── main.rs             # Entry point and main orchestration
│   ├── bootstrap.rs        # Early classification and dispatch
│   ├── cli_args.rs         # Clap argument parsing
│   ├── config.rs           # Configuration resolution
│   ├── fs_atomic.rs        # Shared atomic document writer
│   ├── api.rs              # Provider-agnostic HTTP layer
│   ├── model_catalog.rs    # Model metadata and capabilities
│   ├── model_tiers.rs      # Capability tiers and agent routes
│   ├── session.rs          # Session state and the session index
│   ├── error_log.rs        # Error ring, queue, and JSONL sink
│   ├── tools/              # Built-in tool implementations
│   ├── tty.rs              # Interactive terminal UI root and shared state
│   ├── tty/                # TUI surfaces, renderer, dialogs and themes
│   ├── mcp/                # MCP integration (`mod.rs`, `legacy.rs`)
│   └── ...                 # Other modules
├── src/                    # Legacy TypeScript (retained for reference)
├── tests/                  # Integration tests
├── Cargo.toml              # Rust dependencies and metadata
├── README.md               # User-facing documentation
├── ARCHITECTURE.md         # System design documentation
├── CHANGELOG.md            # Version history and release notes
├── CONTRIBUTING.md         # This file
└── docs/                   # Guides, themes, benchmarks and release notes
```

## Coding Standards

### Rust Style

Follow the official [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/):

- **Formatting**: Use `rustfmt` (run `cargo fmt` before committing)
- **Naming**: 
  - `snake_case` for functions, variables, modules
  - `PascalCase` for types, traits, enums
  - `SCREAMING_SNAKE_CASE` for constants
- **Documentation**: Public APIs must have doc comments (`///`)
- **Error Handling**: Use `anyhow::Result` for application code, specific error types for libraries

### Code Organization

- **Module Size**: Keep modules under 2000 lines where practical
- **Separation of Concerns**: One module per logical domain
- **Flat Structure**: Modules live directly in `rust/`, not nested deeply
- **Subdirectories**: Only for closely related submodules (e.g., `tools/`, `tty/`, `mcp/`)

### Documentation

#### Public API Documentation

Every public function, struct, enum, and trait must have:
- Summary line (first line of doc comment)
- Detailed description (optional, for complex behavior)
- Examples (when behavior is non-obvious)
- Safety notes (for `unsafe` code)
- Error conditions (for `Result`-returning functions)

Example:
```rust
/// Resolves the active configuration from CLI args, env vars, and config files.
///
/// Resolution order (highest to lowest precedence):
/// 1. CLI arguments
/// 2. `CLAUDEX_*` environment variables
/// 3. Explicit config file (`--settings`)
/// 4. Default config (`~/.claudex/config.json`)
///
/// # Errors
///
/// Returns an error if the config file exists but cannot be parsed.
pub fn resolve_config(options: &Options) -> Result<Config> {
    // ...
}
```

#### Module-Level Documentation

Each module should have a header comment explaining:
- Module purpose
- Key types and functions
- Relationships to other modules

Example:
```rust
//! Session state management and persistence.
//!
//! This module owns the Rust-native session format (versioned JSON, not JSONL).
//! It provides operations for creating, resuming, forking, and exporting sessions.
//!
//! Related modules:
//! - [`session_jsonl`]: JSON Lines format utilities
//! - [`messages`]: Message type definitions
```

### Testing

#### Unit Tests

Place unit tests in a `#[cfg(test)]` module at the end of each file:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_resolution() {
        // Test logic
    }
}
```

#### Integration Tests

Place integration tests in `tests/`:

```rust
// tests/session_restore_fixture.rs

#[test]
fn test_restore_session() {
    // End-to-end test
}
```

#### Test Coverage Goals

- **Critical paths**: 100% (auth, permissions, session persistence)
- **Business logic**: 80%+ (API requests, tool execution, config resolution)
- **UI code**: Best effort (TUI rendering, progress display)

#### Running Tests

From PowerShell or Command Prompt on Windows, the helper runs Cargo from the checkout and returns its exit code. For a TUI change, use `scripts\test.bat unit tty` for the binary's TUI unit tests and `scripts\test.bat integration tui_pty_acceptance` for the Windows terminal acceptance suite. Without a filter, `unit` runs all binary unit tests and `integration` runs all integration targets.

`python` must be on `PATH` for the PTY acceptance suite (prompt/transcript editor handoff and terminal copy/clipboard cases), permission-prompt tests, and many MCP fixtures. Node 24+ must be on `PATH` because `cargo test --locked` runs `tests\package_launcher_fixture.rs`; run the launcher-only suite with `node --test tests\package_launcher.test.cjs`. If Cargo uses a custom target directory or target triple, set `CLAUDEX_BINARY` before invoking `bin\claudex.cjs`, or pass the binary explicitly to `scripts\tui_snapshots.bat`.

```bash
# All tests
cargo test --locked

# Specific test
cargo test test_config_resolution

# Integration tests only
cargo test --locked --tests

# With output
cargo test -- --nocapture

# Node launcher only (Node 24+)
node --test tests/package_launcher.test.cjs

# Ignored tests (long-running, flaky)
cargo test -- --ignored

# One thread for process-global, loopback, or timing-sensitive groups
scripts\test.bat serial
scripts\test.bat serial tools::worktree_session
```

#### Clean Windows Test Environment

Tests that resolve model names, effort, fast mode, or credentials read the process environment. A desktop host that injects `CLAUDE_*`, `ANTHROPIC_*`, `CLAUDEX_*`, `OPENAI_*`, `DOGE_*`, or `MAX_THINKING_TOKENS` variables (for example `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS=1`, `CLAUDE_CODE_DISABLE_FAST_MODE=1`, or `CLAUDE_CODE_EFFORT_LEVEL=max`) will make unrelated tests fail before the product code runs. Remove those variables for a representative run; do not print their values, and never put a real token in a command, script, or repository.

```powershell
# Remove host-injected variables for this PowerShell session only.
$hostInjected = @(
  'CLAUDE_CODE_EFFORT_LEVEL',
  'CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS',
  'CLAUDE_CODE_DISABLE_FAST_MODE',
  'CLAUDE_CODE_SUBAGENT_MODEL',
  'CLAUDE_CODE_OAUTH_TOKEN',
  'ANTHROPIC_API_KEY',
  'ANTHROPIC_AUTH_TOKEN',
  'OPENAI_API_KEY',
  'CLAUDEX_API_KEY',
  'CLAUDEX_API_FORMAT',
  'CLAUDEX_BASE_URL',
  'CLAUDEX_MODEL',
  'CLAUDEX_CONFIG_DIR',
  'DOGE_API_KEY',
  'MAX_THINKING_TOKENS'
)
foreach ($name in $hostInjected) {
    Remove-Item "Env:$name" -ErrorAction SilentlyContinue
}
```

For a fresh home/config/data root without touching your normal profile, use the Python wrapper from the checkout (Python 3.8+):

```powershell
py -3 -I scripts\test_with_temp_home.py --bin claudex
py -3 -I scripts\test_with_temp_home.py --bin claudex -- --test-threads=1
```

The wrapper forwards only Windows system/compiler paths and the toolchain selection; provider credentials, URLs, Git settings, and proxy credentials are not forwarded. It is a convenience for trusted developer tests, not a sandbox.

#### Serial Test Groups

Some suites use process-global state (current directory, environment, background task registry, hook stores, error ring) or loopback sockets and must run one at a time. Use `scripts\test.bat serial [filter]` (equivalent to `cargo test --locked --bin claudex [filter] -- --test-threads=1`) or keep them in a serial CI lane.

| Filter | Why serial |
| --- | --- |
| `tools::worktree_session` | Process cwd and worktree cleanup |
| `tty::permissions_dialog` | Process-global permission state |
| `tools::ask_user` | Interactive prompt state |
| `tools::shell_tools` | Background process/task registry |
| `tools::shell_tools::tests::background_command_survives_the_call_and_its_output_file_grows` | Background shell must outlive the call; serial with the two below |
| `tools::shell_tools::tests::task_stop_kills_a_background_shell_and_the_output_stops_growing` | Background shell kill/join timing |
| `tools::shell_tools::tests::run_in_background_spawns_a_registered_task` | Background task registry and env |
| `commands::tests::status_text_delegates_to_its_own_cwd_lookup` | Resolves process cwd and data root twice; a concurrent chdir makes the two lookups disagree |
| `tools::plan_mode`, `plan_file`, `plans` | Shared plans directory and mode state |
| `voice::` | Loopback sockets and Winsock resets |
| `upstream_proxy::` | Loopback WebSocket tunnel |
| `mcp::legacy::` | Loopback OAuth callbacks and headers-helper timing |
| `error_log::` | Process-global error ring and sink |
| `auth::tests::concurrent_refreshes_share_one_token_post` | Concurrent OAuth refresh and env mutation |
| `session::tests::a_warm_index_lists_a_thousand_sessions_without_body_reads` | Wall-clock listing bound |

The three `tools::shell_tools` rows are the parallel-flaky background tests. They already hold the binary-wide cwd/env guard, but their child process and output-file timing still interleave badly with the rest of the suite, so the default parallel CI job excludes them with `--skip` and they run one at a time in the serial and nextest lanes. The `commands::tests::status_text_delegates_to_its_own_cwd_lookup` row is excluded for the same reason: it reads the process cwd before and inside `status_text()`, so another test's `set_current_dir` between those reads changes the answer. Raise internal waits or keep these tests in a serial group instead of adding retries: a retry would hide a real regression in the background task registry or the status lookup.

The timing-sensitive tests called out in the changelog are the session-index warm-list check, the MCP `headersHelper` deadline check, and the MCP loopback OAuth flow/reconnect check. They pass in this serial lane; a red default-parallel run should be reproduced here before product code is changed.

`.github/workflows/ci.yml` runs the normal parallel suite, a `cargo test --test-threads=1` serial job, and a nextest job for these groups. The workflow also clears host-injected provider variables before building or testing, so a local shell or runner image cannot change model, effort, or credential resolution. Add a new serial group to this table, the workflow, and `.config/nextest.toml` when a test starts using process-global state or loopback sockets.

#### Nextest groups and timeouts

`.config/nextest.toml` is the canonical group definition for local nextest runs. It sets `retries = 0`, a 60-second slow-test warning with a four-period hard cap, and one-thread test groups named `shell-background`, `plan`, `worktree`, `voice`, and `mcp-loopback`. The three shell tests get a dedicated 90-second cap; `commands::tests::status_text_delegates_to_its_own_cwd_lookup` joins the same one-thread `shell-background` group with the default timeout.

```powershell
cargo install cargo-nextest --locked
cargo nextest run --locked --all-features
cargo nextest run --locked --all-features -E 'binary(claudex)'
scripts\nextest.bat unit
```

Nextest matches the full Rust test path, so a typo in an override silently leaves the test ungrouped. Verify each `filter` against the real test list before trusting it:

```powershell
# Each command should list the named test (and no other test). No test output
# means the filter does not match the compiled test path.
cargo nextest list --locked --all-features -E "binary(claudex) and test(=commands::tests::status_text_delegates_to_its_own_cwd_lookup)"
cargo nextest list --locked --all-features -E "binary(claudex) and test(=tools::shell_tools::tests::background_command_survives_the_call_and_its_output_file_grows)"
cargo nextest list --locked --all-features -E "binary(claudex) and test(=tools::shell_tools::tests::task_stop_kills_a_background_shell_and_the_output_stops_growing)"
cargo nextest list --locked --all-features -E "binary(claudex) and test(=tools::shell_tools::tests::run_in_background_spawns_a_registered_task)"

# Run just one grouped test under nextest.
cargo nextest run --locked --all-features -E "binary(claudex) and test(=commands::tests::status_text_delegates_to_its_own_cwd_lookup)"

# Same test through libtest, one thread, exact path.
cargo test --locked --bin claudex -- --exact --test-threads=1 commands::tests::status_text_delegates_to_its_own_cwd_lookup
```

`scripts\nextest.bat` clears the same host-injected variables as CI and removes stale ConPTY scratch before running. `scripts\nextest.bat clean` only removes scratch. Do not add `retries` to make a red group green; reproduce the failure with one thread first.

Nextest groups only serialise the tests assigned to that group. The status test still relies on no other test changing the process cwd without the binary-wide `CwdGuard`; keep cwd-mutating tests behind that guard in source, and rerun `scripts\nextest.bat unit` after changing any group.

#### TUI golden frames

The checked-in frames are `tests\golden\fast100\tui_<screen>_<cols>x<rows>.txt` for the `main`, `model`, and `config` screens at 80x24 and 120x30, plus the `tui_snapshots.json` manifest. They are captured from a real Windows pseudo-console by `tests\fast100_tui_snapshots.py`, which runs one child at a time; never parallelise captures.

Prerequisites: Windows with ConPTY, Python 3.8+, and a built `claudex.exe`. The `scripts\tui_snapshots.bat` wrapper clears host-injected provider variables and picks `target\release\claudex.exe`, then `target\debug\claudex.exe`, unless you pass a binary path explicitly.

```powershell
cargo build --locked --release --bin claudex

# Verify only. Captures every screen/size, compares the visible grid, and
# leaves the goldens untouched. Exit 0 = all match, 1 = mismatch/missing
# golden, 2 = binary or arguments invalid.
scripts\tui_snapshots.bat check

# Regenerate after an intended rendering change. This OVERWRITES the .txt
# frames and tui_snapshots.json; inspect the diff and commit only reviewed
# captures.
scripts\tui_snapshots.bat generate target\release\claudex.exe

# Iterate on one screen/size before touching all six frames.
scripts\tui_snapshots.bat check target\release\claudex.exe --screen model --cols 80
```

`check` runs the driver with `--check` and compares only the grid after the `---` header separator. The header records the host binary path, exit status, and byte counts and is intentionally ignored. A mismatch prints a unified diff to stdout and writes the fresh capture, header included, to `target\fast100-tui\actual\tui_<screen>_<cols>x<rows>.txt`. Raw console bytes go to `target\fast100-tui\`. A missing golden is reported as `golden missing` and fails the check; it is never created by `check`.

An exit code of 124 in a capture header is the expected deadline kill for an interactive screen, not a failure. `generate` writes each frame as it is captured and writes the manifest at the end; it does not compare against the old frames, so the diff review is the review step. Do not hand-edit a frame and do not commit a capture you did not generate from a built binary: the frame is evidence, not a placeholder. The harness needs a Windows ConPTY and an interactive-capable binary, so it stays a local check rather than a blocking CI gate.

The Python driver accepts `--bin`, `--check`, `--screen` (`main`, `model`, `config`, or `all`), `--cols` (`80`, `120`, or `0` for both), `--rows` (`0` uses 24 for 80 columns and 30 for 120), `--settle` (seconds before the snapshot deadline, default 4), `--raw-dir`, and `--out-dir`. The wrapper forwards extra arguments after the optional binary path. `--check` reports the binary as missing with exit 2 rather than capturing a partial run.

## Contribution Workflow

### 1. Issue Discussion

Before starting work:
- Check existing issues for duplicates
- For bugs: Provide reproduction steps
- For features: Discuss design approach in an issue first

### 2. Branch Naming

Use descriptive branch names:
- `feature/add-gemini-provider`
- `fix/session-corruption-on-ctrl-c`
- `refactor/modularize-tty`
- `docs/api-documentation`

### 3. Commit Messages

Follow [Conventional Commits](https://www.conventionalcommits.org/):

```
<type>(<scope>): <subject>

<body>

<footer>
```

**Types**:
- `feat`: New feature
- `fix`: Bug fix
- `refactor`: Code restructuring (no behavior change)
- `docs`: Documentation only
- `test`: Test additions or corrections
- `perf`: Performance improvements
- `chore`: Tooling, dependencies, build changes

**Examples**:
```
feat(mcp): add HTTP transport support

Implements HTTP/SSE MCP server transport alongside existing stdio.
Servers configured with http:// or https:// base URLs are now supported.

Closes #123
```

```
fix(session): prevent corruption on SIGINT during write

Wrap session writes in a signal guard to ensure atomic file operations
complete before process termination.

Fixes #456
```

### 4. Pull Requests

#### Before Submitting

**Build & Test**:
- [ ] Code builds without warnings (`cargo build`)
- [ ] All tests pass (`cargo test`)
- [ ] Process-global, loopback, or timing-sensitive tests pass in `scripts\test.bat serial`
- [ ] Grouped run passes with `scripts\nextest.bat unit` (or `cargo nextest run ... -E 'binary(claudex)'`)
- [ ] TUI layout changes pass `scripts\tui_snapshots.bat check`
- [ ] Integration tests added for new features

**Code Quality** (see CI/CD section in README.md):
- [ ] Code is formatted (`cargo fmt -- --check`)
- [ ] No clippy warnings (`cargo clippy --all-features --all-targets -- -D warnings`)
- [ ] No security vulnerabilities (`cargo audit`)

**Documentation**:
- [ ] Public APIs have doc comments
- [ ] CHANGELOG.md updated (see below)
- [ ] README.md updated if user-facing changes

**Note**: All CI checks (security scanning, quality gates, tests) must pass before merge.

#### PR Description Template

```markdown
## Summary

Brief description of the change.

## Motivation

Why is this change needed? What problem does it solve?

## Changes

- Bullet list of key changes
- Keep it concise but complete

## Testing

How was this tested? What scenarios were covered?

## Breaking Changes

List any breaking changes (API changes, config format changes, etc.)

## Checklist

- [ ] Tests added/updated
- [ ] Documentation updated
- [ ] CHANGELOG.md entry added
```

#### Review Process

- Maintainers will review within 3-5 business days
- Address feedback in new commits (don't force-push during review)
- Once approved, maintainer will merge (squash or rebase)

### 5. Changelog Updates

Add an entry to `CHANGELOG.md` under `## [Unreleased]`:

```markdown
## [Unreleased]

### Added
- MCP HTTP transport support (#123)
- `--timeout` flag for request timeout control (#125)

### Fixed
- Session corruption on SIGINT during write (#456)
- Bearer token refresh on 401 (#457)

### Changed
- Default max tokens increased to 8192 (#130)
```

## Migration from TypeScript

### Porting Guidelines

When porting TypeScript code to Rust:

1. **Understand the Contract**: Read the original implementation, identify test coverage
2. **Match Behavior**: Rust should behave identically to TypeScript for the same inputs
3. **Preserve Comments**: Port explanatory comments, especially for edge cases
4. **Update Tests**: Convert Jest tests to Rust tests
5. **Mark Boundaries**: Document what's ported vs. what's still in TypeScript

### Divergence Documentation

If behavior must diverge:
- Document in module header comment
- Explain why (correctness, security, performance)
- Link to relevant issues/discussions

Example:
```rust
// DIVERGENCE: Legacy accepts `--permission-mode accept-edits`, but this was
// never in the documented CLI schema (commander rejects it). Rust only accepts
// `acceptEdits` (camelCase), matching the documented contract.
```

### Legacy Compatibility

- **Config Files**: Rust can read legacy Doge config (read-only)
- **Session Format**: One-way migration via `--migrate-session`
- **Breaking Changes**: Must be called out in CHANGELOG and release notes

## Code Review Focus Areas

Reviewers will pay special attention to:

### Security

- Path validation (no directory traversal)
- Command injection prevention (Bash security)
- Credential handling (never logged or printed)
- Permission checks (all file/process operations gated)

### Correctness

- Error handling (no unwraps in production code)
- Edge cases (empty inputs, malformed data)
- Concurrency (no data races, proper locking)

### Performance

- No unnecessary allocations in hot paths
- Streaming for large data (don't buffer full response)
- Lazy loading where appropriate

### Maintainability

- Clear naming (functions and variables are self-documenting)
- Appropriate abstractions (not over-engineered)
- Tests cover the contract (not implementation details)

## Development Tips

### Fast Iteration

```bash
# Watch mode (requires cargo-watch)
cargo watch -x check -x test

# Check without building
cargo check

# Fast compile with fewer optimizations
cargo build --profile dev
```

### Debugging

```bash
# Print debug info
RUST_LOG=debug cargo run -- <args>

# Rust backtrace on panic
RUST_BACKTRACE=1 cargo run -- <args>

# Full backtrace
RUST_BACKTRACE=full cargo run -- <args>
```

### Profiling

```bash
# Build with debug symbols
cargo build --release --profile release-with-debug

# Profile with perf (Linux) or Instruments (macOS)
# Windows: Use Visual Studio profiler or WPA
```

### IDE Setup

**VS Code**:
- Install `rust-analyzer` extension
- Install `crates` extension (dependency version hints)
- Install `Even Better TOML` extension

**RustRover / IntelliJ IDEA**:
- Install Rust plugin
- Enable Clippy integration

## Common Development Tasks

### Adding a New CLI Command

1. Add subcommand to `cli_args.rs`
2. Implement handler in `commands.rs` (or new module)
3. Add an integration target under `tests/` (for example `tests/<name>.rs`) and unit tests beside the handler
4. Update `--help` documentation
5. Add to CHANGELOG

### Adding a New Tool

1. Define schema in `rust/tools/mod.rs`
2. Implement in `rust/tools/<name>.rs`
3. Add permission classification
4. Register in tool list
5. Add integration test
6. Document in ARCHITECTURE.md

### Adding a New Provider

1. Add variant to `ProviderKind` enum (`api.rs`)
2. Implement request format in `rust/providers.rs`
3. Add auth method in `auth.rs`
4. Add known model descriptors and capability gates in `model_catalog.rs`
5. Update CLI args in `cli_args.rs`
6. Add integration test with mock server
7. Document in README.md

## Release Process

(For maintainers)

### Version Bumping

```bash
# Update Cargo.toml version
# Update CHANGELOG.md (move Unreleased to new version)
# Commit and tag

git commit -am "chore: release v0.2.0"
git tag -a v0.2.0 -m "Release v0.2.0"
git push origin main --tags
```

### Publishing

```bash
# Dry run
cargo publish --dry-run

# Publish to crates.io
cargo publish
```

## Getting Help

- **Questions**: Open a [Discussion](https://github.com/amgsense626-dev/claudex-rust/discussions)
- **Bugs**: Open an [Issue](https://github.com/amgsense626-dev/claudex-rust/issues)
- **Security**: Email security@claudex.example (DO NOT open public issues)

## License

By contributing, you agree that your contributions will be licensed under the same terms as the existing LICENSE file.

---

Thank you for contributing to Claudex! 🦀
