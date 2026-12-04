//! Diagnostic tools for identifying performance bottlenecks

use crate::perf::{MetricsStore, PerformanceMetrics, PerformanceSnapshot};
use serde::{Deserialize, Serialize};

/// Hotspot identification results
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hotspot {
    pub metric: String,
    pub intensity: f64, // 0-1 scale
    pub description: String,
    pub recommendation: String,
}

/// Memory analysis result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryAnalysis {
    pub current_mb: f64,
    pub peak_mb: f64,
    pub average_mb: f64,
    pub growth_rate_mb_per_hour: f64,
    pub potential_leak: bool,
    pub leak_description: Option<String>,
}

/// Diagnostic engine for analyzing performance data
pub struct DiagnosticEngine;

impl DiagnosticEngine {
    /// Identify performance hotspots
    pub fn identify_hotspots(store: &MetricsStore, threshold: f64) -> Vec<Hotspot> {
        let mut hotspots = Vec::new();
        let peak = match store.peak() {
            Some(m) => m,
            None => return hotspots,
        };

        // CPU hotspots
        if peak.cpu_usage > threshold * 100.0 {
            let intensity = (peak.cpu_usage / 100.0).min(1.0);
            hotspots.push(Hotspot {
                metric: "cpu_usage".to_string(),
                intensity,
                description: format!("CPU peak usage: {:.2}%", peak.cpu_usage),
                recommendation: Self::cpu_recommendation(peak.cpu_usage),
            });
        }

        // Memory hotspots
        if peak.memory_percent > threshold * 100.0 {
            let intensity = (peak.memory_percent / 100.0).min(1.0);
            hotspots.push(Hotspot {
                metric: "memory_usage".to_string(),
                intensity,
                description: format!(
                    "Memory peak: {:.2}% ({:.2} MB)",
                    peak.memory_percent,
                    peak.memory_bytes as f64 / 1_000_000.0
                ),
                recommendation: Self::memory_recommendation(peak.memory_bytes),
            });
        }

        // Response time hotspots
        if peak.response_time_ms > 1000.0 {
            let intensity = (peak.response_time_ms / 5000.0).min(1.0);
            hotspots.push(Hotspot {
                metric: "response_time".to_string(),
                intensity,
                description: format!(
                    "Response time peak: {:.2}ms (P99: {:.2}ms)",
                    peak.response_time_ms, peak.response_time_p99_ms
                ),
                recommendation: Self::latency_recommendation(peak.response_time_ms),
            });
        }

        hotspots.sort_by(|a, b| b.intensity.total_cmp(&a.intensity));
        hotspots
    }

    /// Analyze memory usage patterns for potential leaks
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn analyze_memory(store: &MetricsStore) -> MemoryAnalysis {
        Self::analyze_memory_samples(&store.all())
    }

    fn analyze_memory_samples(samples: &[PerformanceSnapshot]) -> MemoryAnalysis {
        let Some((first, rest)) = samples.split_first() else {
            return MemoryAnalysis {
                current_mb: 0.0,
                peak_mb: 0.0,
                average_mb: 0.0,
                growth_rate_mb_per_hour: 0.0,
                potential_leak: false,
                leak_description: None,
            };
        };

        const BYTES_PER_MB: u64 = 1_000_000;
        let mean_mb = |bytes: u128, count: u128| {
            let divisor = count * u128::from(BYTES_PER_MB);
            (bytes / divisor) as f64 + (bytes % divisor) as f64 / divisor as f64
        };
        let last = rest.last().unwrap_or(first);
        let current_bytes = last.metrics.memory_bytes;
        let (total_bytes, peak_bytes) = samples.iter().fold((0_u128, 0), |(sum, peak), sample| {
            let bytes = sample.metrics.memory_bytes;
            (sum + u128::from(bytes), peak.max(bytes))
        });
        let count = samples.len() as u128;
        let current_mb = mean_mb(u128::from(current_bytes), 1);
        let peak_mb = mean_mb(u128::from(peak_bytes), 1);
        let avg_mb = mean_mb(total_bytes, count);

        let elapsed_ms = last.timestamp - first.timestamp;
        let delta_bytes = i128::from(current_bytes) - i128::from(first.metrics.memory_bytes);
        let rate_numerator = delta_bytes * 3_600_000;
        let rate_denominator = i128::from(elapsed_ms) * i128::from(BYTES_PER_MB);
        let growth_rate_mb_per_hour = if elapsed_ms == 0 {
            0.0
        } else {
            rate_numerator as f64 / rate_denominator as f64
        };

        // Compare the unrounded rate and mean with the strict leak thresholds.
        let current_times_count = u128::from(current_bytes) * count;
        let current_excess = current_times_count.checked_sub(total_bytes);
        let potential_leak = elapsed_ms > 0
            && rate_numerator > 10 * rate_denominator
            && current_excess.is_some_and(|excess| excess > total_bytes / 2);

        let leak_description = if potential_leak {
            Some(format!(
                "Memory growing at {:.2} MB/hour. Current usage {:.2}% above average.",
                growth_rate_mb_per_hour,
                ((current_mb - avg_mb) / avg_mb * 100.0)
            ))
        } else {
            None
        };

        MemoryAnalysis {
            current_mb,
            peak_mb,
            average_mb: avg_mb,
            growth_rate_mb_per_hour,
            potential_leak,
            leak_description,
        }
    }

