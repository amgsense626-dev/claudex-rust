# CI/CD Setup Guide

This document provides a quick reference for the CI/CD pipeline configuration.

## Overview

The project uses GitHub Actions with these workflows:
- **ci.yml** - Main test suite and Windows builds
- **security.yml** - Security scanning and vulnerability detection
- **quality.yml** - Code quality gates and metrics
- **benchmarks.yml** - Performance benchmark runs
- **release.yml** - Windows release packaging on version tags or manual dispatch

## Release Gate

- A release must use a `vX.Y.Z` tag or a manually dispatched version with the same exact shape.
- `scripts/verify-release.py` requires the tag, `Cargo.toml` version, and `package.json` version to agree, checks the npm file allowlist and LF pinning, and derives `codeness-<version>-windows-x64.exe`.
- `release.yml` runs a Windows test gate (Python/Node prerequisites, debug build, Node launcher suite, parallel Cargo suite, serial filters, and package-launcher smoke test) before the build job can be packaged.
- `scripts/prepare-package.cjs` builds via Cargo metadata's actual target directory, stages exactly `bin/codeness.cjs` plus `target/release/codeness.exe`, and checks `--version`, `--help`, and invalid-option parity between the native binary and the launcher.
- Package payload excludes the whole `target/` tree and every target-triple directory; only `target/release/codeness.exe` is shipped.

## Local prerequisites

- **Python**: `python` (3.8+) must be on `PATH` for the Windows PTY acceptance fixtures (`tests/tui_pty_acceptance.rs`, including prompt/transcript editor handoff and terminal copy/clipboard cases), permission-prompt tests, and many MCP fixtures. The Windows `py` launcher alone does not satisfy a fixture that declares `"command": "python"`. CI installs Python 3.12 and asserts the major/minor requirement before every Windows test lane.
- **Node**: Node 24+ must be on `PATH` for `tests/package_launcher_fixture.rs`, which `cargo test` invokes, the launcher-only suite `node --test tests/package_launcher.test.cjs`, and `scripts/prepare-package.cjs`. CI installs Node 24 and fails fast if the active major is below 24.
- **Target directory**: every workflow sets `CARGO_TARGET_DIR=target`. The Node launcher defaults to `<package root>/target/release/codeness.exe`; with a custom target directory or target triple, set `CODENESS_BINARY` (or pass the binary to `scripts\tui_snapshots.bat`). `scripts\release.bat --print-target-dir` and `cargo metadata` report the actual root. `scripts\prepare-package.cjs` reads Cargo metadata and stages the verified release binary into the fixed package layout.

## Status Badges

Add these badges to README.md after setting up the repository:

```markdown
[![CI](https://github.com/OWNER/REPO/workflows/CI/badge.svg)](https://github.com/OWNER/REPO/actions/workflows/ci.yml)
[![Security Scanning](https://github.com/OWNER/REPO/workflows/Security%20Scanning/badge.svg)](https://github.com/OWNER/REPO/actions/workflows/security.yml)
[![Code Quality](https://github.com/OWNER/REPO/workflows/Code%20Quality/badge.svg)](https://github.com/OWNER/REPO/actions/workflows/quality.yml)
[![codecov](https://codecov.io/gh/OWNER/REPO/branch/main/graph/badge.svg)](https://codecov.io/gh/OWNER/REPO)
```

**Replace `OWNER/REPO`** with your actual GitHub username/organization and repository name.

## Security Checks (security.yml)

### cargo-audit
- **Purpose**: Scans dependencies for known vulnerabilities
- **Command**: `cargo audit --deny warnings`
- **Schedule**: On PR, push to main, and weekly (Sunday)
- **Installation**: `cargo install cargo-audit --locked`

### cargo-deny
- **Purpose**: Enforces dependency policies
- **Command**: `cargo deny check advisories licenses sources bans` (the `bans` check includes duplicate versions)
- **Configuration**: `deny.toml` in project root
- **Installation**: `cargo install cargo-deny --locked`

