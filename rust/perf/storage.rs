//! Time-series storage for performance metrics with retention policies

use crate::perf::{PerformanceMetrics, PerformanceSnapshot};
use std::collections::VecDeque;
use std::sync::Arc;
use parking_lot::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Configuration for metrics storage
#[derive(Debug, Clone)]
pub struct StorageConfig {
    /// Maximum number of samples to retain
    pub max_samples: usize,
    /// Retention period in seconds
    pub retention_seconds: u64,
    /// Sample interval in seconds
    pub sample_interval_seconds: u64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            max_samples: 10_000,
            retention_seconds: 3600, // 1 hour
            sample_interval_seconds: 1,
        }
    }
}

/// Time-series storage for metrics
pub struct MetricsStore {
    config: StorageConfig,
    samples: Arc<RwLock<VecDeque<PerformanceSnapshot>>>,
}

impl MetricsStore {
    /// Create a new metrics store with the given configuration
    pub fn new(config: StorageConfig) -> Self {
        Self {
            config,
            samples: Arc::new(RwLock::new(VecDeque::with_capacity(config.max_samples))),
        }
    }

    /// Add a new metrics snapshot
    pub fn add(&self, snapshot: PerformanceSnapshot) {
        let mut samples = self.samples.write();
        samples.push_back(snapshot);

        // Enforce max samples limit
        while samples.len() > self.config.max_samples {
            samples.pop_front();
        }

        // Remove expired samples based on retention period
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let cutoff = now.saturating_sub(self.config.retention_seconds * 1000);

        while let Some(oldest) = samples.front() {
            if oldest.timestamp < cutoff {
                samples.pop_front();
            } else {
                break;
            }
        }
    }

    /// Get the most recent snapshot
    pub fn latest(&self) -> Option<PerformanceSnapshot> {
        self.samples.read().back().cloned()
    }

    /// Get all snapshots in the retention window
    pub fn all(&self) -> Vec<PerformanceSnapshot> {
        self.samples.read().iter().cloned().collect()
    }

    /// Get snapshots within a time range (milliseconds since epoch)
    pub fn range(&self, start: u64, end: u64) -> Vec<PerformanceSnapshot> {
        self.samples
            .read()
            .iter()
            .filter(|s| s.timestamp >= start && s.timestamp <= end)
            .cloned()
            .collect()
    }

    /// Get the last N snapshots
    pub fn last_n(&self, n: usize) -> Vec<PerformanceSnapshot> {
        let samples = self.samples.read();
        let start_idx = samples.len().saturating_sub(n);
        samples.iter().skip(start_idx).cloned().collect()
    }

    /// Calculate average metrics over the entire retention window
    pub fn average(&self) -> Option<PerformanceMetrics> {
        let samples = self.samples.read();
        if samples.is_empty() {
            return None;
        }

        let count = samples.len() as f64;
        let mut avg = PerformanceMetrics::default();

        for sample in samples.iter() {
            avg.cpu_usage += sample.metrics.cpu_usage;
            avg.memory_bytes += sample.metrics.memory_bytes;
            avg.memory_percent += sample.metrics.memory_percent;
            avg.response_time_ms += sample.metrics.response_time_ms;
            avg.response_time_p95_ms += sample.metrics.response_time_p95_ms;
            avg.response_time_p99_ms += sample.metrics.response_time_p99_ms;
            avg.total_events += sample.metrics.total_events;
            avg.events_per_sec += sample.metrics.events_per_sec;
            avg.active_operations += sample.metrics.active_operations;
        }

        avg.cpu_usage /= count;
        avg.memory_bytes = (avg.memory_bytes as f64 / count) as u64;
        avg.memory_percent /= count;
        avg.response_time_ms /= count;
        avg.response_time_p95_ms /= count;
        avg.response_time_p99_ms /= count;
        avg.total_events = (avg.total_events as f64 / count) as u64;
        avg.events_per_sec /= count;
        avg.active_operations = (avg.active_operations as f64 / count) as u64;

        // Use thread count from latest sample
        avg.thread_count = samples.back()?.metrics.thread_count;

        Some(avg)
    }

