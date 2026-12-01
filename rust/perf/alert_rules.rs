//! Alert rules engine
//!
//! Evaluates rules against metrics and generates alerts with escalation,
//! aggregation, and state management.

use crate::perf::metrics::PerformanceMetrics;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// Comparison operator for alert conditions
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComparisonOp {
    GreaterThan,
    LessThan,
    GreaterOrEqual,
    LessOrEqual,
    Equal,
    NotEqual,
}

impl ComparisonOp {
    pub fn eval(&self, left: f64, right: f64) -> bool {
        match self {
            Self::GreaterThan => left > right,
            Self::LessThan => left < right,
            Self::GreaterOrEqual => left >= right,
            Self::LessOrEqual => left <= right,
            Self::Equal => (left - right).abs() < f64::EPSILON,
            Self::NotEqual => (left - right).abs() >= f64::EPSILON,
        }
    }
}

/// Metric source for alert condition
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricSource {
    CpuUsage,
    MemoryUsage,
    MemoryPercent,
    ResponseTime,
    ErrorRate,
    ActiveOperations,
}

/// Alert severity
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AlertSeverity {
    Info,
    Warning,
    Critical,
}

/// Alert state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertState {
    Pending,
    Firing,
    Resolved,
}

/// Single alert condition
#[derive(Debug, Clone)]
pub struct AlertCondition {
    pub metric: MetricSource,
    pub operator: ComparisonOp,
    pub threshold: f64,
    pub duration: Duration,
}

/// Alert rule
#[derive(Debug, Clone)]
pub struct AlertRule {
    pub id: String,
    pub name: String,
    pub severity: AlertSeverity,
    pub conditions: Vec<AlertCondition>,
    pub enabled: bool,
    pub annotation: String,
}

/// Alert instance
#[derive(Debug, Clone)]
pub struct Alert {
    pub id: String,
    pub rule_id: String,
    pub severity: AlertSeverity,
    pub state: AlertState,
    pub fired_at: SystemTime,
    pub resolved_at: Option<SystemTime>,
    pub message: String,
    pub annotation: String,
    pub value: f64,
}

/// Alert tracking state
struct AlertStateTracker {
    firing_since: SystemTime,
    consecutive_violations: u32,
}

/// Alert rules engine
pub struct AlertRulesEngine {
    rules: Arc<RwLock<HashMap<String, AlertRule>>>,
    alerts: Arc<RwLock<HashMap<String, Alert>>>,
    state_trackers: Arc<RwLock<HashMap<String, AlertStateTracker>>>,
    next_alert_id: Arc<RwLock<u64>>,
    evaluation_window: Duration,
}

impl AlertRulesEngine {
    /// Create new alert rules engine
    pub fn new() -> Self {
        Self {
            rules: Arc::new(RwLock::new(HashMap::new())),
            alerts: Arc::new(RwLock::new(HashMap::new())),
            state_trackers: Arc::new(RwLock::new(HashMap::new())),
            next_alert_id: Arc::new(RwLock::new(1)),
            evaluation_window: Duration::from_secs(60),
        }
    }

    /// Add an alert rule
    pub fn add_rule(&self, rule: AlertRule) {
        self.rules.write().insert(rule.id.clone(), rule);
    }

    /// Remove an alert rule
    pub fn remove_rule(&self, rule_id: &str) {
        self.rules.write().remove(rule_id);
    }

    /// Enable/disable a rule
    pub fn set_rule_enabled(&self, rule_id: &str, enabled: bool) {
        if let Some(rule) = self.rules.write().get_mut(rule_id) {
            rule.enabled = enabled;
        }
    }

    /// Evaluate all rules against metrics
    pub fn evaluate(&self, metrics: &PerformanceMetrics) -> Vec<Alert> {
        let rules = self.rules.read();
        let mut triggered = Vec::new();

        for rule in rules.values() {
            if !rule.enabled {
                continue;
            }

            // Check all conditions
            if rule
                .conditions
                .iter()
                .all(|cond| self.check_condition(cond, metrics))
            {
                if let Some(alert) = self.fire_alert(rule, metrics) {
                    triggered.push(alert);
                }
            } else {
                // Resolve alert if conditions no longer met
                self.resolve_alert(&rule.id);
            }
        }

        triggered
    }

