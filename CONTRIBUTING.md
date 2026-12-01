# Contributing to Claudex

This guide covers development setup, coding standards, and the contribution workflow for the Claudex Rust implementation.

## Development Environment

### Prerequisites

- **Rust**: 1.98 or later (see `Cargo.toml` for minimum version)
- **Platform**: Windows only (enforced at compile time)
- **Optional**: Bun (for legacy TypeScript runtime)

### Installation

```bash
# Install Rust via rustup
rustup update stable

# Clone the repository
git clone https://github.com/claudex/claudex.git
cd claudex

# Build the project
cargo build

# Run tests
cargo test

# Check formatting
cargo fmt --check

# Run linter
cargo clippy --all-targets --all-features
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
│   ├── api.rs              # Provider-agnostic HTTP layer
│   ├── session.rs          # Session state management
│   ├── tools/              # Built-in tool implementations
│   ├── tty.rs              # Interactive terminal UI
│   ├── tty_modules/        # TUI modularization (in progress)
│   ├── mcp.rs              # MCP server integration
│   └── ...                 # Other modules
├── src/                    # Legacy TypeScript (retained for reference)
├── tests/                  # Integration tests
├── Cargo.toml              # Rust dependencies and metadata
├── README.md               # User-facing documentation
├── ARCHITECTURE.md         # System design documentation
└── CONTRIBUTING.md         # This file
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
- **Subdirectories**: Only for closely related submodules (e.g., `tools/`, `tty_modules/`)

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
// tests/session_lifecycle.rs

#[test]
fn test_create_and_resume_session() {
    // End-to-end test
}
```

#### Test Coverage Goals

- **Critical paths**: 100% (auth, permissions, session persistence)
- **Business logic**: 80%+ (API requests, tool execution, config resolution)
- **UI code**: Best effort (TUI rendering, progress display)

#### Running Tests

From PowerShell or Command Prompt on Windows, the helper runs Cargo from the checkout and returns its exit code. For a TUI change, use `scripts\test.bat unit tty` for the binary's TUI unit tests and `scripts\test.bat integration tui_pty_acceptance` for the Windows terminal acceptance suite. Without a filter, `unit` runs all binary unit tests and `integration` runs all integration targets.

```bash
# All tests
cargo test --locked

# Specific test
cargo test test_config_resolution

# Integration tests only (double quotes work in cmd, PowerShell and Bash)
cargo test --locked --test "*"

# With output
cargo test -- --nocapture

# Ignored tests (long-running, flaky)
cargo test -- --ignored
```

#### Clean Test Environment

Tests that resolve model names, effort, fast mode, or credentials read the process environment. A desktop host that injects `CLAUDE_*`, `ANTHROPIC_*`, or `CLAUDEX_*` variables (for example `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS=1`, `CLAUDE_CODE_DISABLE_FAST_MODE=1`, or `CLAUDE_CODE_EFFORT_LEVEL=max`) will make unrelated tests fail before the product code runs. Unset those variables for a representative run; on Windows PowerShell use `Remove-Item Env:NAME` rather than `env -i`.

Some suites use process-global state (current directory, background task registry, hook stores) and must run serially: `tools::worktree_session`, `tty::permissions_dialog`, `tools::ask_user`, `tools::shell_tools`, `voice`, and the MCP elicitation tests. Use `cargo test --bin claudex -- --test-threads=1` for those groups, or keep them in a serial CI lane.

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
3. Add tests in `tests/commands/`
4. Update `--help` documentation
5. Add to CHANGELOG

### Adding a New Tool

1. Define schema in `tools/mod.rs`
2. Implement in `tools/<name>.rs`
3. Add permission classification
4. Register in tool list
5. Add integration test
6. Document in ARCHITECTURE.md

### Adding a New Provider

1. Add variant to `ProviderKind` enum (`api.rs`)
2. Implement request format in `api/providers.rs`
3. Add auth method in `auth.rs`
4. Update CLI args in `cli_args.rs`
5. Add integration test with mock server
6. Document in README.md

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

- **Questions**: Open a [Discussion](https://github.com/claudex/claudex/discussions)
- **Bugs**: Open an [Issue](https://github.com/claudex/claudex/issues)
- **Security**: Email security@claudex.example (DO NOT open public issues)

## License

By contributing, you agree that your contributions will be licensed under the same terms as the existing LICENSE file.

---

Thank you for contributing to Claudex! 🦀
