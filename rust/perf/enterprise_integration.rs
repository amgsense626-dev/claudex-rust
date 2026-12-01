//! Enterprise monitoring integration example
//!
//! Demonstrates complete integration of all monitoring components:
//! - Prometheus metrics export
//! - Error tracking
//! - Alert rules engine
//! - Behavior analytics
//! - SLA monitoring

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use std::thread;

use crate::perf::{
    MetricsCollector, SystemCollector, MetricsStore, StorageConfig,
    PrometheusExporter, PrometheusConfig,
    ErrorTracker, ErrorCategory, ErrorSeverity,
    AlertRulesEngine, CommonAlerts,
    BehaviorAnalytics, InteractionType,
    SlaMonitor, SlaConfig, SlaMetric,
    PerformanceSnapshot,
};

/// Complete enterprise monitoring system
pub struct EnterpriseMonitor {
    metrics: Arc<MetricsCollector>,
    system_collector: SystemCollector,
    store: MetricsStore,
    prometheus: PrometheusExporter,
    errors: Arc<ErrorTracker>,
    alerts: Arc<AlertRulesEngine>,
    analytics: Arc<BehaviorAnalytics>,
    sla: Arc<SlaMonitor>,
}

impl EnterpriseMonitor {
    /// Create new enterprise monitor with default configuration
    pub fn new() -> Self {
        let metrics = Arc::new(MetricsCollector::new());
        let system_collector = SystemCollector::new(metrics.clone());

        let prometheus = PrometheusExporter::new(PrometheusConfig {
            namespace: "claudex".to_string(),
            subsystem: "app".to_string(),
            include_process_metrics: true,
            include_runtime_metrics: false,
        });

        let errors = Arc::new(ErrorTracker::new(Default::default()));

        let alerts = Arc::new(AlertRulesEngine::new());
        // Add common alert rules
        alerts.add_rule(CommonAlerts::high_cpu_usage());
        alerts.add_rule(CommonAlerts::critical_cpu_usage());
        alerts.add_rule(CommonAlerts::high_memory_usage());
        alerts.add_rule(CommonAlerts::slow_response_time());

        let analytics = Arc::new(BehaviorAnalytics::new(10_000));
        let sla = Arc::new(SlaMonitor::new(SlaConfig::default()));

        Self {
            metrics,
            system_collector,
            store: MetricsStore::new(StorageConfig::default()),
            prometheus,
            errors,
            alerts,
            analytics,
            sla,
        }
    }

    /// Start monitoring loop
    pub fn start_monitoring(&self, interval: Duration) -> Result<(), anyhow::Error> {
        loop {
            // Collect system metrics
            self.system_collector.collect();
            let metrics_snapshot = self.metrics.collect();

            // Store metrics
            self.store.add(PerformanceSnapshot::now(metrics_snapshot.clone()));

            // Check alerts
            let triggered_alerts = self.alerts.evaluate(&metrics_snapshot);
            for alert in &triggered_alerts {
                // Track alert as error
                self.errors.track_error(
                    ErrorCategory::InternalError,
                    ErrorSeverity::Warning,
                    &alert.message,
                );
                eprintln!("⚠️  Alert: {}", alert.message);
            }

            // Record SLA measurements
            if let Some(rt) = metrics_snapshot.avg_response_time {
                self.sla.record_measurement(SlaMetric::ResponseTime, rt.as_secs_f64());
            }
            self.sla.record_measurement(SlaMetric::Uptime, 100.0);

            // Cleanup old data periodically
            if metrics_snapshot.event_count % 100 == 0 {
                self.errors.cleanup();
            }

            thread::sleep(interval);
        }
    }

    /// Export Prometheus metrics
    pub fn export_prometheus(&self) -> Result<String, std::fmt::Error> {
        let metrics = self.metrics.collect();
        self.prometheus.export(&metrics)
    }

    /// Track user interaction
    pub fn track_interaction(
        &self,
        session_id: &str,
        interaction_type: InteractionType,
        metadata: HashMap<String, String>,
    ) {
        self.analytics.record_interaction(session_id, interaction_type, metadata);
    }

    /// Track error
    pub fn track_error(&self, category: ErrorCategory, severity: ErrorSeverity, message: String) {
        self.errors.track_error(category, severity, message);
    }

