# Claudex Rust v0.2.0 Release Notes

**Release Date**: 2026-11-28
**Focus**: Modularization, Performance Infrastructure, Documentation

---

## 2026-12 continuous hardening iteration (unreleased follow-up)

This addendum records changes and clarifications made after the v0.2.0
snapshot. It does not rewrite the release itself.

- TUI: busy turns keep a live draft and prompt queue, cancellation stops only
  the in-flight request, and the effort chip distinguishes the sent request
  from a pending `/effort` change.
- Models and effort: capability tiers, opaque deployment IDs, environment
  precedence, capability-checked thinking budgets, and final-wire effort
  reporting are documented against the current implementation.
- Safety: agent worktree cleanup fails closed; transport, background-job,
  cron, MCP, plugin, and skill limits are explicit; credential files use
  DPAPI plus a hardened DACL, and OAuth refresh now has both an in-process
  single-flight and an `oauth.refresh.lock` cross-process lock.

- The TUI busy turn is now usable while a request is running on Windows:
  drafts stay editable, `Enter` queues the next prompt, and `Esc`/`Ctrl+C`
  cancel only the live request. The status row shows the last sent effort and
  any pending `/effort` change separately.
- MCP runtime discovery and execution cover stdio, HTTP, SSE, and WebSocket,
  including IDE SSE/WS and claude.ai proxy entries. The Rust-only explicit
  config helpers remain stdio-oriented.
- Clean agent worktrees are removed on early returns, panics, launch failures,
  and background settlement; dirty or ahead worktrees are kept and reported.
- `oauth.json` and `github_token.json` use a current-user DPAPI envelope and a
  hardened Windows file DACL. The MCP OAuth/IDP store remains a separate
  plaintext JSON file and is not covered by that writer.
- Plugin bundles, skills, MCP servers, and background jobs are documented
  against their current size, timeout, trust, path, and retention limits.
- The build and test flow documents `bin/claudex.cjs`, the Node launcher
  suite, the `python`-on-PATH fixture requirement, and target-directory
  handling through `CLAUDEX_BINARY`.
- Documentation paths and commands now match the current tree (`rust/tty/`,
  `rust/tools/`, `rust/mcp/`); the historical `tty_modules/` and
  `bun run legacy:dev` claims are removed.

---

## 🎯 Major Improvements

### Code Quality & Maintainability
- **Unwrap Elimination**: Converted ~100 `.unwrap()` calls to proper `Result<T, E>` error handling
- **TUI Modularization**: `rust/tty.rs` is the UI root and state/event loop;
  focused surfaces live under `rust/tty/` (renderer/UI, dialogs, keybindings,
  markdown, stats, themes, and input helpers)
- **MCP Refactoring**: Modularized MCP implementation for better testability

### Documentation
- **Architecture and contribution docs**: `ARCHITECTURE.md`, `CONTRIBUTING.md`,
  and `README.md` describe the current module map, flows, tests, and boundaries
- **Rustdoc Generation**: `cargo doc --all-features --no-deps` builds from the
  binary crate; CI gates broken intra-doc links
- **Performance Guide**: BENCHMARKS.md with profiling and optimization guidance

### Performance Infrastructure
- **Criterion.rs Benchmarks**: Benchmark targets cover:
  - API calls (JSON serialization/deserialization, schema validation)
  - Command parsing and execution
  - MCP tool protocol operations
  - Session metadata and history operations
  - Compilation, concurrency, and performance-monitoring overhead
- **CI Integration**: Benchmark jobs run and upload results; automatic
  threshold enforcement is still a TODO in the workflow
- **Baseline Recording**: Performance baselines for future optimization tracking

### Authentication
- **GitHub OAuth**: Complete OAuth2 device flow implementation for secure authentication
- **JSON Export API**: Session and conversation export with structured JSON format

---

## 📊 Performance Baselines

### Compilation Times
- **Debug Build**: 4m 34s (274 seconds)
- **Release Build**: 1m 20s (80 seconds)
- **Documentation**: 2m 51s (171 seconds)

### Binary Size
- **Debug**: measured size from the v0.2.0 snapshot; path is Cargo's
  `target_directory` plus `debug\claudex.exe`
- **Release**: measured size from the v0.2.0 snapshot; path is Cargo's
  `target_directory` plus `release\claudex.exe` (or the target-triple
  subdirectory)

### Runtime Benchmarks (averages)
- **JSON Serialization**: 2.58 µs (large requests)
- **JSON Deserialization**: 5.00 µs (medium responses)
- **Schema Validation**: 1.27 µs (simple), 4.57 µs (complex)
- **MCP Tool Response**: 332 ns (small), 14.9 µs (large)
- **MCP Validation**: 17-23 ns
- **Command Response Formatting**: 413-450 ns
- **Message History**: 3.9 µs (20 msgs), 86.5 µs (100 msgs)
- **Session ID Operations**: 1.3-674 ns

---

## 🔧 Technical Details

### Code Metrics
- **Files Changed**: 50+
- **Lines Modified**: ~15,000+
- **Tests**: The current tree carries unit, integration, nextest, PTY, and
  launcher suites; see README/CONTRIBUTING for prerequisites

### Dependencies
- Criterion.rs 0.5 for benchmarking
- OAuth2 libraries for GitHub authentication
- Modular structure with clear separation of concerns

---

## 🐛 Bug Fixes

### Compilation Issues Resolved
- Fixed `OsString::from_wide` import in pty.rs
- Added missing `ERROR_MESSAGE_USER_ABORT` import in compact.rs tests
- Resolved FFI signature warnings

---

## 📝 Notes

### Breaking Changes
None. This release is fully backward compatible with v0.1.0.

### Known Issues
- The TUI second pass is incomplete (account catalogs and some interactive
  pickers).
- The MCP OAuth/IDP store remains a plaintext JSON file outside the
  DPAPI/DACL credential writer.
- Benchmark regression thresholds are documented but not enforced by CI yet.

### Migration Guide
No migration required. Existing configurations and data remain compatible.

---

## 🚀 Next Steps (Future Releases)

### v0.3.0 Planned Features
- Performance optimizations based on baseline data
- Remaining warning cleanup
- Enhanced error messages
- Additional OAuth providers

### Performance Targets
- < 4 minutes debug build time
- < 1 minute release build time
- < 5 µs JSON operations
- < 20 MB release binary

---

## 🙏 Acknowledgments

This release represents collaborative work across multiple parallel development sessions:
- OAuth implementation (github-oauth session)
- Unwrap refactoring (refactor-unwrap session)
- TUI modularization (modularize-tty session)
- Documentation (documentation session)
- Performance infrastructure (benchmarks session)
- MCP modularization (modularize-mcp session)

---

## 📦 Installation

```bash
# From source
git clone https://github.com/amgsense626-dev/claudex-rust
cd claudex
cargo build --locked --release --bin claudex

# Binary is at target\release\claudex.exe (Windows)
# unless CARGO_TARGET_DIR or --target-dir selects another root
```

`bin/claudex.cjs` is the tracked Node launcher. It defaults to
`target\release\claudex.exe`; set `CLAUDEX_BINARY` (or
`CLAUDEX_NATIVE_BINARY`) when Cargo uses a custom target directory or target
triple.

---

## 📚 Documentation

- **API Docs**: `cargo doc --all-features --no-deps`; output is under Cargo's
  `target_directory\doc\claudex\`
- **Architecture**: ARCHITECTURE.md
- **Performance**: BENCHMARKS.md
- **Contributing**: CONTRIBUTING.md

---

**Full Changelog**: v0.1.0...v0.2.0