    /// Generate performance report
    pub fn generate_report(store: &MetricsStore) -> PerformanceReport {
        let samples = store.all();
        let latest = samples.last().cloned();
        let peak = store.peak();
        let average = store.average();

        let hotspots = Self::identify_hotspots(store, 0.7);
        let memory_analysis = Self::analyze_memory_samples(&samples);

        PerformanceReport {
            sample_count: samples.len(),
            latest_metrics: latest,
            peak_metrics: peak,
            average_metrics: average,
            hotspots,
            memory_analysis,
        }
    }

    fn cpu_recommendation(cpu_usage: f64) -> String {
        if cpu_usage > 90.0 {
            "Critical CPU usage. Consider: 1) Profile CPU hotspots with perf/flamegraph\
             2) Review for inefficient algorithms\
             3) Scale horizontally if possible"
                .to_string()
        } else if cpu_usage > 70.0 {
            "High CPU usage. Monitor for sustained patterns and consider profiling".to_string()
        } else {
            "CPU usage elevated but acceptable".to_string()
        }
    }

    fn memory_recommendation(bytes: u64) -> String {
        let mb = bytes as f64 / 1_000_000.0;
        if mb > 1000.0 {
            "High memory usage. Check for: 1) Memory leaks via valgrind/heaptrack\
             2) Oversized allocations\
             3) Unbounded caches"
                .to_string()
        } else {
            "Monitor memory trends for potential leaks".to_string()
        }
    }

    fn latency_recommendation(response_time_ms: f64) -> String {
        if response_time_ms > 2000.0 {
            "Critical latency. Profile with: 1) Flamegraph for CPU time\
             2) strace for syscalls\
             3) Database query plans if applicable"
                .to_string()
        } else if response_time_ms > 500.0 {
            "High latency. Enable debug logging and trace execution paths".to_string()
        } else {
            "Latency is acceptable".to_string()
        }
    }
}

/// Complete performance report
#[derive(Debug, Clone, Serialize)]
pub struct PerformanceReport {
    pub sample_count: usize,
    pub latest_metrics: Option<PerformanceSnapshot>,
    pub peak_metrics: Option<PerformanceMetrics>,
    pub average_metrics: Option<PerformanceMetrics>,
    pub hotspots: Vec<Hotspot>,
    pub memory_analysis: MemoryAnalysis,
}