### Security-focused Clippy
- **Purpose**: Additional security lints
- **Flags**: `-D clippy::unwrap_used -D clippy::expect_used -W clippy::suspicious -W clippy::perf -W clippy::correctness`
- **Runs**: All features and targets on Windows
- **Gate**: Advisory (`continue-on-error: true`) while pre-existing debt is paid down; dependency advisories and policies remain blocking.

## Quality Gates (quality.yml)

### Code Formatting (rustfmt)
- **Purpose**: Enforce consistent code style
- **Commands**:
  - `cargo fmt -- --check` reports the pre-existing full-tree debt as advisory
  - `python scripts/check-changed-rustfmt.py <base-sha>` blocks formatting regressions in Rust files changed by the PR/push
- **Fix**: `cargo fmt` to auto-format
- **Blocks PR**: Changed Rust files only; the whole-tree advisory remains visible

### Clippy Pedantic
- **Purpose**: High-quality code standards
- **Command**: `cargo clippy --all-features --all-targets -- -D warnings -W clippy::pedantic`
- **Blocks PR**: No (advisory until the baseline warning set is cleared)

### Code Coverage
- **Purpose**: Ensure adequate test coverage
- **Tool**: `cargo-llvm-cov`
- **Threshold**: At least 70% total line coverage on Windows (CI and Quality)
- **Commands**: `cargo llvm-cov --all-features --workspace`, then `cargo llvm-cov report --fail-under-lines 70` on the same profiles
- **Prerequisites**: Python 3.12 and Node 24 are installed and verified; the same four serial-only tests are skipped in the parallel coverage run.
- **Installation**: `cargo install cargo-llvm-cov --locked`

## Main CI Pipeline (ci.yml)

### Test Suite
- **Platform**: Windows x64 (MSVC); Linux runners are used only for host-independent work
- **Setup**: `actions/setup-python@v5` with Python 3.12 and `actions/setup-node@v4` with Node 24, followed by a fail-fast version check in every Windows test lane
- **Commands**:
  - `cargo build --locked --verbose`
  - `cargo test --locked --verbose --all-features -- --skip background_command_survives_the_call_and_its_output_file_grows --skip task_stop_kills_a_background_shell_and_the_output_stops_growing --skip run_in_background_spawns_a_registered_task --skip status_text_delegates_to_its_own_cwd_lookup`
  - `cargo build --locked --release --verbose`
  - `node scripts/prepare-package.cjs --verify-only`
- The parallel lane skips the four serial-only tests above; the serial and nextest lanes run them with one thread.

### Node launcher tests
- **Setup**: `actions/setup-node@v4` with Node 24
- **Command**: `node --test tests/package_launcher.test.cjs`
- **Rust counterpart**: `tests/package_launcher_fixture.rs` runs in the Cargo test suite and invokes the same `bin/codeness.cjs` against a built binary.

### Documentation
- **Purpose**: Validate all documentation builds
- **Command**: `cargo doc --locked --all-features --no-deps --document-private-items`
- **Flags**: `RUSTDOCFLAGS=-D rustdoc::broken_intra_doc_links`
- The package has no library doctest target. The normal all-feature test suite includes library doctests automatically if one is added.

### Integration Tests
- **Platform**: Windows
- **Command**: `cargo test --locked --tests --all-features` with `pipefail`, so a cargo failure cannot be hidden by `tee`

### Nextest unit groups
- **Platform**: Windows
- **Install**: `taiki-e/install-action@nextest`
- **Command**: `cargo nextest run --locked --all-features -E 'binary(codeness)'`
- **Config**: `.config/nextest.toml` defines slow-timeouts, `retries = 0`, and one-thread groups for shell-background, plan, worktree, voice, and MCP-loopback tests. The `shell-background` group also contains `commands::tests::status_text_delegates_to_its_own_cwd_lookup`, which reads the process cwd twice. The job uploads `target/nextest/default/junit.xml` as `nextest-results`.
- **Local**: `cargo install cargo-nextest --locked`, then `scripts\nextest.bat unit`. The wrapper clears host-injected provider variables and stale ConPTY scratch first.