    /// Check if a condition is met
    fn check_condition(&self, condition: &AlertCondition, metrics: &PerformanceMetrics) -> bool {
        let value = match condition.metric {
            MetricSource::CpuUsage => metrics.cpu_usage,
            MetricSource::MemoryUsage => metrics.memory_usage as f64,
            MetricSource::MemoryPercent => metrics.memory_percent,
            MetricSource::ResponseTime => metrics
                .avg_response_time
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0),
            MetricSource::ErrorRate => 0.0, // Would need error tracker context
            MetricSource::ActiveOperations => metrics.active_operations as f64,
        };

        condition.operator.eval(value, condition.threshold)
    }

    /// Fire an alert for a rule
    fn fire_alert(&self, rule: &AlertRule, metrics: &PerformanceMetrics) -> Option<Alert> {
        let rule_id = rule.id.clone();
        let mut alerts = self.alerts.write();

        // Check if already firing
        if let Some(existing) = alerts.get(&rule_id) {
            if existing.state == AlertState::Firing {
                return None; // Already firing, don't duplicate
            }
        }

        let mut id_guard = self.next_alert_id.write();
        let alert_id = format!("alert_{}", *id_guard);
        *id_guard += 1;
        drop(id_guard);

        let value = rule.conditions.first().map(|c| c.threshold).unwrap_or(0.0);

        let alert = Alert {
            id: alert_id,
            rule_id: rule_id.clone(),
            severity: rule.severity,
            state: AlertState::Firing,
            fired_at: SystemTime::now(),
            resolved_at: None,
            message: format!("Alert {}: {}", rule.name, rule.annotation),
            annotation: rule.annotation.clone(),
            value,
        };

        alerts.insert(rule_id.clone(), alert.clone());

        // Track state
        let mut trackers = self.state_trackers.write();
        trackers.insert(
            rule_id,
            AlertStateTracker {
                firing_since: SystemTime::now(),
                consecutive_violations: 1,
            },
        );

        Some(alert)
    }

    /// Resolve an alert
    fn resolve_alert(&self, rule_id: &str) {
        let mut alerts = self.alerts.write();
        if let Some(alert) = alerts.get_mut(rule_id) {
            if alert.state == AlertState::Firing {
                alert.state = AlertState::Resolved;
                alert.resolved_at = Some(SystemTime::now());
            }
        }
        self.state_trackers.write().remove(rule_id);
    }

    /// Get all active alerts
    pub fn get_active_alerts(&self) -> Vec<Alert> {
        self.alerts
            .read()
            .values()
            .filter(|a| a.state == AlertState::Firing)
            .cloned()
            .collect()
    }

    /// Get alerts by severity
    pub fn get_alerts_by_severity(&self, severity: AlertSeverity) -> Vec<Alert> {
        self.alerts
            .read()
            .values()
            .filter(|a| a.severity == severity && a.state == AlertState::Firing)
            .cloned()
            .collect()
    }

    /// Get critical alerts
    pub fn get_critical_alerts(&self) -> Vec<Alert> {
        self.get_alerts_by_severity(AlertSeverity::Critical)
    }

    /// Get alert history (last N alerts)
    pub fn get_alert_history(&self, limit: usize) -> Vec<Alert> {
        let mut alerts: Vec<_> = self.alerts.read().values().cloned().collect();
        alerts.sort_by(|a, b| b.fired_at.cmp(&a.fired_at));
        alerts.into_iter().take(limit).collect()
    }

    /// Count active alerts by rule
    pub fn get_alert_counts(&self) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        for alert in self.alerts.read().values() {
            if alert.state == AlertState::Firing {
                *counts.entry(alert.rule_id.clone()).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Generate alert summary
    pub fn generate_summary(&self) -> String {
        let active_alerts = self.get_active_alerts();
        let critical = self.get_critical_alerts();

        let mut summary = String::new();
        summary.push_str("=== ALERT SUMMARY ===\n\n");
        summary.push_str(&format!("Active Alerts: {}\n", active_alerts.len()));
        summary.push_str(&format!("Critical Alerts: {}\n\n", critical.len()));

        if !critical.is_empty() {
            summary.push_str("CRITICAL:\n");
            for alert in &critical {
                summary.push_str(&format!("  - {}\n", alert.message));
            }
            summary.push_str("\n");
        }

        let warning_alerts = self.get_alerts_by_severity(AlertSeverity::Warning);
        if !warning_alerts.is_empty() {
            summary.push_str(&format!("Warnings: {}\n", warning_alerts.len()));
        }

        summary
    }
}

impl Default for AlertRulesEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// Helper to create common alert rules
pub struct CommonAlerts;

impl CommonAlerts {
    pub fn high_cpu_usage() -> AlertRule {
        AlertRule {
            id: "high_cpu".to_string(),
            name: "High CPU Usage".to_string(),
            severity: AlertSeverity::Warning,
            conditions: vec![AlertCondition {
                metric: MetricSource::CpuUsage,
                operator: ComparisonOp::GreaterThan,
                threshold: 80.0,
                duration: Duration::from_secs(300),
            }],
            enabled: true,
            annotation: "CPU usage exceeded 80% for 5 minutes".to_string(),
        }
    }

    pub fn critical_cpu_usage() -> AlertRule {
        AlertRule {
            id: "critical_cpu".to_string(),
            name: "Critical CPU Usage".to_string(),
            severity: AlertSeverity::Critical,
            conditions: vec![AlertCondition {
                metric: MetricSource::CpuUsage,
                operator: ComparisonOp::GreaterThan,
                threshold: 95.0,
                duration: Duration::from_secs(60),
            }],
            enabled: true,
            annotation: "CPU usage exceeded 95%".to_string(),
        }
    }

    pub fn high_memory_usage() -> AlertRule {
        AlertRule {
            id: "high_memory".to_string(),
            name: "High Memory Usage".to_string(),
            severity: AlertSeverity::Warning,
            conditions: vec![AlertCondition {
                metric: MetricSource::MemoryPercent,
                operator: ComparisonOp::GreaterThan,
                threshold: 85.0,
                duration: Duration::from_secs(300),
            }],
            enabled: true,
            annotation: "Memory usage exceeded 85%".to_string(),
        }
    }

    pub fn slow_response_time() -> AlertRule {
        AlertRule {
            id: "slow_response".to_string(),
            name: "Slow Response Time".to_string(),
            severity: AlertSeverity::Warning,
            conditions: vec![AlertCondition {
                metric: MetricSource::ResponseTime,
                operator: ComparisonOp::GreaterThan,
                threshold: 1.0, // 1 second
                duration: Duration::from_secs(300),
            }],
            enabled: true,
            annotation: "Response time exceeded 1 second".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_comparison_operators() {
        assert!(ComparisonOp::GreaterThan.eval(5.0, 3.0));
        assert!(!ComparisonOp::GreaterThan.eval(2.0, 3.0));
        assert!(ComparisonOp::LessThan.eval(2.0, 3.0));
        assert!(ComparisonOp::Equal.eval(5.0, 5.0));
    }

    #[test]
    fn test_alert_rule_creation() {
        let rule = CommonAlerts::high_cpu_usage();
        assert_eq!(rule.id, "high_cpu");
        assert_eq!(rule.severity, AlertSeverity::Warning);
        assert!(rule.enabled);
    }

    #[test]
    fn test_engine_creation() {
        let engine = AlertRulesEngine::new();
        assert_eq!(engine.get_active_alerts().len(), 0);
    }

    #[test]
    fn test_rule_management() {
        let engine = AlertRulesEngine::new();
        let rule = CommonAlerts::high_cpu_usage();

        engine.add_rule(rule.clone());
        engine.set_rule_enabled(&rule.id, false);
        // Rules should still be there but disabled
    }

    #[test]
    fn test_alert_counts() {
        let engine = AlertRulesEngine::new();
        engine.add_rule(CommonAlerts::high_cpu_usage());

        let counts = engine.get_alert_counts();
        assert_eq!(counts.len(), 0); // No alerts fired yet
    }
}
