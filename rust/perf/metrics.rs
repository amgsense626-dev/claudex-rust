//! Real-time metrics collection for CPU, memory, latency, and event counts
//!
//! This module provides thread-safe collection of performance metrics.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use serde::{Deserialize, Serialize};

/// Performance metrics snapshot
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PerformanceMetrics {
    /// CPU usage percentage (0-100)
    pub cpu_usage: f64,
    /// Memory usage in bytes
    pub memory_bytes: u64,
    /// Memory usage percentage (0-100)
    pub memory_percent: f64,
    /// Average response time in milliseconds
    pub response_time_ms: f64,
    /// P95 response time in milliseconds
    pub response_time_p95_ms: f64,
    /// P99 response time in milliseconds
    pub response_time_p99_ms: f64,
    /// Total number of events processed
    pub total_events: u64,
    /// Events per second
    pub events_per_sec: f64,
    /// Number of active operations
    pub active_operations: u64,
    /// Thread count
    pub thread_count: u32,
    /// GC pause time in milliseconds (if applicable)
    pub gc_pause_ms: f64,
}

/// Thread-safe metrics collector
pub struct MetricsCollector {
    cpu_usage: Arc<AtomicU64>,
    memory_bytes: Arc<AtomicU64>,
    total_events: Arc<AtomicU64>,
    active_operations: Arc<AtomicU64>,
    response_times: Arc<parking_lot::Mutex<Vec<u64>>>,
    last_collection: Arc<parking_lot::Mutex<Instant>>,
}

impl MetricsCollector {
    /// Create a new metrics collector
    pub fn new() -> Self {
        Self {
            cpu_usage: Arc::new(AtomicU64::new(0)),
            memory_bytes: Arc::new(AtomicU64::new(0)),
            total_events: Arc::new(AtomicU64::new(0)),
            active_operations: Arc::new(AtomicU64::new(0)),
            response_times: Arc::new(parking_lot::Mutex::new(Vec::with_capacity(1024))),
            last_collection: Arc::new(parking_lot::Mutex::new(Instant::now())),
        }
    }

    /// Record a response time measurement in microseconds
    pub fn record_response_time(&self, duration_us: u64) {
        let mut times = self.response_times.lock();
        times.push(duration_us);
        // Keep only last 10k measurements for memory efficiency
        if times.len() > 10000 {
            times.drain(0..5000);
        }
    }

    /// Record an event
    pub fn record_event(&self) {
        self.total_events.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment active operations
    pub fn increment_active_ops(&self) {
        self.active_operations.fetch_add(1, Ordering::Relaxed);
    }

    /// Decrement active operations
    pub fn decrement_active_ops(&self) {
        self.active_operations.fetch_sub(1, Ordering::Relaxed);
    }

    /// Update CPU usage percentage
    pub fn set_cpu_usage(&self, percent: f64) {
        let bits = percent.to_bits();
        self.cpu_usage.store(bits, Ordering::Relaxed);
    }

    /// Update memory usage in bytes
    pub fn set_memory_bytes(&self, bytes: u64) {
        self.memory_bytes.store(bytes, Ordering::Relaxed);
    }

    /// Collect current metrics snapshot
    pub fn collect(&self) -> PerformanceMetrics {
        let cpu_usage = f64::from_bits(self.cpu_usage.load(Ordering::Relaxed));
        let memory_bytes = self.memory_bytes.load(Ordering::Relaxed);
        let total_events = self.total_events.load(Ordering::Relaxed);
        let active_operations = self.active_operations.load(Ordering::Relaxed);

        let response_times = self.response_times.lock();
        let (response_time_ms, response_time_p95_ms, response_time_p99_ms) =
            Self::calculate_percentiles(&response_times);

        let mut last_collection = self.last_collection.lock();
        let elapsed = last_collection.elapsed();
        *last_collection = Instant::now();

        // Estimate memory percentage (assuming 16GB system)
        let memory_percent = (memory_bytes as f64 / (16 * 1024 * 1024 * 1024) as f64) * 100.0;
        let memory_percent = memory_percent.min(100.0);

        // Calculate events per second
        let elapsed_secs = elapsed.as_secs_f64();
        let events_per_sec = if elapsed_secs > 0.0 {
            total_events as f64 / elapsed_secs
        } else {
            0.0
        };

        PerformanceMetrics {
            cpu_usage,
            memory_bytes,
            memory_percent,
            response_time_ms,
            response_time_p95_ms,
            response_time_p99_ms,
            total_events,
            events_per_sec,
            active_operations,
            thread_count: num_cpus::get() as u32,
            gc_pause_ms: 0.0,
        }
    }

    /// Calculate percentiles from response times
    fn calculate_percentiles(times: &[u64]) -> (f64, f64, f64) {
        if times.is_empty() {
            return (0.0, 0.0, 0.0);
        }

        let mut sorted = times.to_vec();
        sorted.sort_unstable();

        let avg = sorted.iter().sum::<u64>() as f64 / sorted.len() as f64 / 1000.0; // Convert to ms
        let p95_idx = ((sorted.len() as f64 * 0.95) as usize).min(sorted.len() - 1);
        let p99_idx = ((sorted.len() as f64 * 0.99) as usize).min(sorted.len() - 1);

        let p95 = sorted[p95_idx] as f64 / 1000.0;
        let p99 = sorted[p99_idx] as f64 / 1000.0;

        (avg, p95, p99)
    }
}

impl Default for MetricsCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for MetricsCollector {
    fn clone(&self) -> Self {
        Self {
            cpu_usage: Arc::clone(&self.cpu_usage),
            memory_bytes: Arc::clone(&self.memory_bytes),
            total_events: Arc::clone(&self.total_events),
            active_operations: Arc::clone(&self.active_operations),
            response_times: Arc::clone(&self.response_times),
            last_collection: Arc::clone(&self.last_collection),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_metrics_collector_creation() {
        let collector = MetricsCollector::new();
        let metrics = collector.collect();
        assert_eq!(metrics.total_events, 0);
        assert_eq!(metrics.active_operations, 0);
    }

    #[test]
    fn test_record_event() {
        let collector = MetricsCollector::new();
        collector.record_event();
        collector.record_event();
        let metrics = collector.collect();
        assert_eq!(metrics.total_events, 2);
    }

    #[test]
    fn test_active_operations() {
        let collector = MetricsCollector::new();
        collector.increment_active_ops();
        collector.increment_active_ops();
        let metrics = collector.collect();
        assert_eq!(metrics.active_operations, 2);

        collector.decrement_active_ops();
        let metrics = collector.collect();
        assert_eq!(metrics.active_operations, 1);
    }

    #[test]
    fn test_response_time_percentiles() {
        let collector = MetricsCollector::new();
        for i in 0..100 {
            collector.record_response_time(i * 1000); // 0-99 ms
        }
        let metrics = collector.collect();
        assert!(metrics.response_time_p95_ms > 0.0);
        assert!(metrics.response_time_p99_ms > 0.0);
    }
}
