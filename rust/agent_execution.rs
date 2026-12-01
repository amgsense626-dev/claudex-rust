//! Agent execution management system
//!
//! Manages execution context, resource limits, timeouts, and cancellation
//! for agent runs. Provides enforcement and monitoring of resource usage.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// Resource usage limits for an agent
#[derive(Clone, Debug)]
pub struct ResourceLimits {
    /// Maximum number of turns (model calls)
    pub max_turns: Option<u32>,
    /// Maximum number of tool calls
    pub max_tool_calls: Option<u32>,
    /// Maximum input tokens
    pub max_input_tokens: Option<u64>,
    /// Maximum output tokens
    pub max_output_tokens: Option<u64>,
    /// Maximum total execution time
    pub max_duration: Option<Duration>,
    /// Maximum memory usage in MB
    pub max_memory_mb: Option<u64>,
    /// Timeout for individual tool calls
    pub tool_timeout: Duration,
}

impl ResourceLimits {
    pub fn default() -> Self {
        Self {
            max_turns: Some(100),
            max_tool_calls: Some(500),
            max_input_tokens: Some(400_000),
            max_output_tokens: Some(16_000),
            max_duration: Some(Duration::from_secs(3600)), // 1 hour
            max_memory_mb: Some(2048),
            tool_timeout: Duration::from_secs(300), // 5 minutes
        }
    }

    pub fn unlimited() -> Self {
        Self {
            max_turns: None,
            max_tool_calls: None,
            max_input_tokens: None,
            max_output_tokens: None,
            max_duration: None,
            max_memory_mb: None,
            tool_timeout: Duration::from_secs(600),
        }
    }

    pub fn strict() -> Self {
        Self {
            max_turns: Some(10),
            max_tool_calls: Some(50),
            max_input_tokens: Some(100_000),
            max_output_tokens: Some(4_000),
            max_duration: Some(Duration::from_secs(300)),
            max_memory_mb: Some(512),
            tool_timeout: Duration::from_secs(60),
        }
    }
}

/// Current resource usage
#[derive(Clone, Debug, Default)]
pub struct ResourceUsage {
    pub turns: u32,
    pub tool_calls: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub elapsed: Duration,
    pub peak_memory_mb: u64,
}

impl ResourceUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    pub fn total_turns_and_calls(&self) -> u32 {
        self.turns + self.tool_calls
    }
}

/// Resource limit that was exceeded
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceLimitExceeded {
    MaxTurns { limit: u32, used: u32 },
    MaxToolCalls { limit: u32, used: u32 },
    MaxInputTokens { limit: u64, used: u64 },
    MaxOutputTokens { limit: u64, used: u64 },
    MaxDuration { limit: Duration, used: Duration },
    MaxMemory { limit: u64, used: u64 },
}

impl ResourceLimitExceeded {
    pub fn is_critical(&self) -> bool {
        matches!(
            self,
            Self::MaxDuration { .. } | Self::MaxMemory { .. }
        )
    }

    pub fn message(&self) -> String {
        match self {
            Self::MaxTurns { limit, used } => {
                format!("Maximum turns exceeded: {} > {}", used, limit)
            }
            Self::MaxToolCalls { limit, used } => {
                format!("Maximum tool calls exceeded: {} > {}", used, limit)
            }
            Self::MaxInputTokens { limit, used } => {
                format!("Maximum input tokens exceeded: {} > {}", used, limit)
            }
            Self::MaxOutputTokens { limit, used } => {
                format!("Maximum output tokens exceeded: {} > {}", used, limit)
            }
            Self::MaxDuration { limit, used } => {
                format!("Maximum duration exceeded: {:?} > {:?}", used, limit)
            }
            Self::MaxMemory { limit, used } => {
                format!("Maximum memory exceeded: {}MB > {}MB", used, limit)
            }
        }
    }

    /// Percentage of limit used (0-100)
    pub fn usage_percent(&self) -> u32 {
        match self {
            Self::MaxTurns { limit, used } => ((*used as f64 / *limit as f64) * 100.0) as u32,
            Self::MaxToolCalls { limit, used } => ((*used as f64 / *limit as f64) * 100.0) as u32,
            Self::MaxInputTokens { limit, used } => ((*used as f64 / *limit as f64) * 100.0) as u32,
            Self::MaxOutputTokens { limit, used } => ((*used as f64 / *limit as f64) * 100.0) as u32,
            Self::MaxDuration { limit, used } => {
                ((used.as_secs_f64() / limit.as_secs_f64()) * 100.0) as u32
            }
            Self::MaxMemory { limit, used } => ((*used as f64 / *limit as f64) * 100.0) as u32,
        }
    }
}

