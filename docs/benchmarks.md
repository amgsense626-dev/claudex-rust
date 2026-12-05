# Performance Benchmarking System

Comprehensive performance benchmarking and monitoring for CodeNess.

## Overview

This system tracks:
- **Compilation time**: clean builds, incremental builds, module changes
- **Runtime performance**: API calls, command processing, MCP tools, session operations
- **Memory usage**: startup, peak, long-running stability
- **Binary size**: release binary footprint

## Directory Structure

```
benches/
├── api_calls.rs       # API request/response serialization
├── commands.rs        # Command parsing and execution
├── compilation.rs     # Compilation time tracking
├── concurrency.rs     # Concurrency and synchronization paths
├── mcp_tools.rs       # MCP tool call performance
├── perf_monitoring.rs # Performance-monitoring overhead
└── session_ops.rs     # Session management operations

baseline_data/
├── compilation.txt    # Compilation benchmarks baseline
├── runtime.txt        # Runtime benchmarks baseline
├── memory.txt         # Memory usage baseline
└── README.md

scripts/
├── run-benchmarks.sh      # Run complete benchmark suite
├── record-baseline.sh     # Record baseline data
├── profile-memory.sh      # Memory profiling
└── README.md

results/                   # Benchmark results (gitignored)
└── *.json                 # hyperfine JSON output

.github/workflows/
└── benchmarks.yml         # CI benchmark automation
```

## Running Benchmarks

The `.sh` helpers and POSIX shell snippets below require Git Bash or WSL. The
Cargo and `hyperfine` commands themselves also run from PowerShell.

### Quick Start

```bash
# Run all Criterion benchmarks
cargo bench

# Run specific benchmark
cargo bench --bench api_calls

# View HTML reports
start target/criterion/report/index.html
```

### Complete Suite

```bash
# Run everything and record baselines
./scripts/run-benchmarks.sh
./scripts/record-baseline.sh
```

### Memory Profiling

```bash
./scripts/profile-memory.sh
```

## Benchmark Categories

### 1. Compilation Time

Measured with **hyperfine** and **cargo-timings**:

```bash
# Clean build
hyperfine --warmup 1 --runs 5 'cargo clean && cargo build --release'

# Incremental build
hyperfine --warmup 1 --runs 10 'cargo build --release'

# Module change
hyperfine --prepare 'touch rust/main.rs' --runs 10 'cargo build --release'

# Detailed analysis
cargo build --release --timings
# Opens cargo-timing.html
```

Binary size analysis:

```bash
cargo install cargo-bloat
cargo bloat --release --crates
cargo bloat --release -n 50
```

### 2. Runtime Performance

Measured with **Criterion.rs**:

- API request/response serialization
- Command parsing and validation
- MCP tool call processing
- Session metadata operations
- Message history serialization

Results include:
- Mean execution time
- Standard deviation
- Confidence intervals
- Regression detection

### 3. Command Response Time

Measured with **hyperfine**:

```bash
hyperfine --warmup 3 --runs 50 'codeness --help'
hyperfine --warmup 3 --runs 50 'codeness --version'
hyperfine --warmup 3 --runs 50 'codeness session list'
```

### 4. Memory Usage

Track memory consumption:

```bash
# Monitor over time
./scripts/profile-memory.sh

# Check binary size
ls -lh target/release/codeness.exe
# With CARGO_TARGET_DIR or --target-dir, use that target root instead.

# Windows: Task Manager / Resource Monitor
# Linux: valgrind --tool=massif
# macOS: Instruments
```

## Baseline Data

Baseline files in `baseline_data/` carry:
- Date and commit hash
- System specifications
- Rust version
- Measured values where recorded

Some snapshot fields are still placeholders (`[TO BE MEASURED]` /
`[TO BE RECORDED]`); treat those as open items, not recorded numbers.

Update baselines after:
- Major optimizations
- Intentional performance changes
- Rust version upgrades

## CI Integration

GitHub Actions workflow (`.github/workflows/benchmarks.yml`):

- **On PR**: Runs the Criterion suites, saves a `pr` baseline, checks out
  `origin/main` for one `api_calls` comparison run, and uploads results
- **On push to main**: Runs the same benchmark job and uploads artifacts
- **Nightly**: Runs the benchmark job and a placeholder report job
- **Baseline files**: The workflow does not commit updated `baseline_data/`
  files; recording them remains a manual step

The documented regression thresholds are:
- Performance degrades >10% without justification
- Memory usage increases >15%
- Compilation time increases >20%

They are not enforced automatically yet: the PR regression step currently
prints `Performance regression check: PASS` and contains a TODO for parsing
Criterion results.

## Regression Detection

Criterion automatically detects regressions:

```bash
# Save baseline
cargo bench -- --save-baseline main

# Make changes...

# Compare against baseline
cargo bench -- --baseline main
```

## Tools Required

Install benchmarking tools:

```bash
cargo install hyperfine
cargo install cargo-bloat
cargo install cargo-flamegraph  # Optional: flame graphs
```

## Performance Goals

Target metrics:

- Clean build: <120 seconds
- Incremental build: <5 seconds
- Module change: <10 seconds
- API call serialization: <100 μs
- Command parsing: <10 μs
- Startup memory: <50 MB
- Binary size: <30 MB

## Profiling for Optimization

### CPU Profiling

```bash
# Linux perf
cargo build --release
perf record -g target/release/codeness
perf report

# Flame graph
cargo flamegraph --bench api_calls
```

### Memory Profiling

```bash
# heaptrack (Linux)
cargo build --release
heaptrack target/release/codeness
heaptrack_gui heaptrack.codeness.*

# valgrind (Linux)
valgrind --tool=massif target/release/codeness
ms_print massif.out.*
```

## Contributing

When making performance-sensitive changes:

1. Run benchmarks before changes
2. Make changes
3. Run benchmarks after
4. Document performance impact in PR
5. Update baselines if improvement is intentional

## References

- [Criterion.rs User Guide](https://bheisler.github.io/criterion.rs/book/)
- [The Rust Performance Book](https://nnethercote.github.io/perf-book/)
- [hyperfine](https://github.com/sharkdp/hyperfine)
- [cargo-bloat](https://github.com/RazrFalcon/cargo-bloat)
