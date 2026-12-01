#!/usr/bin/env bash
# Collect baseline performance data and update baseline files

set -e

RESULTS_DIR="results"
BASELINE_DIR="baseline_data"

if [ ! -d "$RESULTS_DIR" ]; then
    echo "Error: Run run-benchmarks.sh first to generate results/"
    exit 1
fi

DATE=$(date -u +"%Y-%m-%d")
COMMIT=$(git rev-parse HEAD 2>/dev/null || echo 'unknown')
RUST_VERSION=$(rustc --version)

echo "Recording baseline data..."

# Extract compilation benchmark results
if [ -f "$RESULTS_DIR/compilation-clean.json" ]; then
    CLEAN_TIME=$(jq -r '.results[0].mean' "$RESULTS_DIR/compilation-clean.json")
    echo "Clean build: ${CLEAN_TIME}s"
fi

if [ -f "$RESULTS_DIR/compilation-incremental.json" ]; then
    INCR_TIME=$(jq -r '.results[0].mean' "$RESULTS_DIR/compilation-incremental.json")
    echo "Incremental build: ${INCR_TIME}s"
fi

# Update compilation baseline
cat > "$BASELINE_DIR/compilation.txt" <<EOF
# Compilation Benchmarks Baseline
# Date: $DATE
# Commit: $COMMIT
# System: Windows 11 Pro 10.0.26100
# Rust: $RUST_VERSION

## Clean Build (Release)
Time: ${CLEAN_TIME:-TO BE MEASURED} seconds

## Incremental Build (No Changes)
Time: ${INCR_TIME:-TO BE MEASURED} seconds

## Binary Size
See results/binary-size.txt

## Detailed Timing
See results/cargo-timing.html
EOF

echo "Baseline data updated in $BASELINE_DIR/"
echo "Commit and push these baselines for regression tracking"
