//! Time-series storage for performance metrics with retention policies

use crate::perf::{PerformanceMetrics, PerformanceSnapshot};
use parking_lot::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Configuration for metrics storage
#[derive(Debug, Clone)]
pub struct StorageConfig {
    /// Maximum number of samples to retain
    pub max_samples: usize,
    /// Retention period in seconds
    pub retention_seconds: u64,
    /// Sample interval in seconds
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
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

/// Bounded, timestamp-ordered samples. Equal timestamps keep their arrival order.
#[derive(Clone)]
pub struct MetricsStore {
    config: StorageConfig,
    samples: Arc<RwLock<VecDeque<PerformanceSnapshot>>>,
    now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl MetricsStore {
    /// Create a new metrics store with the given configuration
    pub fn new(config: StorageConfig) -> Self {
        Self::with_clock(config, || {
            let elapsed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
    }

    fn with_clock(config: StorageConfig, now_ms: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self {
            config,
            samples: Arc::new(RwLock::new(VecDeque::new())),
            now_ms: Arc::new(now_ms),
        }
    }

    fn cutoff(&self) -> u64 {
        (self.now_ms)().saturating_sub(self.config.retention_seconds.saturating_mul(1000))
    }

    fn expire(samples: &mut VecDeque<PerformanceSnapshot>, cutoff: u64) {
        while samples.front().is_some_and(|s| s.timestamp < cutoff) {
            samples.pop_front();
        }
    }

    fn retained(&self) -> RwLockReadGuard<'_, VecDeque<PerformanceSnapshot>> {
        let samples = self.samples.read();
        let cutoff = self.cutoff();
        if samples.front().is_none_or(|s| s.timestamp >= cutoff) {
            return samples;
        }
        drop(samples);
        let mut samples = self.samples.write();
        Self::expire(&mut samples, self.cutoff());
        RwLockWriteGuard::downgrade(samples)
    }

    /// Retain the newest samples by timestamp, including the retention cutoff itself.
    pub fn add(&self, snapshot: PerformanceSnapshot) {
        if self.config.max_samples == 0 {
            return;
        }
        let mut samples = self.samples.write();
        let cutoff = self.cutoff();
        Self::expire(&mut samples, cutoff);
        if snapshot.timestamp < cutoff {
            return;
        }
        if samples.len() == self.config.max_samples {
            if snapshot.timestamp < samples[0].timestamp {
                return;
            }
            samples.pop_front();
        }
        if samples
            .back()
            .is_none_or(|s| s.timestamp <= snapshot.timestamp)
        {
            samples.push_back(snapshot);
        } else {
            let index = samples.partition_point(|s| s.timestamp <= snapshot.timestamp);
            samples.insert(index, snapshot);
        }
    }

    /// Get the most recent snapshot
    pub fn latest(&self) -> Option<PerformanceSnapshot> {
        self.retained().back().cloned()
    }

    /// Get all snapshots in the retention window
    pub fn all(&self) -> Vec<PerformanceSnapshot> {
        self.retained().iter().cloned().collect()
    }

    /// Get retained snapshots in the inclusive time range (milliseconds since epoch)
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn range(&self, start: u64, end: u64) -> Vec<PerformanceSnapshot> {
        if start > end {
            return Vec::new();
        }
        let samples = self.retained();
        let from = samples.partition_point(|s| s.timestamp < start);
        let to = samples.partition_point(|s| s.timestamp <= end);
        samples.range(from..to).cloned().collect()
    }

    /// Get the last N snapshots
    pub fn last_n(&self, n: usize) -> Vec<PerformanceSnapshot> {
        let samples = self.retained();
        let start_idx = samples.len().saturating_sub(n);
        samples.range(start_idx..).cloned().collect()
    }

    /// Calculate average metrics over the entire retention window
    pub fn average(&self) -> Option<PerformanceMetrics> {
        let samples = self.retained();
        let latest = samples.back()?;
        let n = samples.len() as u128;
        let count = samples.len() as f64;
        let mut avg = PerformanceMetrics::default();
        let (mut bytes, mut events, mut ops) = (0u128, 0u128, 0u128);

        for sample in samples.iter() {
            avg.cpu_usage += sample.metrics.cpu_usage;
            bytes += u128::from(sample.metrics.memory_bytes);
            avg.memory_percent += sample.metrics.memory_percent;
            avg.response_time_ms += sample.metrics.response_time_ms;
            avg.response_time_p95_ms += sample.metrics.response_time_p95_ms;
            avg.response_time_p99_ms += sample.metrics.response_time_p99_ms;
            events += u128::from(sample.metrics.total_events);
            avg.events_per_sec += sample.metrics.events_per_sec;
            ops += u128::from(sample.metrics.active_operations);
            avg.gc_pause_ms += sample.metrics.gc_pause_ms;
        }

        avg.cpu_usage /= count;
        avg.memory_bytes = (bytes / n) as u64;
        avg.memory_percent /= count;
        avg.response_time_ms /= count;
        avg.response_time_p95_ms /= count;
        avg.response_time_p99_ms /= count;
        avg.total_events = (events / n) as u64;
        avg.events_per_sec /= count;
        avg.active_operations = (ops / n) as u64;
        avg.gc_pause_ms /= count;
        avg.thread_count = latest.metrics.thread_count;

        Some(avg)
    }

    /// Get peak metrics over the retention window
    pub fn peak(&self) -> Option<PerformanceMetrics> {
        let samples = self.retained();
        let latest = samples.back()?;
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
            peak.gc_pause_ms = peak.gc_pause_ms.max(sample.metrics.gc_pause_ms);
        }

        peak.thread_count = latest.metrics.thread_count;
        Some(peak)
    }

    /// Clear all stored samples
    pub fn clear(&self) {
        self.samples.write().clear();
    }

    /// Get the number of samples currently stored
    pub fn len(&self) -> usize {
        self.retained().len()
    }

    /// Check if the store is empty
    pub fn is_empty(&self) -> bool {
        self.retained().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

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
        let store = MetricsStore::with_clock(StorageConfig::default(), || 10_000);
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
        let store = MetricsStore::with_clock(config, || 10_000);

        for i in 0..10 {
            store.add(create_snapshot(i * 1000, 50.0));
        }

        assert_eq!(store.len(), 5);
        assert_eq!(store.latest().unwrap().timestamp, 9000);
    }

    #[test]
    fn test_store_range() {
        let store = MetricsStore::with_clock(StorageConfig::default(), || 10_000);
        for i in 0..10 {
            store.add(create_snapshot(i * 1000, 50.0));
        }

        let range = store.range(2000, 5000);
        assert_eq!(range.len(), 4); // 2000, 3000, 4000, 5000
    }

    #[test]
    fn test_store_average() {
        let store = MetricsStore::with_clock(StorageConfig::default(), || 10_000);
        store.add(create_snapshot(1000, 10.0));
        store.add(create_snapshot(2000, 20.0));
        store.add(create_snapshot(3000, 30.0));

        let avg = store.average().unwrap();
        assert_eq!(avg.cpu_usage, 20.0);
    }

    #[test]
    fn test_store_peak() {
        let store = MetricsStore::with_clock(StorageConfig::default(), || 10_000);
        store.add(create_snapshot(1000, 10.0));
        store.add(create_snapshot(2000, 50.0));
        store.add(create_snapshot(3000, 30.0));

        let peak = store.peak().unwrap();
        assert_eq!(peak.cpu_usage, 50.0);
    }

    fn timed_store(config: StorageConfig, now: u64) -> (MetricsStore, Arc<AtomicU64>) {
        let clock = Arc::new(AtomicU64::new(now));
        let reader = Arc::clone(&clock);
        (
            MetricsStore::with_clock(config, move || reader.load(Ordering::Relaxed)),
            clock,
        )
    }

    #[test]
    fn real_store_accepts_current_snapshots_but_not_epoch_fixtures() {
        let store = MetricsStore::new(StorageConfig::default());
        let current = PerformanceSnapshot::now(PerformanceMetrics::default());
        let timestamp = current.timestamp;
        store.add(current);
        store.add(create_snapshot(1000, 50.0));
        assert_eq!(store.len(), 1);
        assert_eq!(store.latest().unwrap().timestamp, timestamp);
    }

    #[test]
    fn each_reader_observes_expiry_without_another_write() {
        let config = StorageConfig {
            retention_seconds: 1,
            ..Default::default()
        };
        for read_kept in [
            (|s: &MetricsStore| s.latest().is_some()) as fn(&MetricsStore) -> bool,
            |s| !s.all().is_empty(),
            |s| !s.range(0, u64::MAX).is_empty(),
            |s| !s.last_n(1).is_empty(),
            |s| s.average().is_some(),
            |s| s.peak().is_some(),
            |s| s.len() != 0,
            |s| !s.is_empty(),
        ] {
            let (store, clock) = timed_store(config.clone(), 10_000);
            store.add(create_snapshot(9_000, 42.0));
            let reader = store.clone();
            assert!(read_kept(&reader));
            clock.store(10_001, Ordering::Relaxed);
            assert!(!read_kept(&reader));
            assert!(store.is_empty());
        }
    }

    #[test]
    fn late_arrivals_do_not_displace_newer_samples_or_reorder_ties() {
        let config = StorageConfig {
            retention_seconds: 2,
            max_samples: 3,
            ..Default::default()
        };
        let store = MetricsStore::with_clock(config, || 10_000);
        for (timestamp, cpu) in [(9_900, 1.0), (8_000, 2.0), (9_900, 3.0), (7_999, 4.0)] {
            store.add(create_snapshot(timestamp, cpu));
        }
        assert_eq!(store.len(), 3);
        assert_eq!(store.latest().unwrap().metrics.cpu_usage, 3.0);
        assert_eq!(store.range(8_000, 8_000)[0].metrics.cpu_usage, 2.0);
        store.add(create_snapshot(9_000, 5.0));
        store.add(create_snapshot(8_001, 6.0));
        assert_eq!(
            store
                .all()
                .iter()
                .map(|s| s.metrics.cpu_usage)
                .collect::<Vec<_>>(),
            [5.0, 1.0, 3.0]
        );
        assert_eq!(
            store
                .last_n(2)
                .iter()
                .map(|s| s.metrics.cpu_usage)
                .collect::<Vec<_>>(),
            [1.0, 3.0]
        );
        assert_eq!(store.range(9_900, 9_900).len(), 2);
        assert!(store.range(9_900, 9_000).is_empty());
        assert!(store.last_n(0).is_empty());
        store.clone().clear();
        assert!(store.is_empty());
    }

    #[test]
    fn zero_and_maximum_limits_do_not_wrap_or_preallocate_the_limit() {
        let disabled = MetricsStore::with_clock(
            StorageConfig {
                retention_seconds: u64::MAX,
                max_samples: 0,
                ..Default::default()
            },
            || u64::MAX,
        );
        disabled.add(create_snapshot(u64::MAX, 1.0));
        assert!(disabled.is_empty());

        let unlimited = MetricsStore::with_clock(
            StorageConfig {
                retention_seconds: u64::MAX,
                max_samples: usize::MAX,
                ..Default::default()
            },
            || u64::MAX,
        );
        unlimited.add(create_snapshot(0, 1.0));
        unlimited.add(create_snapshot(u64::MAX, 2.0));
        assert_eq!(unlimited.range(0, u64::MAX).len(), 2);
        assert_eq!(unlimited.last_n(usize::MAX).len(), 2);

        let zero_age = MetricsStore::with_clock(
            StorageConfig {
                retention_seconds: 0,
                ..Default::default()
            },
            || u64::MAX - 1,
        );
        for t in [u64::MAX - 2, u64::MAX - 1, u64::MAX] {
            zero_age.add(create_snapshot(t, 1.0));
        }
        assert_eq!(
            zero_age
                .all()
                .iter()
                .map(|s| s.timestamp)
                .collect::<Vec<_>>(),
            [u64::MAX - 1, u64::MAX]
        );
    }

    #[test]
    fn aggregates_handle_large_integer_counters_and_use_the_latest_thread_count() {
        let store = MetricsStore::with_clock(StorageConfig::default(), || 20);
        let counters = |timestamp, value, threads, gc| PerformanceSnapshot {
            timestamp,
            metrics: PerformanceMetrics {
                memory_bytes: value,
                total_events: value,
                active_operations: value,
                thread_count: threads,
                gc_pause_ms: gc,
                ..Default::default()
            },
        };
        let above_exact_f64 = (1u64 << 53) + 1;
        store.add(counters(20, above_exact_f64, 7, 10.0));
        assert_eq!(store.average().unwrap().memory_bytes, above_exact_f64);
        store.clear();
        store.add(counters(20, u64::MAX - 1, 7, 10.0));
        store.add(counters(10, u64::MAX, 9, 20.0));
        let avg = store.average().unwrap();
        assert_eq!(
            [avg.memory_bytes, avg.total_events, avg.active_operations],
            [u64::MAX - 1; 3]
        );
        assert_eq!((avg.gc_pause_ms, avg.thread_count), (15.0, 7));
        let peak = store.peak().unwrap();
        assert_eq!(
            [peak.memory_bytes, peak.total_events, peak.active_operations],
            [u64::MAX; 3]
        );
        assert_eq!((peak.gc_pause_ms, peak.thread_count), (20.0, 7));
    }

    #[test]
    fn consumers_report_current_chronological_metrics_then_an_empty_idle_window() {
        use crate::perf::{Dashboard, DiagnosticEngine};
        let config = StorageConfig {
            retention_seconds: 60,
            ..Default::default()
        };
        let (store, clock) = timed_store(config, 120_000);
        for (t, mb) in [(120_000, 30), (60_000, 10)] {
            let mut sample = create_snapshot(t, mb as f64);
            sample.metrics.memory_bytes = mb * 1_000_000;
            store.add(sample);
        }
        let report = DiagnosticEngine::generate_report(&store);
        assert_eq!(report.sample_count, 2);
        assert_eq!(report.memory_analysis.current_mb, 30.0);
        assert_eq!(report.memory_analysis.average_mb, 20.0);
        assert!((report.memory_analysis.growth_rate_mb_per_hour - 1_200.0).abs() < 1e-9);
        let dashboard = Dashboard::new();
        let mut output = Vec::new();
        dashboard.render_to(&mut output, &store).unwrap();
        assert!(
            String::from_utf8(output)
                .unwrap()
                .contains("CURRENT METRICS")
        );
        clock.store(180_001, Ordering::Relaxed);
        let mut output = Vec::new();
        dashboard.render_to(&mut output, &store).unwrap();
        assert!(
            String::from_utf8(output)
                .unwrap()
                .contains("No metrics available")
        );
        let report = DiagnosticEngine::generate_report(&store);
        assert_eq!(report.sample_count, 0);
        assert!(report.average_metrics.is_none() && report.peak_metrics.is_none());
    }
}
