//! Prometheus metrics exporter
//!
//! Exports performance metrics in Prometheus text exposition format for
//! scraping by Prometheus servers. Supports gauges, counters, histograms.

use crate::perf::metrics::PerformanceMetrics;
use std::fmt::Write;
use std::sync::Arc;
use std::time::SystemTime;

/// Prometheus metric type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricType {
    /// Single value that can go up or down
    Gauge,
    /// Monotonically increasing counter
    Counter,
    /// Histogram with buckets
    Histogram,
}

/// Single Prometheus metric
#[derive(Debug, Clone)]
pub struct PrometheusMetric {
    pub name: String,
    pub metric_type: MetricType,
    pub help: String,
    pub value: f64,
    pub labels: Vec<(String, String)>,
}

/// Histogram bucket for latency distribution
#[derive(Debug, Clone)]
pub struct HistogramBucket {
    pub le: f64,
    pub count: u64,
}

/// Prometheus exporter configuration
#[derive(Debug, Clone)]
pub struct PrometheusConfig {
    /// Namespace prefix for all metrics
    pub namespace: String,
    /// Subsystem name (e.g., "api", "tui")
    pub subsystem: String,
    /// Include process metrics (CPU, memory)
    pub include_process_metrics: bool,
    /// Include Go runtime metrics (false for Rust)
    pub include_runtime_metrics: bool,
}

impl Default for PrometheusConfig {
    fn default() -> Self {
        Self {
            namespace: "claudex".to_string(),
            subsystem: "app".to_string(),
            include_process_metrics: true,
            include_runtime_metrics: false,
        }
    }
}

/// Prometheus metrics exporter
pub struct PrometheusExporter {
    config: PrometheusConfig,
    start_time: SystemTime,
}

impl PrometheusExporter {
    /// Create new Prometheus exporter
    pub fn new(config: PrometheusConfig) -> Self {
        Self {
            config,
            start_time: SystemTime::now(),
        }
    }

    /// Generate full metric name with namespace and subsystem
    fn metric_name(&self, name: &str) -> String {
        format!(
            "{}_{}_{}",
            self.config.namespace, self.config.subsystem, name
        )
    }

    /// Export metrics in Prometheus text format
    pub fn export(&self, metrics: &PerformanceMetrics) -> Result<String, std::fmt::Error> {
        let mut output = String::with_capacity(4096);

        // CPU metrics
        self.write_metric(
            &mut output,
            &self.metric_name("cpu_usage_percent"),
            MetricType::Gauge,
            "Current CPU usage percentage",
            metrics.cpu_usage,
            &[],
        )?;

        // Memory metrics
        self.write_metric(
            &mut output,
            &self.metric_name("memory_usage_bytes"),
            MetricType::Gauge,
            "Current memory usage in bytes",
            metrics.memory_usage as f64,
            &[],
        )?;

        self.write_metric(
            &mut output,
            &self.metric_name("memory_usage_percent"),
            MetricType::Gauge,
            "Current memory usage percentage",
            metrics.memory_percent,
            &[],
        )?;

        // Response time metrics (convert to seconds for Prometheus convention)
        if let Some(avg) = metrics.avg_response_time {
            self.write_metric(
                &mut output,
                &self.metric_name("response_time_seconds"),
                MetricType::Gauge,
                "Average response time",
                avg.as_secs_f64(),
                &[("quantile".to_string(), "0.5".to_string())],
            )?;
        }

        if let Some(p95) = metrics.p95_response_time {
            self.write_metric(
                &mut output,
                &self.metric_name("response_time_seconds"),
                MetricType::Gauge,
                "95th percentile response time",
                p95.as_secs_f64(),
                &[("quantile".to_string(), "0.95".to_string())],
            )?;
        }

        if let Some(p99) = metrics.p99_response_time {
            self.write_metric(
                &mut output,
                &self.metric_name("response_time_seconds"),
                MetricType::Gauge,
                "99th percentile response time",
                p99.as_secs_f64(),
                &[("quantile".to_string(), "0.99".to_string())],
            )?;
        }

        // Event counter
        self.write_metric(
            &mut output,
            &self.metric_name("events_total"),
            MetricType::Counter,
            "Total number of events processed",
            metrics.event_count as f64,
            &[],
        )?;

        // Active operations gauge
        self.write_metric(
            &mut output,
            &self.metric_name("active_operations"),
            MetricType::Gauge,
            "Number of currently active operations",
            metrics.active_operations as f64,
            &[],
        )?;

        // Uptime metric
        if let Ok(uptime) = self.start_time.elapsed() {
            self.write_metric(
                &mut output,
                &self.metric_name("uptime_seconds"),
                MetricType::Counter,
                "Process uptime in seconds",
                uptime.as_secs_f64(),
                &[],
            )?;
        }

        Ok(output)
    }

