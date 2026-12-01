//! Agent diagnostics and reporting system
//!
//! Provides comprehensive diagnostic reports combining lifecycle state,
//! execution metrics, health status, and actionable recommendations.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::agent_execution::{AgentExecutionContext, ResourceLimitExceeded};
use crate::agent_health::{HealthStatus, Severity};
use crate::agent_lifecycle::AgentLifecycleState;
use crate::agent_metrics::{AgentSystemSummary, MetricsSnapshot};

/// Export format for diagnostics
#[derive(Clone, Copy, Debug)]
pub enum ExportFormat {
    Json,
    Prometheus,
    Text,
}

/// Complete diagnostic report for an agent
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentDiagnostics {
    pub agent_id: String,
    pub agent_type: String,
    pub session_id: String,

    // State
    pub lifecycle_state: String,
    pub is_running: bool,
    pub uptime: u64, // seconds

    // Metrics
    pub metrics: MetricsSnapshot,

    // Health
    pub health_score: f64,
    pub health_issues: Vec<HealthIssue>,

    // Resource status
    pub resource_warnings: Vec<String>,
    pub resource_critical: Vec<String>,

    // Recommendations
    pub recommendations: Vec<String>,

    // Timestamp
    pub generated_at: Instant,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HealthIssue {
    pub check_name: String,
    pub severity: String,
    pub message: String,
}

impl AgentDiagnostics {
    pub fn new(
        agent_id: String,
        agent_type: String,
        session_id: String,
        lifecycle_state: AgentLifecycleState,
        metrics: MetricsSnapshot,
        health: HealthStatus,
        context: Option<&AgentExecutionContext>,
    ) -> Self {
        let mut diagnostics = Self {
            agent_id: agent_id.clone(),
            agent_type,
            session_id,
            lifecycle_state: lifecycle_state.as_str().to_string(),
            is_running: lifecycle_state.is_active(),
            uptime: metrics.total_duration.as_secs(),
            metrics,
            health_score: health.overall_score,
            health_issues: health
                .checks
                .iter()
                .filter(|c| !c.passed)
                .map(|c| HealthIssue {
                    check_name: c.check_name.clone(),
                    severity: c.severity.as_str().to_string(),
                    message: c.message.clone(),
                })
                .collect(),
            resource_warnings: Vec::new(),
            resource_critical: Vec::new(),
            recommendations: Vec::new(),
            generated_at: Instant::now(),
        };

        // Analyze context if available
        if let Some(ctx) = context {
            if let Ok(limit_check) = ctx.check_limits() {
                for violation in &limit_check.critical_violations {
                    diagnostics.resource_critical.push(violation.message());
                }
                for warning in &limit_check.warnings {
                    diagnostics.resource_warnings.push(warning.message());
                }
            }
        }

        // Generate recommendations
        diagnostics.recommendations = diagnostics.generate_recommendations();

        diagnostics
    }

    fn generate_recommendations(&self) -> Vec<String> {
        let mut recs = Vec::new();

        // Health-based recommendations
        if self.health_score < 50.0 {
            recs.push("Agent health is poor. Consider restarting or investigating errors.".to_string());
        } else if self.health_score < 80.0 {
            recs.push("Agent health is degraded. Monitor closely for further issues.".to_string());
        }

        // Metrics-based recommendations
        if self.metrics.turn_success_rate < 50.0 {
            recs.push("Low turn success rate. Review recent failures and adjust strategy.".to_string());
        }

        if self.metrics.tool_success_rate < 70.0 {
            recs.push("Tool execution failures are high. Check tool availability and permissions.".to_string());
        }

        if self.metrics.recovery_rate < 50.0 && self.metrics.recovery_attempts > 0 {
            recs.push("Low recovery success rate. Review error handling strategy.".to_string());
        }

        // Resource-based recommendations
        if !self.resource_critical.is_empty() {
            recs.push("Critical resource limits exceeded. Agent may be stopped automatically.".to_string());
        } else if !self.resource_warnings.is_empty() {
            recs.push("Approaching resource limits. Consider optimizing or increasing limits.".to_string());
        }

        // Token usage recommendations
        let token_ratio = if self.metrics.input_tokens > 0 {
            self.metrics.output_tokens as f64 / self.metrics.input_tokens as f64
        } else {
            0.0
        };

        if token_ratio < 0.1 && self.metrics.total_turns > 5 {
            recs.push("Low output/input token ratio. Agent may be over-thinking or stuck.".to_string());
        }

        // Error recommendations
        if self.metrics.error_count > 10 {
            recs.push(format!(
                "High error count ({}). Review error patterns and root causes.",
                self.metrics.error_count
            ));
        }

        // State-based recommendations
        if self.lifecycle_state == "paused" {
            recs.push("Agent is paused. Resume when ready to continue execution.".to_string());
        }

        if recs.is_empty() {
            recs.push("Agent is operating normally. Continue monitoring.".to_string());
        }

        recs
    }

    pub fn to_text(&self) -> String {
        let mut output = String::new();

        output.push_str(&format!("=== Agent Diagnostics: {} ===\n", self.agent_id));
        output.push_str(&format!("Type: {}\n", self.agent_type));
        output.push_str(&format!("Session: {}\n", self.session_id));
        output.push_str(&format!("State: {}\n", self.lifecycle_state));
        output.push_str(&format!("Uptime: {}s\n\n", self.uptime));

        output.push_str(&format!("Health Score: {:.1}/100\n", self.health_score));
        if !self.health_issues.is_empty() {
            output.push_str("Health Issues:\n");
            for issue in &self.health_issues {
                output.push_str(&format!("  [{}] {}: {}\n", issue.severity, issue.check_name, issue.message));
            }
            output.push('\n');
        }

        output.push_str("Execution Metrics:\n");
        output.push_str(&format!("  Turns: {} ({:.1}% success)\n", self.metrics.total_turns, self.metrics.turn_success_rate));
        output.push_str(&format!("  Tool Calls: {} ({:.1}% success)\n", self.metrics.total_tool_calls, self.metrics.tool_success_rate));
        output.push_str(&format!("  Tokens: {} ({}in/{}out)\n", self.metrics.total_tokens, self.metrics.input_tokens, self.metrics.output_tokens));
        output.push_str(&format!("  Errors: {} ({}% recovery)\n\n", self.metrics.error_count, self.metrics.recovery_rate));

        if !self.resource_critical.is_empty() {
            output.push_str("CRITICAL Resource Issues:\n");
            for issue in &self.resource_critical {
                output.push_str(&format!("  - {}\n", issue));
            }
            output.push('\n');
        }

        if !self.resource_warnings.is_empty() {
            output.push_str("Resource Warnings:\n");
            for warning in &self.resource_warnings {
                output.push_str(&format!("  - {}\n", warning));
            }
            output.push('\n');
        }

        output.push_str("Recommendations:\n");
        for (i, rec) in self.recommendations.iter().enumerate() {
            output.push_str(&format!("  {}. {}\n", i + 1, rec));
        }

        output
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn to_prometheus(&self) -> String {
        let mut output = String::new();

        // Metrics in Prometheus format
        output.push_str(&format!(
            "# HELP agent_health_score Agent health score (0-100)\n\
             # TYPE agent_health_score gauge\n\
             agent_health_score{{agent_id=\"{}\",agent_type=\"{}\"}} {}\n\n",
            self.agent_id, self.agent_type, self.health_score
        ));

        output.push_str(&format!(
            "# HELP agent_turns_total Total number of turns\n\
             # TYPE agent_turns_total counter\n\
             agent_turns_total{{agent_id=\"{}\",agent_type=\"{}\"}} {}\n\n",
            self.agent_id, self.agent_type, self.metrics.total_turns
        ));

        output.push_str(&format!(
            "# HELP agent_tool_calls_total Total number of tool calls\n\
             # TYPE agent_tool_calls_total counter\n\
             agent_tool_calls_total{{agent_id=\"{}\",agent_type=\"{}\"}} {}\n\n",
            self.agent_id, self.agent_type, self.metrics.total_tool_calls
        ));

        output.push_str(&format!(
            "# HELP agent_tokens_total Total tokens used\n\
             # TYPE agent_tokens_total counter\n\
             agent_tokens_total{{agent_id=\"{}\",agent_type=\"{}\",direction=\"input\"}} {}\n\
             agent_tokens_total{{agent_id=\"{}\",agent_type=\"{}\",direction=\"output\"}} {}\n\n",
            self.agent_id, self.agent_type, self.metrics.input_tokens,
            self.agent_id, self.agent_type, self.metrics.output_tokens
        ));

        output.push_str(&format!(
            "# HELP agent_errors_total Total number of errors\n\
             # TYPE agent_errors_total counter\n\
             agent_errors_total{{agent_id=\"{}\",agent_type=\"{}\"}} {}\n\n",
            self.agent_id, self.agent_type, self.metrics.error_count
        ));

        output.push_str(&format!(
            "# HELP agent_success_rate Success rate percentage\n\
             # TYPE agent_success_rate gauge\n\
             agent_success_rate{{agent_id=\"{}\",agent_type=\"{}\",metric=\"turns\"}} {}\n\
             agent_success_rate{{agent_id=\"{}\",agent_type=\"{}\",metric=\"tools\"}} {}\n\n",
            self.agent_id, self.agent_type, self.metrics.turn_success_rate,
            self.agent_id, self.agent_type, self.metrics.tool_success_rate
        ));

        output
    }
}

/// Diagnostic reporter for the agent system
pub struct DiagnosticReporter {
    // Could hold references to lifecycle manager, metrics collector, etc.
}

impl DiagnosticReporter {
    pub fn new() -> Self {
        Self {}
    }

    pub fn generate_system_summary(
        &self,
        summary: &AgentSystemSummary,
    ) -> String {
        format!(
            "=== Agent System Summary ===\n\
             Total Agents: {}\n\
             Active: {}\n\
             Failed: {}\n\
             \n\
             Total Tool Calls: {}\n\
             Total Tokens: {}\n\
             Total Errors: {}\n\
             \n\
             Average Success Rate: {:.1}%\n\
             System Health Score: {}/100\n",
            summary.total_agents,
            summary.active_agents,
            summary.failed_agents,
            summary.total_tool_calls,
            summary.total_tokens,
            summary.total_errors,
            summary.avg_success_rate,
            summary.system_health_score()
        )
    }

    pub fn export(
        &self,
        diagnostics: &AgentDiagnostics,
        format: ExportFormat,
    ) -> Result<String, String> {
        match format {
            ExportFormat::Json => diagnostics.to_json().map_err(|e| e.to_string()),
            ExportFormat::Prometheus => Ok(diagnostics.to_prometheus()),
            ExportFormat::Text => Ok(diagnostics.to_text()),
        }
    }
}

impl Default for DiagnosticReporter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_health::HealthCheckResult;

    #[test]
    fn test_diagnostics_creation() {
        let metrics = MetricsSnapshot::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
        );

        let health = HealthStatus::new(vec![
            HealthCheckResult::ok("check1", "ok"),
        ]);

        let diagnostics = AgentDiagnostics::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
            AgentLifecycleState::Running,
            metrics,
            health,
            None,
        );

        assert_eq!(diagnostics.agent_id, "agent1");
        assert!(diagnostics.is_running);
        assert!(!diagnostics.recommendations.is_empty());
    }

    #[test]
    fn test_text_export() {
        let metrics = MetricsSnapshot::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
        );

        let health = HealthStatus::new(vec![]);

        let diagnostics = AgentDiagnostics::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
            AgentLifecycleState::Running,
            metrics,
            health,
            None,
        );

        let text = diagnostics.to_text();
        assert!(text.contains("Agent Diagnostics"));
        assert!(text.contains("agent1"));
    }

    #[test]
    fn test_json_export() {
        let metrics = MetricsSnapshot::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
        );

        let health = HealthStatus::new(vec![]);

        let diagnostics = AgentDiagnostics::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
            AgentLifecycleState::Running,
            metrics,
            health,
            None,
        );

        let json = diagnostics.to_json().unwrap();
        assert!(json.contains("agent_id"));
        assert!(json.contains("agent1"));
    }

    #[test]
    fn test_prometheus_export() {
        let metrics = MetricsSnapshot::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
        );

        let health = HealthStatus::new(vec![]);

        let diagnostics = AgentDiagnostics::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
            AgentLifecycleState::Running,
            metrics,
            health,
            None,
        );

        let prom = diagnostics.to_prometheus();
        assert!(prom.contains("agent_health_score"));
        assert!(prom.contains("agent_turns_total"));
    }

    #[test]
    fn test_recommendations() {
        let mut metrics = MetricsSnapshot::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
        );

        // Set up poor metrics
        metrics.total_turns = 10;
        metrics.successful_turns = 2;
        metrics.turn_success_rate = 20.0;

        let health = HealthStatus::new(vec![
            HealthCheckResult::error("test", "test error"),
        ]);

        let diagnostics = AgentDiagnostics::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
            AgentLifecycleState::Running,
            metrics,
            health,
            None,
        );

        assert!(!diagnostics.recommendations.is_empty());
        assert!(diagnostics.recommendations.iter().any(|r| r.contains("success rate")));
    }
}
