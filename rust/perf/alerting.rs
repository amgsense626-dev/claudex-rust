//! Threshold-based alerting system for performance anomalies

use crate::perf::PerformanceMetrics;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Hard cap on retained alert transitions. The old `Vec` had a 1000-element
/// capacity hint but no limit, so a long-lived process could grow without
/// bound as alerts resolved and re-fired.
pub const MAX_ALERT_HISTORY: usize = 1000;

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

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl AlertingSystem {
    /// Create a new alerting system
    pub fn new(config: AlertingConfig) -> Self {
        Self {
            config,
            alerts: parking_lot::Mutex::new(Vec::with_capacity(MAX_ALERT_HISTORY)),
            last_alerts: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    /// Check metrics against thresholds and return only alerts whose severity
    /// changed since the previous check. An unchanged active alert is still
    /// visible through [`Self::alerts`], but does not get re-emitted to polling
    /// callers (and therefore does not flood their log or notification sink).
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
                message: format!("Response time critical: {:.2}ms", metrics.response_time_ms),
                current_value: metrics.response_time_ms,
                threshold: self.config.response_time_critical_ms,
                timestamp: now,
            });
        } else if metrics.response_time_ms >= self.config.response_time_warning_ms {
            new_alerts.push(Alert {
                level: AlertLevel::Warning,
                metric: "response_time".to_string(),
                message: format!("Response time warning: {:.2}ms", metrics.response_time_ms),
                current_value: metrics.response_time_ms,
                threshold: self.config.response_time_warning_ms,
                timestamp: now,
            });
        }

        // Store alerts and deduplicate by metric name
        let mut last_alerts = self.last_alerts.lock();
        let mut emitted = Vec::with_capacity(new_alerts.len());
        for alert in &new_alerts {
            let key = alert.metric.clone();
            if last_alerts.get(&key) != Some(&alert.level) {
                let mut alerts = self.alerts.lock();
                if alerts.len() >= MAX_ALERT_HISTORY {
                    alerts.remove(0);
                }
                alerts.push(alert.clone());
                drop(alerts);
                last_alerts.insert(key, alert.level);
                emitted.push(alert.clone());
            }
        }

        // Clear resolved alerts
        last_alerts.retain(|key, _| new_alerts.iter().any(|alert| alert.metric == *key));

        emitted
    }

    /// Get all alerts
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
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
        let mut last_alerts = self.last_alerts.lock();
        let mut alerts = self.alerts.lock();
        alerts.clear();
        last_alerts.clear();
    }

    /// Get latest alert count
    pub fn count(&self) -> usize {
        self.alerts.lock().len()
    }
}

impl Clone for AlertingSystem {
    fn clone(&self) -> Self {
        let alerts = self.alerts.lock().clone();
        let last_alerts = self.last_alerts.lock().clone();
        Self {
            config: self.config.clone(),
            alerts: parking_lot::Mutex::new(alerts),
            last_alerts: parking_lot::Mutex::new(last_alerts),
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

    #[test]
    fn an_unchanged_alert_is_not_reemitted() {
        let system = AlertingSystem::new(AlertingConfig::default());
        let metrics = PerformanceMetrics {
            cpu_usage: 95.0,
            ..Default::default()
        };

        assert_eq!(system.check(&metrics).len(), 1);
        assert!(system.check(&metrics).is_empty());
        assert_eq!(system.count(), 1);
    }

    #[test]
    fn resolved_alerts_can_fire_again_and_clear_resets_suppression() {
        let system = AlertingSystem::new(AlertingConfig::default());
        let critical = PerformanceMetrics {
            cpu_usage: 95.0,
            ..Default::default()
        };
        let resolved = PerformanceMetrics::default();

        assert_eq!(system.check(&critical).len(), 1);
        assert!(system.check(&resolved).is_empty());
        assert_eq!(system.check(&critical).len(), 1);
        assert_eq!(system.count(), 2);

        system.clear();
        assert_eq!(system.check(&critical).len(), 1);
        assert_eq!(system.count(), 1);
    }

    #[test]
    fn alert_history_stays_bounded() {
        let system = AlertingSystem::new(AlertingConfig::default());
        let critical = PerformanceMetrics {
            cpu_usage: 95.0,
            ..Default::default()
        };
        let resolved = PerformanceMetrics::default();

        for _ in 0..(MAX_ALERT_HISTORY + 7) {
            system.check(&critical);
            system.check(&resolved);
        }
        system.check(&critical);

        assert_eq!(system.count(), MAX_ALERT_HISTORY);
    }
}
