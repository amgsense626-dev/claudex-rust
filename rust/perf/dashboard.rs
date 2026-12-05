//! Unicode-based TUI dashboard for performance visualization

use crate::perf::{MetricsStore, PerformanceMetrics, PerformanceSnapshot};
use std::io::{self, Write};

/// Dashboard for visualizing performance metrics
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct Dashboard {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    width: usize,
    height: usize,
}

impl Dashboard {
    /// Create a new dashboard with default dimensions
    pub fn new() -> Self {
        Self {
            width: 80,
            height: 24,
        }
    }

    /// Create a dashboard with custom dimensions
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn with_dimensions(width: usize, height: usize) -> Self {
        Self { width, height }
    }

    /// Render the dashboard to stdout
    pub fn render(&self, store: &MetricsStore) -> io::Result<()> {
        let mut output = Vec::new();
        self.render_to(&mut output, store)?;
        io::stdout().write_all(&output)?;
        io::stdout().flush()?;
        Ok(())
    }

    /// Render the dashboard to a writer
    pub fn render_to<W: Write>(&self, writer: &mut W, store: &MetricsStore) -> io::Result<()> {
        let latest = store.latest();
        let avg = store.average();
        let peak = store.peak();

        writeln!(
            writer,
            "╔═══════════════════════════════════════════════════════════════════════════════╗"
        )?;
        writeln!(
            writer,
            "║               CODENESS PERFORMANCE MONITORING DASHBOARD                        ║"
        )?;
        writeln!(
            writer,
            "╠═══════════════════════════════════════════════════════════════════════════════╣"
        )?;

        if let Some(latest_metrics) = latest {
            self.render_metrics_section(writer, "CURRENT METRICS", &latest_metrics.metrics)?;
        } else {
            writeln!(
                writer,
                "║  No metrics available                                                         ║"
            )?;
        }

        if let Some(avg_metrics) = avg {
            writeln!(
                writer,
                "╠═══════════════════════════════════════════════════════════════════════════════╣"
            )?;
            self.render_metrics_section(writer, "AVERAGE (RETENTION WINDOW)", &avg_metrics)?;
        }

        if let Some(peak_metrics) = peak {
            writeln!(
                writer,
                "╠═══════════════════════════════════════════════════════════════════════════════╣"
            )?;
            self.render_metrics_section(writer, "PEAK VALUES", &peak_metrics)?;
        }

        writeln!(
            writer,
            "╠═══════════════════════════════════════════════════════════════════════════════╣"
        )?;
        self.render_charts(writer, store)?;
        writeln!(
            writer,
            "╚═══════════════════════════════════════════════════════════════════════════════╝"
        )?;

        Ok(())
    }

    fn render_metrics_section<W: Write>(
        &self,
        writer: &mut W,
        title: &str,
        metrics: &PerformanceMetrics,
    ) -> io::Result<()> {
        writeln!(writer, "║  {:<76} ║", title)?;
        writeln!(
            writer,
            "║  ────────────────────────────────────────────────────────────────────────────  ║"
        )?;

        writeln!(
            writer,
            "║  CPU Usage:        {:>6.2}%  {}  ║",
            metrics.cpu_usage,
            self.bar_chart(metrics.cpu_usage, 100.0, 40)
        )?;

        writeln!(
            writer,
            "║  Memory Usage:     {:>6.2}%  {}  ║",
            metrics.memory_percent,
            self.bar_chart(metrics.memory_percent, 100.0, 40)
        )?;

        writeln!(
            writer,
            "║  Memory (bytes):   {:<15}                                            ║",
            format_bytes(metrics.memory_bytes)
        )?;

        writeln!(
            writer,
            "║  Response Time:    {:>8.2} ms (avg) | {:>8.2} ms (p95) | {:>8.2} ms (p99)  ║",
            metrics.response_time_ms, metrics.response_time_p95_ms, metrics.response_time_p99_ms
        )?;

        writeln!(
            writer,
            "║  Events/sec:       {:>8.2}  |  Total: {:<10}                           ║",
            metrics.events_per_sec, metrics.total_events
        )?;

        writeln!(
            writer,
            "║  Active Ops:       {:<10}  |  Threads: {:<10}                        ║",
            metrics.active_operations, metrics.thread_count
        )?;

        Ok(())
    }

    fn render_charts<W: Write>(&self, writer: &mut W, store: &MetricsStore) -> io::Result<()> {
        let samples = store.last_n(60); // Last 60 samples

        writeln!(
            writer,
            "║  CPU USAGE (Last 60 samples)                                                  ║"
        )?;
        writeln!(
            writer,
            "║  {:<76}  ║",
            self.sparkline(&samples, |m| m.metrics.cpu_usage, 100.0)
        )?;

        writeln!(
            writer,
            "║                                                                               ║"
        )?;
        writeln!(
            writer,
            "║  MEMORY USAGE (Last 60 samples)                                               ║"
        )?;
        writeln!(
            writer,
            "║  {:<76}  ║",
            self.sparkline(&samples, |m| m.metrics.memory_percent, 100.0)
        )?;

        writeln!(
            writer,
            "║                                                                               ║"
        )?;
        writeln!(
            writer,
            "║  RESPONSE TIME (Last 60 samples)                                              ║"
        )?;
        writeln!(
            writer,
            "║  {:<76}  ║",
            self.sparkline_response_time(&samples)
        )?;

        Ok(())
    }

