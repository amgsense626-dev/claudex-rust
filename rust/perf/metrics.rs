//! Real-time metrics collection for CPU, memory, latency, and event counts
//!
//! This module provides thread-safe collection of performance metrics.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

/// Performance metrics snapshot
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PerformanceMetrics {
    /// This process's CPU usage as a percentage of total machine capacity (0-100).
    pub cpu_usage: f64,
    /// Memory usage in bytes
    pub memory_bytes: u64,
    /// Process working set as a percentage of total physical memory (0-100).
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
    /// Number of threads owned by this process when last sampled.
    pub thread_count: u32,
    /// GC pause time in milliseconds (if applicable)
    pub gc_pause_ms: f64,
}

struct RingBuffer {
    samples: VecDeque<u64>,
    capacity: usize,
}

impl RingBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    fn push(&mut self, value: u64) {
        if self.capacity == 0 {
            return;
        }
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(value);
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn to_sorted_vec(&self) -> Vec<u64> {
        let mut samples: Vec<_> = self.samples.iter().copied().collect();
        samples.sort_unstable();
        samples
    }

    fn summary(&self) -> Option<(f64, f64, f64)> {
        if self.samples.is_empty() {
            return None;
        }

        let mut samples: Vec<_> = self.samples.iter().copied().collect();
        let len = samples.len();
        let total: u128 = samples.iter().map(|sample| u128::from(*sample)).sum();
        let avg_ms = total as f64 / len as f64 / 1000.0;

        let p99_idx = ((len as f64 * 0.99) as usize).min(len - 1);
        let (_, p99, _) = samples.select_nth_unstable(p99_idx);
        let p99_ms = *p99 as f64 / 1000.0;

        let p95_idx = ((len as f64 * 0.95) as usize).min(len - 1);
        let p95_ms = if p95_idx == p99_idx {
            p99_ms
        } else {
            let (_, p95, _) = samples[..p99_idx].select_nth_unstable(p95_idx);
            *p95 as f64 / 1000.0
        };

        Some((avg_ms, p95_ms, p99_ms))
    }
}

struct RateState {
    last_collection: Instant,
    last_event_count: u64,
}

/// Thread-safe metrics collector
pub struct MetricsCollector {
    cpu_usage: Arc<AtomicU64>,
    memory_bytes: Arc<AtomicU64>,
    total_events: Arc<AtomicU64>,
    active_operations: Arc<AtomicU64>,
    thread_count: Arc<AtomicU32>,
    response_times: Arc<parking_lot::Mutex<RingBuffer>>,
    rate_state: Arc<parking_lot::Mutex<RateState>>,
}

impl MetricsCollector {
    /// Create a new metrics collector
    pub fn new() -> Self {
        Self {
            cpu_usage: Arc::new(AtomicU64::new(0)),
            memory_bytes: Arc::new(AtomicU64::new(0)),
            total_events: Arc::new(AtomicU64::new(0)),
            active_operations: Arc::new(AtomicU64::new(0)),
            thread_count: Arc::new(AtomicU32::new(
                crate::perf::system_collector::current_thread_count()
                    .unwrap_or_else(|| u32::try_from(num_cpus::get()).unwrap_or(u32::MAX)),
            )),
            response_times: Arc::new(parking_lot::Mutex::new(RingBuffer::new(10000))),
            rate_state: Arc::new(parking_lot::Mutex::new(RateState {
                last_collection: Instant::now(),
                last_event_count: 0,
            })),
        }
    }

    /// Record a response time measurement in microseconds
    pub fn record_response_time(&self, duration_us: u64) {
        let mut times = self.response_times.lock();
        times.push(duration_us);
        // Ring buffer automatically overwrites oldest values, no drain needed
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
        let mut current = self.active_operations.load(Ordering::Relaxed);
        while current > 0 {
            match self.active_operations.compare_exchange_weak(
                current,
                current - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(observed) => current = observed,
            }
        }
    }

