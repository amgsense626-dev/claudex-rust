//! Error tracking system
//!
//! Tracks, categorizes, and aggregates errors with rates, frequencies,
//! and patterns for monitoring and debugging.

use parking_lot::RwLock;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// Error category for classification
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub enum ErrorCategory {
    /// API request error
    ApiError,
    /// Network/connection error
    NetworkError,
    /// Validation error
    ValidationError,
    /// Resource not found
    NotFound,
    /// Unauthorized access
    Unauthorized,
    /// Rate limit exceeded
    RateLimit,
    /// Internal server error
    InternalError,
    /// Timeout
    Timeout,
    /// Database error
    DatabaseError,
    /// Parse/serialization error
    ParseError,
    /// I/O error
    IOError,
    /// Unknown/other error
    Unknown,
}

impl fmt::Display for ErrorCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApiError => write!(f, "api_error"),
            Self::NetworkError => write!(f, "network_error"),
            Self::ValidationError => write!(f, "validation_error"),
            Self::NotFound => write!(f, "not_found"),
            Self::Unauthorized => write!(f, "unauthorized"),
            Self::RateLimit => write!(f, "rate_limit"),
            Self::InternalError => write!(f, "internal_error"),
            Self::Timeout => write!(f, "timeout"),
            Self::DatabaseError => write!(f, "database_error"),
            Self::ParseError => write!(f, "parse_error"),
            Self::IOError => write!(f, "io_error"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

/// Severity level
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ErrorSeverity {
    Info,
    Warning,
    Critical,
}

/// Single error record
#[derive(Debug, Clone)]
pub struct ErrorRecord {
    pub id: u64,
    pub timestamp: SystemTime,
    pub category: ErrorCategory,
    pub severity: ErrorSeverity,
    pub message: String,
    pub stack_trace: Option<String>,
    pub context: HashMap<String, String>,
    pub count: u32,
}

/// Error rate statistics
#[derive(Debug, Clone)]
pub struct ErrorRateStats {
    pub category: ErrorCategory,
    pub count: u64,
    pub rate_per_minute: f64,
    pub rate_per_hour: f64,
    pub last_occurrence: SystemTime,
    pub first_occurrence: SystemTime,
}

/// Error tracking configuration
#[derive(Debug, Clone)]
pub struct ErrorTrackingConfig {
    /// Maximum errors to track
    pub max_errors: usize,
    /// Retention period for old errors
    pub retention: Duration,
    /// Alert on error rate threshold (errors per minute)
    pub error_rate_threshold: f64,
    /// Group similar errors
    pub enable_grouping: bool,
}

impl Default for ErrorTrackingConfig {
    fn default() -> Self {
        Self {
            max_errors: 10_000,
            retention: Duration::from_secs(3600),
            error_rate_threshold: 10.0,
            enable_grouping: true,
        }
    }
}

/// Error tracker
pub struct ErrorTracker {
    config: ErrorTrackingConfig,
    errors: Arc<RwLock<Vec<ErrorRecord>>>,
    error_map: Arc<RwLock<HashMap<String, u64>>>, // group -> count
    category_stats: Arc<RwLock<HashMap<ErrorCategory, ErrorRateStats>>>,
    next_id: Arc<RwLock<u64>>,
    start_time: SystemTime,
}

impl ErrorTracker {
    /// Create new error tracker
    pub fn new(config: ErrorTrackingConfig) -> Self {
        Self {
            config,
            errors: Arc::new(RwLock::new(Vec::new())),
            error_map: Arc::new(RwLock::new(HashMap::new())),
            category_stats: Arc::new(RwLock::new(HashMap::new())),
            next_id: Arc::new(RwLock::new(1)),
            start_time: SystemTime::now(),
        }
    }

    /// Track an error
    pub fn track_error(
        &self,
        category: ErrorCategory,
        severity: ErrorSeverity,
        message: impl Into<String>,
    ) {
        self.track_error_with_context(category, severity, message, None, HashMap::new());
    }

    /// Track error with stack trace
    pub fn track_error_with_stack(
        &self,
        category: ErrorCategory,
        severity: ErrorSeverity,
        message: impl Into<String>,
        stack_trace: impl Into<String>,
    ) {
        self.track_error_with_context(
            category,
            severity,
            message,
            Some(stack_trace.into()),
            HashMap::new(),
        );
    }

    /// Track error with context
    pub fn track_error_with_context(
        &self,
        category: ErrorCategory,
        severity: ErrorSeverity,
        message: impl Into<String>,
        stack_trace: Option<String>,
        context: HashMap<String, String>,
    ) {
        let msg = message.into();
        let timestamp = SystemTime::now();

        // Generate error ID
        let mut id_guard = self.next_id.write();
        let id = *id_guard;
        *id_guard += 1;
        drop(id_guard);

        let record = ErrorRecord {
            id,
            timestamp,
            category,
            severity,
            message: msg.clone(),
            stack_trace,
            context,
            count: 1,
        };

        // Add to errors list
        let mut errors = self.errors.write();
        if errors.len() >= self.config.max_errors {
            errors.remove(0); // Remove oldest
        }
        errors.push(record.clone());
        drop(errors);

        // Update statistics
        self.update_stats(category, timestamp);

        // Update error map for grouping
        if self.config.enable_grouping {
            let key = format!("{}:{}", category, msg);
            let mut error_map = self.error_map.write();
            *error_map.entry(key).or_insert(0) += 1;
        }
    }

    /// Update category statistics
    fn update_stats(&self, category: ErrorCategory, timestamp: SystemTime) {
        let mut stats = self.category_stats.write();
        let entry = stats.entry(category).or_insert_with(|| ErrorRateStats {
            category,
            count: 0,
            rate_per_minute: 0.0,
            rate_per_hour: 0.0,
            last_occurrence: timestamp,
            first_occurrence: timestamp,
        });

        entry.count += 1;
        entry.last_occurrence = timestamp;

        // Calculate rates
        if let Ok(elapsed) = timestamp.duration_since(entry.first_occurrence) {
            let secs = elapsed.as_secs_f64();
            if secs > 0.0 {
                entry.rate_per_minute = entry.count as f64 / (secs / 60.0);
                entry.rate_per_hour = entry.count as f64 / (secs / 3600.0);
            }
        }
    }

    /// Get all errors
    pub fn get_all_errors(&self) -> Vec<ErrorRecord> {
        self.errors.read().clone()
    }

    /// Get errors by category
    pub fn get_errors_by_category(&self, category: ErrorCategory) -> Vec<ErrorRecord> {
        self.errors
            .read()
            .iter()
            .filter(|e| e.category == category)
            .cloned()
            .collect()
    }

    /// Get errors with severity >= threshold
    pub fn get_errors_by_severity(&self, min_severity: ErrorSeverity) -> Vec<ErrorRecord> {
        self.errors
            .read()
            .iter()
            .filter(|e| e.severity >= min_severity)
            .cloned()
            .collect()
    }

    /// Get recent errors
    pub fn get_recent_errors(&self, count: usize) -> Vec<ErrorRecord> {
        let errors = self.errors.read();
        errors
            .iter()
            .rev()
            .take(count)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    /// Get error rate stats for all categories
    pub fn get_error_rate_stats(&self) -> Vec<ErrorRateStats> {
        let stats = self.category_stats.read();
        let mut result: Vec<_> = stats.values().cloned().collect();
        result.sort_by(|a, b| b.rate_per_minute.partial_cmp(&a.rate_per_minute).unwrap());
        result
    }

    /// Get stats for specific category
    pub fn get_category_stats(&self, category: ErrorCategory) -> Option<ErrorRateStats> {
        self.category_stats.read().get(&category).cloned()
    }

    /// Clear old errors
    pub fn cleanup(&self) {
        let now = SystemTime::now();
        let retention = self.config.retention;

        let mut errors = self.errors.write();
        errors.retain(|e| {
            if let Ok(age) = now.duration_since(e.timestamp) {
                age <= retention
            } else {
                true
            }
        });
    }

    /// Get error rate (errors per minute across all categories)
    pub fn get_total_error_rate(&self) -> f64 {
        let stats = self.category_stats.read();
        stats.values().map(|s| s.rate_per_minute).sum()
    }

    /// Get error count for category
    pub fn get_error_count(&self, category: ErrorCategory) -> u64 {
        self.category_stats
            .read()
            .get(&category)
            .map(|s| s.count)
            .unwrap_or(0)
    }

    /// Get total error count
    pub fn get_total_error_count(&self) -> u64 {
        self.category_stats.read().values().map(|s| s.count).sum()
    }

    /// Get top error categories by frequency
    pub fn get_top_categories(&self, limit: usize) -> Vec<(ErrorCategory, u64)> {
        let mut cats: Vec<_> = self
            .category_stats
            .read()
            .iter()
            .map(|(cat, stats)| (*cat, stats.count))
            .collect();
        cats.sort_by(|a, b| b.1.cmp(&a.1));
        cats.into_iter().take(limit).collect()
    }

    /// Generate error summary report
    pub fn generate_report(&self) -> String {
        let mut report = String::new();
        report.push_str("=== ERROR TRACKING REPORT ===\n\n");

        let total_errors = self.get_total_error_count();
        let total_rate = self.get_total_error_rate();

        report.push_str(&format!("Total Errors: {}\n", total_errors));
        report.push_str(&format!("Error Rate: {:.2} errors/min\n\n", total_rate));

        let top_cats = self.get_top_categories(5);
        report.push_str("Top Error Categories:\n");
        for (cat, count) in top_cats {
            report.push_str(&format!("  - {}: {}\n", cat, count));
        }

        let recent = self.get_recent_errors(5);
        if !recent.is_empty() {
            report.push_str("\nRecent Errors:\n");
            for err in recent {
                report.push_str(&format!(
                    "  - [{:?}] {} ({})\n",
                    err.severity, err.message, err.category
                ));
            }
        }

        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_tracking() {
        let tracker = ErrorTracker::new(ErrorTrackingConfig::default());

        tracker.track_error(
            ErrorCategory::ApiError,
            ErrorSeverity::Warning,
            "API call failed",
        );

        let errors = tracker.get_all_errors();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].category, ErrorCategory::ApiError);
    }

    #[test]
    fn test_error_categorization() {
        let tracker = ErrorTracker::new(ErrorTrackingConfig::default());

        tracker.track_error(
            ErrorCategory::NetworkError,
            ErrorSeverity::Warning,
            "Network down",
        );
        tracker.track_error(
            ErrorCategory::InternalError,
            ErrorSeverity::Critical,
            "Internal error",
        );

        let network_errors = tracker.get_errors_by_category(ErrorCategory::NetworkError);
        assert_eq!(network_errors.len(), 1);

        let critical = tracker.get_errors_by_severity(ErrorSeverity::Critical);
        assert_eq!(critical.len(), 1);
    }

    #[test]
    fn test_error_rate_stats() {
        let tracker = ErrorTracker::new(ErrorTrackingConfig::default());

        for _ in 0..10 {
            tracker.track_error(
                ErrorCategory::Timeout,
                ErrorSeverity::Warning,
                "Request timeout",
            );
        }

        let stats = tracker.get_category_stats(ErrorCategory::Timeout);
        assert!(stats.is_some());
        assert_eq!(stats.unwrap().count, 10);
    }

    #[test]
    fn test_error_cleanup() {
        let config = ErrorTrackingConfig {
            retention: Duration::from_secs(0),
            ..Default::default()
        };
        let tracker = ErrorTracker::new(config);

        tracker.track_error(ErrorCategory::Unknown, ErrorSeverity::Info, "Test error");
        assert_eq!(tracker.get_all_errors().len(), 1);

        std::thread::sleep(Duration::from_millis(10));
        tracker.cleanup();
        assert_eq!(tracker.get_all_errors().len(), 0);
    }
}