/// Resource limit check result
#[derive(Clone, Debug)]
pub struct LimitCheck {
    pub passed: bool,
    pub critical_violations: Vec<ResourceLimitExceeded>,
    pub warnings: Vec<ResourceLimitExceeded>,
    pub headroom: BTreeMap<String, u32>, // percentage of limit remaining
}

impl LimitCheck {
    pub fn is_ok(&self) -> bool {
        self.passed && self.critical_violations.is_empty()
    }

    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }

    pub fn should_stop(&self) -> bool {
        !self.critical_violations.is_empty()
    }
}

/// Tool execution strategy
#[derive(Clone, Debug)]
pub enum ToolExecutionStrategy {
    /// Execute tools sequentially
    Sequential,
    /// Execute up to N tools in parallel
    Parallel { max_concurrent: usize },
    /// Priority queue-based execution
    Priority { queue_size: usize },
}

impl Default for ToolExecutionStrategy {
    fn default() -> Self {
        Self::Sequential
    }
}

/// Execution context for an agent run
pub struct AgentExecutionContext {
    pub agent_id: String,
    pub agent_type: String,
    pub session_id: String,

    // Resource management
    pub limits: ResourceLimits,
    pub usage: ResourceUsage,
    pub start_time: Instant,

    // Execution control
    pub cancelled: Arc<std::sync::atomic::AtomicBool>,
    pub deadline: Option<Instant>,

    // Monitoring
    pub metrics: Arc<std::sync::Mutex<ExecutionMetrics>>,

    // Tool execution
    pub tool_strategy: ToolExecutionStrategy,
}

/// Metrics tracked during execution
#[derive(Clone, Debug, Default)]
pub struct ExecutionMetrics {
    pub turns_completed: u32,
    pub tool_calls_attempted: u32,
    pub tool_calls_succeeded: u32,
    pub tool_calls_failed: u32,
    pub errors_encountered: u32,
    pub recoveries_attempted: u32,
    pub recoveries_succeeded: u32,
}

impl AgentExecutionContext {
    pub fn new(
        agent_id: String,
        agent_type: String,
        session_id: String,
        limits: ResourceLimits,
    ) -> Self {
        Self {
            agent_id,
            agent_type,
            session_id,
            limits,
            usage: ResourceUsage::default(),
            start_time: Instant::now(),
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            deadline: None,
            metrics: Arc::new(std::sync::Mutex::new(ExecutionMetrics::default())),
            tool_strategy: ToolExecutionStrategy::default(),
        }
    }

    /// Check if execution has been cancelled
    pub fn is_cancelled(&self) -> bool {
        self.cancelled
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Request cancellation
    pub fn request_cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Check if deadline has passed
    pub fn is_deadline_exceeded(&self) -> bool {
        self.deadline
            .map(|d| Instant::now() > d)
            .unwrap_or(false)
    }

    /// Set execution deadline
    pub fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }

    /// Set execution timeout
    pub fn set_timeout(&mut self, duration: Duration) {
        self.deadline = Some(Instant::now() + duration);
    }

    /// Time remaining until deadline
    pub fn time_remaining(&self) -> Option<Duration> {
        self.deadline.and_then(|d| {
            let remaining = d.checked_duration_since(Instant::now());
            remaining.or_else(|| Some(Duration::ZERO))
        })
    }

