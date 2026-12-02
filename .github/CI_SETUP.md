# CI/CD Setup Guide

This document provides a quick reference for the CI/CD pipeline configuration.

## Overview

The project uses GitHub Actions with three main workflows:
- **ci.yml** - Main test suite and Windows builds
- **security.yml** - Security scanning and vulnerability detection
- **quality.yml** - Code quality gates and metrics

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

## Quality Gates (quality.yml)

### Code Formatting (rustfmt)
- **Purpose**: Enforce consistent code style
- **Command**: `cargo fmt -- --check`
- **Fix**: `cargo fmt` to auto-format
- **Blocks PR**: Yes

### Clippy Pedantic
- **Purpose**: High-quality code standards
- **Command**: `cargo clippy --all-features --all-targets -- -D warnings -W clippy::pedantic`
- **Blocks PR**: Yes

### Code Coverage
- **Purpose**: Ensure adequate test coverage
- **Tool**: `cargo-llvm-cov`
- **Threshold**: At least 70% total line coverage on Windows (CI and Quality)
- **Commands**: `cargo llvm-cov --all-features --workspace`, then `cargo llvm-cov report --fail-under-lines 70` on the same profiles
- **Installation**: `cargo install cargo-llvm-cov --locked`

## Main CI Pipeline (ci.yml)

### Test Suite
- **Platform**: Windows x64 (MSVC); Linux runners are used only for host-independent work
- **Commands**:
  - `cargo build --verbose`
  - `cargo test --verbose --all-features`
  - `cargo build --release --verbose`

### Documentation
- **Purpose**: Validate all documentation builds
- **Command**: `cargo doc --all-features --no-deps --document-private-items`
- **Flags**: `RUSTDOCFLAGS=-D warnings`
- The package has no library doctest target. The normal all-feature test suite includes library doctests automatically if one is added.

### Integration Tests
- **Platform**: Windows
- **Command**: `cargo test --test '*' --all-features`

### Nextest unit groups
- **Platform**: Windows
- **Install**: `taiki-e/install-action@nextest`
- **Command**: `cargo nextest run --locked --all-features -E 'binary(claudex)'`
- **Config**: `.config/nextest.toml` defines slow-timeouts, `retries = 0`, and one-thread groups for shell-background, plan, worktree, voice, and MCP-loopback tests. The `shell-background` group also contains `commands::tests::status_text_delegates_to_its_own_cwd_lookup`, which reads the process cwd twice. The job uploads `target/nextest/default/junit.xml` as `nextest-results`.
- **Local**: `cargo install cargo-nextest --locked`, then `scripts\nextest.bat unit`. The wrapper clears host-injected provider variables and stale ConPTY scratch first.

### TUI golden frames (local, not a CI gate)
- **Harness**: `tests/fast100_tui_snapshots.py` (real Windows ConPTY, serial)
- **Check**: `scripts\tui_snapshots.bat check`
- **Regenerate**: `scripts\tui_snapshots.bat generate target\release\claudex.exe`
- `check` compares only the visible grid; per-capture headers (binary path, exit code, byte count) are ignored.

## Running Locally

### Quick Pre-PR Check
```bash
# Format code
cargo fmt

# Run all checks
cargo fmt -- --check
cargo clippy --all-features --all-targets -- -D warnings
cargo test --all-features
cargo nextest run --locked --all-features -E 'binary(claudex)'
scripts\tui_snapshots.bat check
cargo audit
```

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

# 2. Clippy (pedantic)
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
- CI runs `cargo fmt -- --check` which only validates

### Clippy warnings fail CI
- CI uses `-D warnings` to treat warnings as errors
- Fix all clippy suggestions before pushing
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
