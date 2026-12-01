//! User behavior analytics
//!
//! Tracks user interactions, sessions, feature usage patterns, and
//! behavioral metrics for analytics and optimization.

use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// User interaction type
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum InteractionType {
    /// Command execution
    CommandExecuted,
    /// API call made
    ApiCall,
    /// Query submitted
    QuerySubmitted,
    /// Session started
    SessionStart,
    /// Session ended
    SessionEnd,
    /// Error encountered
    ErrorOccurred,
    /// Settings changed
    SettingsChanged,
    /// Feature used
    FeatureUsed,
}

/// User session
#[derive(Debug, Clone)]
pub struct UserSession {
    pub session_id: String,
    pub user_id: String,
    pub started_at: SystemTime,
    pub ended_at: Option<SystemTime>,
    pub interactions: u32,
    pub commands_executed: u32,
    pub api_calls: u32,
    pub errors: u32,
}

/// User interaction event
#[derive(Debug, Clone)]
pub struct InteractionEvent {
    pub event_id: u64,
    pub session_id: String,
    pub interaction_type: InteractionType,
    pub timestamp: SystemTime,
    pub metadata: HashMap<String, String>,
}

/// Feature usage statistics
#[derive(Debug, Clone)]
pub struct FeatureUsage {
    pub name: String,
    pub usage_count: u64,
    pub unique_users: u64,
    pub last_used: SystemTime,
    pub avg_session_duration: Duration,
}

/// User behavior analytics
pub struct BehaviorAnalytics {
    sessions: Arc<RwLock<HashMap<String, UserSession>>>,
    events: Arc<RwLock<Vec<InteractionEvent>>>,
    features: Arc<RwLock<HashMap<String, FeatureUsage>>>,
    next_event_id: Arc<RwLock<u64>>,
    max_events: usize,
}