    /// Update CPU usage percentage
    pub fn set_cpu_usage(&self, percent: f64) {
        let percent = if percent.is_finite() {
            percent.clamp(0.0, 100.0)
        } else {
            0.0
        };
        let bits = percent.to_bits();
        self.cpu_usage.store(bits, Ordering::Relaxed);
    }

    /// Update memory usage in bytes
    pub fn set_memory_bytes(&self, bytes: u64) {
        self.memory_bytes.store(bytes, Ordering::Relaxed);
    }

    /// Update the number of threads owned by this process.
    pub fn set_thread_count(&self, count: u32) {
        self.thread_count.store(count, Ordering::Relaxed);
    }

    /// Collect current metrics snapshot
    pub fn collect(&self) -> PerformanceMetrics {
        let cpu_usage = f64::from_bits(self.cpu_usage.load(Ordering::Relaxed));
        let memory_bytes = self.memory_bytes.load(Ordering::Relaxed);
        let total_events = self.total_events.load(Ordering::Relaxed);
        let active_operations = self.active_operations.load(Ordering::Relaxed);

        let (response_time_ms, response_time_p95_ms, response_time_p99_ms) = self
            .response_times
            .lock()
            .summary()
            .unwrap_or((0.0, 0.0, 0.0));

        let mut rate = self.rate_state.lock();
        let elapsed_secs = rate.last_collection.elapsed().as_secs_f64();
        let event_delta = total_events.saturating_sub(rate.last_event_count);
        rate.last_event_count = total_events;
        rate.last_collection = Instant::now();
        let events_per_sec = if elapsed_secs > 0.0 {
            event_delta as f64 / elapsed_secs
        } else {
            0.0
        };

        let memory_percent = system_total_memory_bytes()
            .filter(|total| *total > 0)
            .map_or(0.0, |total| {
                (memory_bytes as f64 / total as f64 * 100.0).clamp(0.0, 100.0)
            });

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
            thread_count: self.thread_count.load(Ordering::Relaxed),
            gc_pause_ms: 0.0,
        }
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
            thread_count: Arc::clone(&self.thread_count),
            response_times: Arc::clone(&self.response_times),
            rate_state: Arc::clone(&self.rate_state),
        }
    }
}

