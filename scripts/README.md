# Performance Benchmarking Scripts

Automation scripts for running benchmarks and recording baseline data.

## Scripts

### `run-benchmarks.sh`
Runs complete benchmark suite:
- Compilation time (clean, incremental, module change)
- Runtime performance (Criterion benchmarks)
- Command response times (hyperfine)
- Binary size analysis (cargo-bloat)

```bash
./scripts/run-benchmarks.sh
```

Results saved to `results/` directory.

### `record-baseline.sh`
Records benchmark results as baseline data:
- Extracts metrics from result files
- Updates `baseline_data/*.txt` files
- Ready for git commit

```bash
./scripts/record-baseline.sh
```

### `profile-memory.sh`
Monitors memory usage over time:
- Tracks RSS memory usage
- Samples every 5 seconds
- Useful for leak detection

```bash
./scripts/profile-memory.sh
```

## Requirements

Install tools:
```bash
cargo install hyperfine cargo-bloat criterion
```

## CI Integration

See `.github/workflows/benchmarks.yml` for automated benchmark runs on:
- Pull requests (compare against main)
- Main branch (update baselines)
- Nightly (regression detection)
