//! SLA monitoring system
//!
//! Service Level Agreement monitoring with uptime, availability,
//! latency targets, and SLI/SLO tracking.

use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// SLA metric type
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum SlaMetric {
    /// Uptime percentage
    Uptime,
    /// Availability percentage
    Availability,
    /// Response time (P95, P99)
    ResponseTime,
    /// Error rate
    ErrorRate,
    /// Throughput (requests per second)
    Throughput,
}

/// SLA target configuration
#[derive(Debug, Clone)]
pub struct SlaTarget {
    pub metric: SlaMetric,
    pub target_value: f64,
    pub measurement_window: Duration,
    pub description: String,
}

/// SLA measurement record
#[derive(Debug, Clone)]
pub struct SlaMeasurement {
    pub timestamp: SystemTime,
    pub metric: SlaMetric,
    pub value: f64,
    pub target: f64,
    pub in_compliance: bool,
}

/// SLA compliance status
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComplianceStatus {
    Compliant,
    AtRisk,
    Breached,
}

/// SLA report for a metric
#[derive(Debug, Clone)]
pub struct SlaReport {
    pub metric: SlaMetric,
    pub target: f64,
    pub current_value: f64,
    pub compliance_rate: f64,
    pub status: ComplianceStatus,
    pub measurements_count: usize,
    pub period_start: SystemTime,
    pub period_end: SystemTime,
}

/// SLA monitoring configuration
#[derive(Debug, Clone)]
pub struct SlaConfig {
    /// SLA targets
    pub targets: Vec<SlaTarget>,
    /// Measurement retention
    pub retention: Duration,
    /// At-risk threshold (percentage below target)
    pub at_risk_threshold: f64,
}

impl Default for SlaConfig {
    fn default() -> Self {
        Self {
            targets: vec![
                SlaTarget {
                    metric: SlaMetric::Uptime,
                    target_value: 99.9, // 99.9% uptime
                    measurement_window: Duration::from_secs(86400),
                    description: "99.9% uptime SLA".to_string(),
                },
                SlaTarget {
                    metric: SlaMetric::ResponseTime,
                    target_value: 0.5, // 500ms P95
                    measurement_window: Duration::from_secs(3600),
                    description: "P95 response time under 500ms".to_string(),
                },
                SlaTarget {
                    metric: SlaMetric::ErrorRate,
                    target_value: 1.0, // <1% error rate
                    measurement_window: Duration::from_secs(3600),
                    description: "Error rate below 1%".to_string(),
                },
            ],
            retention: Duration::from_secs(86400 * 30), // 30 days
            at_risk_threshold: 0.95,                    // 95% of target triggers at-risk
        }
    }
}

/// SLA monitoring system
pub struct SlaMonitor {
    config: SlaConfig,
    measurements: Arc<RwLock<Vec<SlaMeasurement>>>,
    uptime_start: SystemTime,
    downtime_records: Arc<RwLock<Vec<(SystemTime, Duration)>>>,
    total_requests: Arc<RwLock<u64>>,
    successful_requests: Arc<RwLock<u64>>,
}

impl SlaMonitor {
    /// Create new SLA monitor
    pub fn new(config: SlaConfig) -> Self {
        Self {
            config,
            measurements: Arc::new(RwLock::new(Vec::new())),
            uptime_start: SystemTime::now(),
            downtime_records: Arc::new(RwLock::new(Vec::new())),
            total_requests: Arc::new(RwLock::new(0)),
            successful_requests: Arc::new(RwLock::new(0)),
        }
    }

    /// Record a measurement
    pub fn record_measurement(&self, metric: SlaMetric, value: f64) {
        let target = self
            .config
            .targets
            .iter()
            .find(|t| t.metric == metric)
            .map(|t| t.target_value)
            .unwrap_or(0.0);

        let in_compliance = match metric {
            SlaMetric::Uptime | SlaMetric::Availability | SlaMetric::Throughput => value >= target,
            SlaMetric::ResponseTime | SlaMetric::ErrorRate => value <= target,
        };

        let measurement = SlaMeasurement {
            timestamp: SystemTime::now(),
            metric,
            value,
            target,
            in_compliance,
        };

        let mut measurements = self.measurements.write();
        measurements.push(measurement);

        // Cleanup old measurements
        let now = SystemTime::now();
        measurements.retain(|m| {
            if let Ok(age) = now.duration_since(m.timestamp) {
                age <= self.config.retention
            } else {
                true
            }
        });
    }