    /// Check resource limits
    pub fn check_limits(&self) -> Result<LimitCheck> {
        let mut critical = Vec::new();
        let mut warnings = Vec::new();
        let mut headroom = BTreeMap::new();

        // Check turns
        if let Some(limit) = self.limits.max_turns {
            if self.usage.turns > limit {
                critical.push(ResourceLimitExceeded::MaxTurns {
                    limit,
                    used: self.usage.turns,
                });
            } else {
                let used_pct = (self.usage.turns as f64 / limit as f64) * 100.0;
                headroom.insert("turns".to_string(), (100.0 - used_pct) as u32);
                if used_pct > 80.0 {
                    warnings.push(ResourceLimitExceeded::MaxTurns {
                        limit,
                        used: self.usage.turns,
                    });
                }
            }
        }

        // Check tool calls
        if let Some(limit) = self.limits.max_tool_calls {
            if self.usage.tool_calls > limit {
                critical.push(ResourceLimitExceeded::MaxToolCalls {
                    limit,
                    used: self.usage.tool_calls,
                });
            } else {
                let used_pct = (self.usage.tool_calls as f64 / limit as f64) * 100.0;
                headroom.insert("tool_calls".to_string(), (100.0 - used_pct) as u32);
                if used_pct > 80.0 {
                    warnings.push(ResourceLimitExceeded::MaxToolCalls {
                        limit,
                        used: self.usage.tool_calls,
                    });
                }
            }
        }

        // Check input tokens
        if let Some(limit) = self.limits.max_input_tokens {
            if self.usage.input_tokens > limit {
                critical.push(ResourceLimitExceeded::MaxInputTokens {
                    limit,
                    used: self.usage.input_tokens,
                });
            } else {
                let used_pct = (self.usage.input_tokens as f64 / limit as f64) * 100.0;
                headroom.insert("input_tokens".to_string(), (100.0 - used_pct) as u32);
                if used_pct > 80.0 {
                    warnings.push(ResourceLimitExceeded::MaxInputTokens {
                        limit,
                        used: self.usage.input_tokens,
                    });
                }
            }
        }

        // Check output tokens
        if let Some(limit) = self.limits.max_output_tokens {
            if self.usage.output_tokens > limit {
                critical.push(ResourceLimitExceeded::MaxOutputTokens {
                    limit,
                    used: self.usage.output_tokens,
                });
            } else {
                let used_pct = (self.usage.output_tokens as f64 / limit as f64) * 100.0;
                headroom.insert("output_tokens".to_string(), (100.0 - used_pct) as u32);
                if used_pct > 80.0 {
                    warnings.push(ResourceLimitExceeded::MaxOutputTokens {
                        limit,
                        used: self.usage.output_tokens,
                    });
                }
            }
        }

        // Check duration
        self.usage.elapsed = self.start_time.elapsed();
        if let Some(limit) = self.limits.max_duration {
            if self.usage.elapsed > limit {
                critical.push(ResourceLimitExceeded::MaxDuration {
                    limit,
                    used: self.usage.elapsed,
                });
            } else {
                let remaining_ms = (limit.as_millis() as f64 - self.usage.elapsed.as_millis() as f64)
                    / limit.as_millis() as f64
                    * 100.0;
                headroom.insert("duration".to_string(), remaining_ms as u32);
                if remaining_ms < 20.0 {
                    warnings.push(ResourceLimitExceeded::MaxDuration {
                        limit,
                        used: self.usage.elapsed,
                    });
                }
            }
        }

        // Check memory
        let current_memory = get_current_memory_mb();
        self.usage.peak_memory_mb = self.usage.peak_memory_mb.max(current_memory);

        if let Some(limit) = self.limits.max_memory_mb {
            if self.usage.peak_memory_mb > limit {
                critical.push(ResourceLimitExceeded::MaxMemory {
                    limit,
                    used: self.usage.peak_memory_mb,
                });
            } else {
                let used_pct = (self.usage.peak_memory_mb as f64 / limit as f64) * 100.0;
                headroom.insert("memory".to_string(), (100.0 - used_pct) as u32);
                if used_pct > 80.0 {
                    warnings.push(ResourceLimitExceeded::MaxMemory {
                        limit,
                        used: self.usage.peak_memory_mb,
                    });
                }
            }
        }

        Ok(LimitCheck {
            passed: critical.is_empty(),
            critical_violations: critical,
            warnings,
            headroom,
        })
    }

    /// Record a completed turn
    pub fn record_turn(&mut self, tokens_in: u64, tokens_out: u64) {
        self.usage.turns += 1;
        self.usage.input_tokens += tokens_in;
        self.usage.output_tokens += tokens_out;

        if let Ok(mut metrics) = self.metrics.lock() {
            metrics.turns_completed += 1;
        }
    }

    /// Record a tool call attempt
    pub fn record_tool_call(&mut self, success: bool) {
        self.usage.tool_calls += 1;

        if let Ok(mut metrics) = self.metrics.lock() {
            metrics.tool_calls_attempted += 1;
            if success {
                metrics.tool_calls_succeeded += 1;
            } else {
                metrics.tool_calls_failed += 1;
            }
        }
    }

    /// Record an error
    pub fn record_error(&self) {
        if let Ok(mut metrics) = self.metrics.lock() {
            metrics.errors_encountered += 1;
        }
    }

    /// Record recovery attempt
    pub fn record_recovery_attempt(&self, success: bool) {
        if let Ok(mut metrics) = self.metrics.lock() {
            metrics.recoveries_attempted += 1;
            if success {
                metrics.recoveries_succeeded += 1;
            }
        }
    }
}

/// Get current process memory usage in MB
fn get_current_memory_mb() -> u64 {
    // This is a placeholder; in production, use proper memory measurement
    // For Linux: read from /proc/self/status
    // For Windows: use GetProcessMemoryInfo via winapi
    // For macOS: use task_info
    0 // Placeholder
}

/// Executor for agent runs with resource management
pub struct AgentExecutor {
    contexts: BTreeMap<String, AgentExecutionContext>,
}

impl AgentExecutor {
    pub fn new() -> Self {
        Self {
            contexts: BTreeMap::new(),
        }
    }