### Serial cargo groups
- **Source of truth**: `scripts/serial-groups.txt`
- **Fail-fast check**: `scripts/check-serial-groups.ps1` lists the binary's tests and fails if any filter matches zero tests
- **Run locally**: `scripts\test.bat serial-groups`

### TUI golden frames (local, not a CI gate)
- **Harness**: `tests/fast100_tui_snapshots.py` (real Windows ConPTY, serial)
- **Check**: `scripts\tui_snapshots.bat check`
- **Regenerate**: `scripts\tui_snapshots.bat generate target\release\codeness.exe`
- `check` compares only the visible grid; per-capture headers (binary path, exit code, byte count) are ignored.

## Running Locally

### Quick Pre-PR Check
```bash
# Format code
cargo fmt

# Run all checks
cargo fmt -- --check
cargo clippy --all-features --all-targets -- -D warnings
cargo test --locked --all-features
cargo nextest run --locked --all-features -E 'binary(codeness)'
node --test tests/package_launcher.test.cjs
node scripts/prepare-package.cjs
scripts\test.bat serial-groups
scripts\tui_snapshots.bat check
cargo audit
```

`cargo fmt --check` and clippy are advisory in CI today; run them locally before sending a change, but do not assume a red advisory job blocks the merge.

### Install All CI Tools
```bash
# Security tools
cargo install cargo-audit cargo-deny

# Coverage tool
cargo install cargo-llvm-cov

# Optional: Code metrics
cargo install tokei cargo-bloat
```

### Full Local CI Simulation
```bash
# 1. Format check
cargo fmt -- --check

# 2. Clippy (pedantic; advisory in CI)
cargo clippy --all-features --all-targets -- \
  -D warnings \
  -W clippy::pedantic \
  -W clippy::nursery

# 3. Security audit
cargo audit --deny warnings

# 4. Dependency policy
cargo deny check

# 5. Tests with coverage (on Windows)
cargo llvm-cov --all-features --workspace
cargo llvm-cov report --fail-under-lines 70

# 6. Documentation
cargo doc --all-features --no-deps

# 7. Build release
cargo build --release
```

## Configuration Files

- **deny.toml** - cargo-deny license and security policies
- **.config/nextest.toml** - nextest slow-timeouts and serial test groups
- **.github/workflows/ci.yml** - Main CI pipeline
- **.github/workflows/security.yml** - Security scanning
- **.github/workflows/quality.yml** - Quality gates
- **.github/workflows/benchmarks.yml** - Performance benchmarks
- **.github/workflows/release.yml** - Release automation

## Codecov Setup

To enable coverage reporting:

1. Sign up at [codecov.io](https://codecov.io)
2. Add your repository
3. Set the Actions secret `CODECOV_TOKEN` if the repository requires authenticated uploads.

The workflow uses `codecov/codecov-action@v5` to upload `lcov.info`. Uploads are best-effort; the local 70% line-coverage gate is independent of Codecov.

## Troubleshooting

### "cargo-audit not found" in CI
- The workflow installs it automatically: `cargo install cargo-audit --locked`

### Format check fails
- Run `cargo fmt` locally before committing
- The full-tree `cargo fmt -- --check` remains advisory, but changed Rust files must now be rustfmt-clean and are checked with `rustfmt --check`.

### Clippy warnings appear in CI
- The Clippy jobs use `-D warnings` but run with `continue-on-error: true` while the baseline debt is cleared
- Fix suggestions in the files you touch; a green advisory job is not a merge requirement yet
- Some lints can be allowed with `#[allow(clippy::lint_name)]` if justified

### Coverage below threshold
- Add more tests to increase coverage
- Current threshold: 70%
- Reproduce the line-coverage gate with `cargo llvm-cov report --fail-under-lines 70` after collecting coverage on Windows.

### Chrono unmaintained warning
- Currently allowed (warning only)
- Monitor for maintained alternatives or forks
- See `deny.toml` advisories.ignore to suppress specific warnings

## Contributing

See [CONTRIBUTING.md](../CONTRIBUTING.md) for the full contribution workflow and PR checklist.