impl PerformanceReport {
    /// Generate a formatted text summary
    pub fn summary(&self) -> String {
        let mut output = String::new();

        output.push_str("=== PERFORMANCE DIAGNOSTIC REPORT ===\n\n");
        output.push_str(&format!("Samples analyzed: {}\n\n", self.sample_count));

        if let Some(peak) = &self.peak_metrics {
            output.push_str("PEAK METRICS:\n");
            output.push_str(&format!("  CPU: {:.2}%\n", peak.cpu_usage));
            output.push_str(&format!(
                "  Memory: {:.2}% ({:.2} MB)\n",
                peak.memory_percent,
                peak.memory_bytes as f64 / 1_000_000.0
            ));
            output.push_str(&format!(
                "  Response time: {:.2}ms (P99: {:.2}ms)\n\n",
                peak.response_time_ms, peak.response_time_p99_ms
            ));
        }

        if !self.hotspots.is_empty() {
            output.push_str("HOTSPOTS DETECTED:\n");
            for (i, hotspot) in self.hotspots.iter().enumerate() {
                output.push_str(&format!(
                    "  {}. {} (Intensity: {:.0}%)\n",
                    i + 1,
                    hotspot.metric,
                    hotspot.intensity * 100.0
                ));
                output.push_str(&format!("     {}\n", hotspot.description));
                output.push_str(&format!("     → {}\n\n", hotspot.recommendation));
            }
        }

        if self.memory_analysis.potential_leak {
            output.push_str("⚠️  POTENTIAL MEMORY LEAK DETECTED\n");
            if let Some(desc) = &self.memory_analysis.leak_description {
                output.push_str(&format!("   {}\n\n", desc));
            }
        }

        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perf::StorageConfig;

    #[test]
    fn test_memory_analysis() {
        let store = MetricsStore::new(StorageConfig::default());
        let analysis = DiagnosticEngine::analyze_memory(&store);
        assert_eq!(analysis.current_mb, 0.0);
        assert!(!analysis.potential_leak);
    }

    #[test]
    fn test_generate_report() {
        let store = MetricsStore::new(StorageConfig::default());
        let report = DiagnosticEngine::generate_report(&store);
        assert_eq!(report.sample_count, 0);
        assert!(report.hotspots.is_empty());
    }

    #[test]
    fn test_report_summary() {
        let store = MetricsStore::new(StorageConfig::default());
        let report = DiagnosticEngine::generate_report(&store);
        let summary = report.summary();
        assert!(summary.contains("PERFORMANCE DIAGNOSTIC REPORT"));
    }

    fn memory_store(samples: &[(u64, u64)]) -> MetricsStore {
        let start = PerformanceSnapshot::now(PerformanceMetrics::default()).timestamp;
        let store = MetricsStore::new(StorageConfig {
            retention_seconds: 24 * 60 * 60,
            ..Default::default()
        });
        for &(elapsed_ms, memory_bytes) in samples {
            store.add(PerformanceSnapshot {
                timestamp: start + elapsed_ms,
                metrics: PerformanceMetrics {
                    memory_bytes,
                    ..Default::default()
                },
            });
        }
        store
    }

    #[test]
    fn report_memory_average_handles_large_counters_without_overflow() {
        let report =
            DiagnosticEngine::generate_report(&memory_store(&[(0, u64::MAX), (1, u64::MAX)]));

        assert_eq!(report.sample_count, 2);
        assert_eq!(
            report.memory_analysis.average_mb,
            u64::MAX as f64 / 1_000_000.0
        );
        assert_eq!(report.average_metrics.unwrap().memory_bytes, u64::MAX);
    }

    #[test]
    fn report_memory_average_retains_fractional_bytes() {
        let report = DiagnosticEngine::generate_report(&memory_store(&[(0, 1), (1, 2)]));

        assert_eq!(report.memory_analysis.average_mb, 1.5 / 1_000_000.0);
        assert_eq!(report.average_metrics.unwrap().memory_bytes, 1);
    }

    #[test]
    fn memory_growth_preserves_small_changes_near_u64_limit() {
        let analysis = DiagnosticEngine::analyze_memory(&memory_store(&[
            (0, u64::MAX - 1),
            (3_600_000, u64::MAX),
        ]));

        assert_eq!(analysis.growth_rate_mb_per_hour, 1.0 / 1_000_000.0);
    }

    #[test]
    fn report_exposes_growth_trend_and_leak_warning() {
        // Average 15 MB, current 25 MB: above the 1.5x average leak gate.
        let report = DiagnosticEngine::generate_report(&memory_store(&[
            (0, 10_000_000),
            (180_000, 10_000_000),
            (360_000, 25_000_000),
        ]));

        assert_eq!(report.memory_analysis.average_mb, 15.0);
        assert_eq!(report.memory_analysis.growth_rate_mb_per_hour, 150.0);
        assert!(report.memory_analysis.potential_leak);
        assert!(
            report
                .memory_analysis
                .leak_description
                .as_deref()
                .unwrap()
                .contains("150.00 MB/hour")
        );
        assert!(report.summary().contains("POTENTIAL MEMORY LEAK DETECTED"));
    }

    #[test]
    fn memory_growth_handles_decreases_and_zero_elapsed_windows() {
        let decreased = DiagnosticEngine::analyze_memory(&memory_store(&[
            (0, 20_000_000),
            (3_600_000, 10_000_000),
        ]));
        assert_eq!(decreased.growth_rate_mb_per_hour, -10.0);

        let no_elapsed =
            DiagnosticEngine::analyze_memory(&memory_store(&[(0, 10_000_000), (0, 20_000_000)]));
        assert_eq!(no_elapsed.growth_rate_mb_per_hour, 0.0);
    }

    #[test]
    fn hotspot_sorting_is_panic_safe_for_non_finite_metrics() {
        let start = PerformanceSnapshot::now(PerformanceMetrics::default()).timestamp;
        let store = MetricsStore::new(StorageConfig::default());
        store.add(PerformanceSnapshot {
            timestamp: start,
            metrics: PerformanceMetrics {
                cpu_usage: f64::NAN,
                ..Default::default()
            },
        });
        let hotspots = DiagnosticEngine::identify_hotspots(&store, 0.7);
        assert!(hotspots.iter().all(|hotspot| hotspot.intensity.is_finite()));
    }
}