    /// Get peak metrics over the retention window
    pub fn peak(&self) -> Option<PerformanceMetrics> {
        let samples = self.samples.read();
        if samples.is_empty() {
            return None;
        }

        let mut peak = PerformanceMetrics::default();
        for sample in samples.iter() {
            peak.cpu_usage = peak.cpu_usage.max(sample.metrics.cpu_usage);
            peak.memory_bytes = peak.memory_bytes.max(sample.metrics.memory_bytes);
            peak.memory_percent = peak.memory_percent.max(sample.metrics.memory_percent);
            peak.response_time_ms = peak.response_time_ms.max(sample.metrics.response_time_ms);
            peak.response_time_p95_ms = peak
                .response_time_p95_ms
                .max(sample.metrics.response_time_p95_ms);
            peak.response_time_p99_ms = peak
                .response_time_p99_ms
                .max(sample.metrics.response_time_p99_ms);
            peak.total_events = peak.total_events.max(sample.metrics.total_events);
            peak.events_per_sec = peak.events_per_sec.max(sample.metrics.events_per_sec);
            peak.active_operations = peak.active_operations.max(sample.metrics.active_operations);
        }

        peak.thread_count = samples.back()?.metrics.thread_count;
        Some(peak)
    }

    /// Clear all stored samples
    pub fn clear(&self) {
        self.samples.write().clear();
    }

    /// Get the number of samples currently stored
    pub fn len(&self) -> usize {
        self.samples.read().len()
    }

    /// Check if the store is empty
    pub fn is_empty(&self) -> bool {
        self.samples.read().is_empty()
    }
}

impl Clone for MetricsStore {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            samples: Arc::clone(&self.samples),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_snapshot(timestamp: u64, cpu: f64) -> PerformanceSnapshot {
        PerformanceSnapshot {
            timestamp,
            metrics: PerformanceMetrics {
                cpu_usage: cpu,
                ..Default::default()
            },
        }
    }

    #[test]
    fn test_store_add_and_retrieve() {
        let store = MetricsStore::new(StorageConfig::default());
        let snapshot = create_snapshot(1000, 50.0);
        store.add(snapshot.clone());

        assert_eq!(store.len(), 1);
        assert_eq!(store.latest().unwrap().timestamp, 1000);
    }

    #[test]
    fn test_store_max_samples() {
        let config = StorageConfig {
            max_samples: 5,
            ..Default::default()
        };
        let store = MetricsStore::new(config);

        for i in 0..10 {
            store.add(create_snapshot(i * 1000, 50.0));
        }

        assert_eq!(store.len(), 5);
        assert_eq!(store.latest().unwrap().timestamp, 9000);
    }

    #[test]
    fn test_store_range() {
        let store = MetricsStore::new(StorageConfig::default());
        for i in 0..10 {
            store.add(create_snapshot(i * 1000, 50.0));
        }

        let range = store.range(2000, 5000);
        assert_eq!(range.len(), 4); // 2000, 3000, 4000, 5000
    }

    #[test]
    fn test_store_average() {
        let store = MetricsStore::new(StorageConfig::default());
        store.add(create_snapshot(1000, 10.0));
        store.add(create_snapshot(2000, 20.0));
        store.add(create_snapshot(3000, 30.0));

        let avg = store.average().unwrap();
        assert_eq!(avg.cpu_usage, 20.0);
    }

    #[test]
    fn test_store_peak() {
        let store = MetricsStore::new(StorageConfig::default());
        store.add(create_snapshot(1000, 10.0));
        store.add(create_snapshot(2000, 50.0));
        store.add(create_snapshot(3000, 30.0));

        let peak = store.peak().unwrap();
        assert_eq!(peak.cpu_usage, 50.0);
    }
}
