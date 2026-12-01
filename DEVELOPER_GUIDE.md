# Developer Guide

Complete guide to developing Claudex - from first setup to advanced debugging.

## 🚀 Quick Start

**New to the project?** Start here:

1. **[QUICKSTART.md](QUICKSTART.md)** - Get running in 5 minutes
2. **[CONTRIBUTING.md](CONTRIBUTING.md)** - Full development workflow
3. **[ARCHITECTURE.md](ARCHITECTURE.md)** - Understand the codebase

**Having issues?**
- **[FAQ.md](FAQ.md)** - Common questions
- **[TROUBLESHOOTING.md](TROUBLESHOOTING.md)** - Step-by-step solutions
- **[DEBUGGING.md](DEBUGGING.md)** - Debugging techniques

## 📚 Documentation Index

| Document | Purpose |
|----------|---------|
| [README.md](README.md) | Project overview and features |
| [QUICKSTART.md](QUICKSTART.md) | 5-minute setup guide |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Development workflow and standards |
| [ARCHITECTURE.md](ARCHITECTURE.md) | System design and structure |
| [DEBUGGING.md](DEBUGGING.md) | Debugging tools and techniques |
| [FAQ.md](FAQ.md) | Frequently asked questions |
| [TROUBLESHOOTING.md](TROUBLESHOOTING.md) | Common issues and solutions |
| [CHANGELOG.md](CHANGELOG.md) | Version history |

## 🛠️ Development Environment

### Prerequisites

