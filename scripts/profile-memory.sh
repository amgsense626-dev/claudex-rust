#!/usr/bin/env bash
# Monitor memory usage of codeness during operation

set -e

if [ ! -f target/release/codeness.exe ] && [ ! -f target/release/codeness ]; then
    echo "Error: Build release binary first"
    exit 1
fi

BINARY="target/release/codeness.exe"
[ -f target/release/codeness ] && BINARY="target/release/codeness"

echo "=== Memory Profiling ==="
echo "Starting codeness and monitoring memory usage..."
echo "Press Ctrl+C to stop"
echo ""

# Start codeness in background
$BINARY &
PID=$!

echo "Process PID: $PID"
echo ""
echo "Time(s) | Memory(KB)"
echo "--------|----------"

# Monitor memory every 5 seconds
SECONDS=0
while kill -0 $PID 2>/dev/null; do
    if command -v tasklist &> /dev/null; then
        # Windows
        MEM=$(tasklist /FI "PID eq $PID" /FO CSV | tail -n 1 | cut -d',' -f5 | tr -d ' "K')
    else
        # Unix-like
        MEM=$(ps -p $PID -o rss= | tr -d ' ')
    fi

    printf "%7d | %10s\n" $SECONDS "$MEM"
    sleep 5
    SECONDS=$((SECONDS + 5))
done

echo ""
echo "Process ended"
