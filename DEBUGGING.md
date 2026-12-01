# Debugging Guide

Comprehensive guide to debugging Claudex during development.

## Quick Reference

```bash
# Debug logging
RUST_LOG=debug cargo run -- <args>

# Full backtrace on panic
RUST_BACKTRACE=full cargo run -- <args>

# Trace specific module
RUST_LOG=claudex::api=trace cargo run -- <args>

# Check without running
cargo check

# Watch for changes
cargo watch -x check -x test
```

## Environment Variables

### Logging Control

```bash
# Log levels: trace, debug, info, warn, error
RUST_LOG=debug                    # All modules at debug level
RUST_LOG=claudex=trace            # Claudex at trace, others default
RUST_LOG=claudex::api=trace       # Just API module at trace
RUST_LOG=warn,claudex::mcp=debug  # Warn by default, MCP at debug
```

### Backtrace Control

```bash
RUST_BACKTRACE=1       # Short backtrace on panic
RUST_BACKTRACE=full    # Full backtrace with line numbers
RUST_BACKTRACE=0       # Disable backtrace
```

### Debug Features

```bash
# Dump request/response bodies
CLAUDEX_DEBUG_API=1

# Show permission checks
CLAUDEX_DEBUG_PERMS=1

# Trace session state changes
CLAUDEX_DEBUG_SESSION=1

# Log MCP server communication
CLAUDEX_DEBUG_MCP=1
```

## Debugging Techniques

### 1. Printf Debugging

The classic approach - add `dbg!()` or `eprintln!()`:

```rust
// Print variable with file:line context
dbg!(config);

// Custom message to stderr
eprintln!("DEBUG: api_key length = {}", api_key.len());

// Pretty-print complex structures
eprintln!("{:#?}", session_state);
```

**Tip**: Use `eprintln!()` instead of `println!()` to avoid mixing with stdout output.

### 2. Conditional Compilation

Add debug-only code that disappears in release builds:

```rust
#[cfg(debug_assertions)]
{
    eprintln!("DEBUG MODE: Processing {} messages", messages.len());
}

// Or as a constant
const DEBUG: bool = cfg!(debug_assertions);
if DEBUG {
    eprintln!("Debug info here");
}
```

### 3. Logging Framework

Use `tracing` macros for structured logging:

```rust
use tracing::{debug, info, warn, error, trace};

trace!("Entering function with param: {}", param);
debug!("Processing item: {:?}", item);
info!("Task completed: {} items processed", count);
warn!("Unusual condition detected: {}", reason);
error!("Operation failed: {}", error);
```

**Control with `RUST_LOG`**:
```bash
RUST_LOG=trace cargo run --    # Everything
RUST_LOG=debug cargo run --    # Debug and above
RUST_LOG=info cargo run --     # Info and above (default)
```

### 4. Test-Driven Debugging

Write a failing test to reproduce the bug:

```rust
#[test]
fn test_bug_reproduction() {
    let input = "problematic input";
    let result = buggy_function(input);
    assert_eq!(result, expected);  // Fails, showing actual output
}
```

Run with:
```bash
cargo test test_bug_reproduction -- --nocapture
```

### 5. Binary Search for Regressions

Find which commit introduced a bug:

```bash
git bisect start
git bisect bad HEAD               # Current commit is bad
git bisect good v0.1.0            # Last known good version

# Git will checkout commits - test each one
cargo test
git bisect good   # or git bisect bad

# When done
git bisect reset
```

## Debugging Specific Issues

### API Requests

**Problem**: API calls failing or returning unexpected results

```bash
# Enable API debug logging
RUST_LOG=claudex::api=debug cargo run -- -p "test"

# Dump full request/response
CLAUDEX_DEBUG_API=1 cargo run -- -p "test"

# Use httpie/curl to replicate the request
curl -X POST https://api.anthropic.com/v1/messages \
  -H "x-api-key: $ANTHROPIC_API_KEY" \
  -H "anthropic-version: 2023-06-01" \
  -H "content-type: application/json" \
  -d '{
    "model": "claude-sonnet-4-20250514",
    "max_tokens": 1024,
    "messages": [{"role": "user", "content": "test"}]
  }'
```