- **Windows** (required - Windows-only build)
- **Rust 1.98+** via [rustup](https://rustup.rs/)
- **Visual Studio C++ Build Tools** (for linking)
- **API Key** from [Anthropic Console](https://console.anthropic.com/)

### First-Time Setup

```bash
# Clone repository
git clone https://github.com/claudex/claudex.git
cd "claudex/claudex rust"

# Run automated setup
scripts\setup.bat

# Or manual setup:
rustup update stable
cargo build
```

### Recommended Tools

```bash
# Install development tools
cargo install cargo-watch    # Auto-rebuild on changes
cargo install cargo-outdated # Check dependency versions
cargo install cargo-audit    # Security scanning
```

### VS Code Setup

1. Open `claudex rust` folder in VS Code
2. Install recommended extensions (prompt appears automatically)
3. Extensions installed:
   - `rust-analyzer` - Language support
   - `crates` - Dependency version hints
   - `even-better-toml` - TOML editing
   - `vscode-lldb` - Debugger

## 🔧 Development Workflows

### Quick Commands

```bash
# Using dev helper script
scripts\dev.bat build          # Build debug
scripts\dev.bat run -- --help  # Run with args
scripts\dev.bat test           # Run tests
scripts\dev.bat check          # Quick compile check
scripts\dev.bat fmt            # Format code
scripts\dev.bat clippy         # Run linter
scripts\dev.bat doc            # Generate docs

# Direct cargo commands
cargo build                    # Debug build (fast)
cargo build --release          # Release build (slow, optimized)
cargo run -- <args>            # Build and run
cargo test                     # Run all tests
cargo check                    # Check without building
```

### VS Code Tasks

Press `Ctrl+Shift+B` to see build tasks:
- **cargo: build** - Debug build
- **cargo: test** - Run tests
- **cargo: clippy** - Run linter
- **Pre-commit checks** - Full validation

Or press `Ctrl+Shift+P` → "Tasks: Run Task"

### Debugging in VS Code

1. Open source file
2. Click gutter to set breakpoint (red dot)
3. Press `F5` or select debug configuration
4. Available configurations:
   - **Debug: claudex** - Basic debug
   - **Debug: Interactive mode** - Debug REPL
   - **Debug: Tests** - Debug test suite
   - **Debug: MCP enabled** - Debug with MCP servers

Variables, call stack, and watches appear in left sidebar.

**Keyboard shortcuts**:
- `F5` - Start debugging
- `F9` - Toggle breakpoint
- `F10` - Step over
- `F11` - Step into
- `Shift+F11` - Step out
- `F5` - Continue

### Watch Mode

Auto-rebuild on file changes:

```bash
scripts\watch.bat
# Or: cargo watch -x check -x test
```

Runs `cargo check` and `cargo test` on every save. Press Ctrl+C to stop.

## 🧪 Testing

### Running Tests

```bash
# All tests
scripts\test.bat all

# Unit tests only
scripts\test.bat unit

# Integration tests only
scripts\test.bat integration

# Specific test with output
scripts\test.bat specific test_config_resolution

# Verbose output
scripts\test.bat verbose

# Direct cargo
cargo test -- --nocapture
```

### Writing Tests

**Unit tests** (in source file):
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_feature() {
        let result = function_under_test();
        assert_eq!(result, expected);
    }
}
```

**Integration tests** (`tests/` directory):
```rust
// tests/integration_test.rs
#[test]
fn test_end_to_end() {
    // Full workflow test
}
```

See [CONTRIBUTING.md](CONTRIBUTING.md#testing) for coverage goals and best practices.

## 🐛 Debugging

### Environment Variables

```bash
# Enable debug logging
set RUST_LOG=debug
set RUST_BACKTRACE=1

# Module-specific logging
set RUST_LOG=claudex::api=trace

# Debug features
set CLAUDEX_DEBUG_API=1
set CLAUDEX_DEBUG_MCP=1
set CLAUDEX_DEBUG_PERMS=1
```

### Quick Debugging

```bash
# Full debug output
set RUST_LOG=trace
set RUST_BACKTRACE=full
cargo run -- <args> 2> debug.log

# Check diagnostics
cargo run -- doctor --details
```

### Common Issues

| Issue | Quick Fix |
|-------|-----------|
| No API key | `set ANTHROPIC_API_KEY=sk-ant-...` |
| Build errors | `cargo clean && cargo build` |
| Test failures | `cargo test -- --nocapture` |
| Slow build | Use `cargo build` not `--release` |
| Rust outdated | `rustup update stable` |

See [DEBUGGING.md](DEBUGGING.md) for comprehensive debugging guide.

## 📝 Code Style

### Formatting

```bash
# Auto-format all code
cargo fmt

# Check formatting (CI)
cargo fmt -- --check
```

**Automatic in VS Code**: Format on save is enabled.

### Linting

```bash
# Run clippy
cargo clippy --all-targets --all-features

# Stricter (treat warnings as errors)
cargo clippy -- -D warnings
```

### Documentation

All public items require doc comments:

```rust
/// Brief description of function.
///
/// More detailed explanation if needed.
///
/// # Examples
///
/// ```
/// let result = my_function(arg);
/// assert_eq!(result, expected);
/// ```
///
/// # Errors
///
/// Returns error if...
pub fn my_function(arg: Type) -> Result<Output> {
    // ...
}
```

Generate docs: `cargo doc --open`

## 🔄 Git Workflow

### Branch Naming

```
feature/add-feature-name
fix/fix-bug-description
refactor/refactor-description
docs/documentation-change
```

### Commit Messages

Follow [Conventional Commits](https://www.conventionalcommits.org/):

```
feat(scope): add new feature
fix(scope): fix bug description
refactor(scope): refactor description
docs: update documentation
test: add test coverage
```

### Before Committing

```bash
# Run pre-commit checks
cargo fmt --check
cargo clippy -- -D warnings
cargo test

# Or use VS Code task: "Pre-commit checks"
```

### Pull Request Checklist

- [ ] Code builds without warnings
- [ ] All tests pass
- [ ] Code is formatted (`cargo fmt`)
- [ ] No clippy warnings
- [ ] Public APIs documented
- [ ] Tests added for new features
- [ ] CHANGELOG.md updated

See [CONTRIBUTING.md](CONTRIBUTING.md#contribution-workflow) for full PR process.

## 🏗️ Build Profiles

### Debug Build (Development)

```bash
cargo build
# Fast compile, slow runtime, includes debug symbols
```

**Use for**: Daily development, debugging

### Release Build (Production)

```bash
cargo build --release
scripts\release.bat
# Slow compile, fast runtime, optimized
```

**Use for**: Testing final performance, distribution

### Profile Comparison

| Aspect | Debug | Release |
|--------|-------|---------|
| Compile time | ~1-2 min | ~5-10 min |
| Binary size | ~200 MB | ~20 MB |
| Runtime speed | Slow | Fast |
| Panics | Detailed | Concise |
| Assertions | Enabled | Disabled |

## 📦 Dependencies

### Viewing Dependencies

```bash
# Dependency tree
cargo tree

# Check for updates
cargo outdated

# Security audit
cargo audit
```

### Adding Dependencies

Edit `Cargo.toml`:
```toml
[dependencies]
new-crate = "1.0"
```

Prefer:
- Exact versions for critical deps: `"=1.0.0"`
- Caret for semver-compatible: `"^1.0"` or `"1.0"`
- Well-maintained crates with recent activity

## 🔌 MCP Development

### Testing MCP Servers

```bash
# Configure server
# Edit ~/.claudex/mcp.json

# List servers
cargo run -- mcp list %USERPROFILE%\.claudex\mcp.json

# Debug MCP
set RUST_LOG=claudex::mcp=trace
set CLAUDEX_DEBUG_MCP=1
cargo run -- --mcp %USERPROFILE%\.claudex\mcp.json
```

### Writing MCP Servers

See [MCP Documentation](https://modelcontextprotocol.io/) for creating servers.

Test server manually:
```bash
your-mcp-server.exe args
# Should output JSON-RPC messages
```

## 🚢 Release Process

### Version Bump

1. Update version in `Cargo.toml`
2. Update `CHANGELOG.md` (move Unreleased → version)
3. Commit: `git commit -am "chore: release v0.X.0"`
4. Tag: `git tag -a v0.X.0 -m "Release v0.X.0"`
5. Push: `git push origin main --tags`

### Building Release

```bash
scripts\release.bat
# Binary at: target\release\claudex.exe
```

### Publishing

```bash
# Dry run
cargo publish --dry-run

# Publish to crates.io
cargo publish
```

## 📊 Performance

### Profiling

```bash
# Build with debug symbols
cargo build --release --profile release-with-debug

# Profile with Windows tools:
# - Visual Studio Profiler
# - Windows Performance Analyzer
```

### Benchmarking

```bash
# Run benchmarks (if defined)
cargo bench

# Profile specific benchmark
cargo bench --bench api_benchmark
```

## 🔒 Security

### Best Practices

1. **Never commit API keys** - Use environment variables
2. **Validate all inputs** - Especially file paths
3. **Use `anyhow::Result`** - No `unwrap()` in production
4. **Check permissions** - Gate file/process operations
5. **Audit dependencies** - Run `cargo audit` regularly

### Security Review

Before merging security-sensitive code:
1. Run `cargo clippy -- -D warnings`
2. Check for `unwrap()`, `expect()`, `panic!()`
3. Validate path traversal protection
4. Test permission system integration

## 📈 Optimization Tips

### Compile Time

```bash
# Use cargo check instead of build
cargo check  # 10x faster

# Parallel compilation (Cargo.toml)
[build]
jobs = 4

# Incremental compilation (enabled by default)
```

### Runtime Performance

- Use `--release` for benchmarks
- Profile before optimizing
- Avoid clones in hot paths
- Use `&str` over `String` where possible
- Lazy initialization for large data

## 🤝 Getting Help

### Resources

- **Documentation**: This guide and linked docs
- **Diagnostics**: `cargo run -- doctor --details`
- **GitHub Issues**: Bug reports and features
- **GitHub Discussions**: Questions and ideas

### Before Asking

1. Check [FAQ.md](FAQ.md)
2. Search existing issues
3. Run `claudex doctor --details`
4. Enable debug logging: `RUST_LOG=debug`

### Creating Issues

**Bug reports** should include:
- Rust version: `rustc --version`
- Windows version
- Full command and error
- `claudex doctor` output
- Steps to reproduce

**Feature requests** should include:
- Use case description
- Proposed API/UX
- Alternative approaches considered

## 📖 Additional Reading

### Rust Learning

- [The Rust Book](https://doc.rust-lang.org/book/)
- [Rust By Example](https://doc.rust-lang.org/rust-by-example/)
- [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/)

### Project Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md) - System design
- [CONTRIBUTING.md](CONTRIBUTING.md) - Detailed workflow
- [CHANGELOG.md](CHANGELOG.md) - Version history

### External Resources

- [Anthropic API Docs](https://docs.anthropic.com/)
- [MCP Documentation](https://modelcontextprotocol.io/)
- [Cargo Book](https://doc.rust-lang.org/cargo/)

---

**Welcome to Claudex development!** 🦀

For questions, open a [GitHub Discussion](https://github.com/claudex/claudex/discussions).
For bugs, open a [GitHub Issue](https://github.com/claudex/claudex/issues).
