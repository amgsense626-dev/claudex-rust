# Performance Monitoring System

Real-time performance monitoring for codeness with metrics collection, visualization, alerting, and diagnostics.

These examples describe code inside the `codeness` binary. The package has no
library target, so use `crate::perf::{...}`; external `use codeness::perf::{...}`
code does not compile against this checkout.

## Architecture

The monitoring system is modular and consists of:

- **metrics**: Thread-safe metrics collection (CPU, memory, latency, events)
- **storage**: Time-series storage with configurable retention policies
- **dashboard**: Unicode-based TUI dashboard with real-time charts
- **alerting**: Threshold-based alerts for performance anomalies
- **diagnostic**: Hotspot identification and memory leak detection
- **system_collector**: Windows API integration for system metrics

## Usage

### Basic Setup

```rust
use crate::perf::{
    AlertingConfig, AlertingSystem, Dashboard, MetricsCollector, MetricsStore,
    PerformanceSnapshot, StorageConfig, SystemCollector,
};

// Create collector
let collector = MetricsCollector::new();
let system = SystemCollector::new(collector.clone());

// Create storage
let store = MetricsStore::new(StorageConfig {
    max_samples: 10_000,
    retention_seconds: 3600, // 1 hour
    sample_interval_seconds: 1,
});

// Create alerting
let alerts = AlertingSystem::new(AlertingConfig::default());

// Create dashboard
let dashboard = Dashboard::new();
```

### Collecting Metrics

```rust
// Record operations
collector.record_event();
collector.increment_active_ops();

// Time an operation
let start = std::time::Instant::now();
// ... do work ...
let duration = start.elapsed();
collector.record_response_time(duration.as_micros() as u64);
collector.decrement_active_ops();

// Collect system metrics
system.collect();

// Collect once; `events_per_sec` is a delta over the interval between calls.
let metrics = collector.collect();
store.add(PerformanceSnapshot::now(metrics.clone()));

// Check alerts. Only severity transitions are returned, so a caller polling
// once per second does not re-log the same active alert.
let triggered = alerts.check(&metrics);
for alert in triggered {
    println!("ALERT [{}]: {}", alert.level, alert.message);
}
```

### Visualization

```rust
// Render dashboard
dashboard.render(&store)?;

// Get diagnostics
use crate::perf::DiagnosticEngine;

let hotspots = DiagnosticEngine::identify_hotspots(&store, 0.7);
let memory_analysis = DiagnosticEngine::analyze_memory(&store);
let report = DiagnosticEngine::generate_report(&store);

println!("{}", report.summary());
```

## Periodic Collection

For continuous monitoring, run collection in a background thread:

```rust
use std::thread;
use std::time::Duration;

let collector = MetricsCollector::new();
let system = SystemCollector::new(collector.clone());
let store = MetricsStore::new(StorageConfig::default());

let collector_clone = collector.clone();
let store_clone = store.clone();

thread::spawn(move || {
    loop {
        // Collect system metrics
        system.collect();
        
        // Store snapshot
        let metrics = collector_clone.collect();
        store_clone.add(PerformanceSnapshot::now(metrics));
        
        thread::sleep(Duration::from_secs(1));
    }
});
```

## Alert Configuration

```rust
let config = AlertingConfig {
    cpu_warning: 70.0,           // 70% CPU triggers warning
    cpu_critical: 90.0,          // 90% CPU triggers critical
    memory_warning_percent: 75.0,
    memory_critical_percent: 90.0,
    response_time_warning_ms: 500.0,
    response_time_critical_ms: 2000.0,
    p99_response_time_critical_ms: 5000.0,
    enabled: true,
};

let alerts = AlertingSystem::new(config);
```

Alert history is capped at `MAX_ALERT_HISTORY` (1000 transitions). Resolving an
alert clears its suppression state, so it can fire again on a later regression.

## Benchmark Integration

The monitoring system integrates with existing criterion benchmarks:

```bash
# Run performance monitoring benchmarks
cargo bench --bench perf_monitoring

# Results show:
# - Monitoring overhead measured by the benchmark
# - Metrics collection performance
# - Concurrent collection throughput
```

