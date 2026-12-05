#!/usr/bin/env bash
# Run all benchmarks and record baseline data

set -e

echo "=== CodeNess Performance Benchmark Suite ==="
echo "Date: $(date -u +"%Y-%m-%d %H:%M:%S UTC")"
echo "Commit: $(git rev-parse HEAD 2>/dev/null || echo 'N/A')"
echo "Rust: $(rustc --version)"
echo ""

# Check if hyperfine is installed
if ! command -v hyperfine &> /dev/null; then
    echo "Installing hyperfine..."
    cargo install hyperfine
fi

# Check if cargo-bloat is installed
if ! command -v cargo-bloat &> /dev/null; then
    echo "Installing cargo-bloat..."
    cargo install cargo-bloat
fi

echo "=== 1. Compilation Benchmarks ==="
echo "Running clean build benchmark..."
hyperfine --warmup 1 --runs 3 --export-json results/compilation-clean.json \
    'cargo clean && cargo build --release'

echo "Running incremental build benchmark..."
hyperfine --warmup 1 --runs 10 --export-json results/compilation-incremental.json \
    'cargo build --release'

echo "Running single module change benchmark..."
hyperfine --prepare 'touch rust/main.rs' --runs 10 --export-json results/compilation-module.json \
    'cargo build --release'

echo "Analyzing binary size..."
cargo bloat --release --crates > results/binary-size.txt

echo "Generating timing report..."
cargo clean
cargo build --release --timings
cp target/cargo-timings/cargo-timing.html results/

echo ""
echo "=== 2. Runtime Performance Benchmarks ==="
echo "Running Criterion benchmarks..."
cargo bench --bench api_calls
cargo bench --bench commands
cargo bench --bench mcp_tools
cargo bench --bench session_ops

echo ""
echo "=== 3. Command Response Time Benchmarks ==="
if [ -f target/release/codeness.exe ]; then
    BINARY="target/release/codeness.exe"
elif [ -f target/release/codeness ]; then
    BINARY="target/release/codeness"
else
    echo "Binary not found!"
    exit 1
fi

hyperfine --warmup 3 --runs 50 --export-json results/cmd-help.json \
    "$BINARY --help"

hyperfine --warmup 3 --runs 50 --export-json results/cmd-version.json \
    "$BINARY --version"

echo ""
echo "=== Benchmarks Complete ==="
echo "Results saved to results/"
echo "Criterion HTML reports: target/criterion/report/index.html"