    /// Generate a horizontal bar chart
    fn bar_chart(&self, value: f64, max: f64, width: usize) -> String {
        let filled = if value.is_finite() && max.is_finite() && max > 0.0 {
            ((value / max) * width as f64) as usize
        } else {
            0
        };
        let filled = filled.min(width);
        let empty = width.saturating_sub(filled);

        let bar = "█".repeat(filled) + &"░".repeat(empty);
        format!("[{}]", bar)
    }

    /// Generate a sparkline chart
    fn sparkline<F>(&self, samples: &[PerformanceSnapshot], extractor: F, max_value: f64) -> String
    where
        F: Fn(&PerformanceSnapshot) -> f64,
    {
        if samples.is_empty() {
            return " ".repeat(76);
        }

        let chars = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        let mut result = String::with_capacity(76);

        for sample in samples.iter().take(76) {
            let value = extractor(sample);
            let normalized = (value / max_value).clamp(0.0, 1.0);
            let idx = (normalized * (chars.len() - 1) as f64) as usize;
            result.push(chars[idx]);
        }

        // `String::len` counts UTF-8 bytes, while each block glyph is three
        // bytes. Pad by display characters or the dashboard's box border shifts
        // after only ~26 samples.
        while result.chars().count() < 76 {
            result.push(' ');
        }

        result
    }

    /// Generate sparkline for response times with dynamic scaling
    fn sparkline_response_time(&self, samples: &[PerformanceSnapshot]) -> String {
        if samples.is_empty() {
            return " ".repeat(76);
        }

        // Find max response time for scaling
        let max_time = samples
            .iter()
            .map(|s| s.metrics.response_time_ms)
            .fold(0.0_f64, f64::max)
            .max(1.0);

        self.sparkline(samples, |m| m.metrics.response_time_ms, max_time)
    }
}

impl Default for Dashboard {
    fn default() -> Self {
        Self::new()
    }
}

/// Format bytes in human-readable format
fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit_idx = 0;

    while value >= 1024.0 && unit_idx < UNITS.len() - 1 {
        value /= 1024.0;
        unit_idx += 1;
    }

    format!("{:.2} {}", value, UNITS[unit_idx])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perf::StorageConfig;

    #[test]
    fn test_dashboard_creation() {
        let dashboard = Dashboard::new();
        assert_eq!(dashboard.width, 80);
        assert_eq!(dashboard.height, 24);
    }

    #[test]
    fn test_dashboard_render_empty() {
        let dashboard = Dashboard::new();
        let store = MetricsStore::new(StorageConfig::default());
        let mut output = Vec::new();

        dashboard.render_to(&mut output, &store).unwrap();
        let rendered = String::from_utf8(output).unwrap();

        assert!(rendered.contains("CODENESS PERFORMANCE MONITORING DASHBOARD"));
    }

    #[test]
    fn test_format_bytes() {
        assert_eq!(format_bytes(1024), "1.00 KB");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.00 GB");
    }

    #[test]
    fn test_bar_chart() {
        let dashboard = Dashboard::new();
        let bar = dashboard.bar_chart(50.0, 100.0, 10);
        assert!(bar.contains("█"));
        assert!(bar.contains("░"));
    }

    #[test]
    fn sparkline_pads_by_characters_not_utf8_bytes() {
        let dashboard = Dashboard::new();
        let store = MetricsStore::new(StorageConfig::default());
        for index in 0..3 {
            let mut metrics = PerformanceMetrics::default();
            metrics.cpu_usage = 10.0 + index as f64;
            store.add(crate::perf::PerformanceSnapshot {
                timestamp: performance_timestamp(index),
                metrics,
            });
        }
        let sparkline = dashboard.sparkline(&store.all(), |sample| sample.metrics.cpu_usage, 100.0);
        assert_eq!(sparkline.chars().count(), 76);
    }

    #[test]
    fn non_finite_values_do_not_panic_or_overfill_the_bar() {
        let dashboard = Dashboard::new();
        assert_eq!(dashboard.bar_chart(f64::NAN, 100.0, 10), "[░░░░░░░░░░]");
        assert_eq!(dashboard.bar_chart(10.0, f64::NAN, 10), "[░░░░░░░░░░]");
    }

    fn performance_timestamp(index: usize) -> u64 {
        crate::perf::PerformanceSnapshot::now(PerformanceMetrics::default()).timestamp
            + index as u64
    }
}
