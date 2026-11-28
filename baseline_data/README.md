# Baseline Performance Data

This directory contains baseline performance measurements for regression testing.

## Files

- `compilation.txt` - Compilation time benchmarks
- `runtime.txt` - Runtime performance benchmarks  
- `memory.txt` - Memory usage benchmarks
- `criterion/` - Criterion.rs HTML reports (auto-generated)

## Recording Baselines

After running benchmarks, record results with:
- Date
- Git commit hash
- System specs (CPU, RAM, OS)
- Rust version
- Benchmark results

## Comparing Against Baseline

```bash
# Run benchmarks and compare
cargo bench

# View HTML reports
open target/criterion/report/index.html
```

## Regression Detection

CI pipeline fails if:
- Performance degrades >10% without justification
- Memory usage increases >15%
- Compilation time increases >20%