**Check**:
- API key set correctly: `echo $ANTHROPIC_API_KEY`
- Network connectivity: `curl -I https://api.anthropic.com`
- Request format matches API docs

### Session Corruption

**Problem**: Session file won't load or has corrupted data

```bash
# Check session file structure
cat ~/.claudex/sessions/<session-id>.json | jq .

# Validate JSON syntax
jq empty ~/.claudex/sessions/<session-id>.json

# Check for incomplete writes (file should end with } or ])
tail -c 100 ~/.claudex/sessions/<session-id>.json

# Export to readable format
claudex session export <session-id> > session.md
```

**Fix**:
1. Find last good backup: `ls -lt ~/.claudex/sessions/`
2. Restore from backup or export
3. If no backup, manually fix JSON syntax

### MCP Server Issues

**Problem**: MCP server not connecting or tools not available

```bash
# List configured servers
claudex mcp list ~/.claudex/mcp.json

# Test server manually
stdio-server-command arg1 arg2    # Should print JSON-RPC

# Debug MCP communication
RUST_LOG=claudex::mcp=trace cargo run -- <args>
CLAUDEX_DEBUG_MCP=1 cargo run -- <args>
```

**Check**:
- Server binary exists and is executable
- Server outputs valid JSON-RPC on stdout
- Server doesn't write to stdout except JSON-RPC
- `mcp.json` syntax is valid

### Permission Denials

**Problem**: Operations blocked by permission system

```bash
# Show permission checks
CLAUDEX_DEBUG_PERMS=1 cargo run -- <args>

# Check active permission mode
claudex doctor --details

# Temporarily bypass (for debugging only)
cargo run -- --permission-mode bypass <args>
```

**Check**:
- Operation requires permission not granted
- Permission mode is correct for use case
- No typos in permission names

### TUI Rendering Issues

**Problem**: Terminal UI glitches, incorrect layout, missing text

```bash
# Check terminal size
echo $COLUMNS $LINES

# Force specific size
stty cols 80 rows 24

# Debug TUI rendering
RUST_LOG=claudex::tty=debug cargo run --

# Try without chrome (simpler layout)
cargo run -- --no-chrome
```

**Check**:
- Terminal supports ANSI escape codes
- Terminal is wide enough (minimum 40 cols)
- No conflicting TERM environment variable

### Memory Leaks

**Problem**: Memory usage grows over time

```bash
# Profile memory with valgrind (if available on Windows via WSL)
valgrind --leak-check=full ./target/debug/claudex

# Or use Windows Performance Analyzer
# Build with symbols
cargo build --profile release-with-debug

# Monitor with Task Manager while running
claudex --long-running-command
```

**Check**:
- Large strings not being dropped (session history)
- MCP servers accumulating buffers
- Circular references (should use `Weak<T>`)

### Compilation Errors

**Problem**: Code doesn't compile

```bash
# Full error details
cargo build 2>&1 | less

# Check for missing dependencies
cargo tree

# Update dependencies
cargo update

# Clean and rebuild
cargo clean && cargo build

# Check specific feature combinations
cargo check --no-default-features
cargo check --all-features
```

## IDE Debugging

### VS Code

**Setup** (requires `.vscode/launch.json` - see below):

1. Install `rust-analyzer` extension
2. Set breakpoints by clicking line gutter
3. Press F5 or Run → Start Debugging
4. Use Debug Console for REPL

**Features**:
- Step through code (F10 = step over, F11 = step into)
- Inspect variables in Variables pane
- Watch expressions in Watch pane
- Conditional breakpoints (right-click breakpoint)

### RustRover / IntelliJ IDEA

1. Install Rust plugin
2. Right-click `main.rs` → Debug 'Run claudex'
3. Set breakpoints in editor gutter
4. Use debugger controls to step through

### Command Line Debugger (GDB/LLDB)