impl BehaviorAnalytics {
    /// Create new behavior analytics
    pub fn new(max_events: usize) -> Self {
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            events: Arc::new(RwLock::new(Vec::with_capacity(max_events))),
            features: Arc::new(RwLock::new(HashMap::new())),
            next_event_id: Arc::new(RwLock::new(1)),
            max_events,
        }
    }

    /// Start a new user session
    pub fn start_session(&self, user_id: impl Into<String>) -> String {
        let session_id = format!(
            "sess_{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );

        let session = UserSession {
            session_id: session_id.clone(),
            user_id: user_id.into(),
            started_at: SystemTime::now(),
            ended_at: None,
            interactions: 0,
            commands_executed: 0,
            api_calls: 0,
            errors: 0,
        };

        self.sessions.write().insert(session_id.clone(), session);

        // Record session start event
        self.record_interaction(&session_id, InteractionType::SessionStart, HashMap::new());

        session_id
    }

    /// End a user session
    pub fn end_session(&self, session_id: &str) {
        let mut sessions = self.sessions.write();
        if let Some(session) = sessions.get_mut(session_id) {
            session.ended_at = Some(SystemTime::now());
        }

        // Record session end event
        self.record_interaction(session_id, InteractionType::SessionEnd, HashMap::new());
    }

    /// Record a user interaction
    pub fn record_interaction(
        &self,
        session_id: &str,
        interaction_type: InteractionType,
        metadata: HashMap<String, String>,
    ) {
        let mut id_guard = self.next_event_id.write();
        let event_id = *id_guard;
        *id_guard += 1;
        drop(id_guard);

        let event = InteractionEvent {
            event_id,
            session_id: session_id.to_string(),
            interaction_type,
            timestamp: SystemTime::now(),
            metadata,
        };

        // Add to events
        let mut events = self.events.write();
        if events.len() >= self.max_events {
            events.remove(0); // Remove oldest
        }
        events.push(event);
        drop(events);

        // Update session interaction counters
        let mut sessions = self.sessions.write();
        if let Some(session) = sessions.get_mut(session_id) {
            session.interactions += 1;
            match interaction_type {
                InteractionType::CommandExecuted => session.commands_executed += 1,
                InteractionType::ApiCall => session.api_calls += 1,
                InteractionType::ErrorOccurred => session.errors += 1,
                _ => {}
            }
        }
    }

    /// Track feature usage
    pub fn track_feature(&self, feature_name: impl Into<String>) {
        let name = feature_name.into();
        let mut features = self.features.write();

        features
            .entry(name.clone())
            .and_modify(|f| {
                f.usage_count += 1;
                f.last_used = SystemTime::now();
            })
            .or_insert_with(|| FeatureUsage {
                name,
                usage_count: 1,
                unique_users: 1,
                last_used: SystemTime::now(),
                avg_session_duration: Duration::from_secs(0),
            });
    }

    /// Get session by ID
    pub fn get_session(&self, session_id: &str) -> Option<UserSession> {
        self.sessions.read().get(session_id).cloned()
    }

    /// Get all active sessions
    pub fn get_active_sessions(&self) -> Vec<UserSession> {
        self.sessions
            .read()
            .values()
            .filter(|s| s.ended_at.is_none())
            .cloned()
            .collect()
    }

    /// Get user sessions
    pub fn get_user_sessions(&self, user_id: &str) -> Vec<UserSession> {
        self.sessions
            .read()
            .values()
            .filter(|s| s.user_id == user_id)
            .cloned()
            .collect()
    }

    /// Get recent events
    pub fn get_recent_events(&self, count: usize) -> Vec<InteractionEvent> {
        let events = self.events.read();
        events
            .iter()
            .rev()
            .take(count)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    /// Get events for session
    pub fn get_session_events(&self, session_id: &str) -> Vec<InteractionEvent> {
        self.events
            .read()
            .iter()
            .filter(|e| e.session_id == session_id)
            .cloned()
            .collect()
    }

    /// Get events by type
    pub fn get_events_by_type(&self, interaction_type: InteractionType) -> Vec<InteractionEvent> {
        self.events
            .read()
            .iter()
            .filter(|e| e.interaction_type == interaction_type)
            .cloned()
            .collect()
    }

    /// Get top features by usage
    pub fn get_top_features(&self, limit: usize) -> Vec<FeatureUsage> {
        let mut features: Vec<_> = self.features.read().values().cloned().collect();
        features.sort_by(|a, b| b.usage_count.cmp(&a.usage_count));
        features.into_iter().take(limit).collect()
    }

    /// Get feature usage
    pub fn get_feature_usage(&self, name: &str) -> Option<FeatureUsage> {
        self.features.read().get(name).cloned()
    }

    /// Get session duration
    pub fn get_session_duration(&self, session_id: &str) -> Option<Duration> {
        if let Some(session) = self.sessions.read().get(session_id) {
            let end = session.ended_at.unwrap_or_else(SystemTime::now);
            end.duration_since(session.started_at).ok()
        } else {
            None
        }
    }

    /// Calculate average session duration
    pub fn get_average_session_duration(&self) -> Duration {
        let sessions = self.sessions.read();
        if sessions.is_empty() {
            return Duration::from_secs(0);
        }

        let total: Duration = sessions
            .values()
            .filter_map(|s| {
                let end = s.ended_at.unwrap_or_else(SystemTime::now);
                end.duration_since(s.started_at).ok()
            })
            .sum();

        let count = sessions
            .iter()
            .filter(|(_, s)| s.ended_at.is_some())
            .count();
        if count > 0 {
            total / count as u32
        } else {
            Duration::from_secs(0)
        }
    }

    /// Get session statistics
    pub fn get_session_stats(&self) -> HashMap<String, u64> {
        let sessions = self.sessions.read();
        let mut stats = HashMap::new();

        stats.insert("total_sessions".to_string(), sessions.len() as u64);

        let active = sessions.values().filter(|s| s.ended_at.is_none()).count();
        stats.insert("active_sessions".to_string(), active as u64);

        let total_interactions: u32 = sessions.values().map(|s| s.interactions).sum();
        stats.insert("total_interactions".to_string(), total_interactions as u64);

        let total_commands: u32 = sessions.values().map(|s| s.commands_executed).sum();
        stats.insert("total_commands".to_string(), total_commands as u64);

        let total_api_calls: u32 = sessions.values().map(|s| s.api_calls).sum();
        stats.insert("total_api_calls".to_string(), total_api_calls as u64);

        let total_errors: u32 = sessions.values().map(|s| s.errors).sum();
        stats.insert("total_errors".to_string(), total_errors as u64);

        stats
    }

    /// Get interaction count by type
    pub fn get_interaction_counts(&self) -> HashMap<String, u64> {
        let events = self.events.read();
        let mut counts = HashMap::new();

        for event in events.iter() {
            let key = format!("{:?}", event.interaction_type);
            *counts.entry(key).or_insert(0) += 1;
        }

        counts
    }

    /// Generate behavior report
    pub fn generate_report(&self) -> String {
        let mut report = String::new();
        report.push_str("=== BEHAVIOR ANALYTICS REPORT ===\n\n");

        let stats = self.get_session_stats();
        report.push_str(&format!(
            "Total Sessions: {}\n",
            stats.get("total_sessions").unwrap_or(&0)
        ));
        report.push_str(&format!(
            "Active Sessions: {}\n",
            stats.get("active_sessions").unwrap_or(&0)
        ));

        let avg_duration = self.get_average_session_duration();
        report.push_str(&format!(
            "Average Session Duration: {:.1}s\n\n",
            avg_duration.as_secs_f64()
        ));

        let top_features = self.get_top_features(5);
        if !top_features.is_empty() {
            report.push_str("Top Features:\n");
            for feature in top_features {
                report.push_str(&format!(
                    "  - {}: {} uses\n",
                    feature.name, feature.usage_count
                ));
            }
        }

        let interaction_counts = self.get_interaction_counts();
        if !interaction_counts.is_empty() {
            report.push_str("\nInteractions:\n");
            let mut sorted: Vec<_> = interaction_counts.into_iter().collect();
            sorted.sort_by(|a, b| b.1.cmp(&a.1));
            for (itype, count) in sorted.into_iter().take(5) {
                report.push_str(&format!("  - {}: {}\n", itype, count));
            }
        }

        report
    }

    /// Clear old sessions
    pub fn cleanup(&self, before: SystemTime) {
        let mut sessions = self.sessions.write();
        sessions.retain(|_, session| {
            let end = session.ended_at.unwrap_or_else(SystemTime::now);
            end > before
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_lifecycle() {
        let analytics = BehaviorAnalytics::new(1000);
        let session_id = analytics.start_session("user123");

        assert!(analytics.get_session(&session_id).is_some());
        assert_eq!(analytics.get_active_sessions().len(), 1);

        analytics.end_session(&session_id);
        let session = analytics.get_session(&session_id).unwrap();
        assert!(session.ended_at.is_some());
    }

    #[test]
    fn test_interaction_recording() {
        let analytics = BehaviorAnalytics::new(1000);
        let session_id = analytics.start_session("user123");

        let mut metadata = HashMap::new();
        metadata.insert("command".to_string(), "help".to_string());
        analytics.record_interaction(&session_id, InteractionType::CommandExecuted, metadata);

        let session = analytics.get_session(&session_id).unwrap();
        assert_eq!(session.commands_executed, 1);
        assert_eq!(session.interactions, 2); // Session start + command
    }

    #[test]
    fn test_feature_tracking() {
        let analytics = BehaviorAnalytics::new(1000);
        analytics.track_feature("search");
        analytics.track_feature("search");
        analytics.track_feature("export");

        let search_usage = analytics.get_feature_usage("search").unwrap();
        assert_eq!(search_usage.usage_count, 2);

        let top = analytics.get_top_features(1);
        assert_eq!(top[0].name, "search");
    }

    #[test]
    fn test_session_stats() {
        let analytics = BehaviorAnalytics::new(1000);
        let s1 = analytics.start_session("user1");
        let s2 = analytics.start_session("user2");

        let stats = analytics.get_session_stats();
        assert_eq!(stats.get("total_sessions"), Some(&2));
        assert_eq!(stats.get("active_sessions"), Some(&2));

        analytics.end_session(&s1);
        let stats = analytics.get_session_stats();
        assert_eq!(stats.get("active_sessions"), Some(&1));
    }
}
