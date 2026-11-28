//! Diagnostic tools for identifying performance bottlenecks

use crate::perf::{PerformanceMetrics, PerformanceSnapshot, MetricsStore};
use serde::{Deserialize, Serialize};

/// Hotspot identification results
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hotspot {
    pub metric: String,
    pub intensity: f64,  // 0-1 scale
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
                description: format!("Memory peak: {:.2}% ({:.2} MB)",
                    peak.memory_percent,
                    peak.memory_bytes as f64 / 1_000_000.0),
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

        hotspots.sort_by(|a, b| b.intensity.partial_cmp(&a.intensity).unwrap());
        hotspots
    }

    /// Analyze memory usage patterns for potential leaks
    pub fn analyze_memory(store: &MetricsStore) -> MemoryAnalysis {
        let samples = store.all();

        if samples.is_empty() {
            return MemoryAnalysis {
                current_mb: 0.0,
                peak_mb: 0.0,
                average_mb: 0.0,
                growth_rate_mb_per_hour: 0.0,
                potential_leak: false,
                leak_description: None,
            };
        }

        let to_mb = |bytes: u64| -> f64 { bytes as f64 / 1_000_000.0 };

        let current_mb = to_mb(samples.last().unwrap().metrics.memory_bytes);
        let peak_mb = to_mb(
            samples.iter().map(|s| s.metrics.memory_bytes).max().unwrap_or(0)
        );
        let avg_mb = to_mb(
            (samples.iter().map(|s| s.metrics.memory_bytes).sum::<u64>() as f64 / samples.len() as f64) as u64
        );

        // Calculate growth rate over the window
        let growth_rate_mb_per_hour = if samples.len() > 1 {
            let first = to_mb(samples[0].metrics.memory_bytes);
            let last = to_mb(samples[samples.len() - 1].metrics.memory_bytes);
            let time_diff = (samples[samples.len() - 1].timestamp - samples[0].timestamp) as f64 / 1000.0 / 3600.0;

            if time_diff > 0.0 {
                (last - first) / time_diff
            } else {
                0.0
            }
        } else {
            0.0
        };

        // Heuristic for memory leak detection
        let potential_leak = growth_rate_mb_per_hour > 10.0 && current_mb > avg_mb * 1.5;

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
        let latest = store.latest();
        let peak = store.peak();
        let average = store.average();

        let hotspots = Self::identify_hotspots(store, 0.7);
        let memory_analysis = Self::analyze_memory(store);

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
             3) Scale horizontally if possible".to_string()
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
             3) Unbounded caches".to_string()
        } else {
            "Monitor memory trends for potential leaks".to_string()
        }
    }

    fn latency_recommendation(response_time_ms: f64) -> String {
        if response_time_ms > 2000.0 {
            "Critical latency. Profile with: 1) Flamegraph for CPU time\
             2) strace for syscalls\
             3) Database query plans if applicable".to_string()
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
            output.push_str(&format!("  Memory: {:.2}% ({:.2} MB)\n",
                peak.memory_percent,
                peak.memory_bytes as f64 / 1_000_000.0));
            output.push_str(&format!("  Response time: {:.2}ms (P99: {:.2}ms)\n\n",
                peak.response_time_ms,
                peak.response_time_p99_ms));
        }

        if !self.hotspots.is_empty() {
            output.push_str("HOTSPOTS DETECTED:\n");
            for (i, hotspot) in self.hotspots.iter().enumerate() {
                output.push_str(&format!("  {}. {} (Intensity: {:.0}%)\n",
                    i + 1,
                    hotspot.metric,
                    hotspot.intensity * 100.0));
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
}