    /// Start new execution context
    pub fn start(
        &mut self,
        agent_id: String,
        agent_type: String,
        session_id: String,
        limits: ResourceLimits,
    ) -> Result<Arc<AgentExecutionContext>> {
        if self.contexts.contains_key(&agent_id) {
            bail!("Execution context already exists for agent {}", agent_id);
        }

        let context = Arc::new(AgentExecutionContext::new(
            agent_id.clone(),
            agent_type,
            session_id,
            limits,
        ));

        self.contexts.insert(agent_id, (*context).clone());
        Ok(context)
    }

    /// Get execution context
    pub fn get(&self, agent_id: &str) -> Option<AgentExecutionContext> {
        self.contexts.get(agent_id).cloned()
    }

    /// Remove context
    pub fn remove(&mut self, agent_id: &str) -> Option<AgentExecutionContext> {
        self.contexts.remove(agent_id)
    }

    /// Cancel agent execution
    pub fn cancel(&self, agent_id: &str) -> Result<()> {
        let context = self
            .contexts
            .get(agent_id)
            .with_context(|| format!("Agent {} not found", agent_id))?;

        context.request_cancel();
        Ok(())
    }

    /// Get all active contexts
    pub fn active_contexts(&self) -> Vec<String> {
        self.contexts.keys().cloned().collect()
    }

    /// Count of active contexts
    pub fn active_count(&self) -> usize {
        self.contexts.len()
    }
}

impl Clone for AgentExecutionContext {
    fn clone(&self) -> Self {
        Self {
            agent_id: self.agent_id.clone(),
            agent_type: self.agent_type.clone(),
            session_id: self.session_id.clone(),
            limits: self.limits.clone(),
            usage: self.usage.clone(),
            start_time: self.start_time,
            cancelled: Arc::clone(&self.cancelled),
            deadline: self.deadline,
            metrics: Arc::clone(&self.metrics),
            tool_strategy: self.tool_strategy.clone(),
        }
    }
}

impl Default for AgentExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resource_limits_presets() {
        let default = ResourceLimits::default();
        assert!(default.max_turns.is_some());
        assert!(default.max_duration.is_some());

        let unlimited = ResourceLimits::unlimited();
        assert!(unlimited.max_turns.is_none());
        assert!(unlimited.max_duration.is_none());

        let strict = ResourceLimits::strict();
        assert!(strict.max_turns.is_some());
        assert!(strict.max_turns.unwrap() < default.max_turns.unwrap());
    }

    #[test]
    fn test_resource_usage() {
        let usage = ResourceUsage {
            input_tokens: 100,
            output_tokens: 50,
            ..Default::default()
        };

        assert_eq!(usage.total_tokens(), 150);
    }

    #[test]
    fn test_limit_exceeded_messages() {
        let exceeded = ResourceLimitExceeded::MaxTurns {
            limit: 10,
            used: 15,
        };
        let msg = exceeded.message();
        assert!(msg.contains("15"));
        assert!(msg.contains("10"));
    }

    #[test]
    fn test_execution_context_creation() {
        let ctx = AgentExecutionContext::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
            ResourceLimits::default(),
        );

        assert_eq!(ctx.agent_id, "agent1");
        assert!(!ctx.is_cancelled());
        assert!(!ctx.is_deadline_exceeded());
    }

    #[test]
    fn test_cancellation() {
        let ctx = AgentExecutionContext::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
            ResourceLimits::default(),
        );

        assert!(!ctx.is_cancelled());
        ctx.request_cancel();
        assert!(ctx.is_cancelled());
    }

    #[test]
    fn test_timeout() {
        let mut ctx = AgentExecutionContext::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
            ResourceLimits::default(),
        );

        ctx.set_timeout(Duration::from_secs(5));
        assert!(ctx.deadline.is_some());
        assert!(!ctx.is_deadline_exceeded());
    }

    #[test]
    fn test_limit_check() {
        let mut ctx = AgentExecutionContext::new(
            "agent1".to_string(),
            "general-purpose".to_string(),
            "session1".to_string(),
            ResourceLimits {
                max_turns: Some(10),
                ..ResourceLimits::default()
            },
        );

        ctx.usage.turns = 5;
        let check = ctx.check_limits().unwrap();
        assert!(check.is_ok());

        ctx.usage.turns = 15;
        let check = ctx.check_limits().unwrap();
        assert!(!check.is_ok());
        assert!(!check.critical_violations.is_empty());
    }

    #[test]
    fn test_executor() {
        let mut executor = AgentExecutor::new();

        let ctx = executor
            .start(
                "agent1".to_string(),
                "general-purpose".to_string(),
                "session1".to_string(),
                ResourceLimits::default(),
            )
            .unwrap();

        assert_eq!(executor.active_count(), 1);
        assert_eq!(executor.active_contexts(), vec!["agent1"]);

        executor.cancel("agent1").unwrap();
        assert!(ctx.is_cancelled());

        executor.remove("agent1");
        assert_eq!(executor.active_count(), 0);
    }
}