    /// Generate comprehensive status report
    pub fn generate_status_report(&self) -> String {
        let mut report = String::new();

        report.push_str("╔═══════════════════════════════════════════════════════╗\n");
        report.push_str("║     ENTERPRISE MONITORING STATUS REPORT              ║\n");
        report.push_str("╚═══════════════════════════════════════════════════════╝\n\n");

        // Metrics summary
        let metrics = self.metrics.collect();
        report.push_str("📊 CURRENT METRICS\n");
        report.push_str(&format!("  CPU Usage: {:.1}%\n", metrics.cpu_usage));
        report.push_str(&format!("  Memory: {:.1}% ({} MB)\n",
            metrics.memory_percent,
            metrics.memory_usage / (1024 * 1024)
        ));
        if let Some(rt) = metrics.avg_response_time {
            report.push_str(&format!("  Avg Response Time: {:.0}ms\n", rt.as_millis()));
        }
        report.push_str(&format!("  Active Operations: {}\n", metrics.active_operations));
        report.push_str(&format!("  Total Events: {}\n\n", metrics.event_count));

        // Alerts
        let active_alerts = self.alerts.get_active_alerts();
        let critical_alerts = self.alerts.get_critical_alerts();
        report.push_str("🚨 ALERTS\n");
        report.push_str(&format!("  Active: {}\n", active_alerts.len()));
        report.push_str(&format!("  Critical: {}\n\n", critical_alerts.len()));

        // Errors
        let error_count = self.errors.get_total_error_count();
        let error_rate = self.errors.get_total_error_rate();
        report.push_str("❌ ERRORS\n");
        report.push_str(&format!("  Total: {}\n", error_count));
        report.push_str(&format!("  Rate: {:.2} errors/min\n", error_rate));

        let top_errors = self.errors.get_top_categories(3);
        if !top_errors.is_empty() {
            report.push_str("  Top Categories:\n");
            for (cat, count) in top_errors {
                report.push_str(&format!("    - {}: {}\n", cat, count));
            }
        }
        report.push_str("\n");

        // Analytics
        let session_stats = self.analytics.get_session_stats();
        report.push_str("👥 USER ANALYTICS\n");
        report.push_str(&format!("  Total Sessions: {}\n",
            session_stats.get("total_sessions").unwrap_or(&0)
        ));
        report.push_str(&format!("  Active Sessions: {}\n",
            session_stats.get("active_sessions").unwrap_or(&0)
        ));

        let top_features = self.analytics.get_top_features(3);
        if !top_features.is_empty() {
            report.push_str("  Top Features:\n");
            for feature in top_features {
                report.push_str(&format!("    - {}: {} uses\n", feature.name, feature.usage_count));
            }
        }
        report.push_str("\n");

        // SLA
        let uptime = self.sla.calculate_uptime();
        let availability = self.sla.calculate_availability();
        report.push_str("📈 SLA STATUS\n");
        report.push_str(&format!("  Uptime: {:.3}%\n", uptime));
        report.push_str(&format!("  Availability: {:.3}%\n", availability));

        let breached = self.sla.get_breached_slas();
        let at_risk = self.sla.get_at_risk_slas();
        if !breached.is_empty() {
            report.push_str(&format!("  ⚠️  Breached SLAs: {}\n", breached.len()));
        }
        if !at_risk.is_empty() {
            report.push_str(&format!("  ⚠️  At-Risk SLAs: {}\n", at_risk.len()));
        }

        report
    }

    /// Get references to components for advanced usage
    pub fn metrics(&self) -> Arc<MetricsCollector> {
        self.metrics.clone()
    }

    pub fn errors(&self) -> Arc<ErrorTracker> {
        self.errors.clone()
    }

    pub fn alerts(&self) -> Arc<AlertRulesEngine> {
        self.alerts.clone()
    }

    pub fn analytics(&self) -> Arc<BehaviorAnalytics> {
        self.analytics.clone()
    }

    pub fn sla(&self) -> Arc<SlaMonitor> {
        self.sla.clone()
    }
}

impl Default for EnterpriseMonitor {
    fn default() -> Self {
        Self::new()
    }
}

/// Example: HTTP metrics endpoint handler
pub fn metrics_endpoint_handler(monitor: &EnterpriseMonitor) -> Result<String, String> {
    monitor.export_prometheus().map_err(|e| format!("Failed to export metrics: {}", e))
}

/// Example: Command execution with full tracking
pub fn execute_command_with_tracking(
    monitor: &EnterpriseMonitor,
    session_id: &str,
    command: &str,
) -> Result<(), anyhow::Error> {
    let start = std::time::Instant::now();

    // Track interaction
    let mut metadata = HashMap::new();
    metadata.insert("command".to_string(), command.to_string());
    monitor.track_interaction(session_id, InteractionType::CommandExecuted, metadata);

    // Simulate command execution
    // ... actual command logic here ...

    let elapsed = start.elapsed();

    // Record response time for SLA
    monitor.sla.record_measurement(SlaMetric::ResponseTime, elapsed.as_secs_f64());
    monitor.sla.record_request(true);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_enterprise_monitor_creation() {
        let monitor = EnterpriseMonitor::new();
        let report = monitor.generate_status_report();
        assert!(report.contains("ENTERPRISE MONITORING STATUS REPORT"));
    }

    #[test]
    fn test_prometheus_export() {
        let monitor = EnterpriseMonitor::new();
        let metrics = monitor.export_prometheus().unwrap();
        assert!(metrics.contains("claudex_app"));
    }

    #[test]
    fn test_error_tracking_integration() {
        let monitor = EnterpriseMonitor::new();
        monitor.track_error(
            ErrorCategory::ApiError,
            ErrorSeverity::Warning,
            "Test error".to_string(),
        );

        let report = monitor.generate_status_report();
        assert!(report.contains("ERRORS"));
    }

    #[test]
    fn test_interaction_tracking() {
        let monitor = EnterpriseMonitor::new();
        let session_id = monitor.analytics.start_session("test_user");

        let mut metadata = HashMap::new();
        metadata.insert("test".to_string(), "value".to_string());
        monitor.track_interaction(&session_id, InteractionType::CommandExecuted, metadata);

        let stats = monitor.analytics.get_session_stats();
        assert_eq!(stats.get("total_sessions"), Some(&1));
    }
}