fn system_total_memory_bytes() -> Option<u64> {
    static TOTAL: OnceLock<Option<u64>> = OnceLock::new();
    *TOTAL.get_or_init(crate::perf::system_collector::system_total_memory_bytes)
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
    fn test_active_operations_do_not_underflow() {
        let collector = MetricsCollector::new();
        collector.decrement_active_ops();
        collector.decrement_active_ops();
        assert_eq!(collector.collect().active_operations, 0);
    }

    #[test]
    fn non_finite_cpu_samples_are_sanitized() {
        let collector = MetricsCollector::new();
        collector.set_cpu_usage(f64::NAN);
        assert_eq!(collector.collect().cpu_usage, 0.0);
        collector.set_cpu_usage(250.0);
        assert_eq!(collector.collect().cpu_usage, 100.0);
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

    #[test]
    fn test_ring_buffer_basic() {
        let mut rb = RingBuffer::new(5);
        assert!(rb.is_empty());

        rb.push(10);
        rb.push(20);
        rb.push(30);

        let sorted = rb.to_sorted_vec();
        assert_eq!(sorted, vec![10, 20, 30]);
    }

    #[test]
    fn test_ring_buffer_wraparound() {
        let mut rb = RingBuffer::new(5);

        // Fill the buffer
        for i in 1..=5 {
            rb.push(i * 10);
        }
        assert_eq!(rb.to_sorted_vec(), vec![10, 20, 30, 40, 50]);

        // Overwrite oldest values
        rb.push(60);
        rb.push(70);

        // Should contain [60, 70, 30, 40, 50]
        let sorted = rb.to_sorted_vec();
        assert_eq!(sorted, vec![30, 40, 50, 60, 70]);
    }

    #[test]
    fn test_ring_buffer_full_overwrite() {
        let mut rb = RingBuffer::new(3);

        // Fill completely
        rb.push(100);
        rb.push(200);
        rb.push(300);

        // Overwrite all
        rb.push(10);
        rb.push(20);
        rb.push(30);

        let sorted = rb.to_sorted_vec();
        assert_eq!(sorted, vec![10, 20, 30]);
    }

    #[test]
    fn test_metrics_with_ring_buffer_overflow() {
        let collector = MetricsCollector::new();

        // Record more than 10k values to test ring buffer wraparound
        for i in 0..15000 {
            collector.record_response_time((i % 1000) * 1000); // Cycle 0-999 ms
        }

        let metrics = collector.collect();

        // Should still have valid percentiles
        assert!(metrics.response_time_ms >= 0.0);
        assert!(metrics.response_time_p95_ms > 0.0);
        assert!(metrics.response_time_p99_ms > 0.0);
        assert!(metrics.response_time_p99_ms >= metrics.response_time_p95_ms);
        assert!(metrics.response_time_p95_ms >= metrics.response_time_ms);
    }

    #[test]
    fn test_ring_buffer_percentile_accuracy() {
        let collector = MetricsCollector::new();

        // Record 1000 values: 0, 1000, 2000, ..., 999000 microseconds
        for i in 0..1000 {
            collector.record_response_time(i * 1000);
        }

        let metrics = collector.collect();

        // P95 should be around 950ms, P99 around 990ms
        assert!(metrics.response_time_p95_ms >= 940.0 && metrics.response_time_p95_ms <= 960.0);
        assert!(metrics.response_time_p99_ms >= 980.0 && metrics.response_time_p99_ms <= 1000.0);
    }

    #[test]
    fn test_ring_buffer_no_reallocation() {
        let collector = MetricsCollector::new();

        // Record exactly at capacity
        for i in 0..10000 {
            collector.record_response_time(i);
        }

        // Record beyond capacity - should not cause reallocation or panic
        for i in 10000..20000 {
            collector.record_response_time(i);
        }

        let metrics = collector.collect();
        assert!(metrics.response_time_ms > 0.0);
    }

    #[test]
    fn percentiles_are_exact_and_ignore_extreme_ring_overflow() {
        let collector = MetricsCollector::new();
        for i in 0..1000 {
            collector.record_response_time(i * 1000);
        }
        let metrics = collector.collect();
        assert!((metrics.response_time_p95_ms - 950.0).abs() < f64::EPSILON);
        assert!((metrics.response_time_p99_ms - 990.0).abs() < f64::EPSILON);
    }

    #[test]
    fn thread_count_is_the_live_process_count_not_the_cpu_count() {
        let collector = MetricsCollector::new();
        let initial = collector.collect().thread_count;
        assert!(initial > 0);
        collector.set_thread_count(initial.saturating_add(3));
        assert_eq!(collector.collect().thread_count, initial + 3);
    }

    #[test]
    fn events_per_second_uses_the_interval_delta_not_the_lifetime_total() {
        let collector = MetricsCollector::new();
        collector.record_event();
        collector.record_event();
        {
            let mut rate = collector.rate_state.lock();
            rate.last_collection = Instant::now()
                .checked_sub(std::time::Duration::from_secs(2))
                .expect("two seconds in the past");
        }
        let first = collector.collect();
        assert!((first.events_per_sec - 1.0).abs() < 0.1, "{first:?}");

        collector.record_event();
        collector.record_event();
        {
            let mut rate = collector.rate_state.lock();
            rate.last_event_count = 2;
            rate.last_collection = Instant::now()
                .checked_sub(std::time::Duration::from_secs(1))
                .expect("one second in the past");
        }
        let second = collector.collect();
        assert!((second.events_per_sec - 2.0).abs() < 0.1, "{second:?}");
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn memory_percentage_uses_physical_memory() {
        let total = system_total_memory_bytes().expect("physical memory");
        let collector = MetricsCollector::new();
        collector.set_memory_bytes(total / 4);
        let percent = collector.collect().memory_percent;
        assert!((percent - 25.0).abs() < 0.01, "{percent}");
    }
}