    /// Write a single metric in Prometheus format
    fn write_metric(
        &self,
        output: &mut String,
        name: &str,
        metric_type: MetricType,
        help: &str,
        value: f64,
        labels: &[(String, String)],
    ) -> Result<(), std::fmt::Error> {
        // Write TYPE comment (only once per metric name)
        writeln!(
            output,
            "# TYPE {} {}",
            name,
            match metric_type {
                MetricType::Gauge => "gauge",
                MetricType::Counter => "counter",
                MetricType::Histogram => "histogram",
            }
        )?;

        // Write HELP comment
        writeln!(output, "# HELP {} {}", name, help)?;

        // Write metric value with labels
        write!(output, "{}", name)?;
        if !labels.is_empty() {
            write!(output, "{{")?;
            for (i, (key, val)) in labels.iter().enumerate() {
                if i > 0 {
                    write!(output, ",")?;
                }
                write!(output, "{}=\"{}\"", key, val)?;
            }
            write!(output, "}}")?;
        }
        writeln!(output, " {}", value)?;

        Ok(())
    }

    /// Export histogram metric with buckets
    pub fn export_histogram(
        &self,
        name: &str,
        help: &str,
        buckets: &[HistogramBucket],
        sum: f64,
        count: u64,
    ) -> Result<String, std::fmt::Error> {
        let mut output = String::with_capacity(1024);
        let full_name = self.metric_name(name);

        writeln!(output, "# TYPE {} histogram", full_name)?;
        writeln!(output, "# HELP {} {}", full_name, help)?;

        // Write buckets
        for bucket in buckets {
            writeln!(
                output,
                "{}_bucket{{le=\"{}\"}} {}",
                full_name, bucket.le, bucket.count
            )?;
        }

        // +Inf bucket
        writeln!(output, "{}_bucket{{le=\"+Inf\"}} {}", full_name, count)?;

        // Sum and count
        writeln!(output, "{}_sum {}", full_name, sum)?;
        writeln!(output, "{}_count {}", full_name, count)?;

        Ok(output)
    }
}

/// HTTP server for Prometheus metrics endpoint
#[cfg(feature = "prometheus-server")]
pub struct PrometheusServer {
    exporter: Arc<PrometheusExporter>,
    port: u16,
}

#[cfg(feature = "prometheus-server")]
impl PrometheusServer {
    pub fn new(exporter: PrometheusExporter, port: u16) -> Self {
        Self {
            exporter: Arc::new(exporter),
            port,
        }
    }

    pub fn start(&self) -> std::io::Result<()> {
        // HTTP server implementation would go here
        // Using tokio or hyper to serve metrics at /metrics endpoint
        unimplemented!("HTTP server requires tokio/hyper feature")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perf::metrics::PerformanceMetrics;
    use std::time::Duration;

    #[test]
    fn test_exporter_creation() {
        let config = PrometheusConfig::default();
        let exporter = PrometheusExporter::new(config);
        assert_eq!(exporter.config.namespace, "claudex");
    }

    #[test]
    fn test_metric_export() {
        let config = PrometheusConfig::default();
        let exporter = PrometheusExporter::new(config);

        let metrics = PerformanceMetrics {
            cpu_usage: 45.5,
            memory_usage: 1024 * 1024 * 100,
            memory_percent: 25.0,
            avg_response_time: Some(Duration::from_millis(150)),
            p95_response_time: Some(Duration::from_millis(300)),
            p99_response_time: Some(Duration::from_millis(500)),
            event_count: 1000,
            active_operations: 5,
        };

        let output = exporter.export(&metrics).unwrap();

        assert!(output.contains("claudex_app_cpu_usage_percent"));
        assert!(output.contains("45.5"));
        assert!(output.contains("claudex_app_memory_usage_bytes"));
        assert!(output.contains("claudex_app_response_time_seconds"));
        assert!(output.contains("quantile=\"0.95\""));
        assert!(output.contains("claudex_app_events_total"));
        assert!(output.contains("# TYPE"));
        assert!(output.contains("# HELP"));
    }

    #[test]
    fn test_histogram_export() {
        let config = PrometheusConfig::default();
        let exporter = PrometheusExporter::new(config);

        let buckets = vec![
            HistogramBucket {
                le: 0.1,
                count: 100,
            },
            HistogramBucket {
                le: 0.5,
                count: 450,
            },
            HistogramBucket {
                le: 1.0,
                count: 900,
            },
        ];

        let output = exporter
            .export_histogram(
                "request_duration",
                "Request duration histogram",
                &buckets,
                450.5,
                1000,
            )
            .unwrap();

        assert!(output.contains("# TYPE claudex_app_request_duration histogram"));
        assert!(output.contains("le=\"0.1\""));
        assert!(output.contains("le=\"+Inf\""));
        assert!(output.contains("_sum 450.5"));
        assert!(output.contains("_count 1000"));
    }
}