    /// Record downtime event
    pub fn record_downtime(&self, duration: Duration) {
        self.downtime_records
            .write()
            .push((SystemTime::now(), duration));
    }

    /// Record request outcome
    pub fn record_request(&self, success: bool) {
        *self.total_requests.write() += 1;
        if success {
            *self.successful_requests.write() += 1;
        }
    }

    /// Calculate uptime percentage
    pub fn calculate_uptime(&self) -> f64 {
        let now = SystemTime::now();
        let total_time = now
            .duration_since(self.uptime_start)
            .unwrap_or_default()
            .as_secs_f64();

        if total_time == 0.0 {
            return 100.0;
        }

        let downtime_records = self.downtime_records.read();
        let total_downtime: f64 = downtime_records.iter().map(|(_, d)| d.as_secs_f64()).sum();

        ((total_time - total_downtime) / total_time) * 100.0
    }

    /// Calculate availability percentage
    pub fn calculate_availability(&self) -> f64 {
        let total = *self.total_requests.read();
        if total == 0 {
            return 100.0;
        }

        let successful = *self.successful_requests.read();
        (successful as f64 / total as f64) * 100.0
    }

    /// Get compliance status for a metric
    pub fn get_compliance_status(&self, metric: SlaMetric) -> ComplianceStatus {
        let target = self
            .config
            .targets
            .iter()
            .find(|t| t.metric == metric)
            .map(|t| t.target_value)
            .unwrap_or(0.0);

        let measurements = self.measurements.read();
        let relevant: Vec<_> = measurements.iter().filter(|m| m.metric == metric).collect();

        if relevant.is_empty() {
            return ComplianceStatus::Compliant;
        }

        let compliant_count = relevant.iter().filter(|m| m.in_compliance).count();
        let compliance_rate = compliant_count as f64 / relevant.len() as f64;

        if compliance_rate >= 1.0 {
            ComplianceStatus::Compliant
        } else if compliance_rate >= self.config.at_risk_threshold {
            ComplianceStatus::AtRisk
        } else {
            ComplianceStatus::Breached
        }
    }

    /// Generate SLA report for a metric
    pub fn generate_report(&self, metric: SlaMetric) -> Option<SlaReport> {
        let target_config = self.config.targets.iter().find(|t| t.metric == metric)?;

        let measurements = self.measurements.read();
        let relevant: Vec<_> = measurements
            .iter()
            .filter(|m| m.metric == metric)
            .cloned()
            .collect();

        if relevant.is_empty() {
            return None;
        }

        let compliant_count = relevant.iter().filter(|m| m.in_compliance).count();
        let compliance_rate = (compliant_count as f64 / relevant.len() as f64) * 100.0;

        let current_value = relevant.last()?.value;
        let status = self.get_compliance_status(metric);

        let period_start = relevant.first()?.timestamp;
        let period_end = relevant.last()?.timestamp;

        Some(SlaReport {
            metric,
            target: target_config.target_value,
            current_value,
            compliance_rate,
            status,
            measurements_count: relevant.len(),
            period_start,
            period_end,
        })
    }

    /// Generate full SLA report
    pub fn generate_full_report(&self) -> String {
        let mut report = String::new();
        report.push_str("=== SLA MONITORING REPORT ===\n\n");

        let uptime = self.calculate_uptime();
        let availability = self.calculate_availability();

        report.push_str(&format!("Uptime: {:.3}%\n", uptime));
        report.push_str(&format!("Availability: {:.3}%\n\n", availability));

        report.push_str("SLA Compliance:\n");
        for target in &self.config.targets {
            if let Some(sla_report) = self.generate_report(target.metric) {
                let status_str = match sla_report.status {
                    ComplianceStatus::Compliant => "✓ COMPLIANT",
                    ComplianceStatus::AtRisk => "⚠ AT RISK",
                    ComplianceStatus::Breached => "✗ BREACHED",
                };

                report.push_str(&format!(
                    "  {} - {:?}: {:.2}% compliance (target: {:.2}) [{}]\n",
                    status_str,
                    target.metric,
                    sla_report.compliance_rate,
                    sla_report.target,
                    target.description
                ));
            }
        }

        let total = *self.total_requests.read();
        let successful = *self.successful_requests.read();
        report.push_str(&format!(
            "\nRequests: {} total, {} successful\n",
            total, successful
        ));

        report
    }