```bash
# Build with debug symbols
cargo build

# Run in debugger
rust-gdb ./target/debug/claudex
# or
rust-lldb ./target/debug/claudex

# Common commands
(gdb) break main                 # Set breakpoint
(gdb) run --help                # Run with args
(gdb) next                      # Step over
(gdb) step                      # Step into
(gdb) print variable            # Inspect variable
(gdb) backtrace                 # Show call stack
(gdb) continue                  # Resume execution
(gdb) quit                      # Exit
```

## Performance Profiling

### Cargo Flamegraph

```bash
# Install
cargo install flamegraph

# Profile (requires perf on Linux, DTrace on macOS)
# Windows: Use Visual Studio profiler instead
cargo flamegraph -- <args>

# Opens flamegraph.svg in browser
```

### Benchmarking

```bash
# Run benchmarks
cargo bench

# Profile specific benchmark
cargo bench --bench api_benchmark -- --profile-time=10
```

### Time Individual Operations

```rust
use std::time::Instant;

let start = Instant::now();
expensive_operation();
eprintln!("Operation took: {:?}", start.elapsed());
```

## Common Pitfalls

### 1. Unwrap in Production Code

**Problem**: `unwrap()` causes panic on `None`/`Err`

**Solution**: Use proper error handling
```rust
// Bad
let value = option.unwrap();

// Good
let value = option.context("Missing required value")?;
```

### 2. Mutex Deadlocks

**Problem**: Two threads waiting for each other's locks

**Debug**:
```bash
# Attach debugger and check thread states
rust-gdb --pid <process-id>
(gdb) info threads
(gdb) thread apply all backtrace
```

**Solution**: Always acquire locks in consistent order

### 3. Blocking Async Runtime

**Problem**: `.await` in non-async context or blocking sync code in async

**Solution**: Use `tokio::task::spawn_blocking` for sync code in async context
```rust
let result = tokio::task::spawn_blocking(move || {
    // CPU-intensive or blocking I/O
}).await?;
```

### 4. Missing Error Context

**Problem**: Generic errors with no context about what failed

**Solution**: Use `anyhow::Context`
```rust
use anyhow::Context;

fs::read_to_string(path)
    .context(format!("Failed to read config from {}", path))?
```

## Useful Cargo Commands

```bash
# Explain compiler error
cargo explain E0308

# Show dependency tree
cargo tree

# Find duplicate dependencies
cargo tree --duplicates

# Check for outdated deps
cargo outdated

# Audit dependencies for security issues
cargo audit

# Generate documentation and open in browser
cargo doc --open

# Expand macros
cargo expand

# Check unused dependencies
cargo udeps

# Profile compile time
cargo build --timings
```

## Debug Build vs Release Build

| Feature | Debug (`cargo build`) | Release (`cargo build --release`) |
|---------|----------------------|-----------------------------------|
| Optimization | None (fast compile) | Full (slow compile, fast runtime) |
| Debug symbols | Yes | No (unless `release-with-debug`) |
| Assertions | Enabled | Disabled |
| Overflow checks | Enabled | Disabled |
| Size | Larger | Smaller |
| Use for | Development, debugging | Production, benchmarking |

## Getting Help

**Still stuck?**

1. Search existing issues: https://github.com/claudex/claudex/issues
2. Run diagnostics: `claudex doctor --details`
3. Check logs: `~/.claudex/logs/`
4. Enable all debug logging: `RUST_LOG=trace RUST_BACKTRACE=full cargo run -- <args>`
5. Create minimal reproduction case
6. Open an issue with:
   - Rust version (`rustc --version`)
   - Windows version
   - Full command run
   - Error output
   - `claudex doctor` output

## Additional Resources

- [Rust Debugging Guide](https://rust-lang.github.io/rustc-guide/debugging-support.html)
- [Tracing Documentation](https://docs.rs/tracing/)
- [Cargo Book](https://doc.rust-lang.org/cargo/)
- [CONTRIBUTING.md](CONTRIBUTING.md) - Development workflow
- [ARCHITECTURE.md](ARCHITECTURE.md) - System design for understanding code flow
