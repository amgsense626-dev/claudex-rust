//! Threshold-based alerting system for performance anomalies

use crate::perf::PerformanceMetrics;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Alert severity levels
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
pub enum AlertLevel {
    Info,
    Warning,
    Critical,
}

/// Alert triggered by monitoring thresholds
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alert {
    pub level: AlertLevel,
    pub metric: String,
    pub message: String,
    pub current_value: f64,
    pub threshold: f64,
    pub timestamp: u64,
}

/// Alerting configuration with threshold rules
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertingConfig {
    pub cpu_warning: f64,
    pub cpu_critical: f64,
    pub memory_warning_percent: f64,
    pub memory_critical_percent: f64,
    pub response_time_warning_ms: f64,
    pub response_time_critical_ms: f64,
    pub p99_response_time_critical_ms: f64,
    pub enabled: bool,
}

impl Default for AlertingConfig {
    fn default() -> Self {
        Self {
            cpu_warning: 70.0,
            cpu_critical: 90.0,
            memory_warning_percent: 75.0,
            memory_critical_percent: 90.0,
            response_time_warning_ms: 500.0,
            response_time_critical_ms: 2000.0,
            p99_response_time_critical_ms: 5000.0,
            enabled: true,
        }
    }
}

/// Alerting system with alert history
pub struct AlertingSystem {
    config: AlertingConfig,
    alerts: parking_lot::Mutex<Vec<Alert>>,
    last_alerts: parking_lot::Mutex<HashMap<String, AlertLevel>>,
}

impl AlertingSystem {
    /// Create a new alerting system
    pub fn new(config: AlertingConfig) -> Self {
        Self {
            config,
            alerts: parking_lot::Mutex::new(Vec::with_capacity(1000)),
            last_alerts: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    /// Check metrics against thresholds and generate alerts
    pub fn check(&self, metrics: &PerformanceMetrics) -> Vec<Alert> {
        if !self.config.enabled {
            return Vec::new();
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let mut new_alerts = Vec::new();

        // CPU checks
        if metrics.cpu_usage >= self.config.cpu_critical {
            new_alerts.push(Alert {
                level: AlertLevel::Critical,
                metric: "cpu_usage".to_string(),
                message: format!("CPU usage critical: {:.2}%", metrics.cpu_usage),
                current_value: metrics.cpu_usage,
                threshold: self.config.cpu_critical,
                timestamp: now,
            });
        } else if metrics.cpu_usage >= self.config.cpu_warning {
            new_alerts.push(Alert {
                level: AlertLevel::Warning,
                metric: "cpu_usage".to_string(),
                message: format!("CPU usage warning: {:.2}%", metrics.cpu_usage),
                current_value: metrics.cpu_usage,
                threshold: self.config.cpu_warning,
                timestamp: now,
            });
        }

        // Memory checks
        if metrics.memory_percent >= self.config.memory_critical_percent {
            new_alerts.push(Alert {
                level: AlertLevel::Critical,
                metric: "memory_usage".to_string(),
                message: format!(
                    "Memory usage critical: {:.2}% ({} bytes)",
                    metrics.memory_percent, metrics.memory_bytes
                ),
                current_value: metrics.memory_percent,
                threshold: self.config.memory_critical_percent,
                timestamp: now,
            });
        } else if metrics.memory_percent >= self.config.memory_warning_percent {
            new_alerts.push(Alert {
                level: AlertLevel::Warning,
                metric: "memory_usage".to_string(),
                message: format!(
                    "Memory usage warning: {:.2}% ({} bytes)",
                    metrics.memory_percent, metrics.memory_bytes
                ),
                current_value: metrics.memory_percent,
                threshold: self.config.memory_warning_percent,
                timestamp: now,
            });
        }

        // Response time checks
        if metrics.response_time_p99_ms >= self.config.p99_response_time_critical_ms {
            new_alerts.push(Alert {
                level: AlertLevel::Critical,
                metric: "response_time_p99".to_string(),
                message: format!(
                    "P99 response time critical: {:.2}ms",
                    metrics.response_time_p99_ms
                ),
                current_value: metrics.response_time_p99_ms,
                threshold: self.config.p99_response_time_critical_ms,
                timestamp: now,
            });
        } else if metrics.response_time_ms >= self.config.response_time_critical_ms {
            new_alerts.push(Alert {
                level: AlertLevel::Critical,
                metric: "response_time".to_string(),
                message: format!(
                    "Response time critical: {:.2}ms",
                    metrics.response_time_ms
                ),
                current_value: metrics.response_time_ms,
                threshold: self.config.response_time_critical_ms,
                timestamp: now,
            });
        } else if metrics.response_time_ms >= self.config.response_time_warning_ms {
            new_alerts.push(Alert {
                level: AlertLevel::Warning,
                metric: "response_time".to_string(),
                message: format!(
                    "Response time warning: {:.2}ms",
                    metrics.response_time_ms
                ),
                current_value: metrics.response_time_ms,
                threshold: self.config.response_time_warning_ms,
                timestamp: now,
            });
        }

        // Store alerts and deduplicate by metric name
        let mut last_alerts = self.last_alerts.lock();
        for alert in &new_alerts {
            let key = alert.metric.clone();
            if last_alerts.get(&key) != Some(&alert.level) {
                self.alerts.lock().push(alert.clone());
                last_alerts.insert(key, alert.level);
            }
        }

        // Clear resolved alerts
        for key in last_alerts.keys().collect::<Vec<_>>() {
            if !new_alerts.iter().any(|a| a.metric == *key) {
                last_alerts.remove(key);
            }
        }

        new_alerts
    }

    /// Get all alerts
    pub fn alerts(&self) -> Vec<Alert> {
        self.alerts.lock().clone()
    }

    /// Get alerts of a specific level or higher
    pub fn alerts_since(&self, level: AlertLevel) -> Vec<Alert> {
        self.alerts
            .lock()
            .iter()
            .filter(|a| a.level >= level)
            .cloned()
            .collect()
    }

    /// Clear alert history
    pub fn clear(&self) {
        self.alerts.lock().clear();
    }

    /// Get latest alert count
    pub fn count(&self) -> usize {
        self.alerts.lock().len()
    }
}

impl Clone for AlertingSystem {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            alerts: parking_lot::Mutex::new(self.alerts.lock().clone()),
            last_alerts: parking_lot::Mutex::new(self.last_alerts.lock().clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_alerting_system_creation() {
        let system = AlertingSystem::new(AlertingConfig::default());
        assert_eq!(system.count(), 0);
    }

    #[test]
    fn test_cpu_alert_critical() {
        let system = AlertingSystem::new(AlertingConfig::default());
        let metrics = PerformanceMetrics {
            cpu_usage: 95.0,
            ..Default::default()
        };

        let alerts = system.check(&metrics);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].level, AlertLevel::Critical);
    }

    #[test]
    fn test_memory_alert_warning() {
        let system = AlertingSystem::new(AlertingConfig::default());
        let metrics = PerformanceMetrics {
            memory_percent: 80.0,
            ..Default::default()
        };

        let alerts = system.check(&metrics);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].level, AlertLevel::Warning);
    }

    #[test]
    fn test_no_alerts_when_disabled() {
        let mut config = AlertingConfig::default();
        config.enabled = false;
        let system = AlertingSystem::new(config);

        let metrics = PerformanceMetrics {
            cpu_usage: 95.0,
            ..Default::default()
        };

        let alerts = system.check(&metrics);
        assert_eq!(alerts.len(), 0);
    }
}