    /// Get all measurements for a metric
    pub fn get_measurements(&self, metric: SlaMetric) -> Vec<SlaMeasurement> {
        self.measurements
            .read()
            .iter()
            .filter(|m| m.metric == metric)
            .cloned()
            .collect()
    }

    /// Get breached SLAs
    pub fn get_breached_slas(&self) -> Vec<SlaMetric> {
        self.config
            .targets
            .iter()
            .filter_map(|target| {
                if self.get_compliance_status(target.metric) == ComplianceStatus::Breached {
                    Some(target.metric)
                } else {
                    None
                }
            })
            .collect()
    }

    /// Get at-risk SLAs
    pub fn get_at_risk_slas(&self) -> Vec<SlaMetric> {
        self.config
            .targets
            .iter()
            .filter_map(|target| {
                if self.get_compliance_status(target.metric) == ComplianceStatus::AtRisk {
                    Some(target.metric)
                } else {
                    None
                }
            })
            .collect()
    }

    /// Calculate error budget remaining (for SRE practices)
    pub fn calculate_error_budget(&self, metric: SlaMetric) -> Option<f64> {
        let report = self.generate_report(metric)?;
        let allowed_error = 100.0 - report.target;
        let actual_error = 100.0 - report.compliance_rate;
        Some(allowed_error - actual_error)
    }

    /// Export SLA metrics for Prometheus
    pub fn export_prometheus_metrics(&self) -> HashMap<String, f64> {
        let mut metrics = HashMap::new();

        metrics.insert("sla_uptime_percent".to_string(), self.calculate_uptime());
        metrics.insert(
            "sla_availability_percent".to_string(),
            self.calculate_availability(),
        );

        for target in &self.config.targets {
            if let Some(report) = self.generate_report(target.metric) {
                let metric_name = format!("sla_compliance_{:?}", target.metric).to_lowercase();
                metrics.insert(metric_name, report.compliance_rate);

                let status_value = match report.status {
                    ComplianceStatus::Compliant => 1.0,
                    ComplianceStatus::AtRisk => 0.5,
                    ComplianceStatus::Breached => 0.0,
                };
                let status_name = format!("sla_status_{:?}", target.metric).to_lowercase();
                metrics.insert(status_name, status_value);
            }
        }

        metrics
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sla_monitor_creation() {
        let config = SlaConfig::default();
        let monitor = SlaMonitor::new(config);
        assert_eq!(monitor.calculate_uptime(), 100.0);
    }

    #[test]
    fn test_uptime_calculation() {
        let monitor = SlaMonitor::new(SlaConfig::default());
        monitor.record_downtime(Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(10));
        let uptime = monitor.calculate_uptime();
        assert!(uptime < 100.0);
    }

    #[test]
    fn test_availability_calculation() {
        let monitor = SlaMonitor::new(SlaConfig::default());
        monitor.record_request(true);
        monitor.record_request(true);
        monitor.record_request(false);

        let availability = monitor.calculate_availability();
        assert!((availability - 66.67).abs() < 0.1);
    }

    #[test]
    fn test_measurement_recording() {
        let monitor = SlaMonitor::new(SlaConfig::default());
        monitor.record_measurement(SlaMetric::ResponseTime, 0.3);

        let measurements = monitor.get_measurements(SlaMetric::ResponseTime);
        assert_eq!(measurements.len(), 1);
        assert!(measurements[0].in_compliance);
    }

    #[test]
    fn test_compliance_status() {
        let monitor = SlaMonitor::new(SlaConfig::default());

        // All compliant
        for _ in 0..10 {
            monitor.record_measurement(SlaMetric::ResponseTime, 0.3);
        }
        assert_eq!(
            monitor.get_compliance_status(SlaMetric::ResponseTime),
            ComplianceStatus::Compliant
        );

        // Add breaches
        for _ in 0..10 {
            monitor.record_measurement(SlaMetric::ResponseTime, 1.0);
        }
        let status = monitor.get_compliance_status(SlaMetric::ResponseTime);
        assert!(status == ComplianceStatus::AtRisk || status == ComplianceStatus::Breached);
    }
}