### Local hot-path probes

The startup parser, token estimator, context breakdown, tool-result budget,
attachment recent-tool scan, and bounded file-state cache have synthetic
network-free probes in `hot_paths.rs`:

```bash
cargo test --bin codeness perf::hot_paths -- --nocapture
```

The probes build their fixtures before timing, warm once, print median/min/max
for each path, and assert the semantic result after every run. They use no
network, credentials, paid calls, or provider fixtures.

## Dashboard Example

```
╔═══════════════════════════════════════════════════════════════════════════════╗
║               CODENESS PERFORMANCE MONITORING DASHBOARD                        ║
╠═══════════════════════════════════════════════════════════════════════════════╣
║  CURRENT METRICS                                                              ║
║  ────────────────────────────────────────────────────────────────────────────  ║
║  CPU Usage:         45.23%  [████████████████████░░░░░░░░░░░░░░░░░░░░]       ║
║  Memory Usage:      62.10%  [█████████████████████████░░░░░░░░░░░░░░░]       ║
║  Memory (bytes):   2.34 GB                                                    ║
║  Response Time:      123.45 ms (avg) |   245.67 ms (p95) |   489.12 ms (p99) ║
║  Events/sec:         42.30  |  Total: 152340                                  ║
║  Active Ops:       5          |  Threads: 8                                   ║
╠═══════════════════════════════════════════════════════════════════════════════╣
║  CPU USAGE (Last 60 samples)                                                  ║
║  ▂▃▄▅▆▅▄▃▂▃▄▅▆▇█▇▆▅▄▃▂▃▄▅▆▅▄▃▂▃▄▅▆▅▄▃▂▃▄▅▆▅▄▃▂▃▄▅▆▅▄▃▂▃▄▅▆▅▄▃▂▃▄            ║
╚═══════════════════════════════════════════════════════════════════════════════╝
```

## Diagnostic Reports

```rust
let report = DiagnosticEngine::generate_report(&store);

// Hotspot detection
for hotspot in &report.hotspots {
    println!("Hotspot: {} (intensity: {:.0}%)", 
        hotspot.metric, 
        hotspot.intensity * 100.0);
    println!("  {}", hotspot.description);
    println!("  → {}", hotspot.recommendation);
}

// Memory leak detection
if report.memory_analysis.potential_leak {
    println!("⚠️  Memory leak detected!");
    println!("Growth rate: {:.2} MB/hour", 
        report.memory_analysis.growth_rate_mb_per_hour);
}
```

## Performance Characteristics

- **Overhead**: measured by `benches/perf_monitoring.rs`; treat the benchmark
  result as authoritative rather than a fixed guarantee
- **Memory**: bounded by the sample/alert limits below; actual footprint scales
  with the stored `PerformanceSnapshot` size
- **Thread-safe**: Atomic counters for the hot path; bounded locks for the
  response-time ring and collection interval
- **Bounded history**: 10k response samples, 1k alert transitions, 10k stored
  snapshots by default
- **Windows native**: Uses GetProcessTimes, GetSystemTimes,
  K32GetProcessMemoryInfo, GlobalMemoryStatusEx and a Toolhelp thread snapshot

## Integration Points

The monitoring system can be integrated at:

1. **API layer**: Track request/response times
2. **MCP tools**: Monitor tool execution latency
3. **Session operations**: Track session lifecycle metrics
4. **Commands**: Monitor command execution performance
5. **Background tasks**: Track async operation throughput

## Files

- `rust/perf/mod.rs` - Module entry point
- `rust/perf/metrics.rs` - Core metrics collection
- `rust/perf/storage.rs` - Time-series storage
- `rust/perf/dashboard.rs` - TUI visualization
- `rust/perf/alerting.rs` - Alert system
- `rust/perf/diagnostic.rs` - Diagnostic engine
- `rust/perf/system_collector.rs` - Windows system metrics
- `benches/perf_monitoring.rs` - Performance benchmarks
