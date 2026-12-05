use criterion::{Criterion, black_box, criterion_group, criterion_main};
use std::time::{Duration, Instant};

// Mock the perf module types for the benchmark
// In real usage, these would be from the codeness crate
mod perf_mock {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub struct MetricsCollector {
        events: Arc<AtomicU64>,
        response_times: Arc<parking_lot::Mutex<VecDeque<u64>>>,
        active_ops: Arc<AtomicU64>,
    }

    impl MetricsCollector {
        pub fn new() -> Self {
            Self {
                events: Arc::new(AtomicU64::new(0)),
                response_times: Arc::new(parking_lot::Mutex::new(VecDeque::with_capacity(10_000))),
                active_ops: Arc::new(AtomicU64::new(0)),
            }
        }

        pub fn record_event(&self) {
            self.events.fetch_add(1, Ordering::Relaxed);
        }

        pub fn record_response_time(&self, duration_us: u64) {
            let mut samples = self.response_times.lock();
            if samples.len() == 10_000 {
                samples.pop_front();
            }
            samples.push_back(duration_us);
        }

        pub fn increment_active_ops(&self) {
            self.active_ops.fetch_add(1, Ordering::Relaxed);
        }

        pub fn decrement_active_ops(&self) {
            self.active_ops.fetch_sub(1, Ordering::Relaxed);
        }
    }

    impl Clone for MetricsCollector {
        fn clone(&self) -> Self {
            Self {
                events: Arc::clone(&self.events),
                response_times: Arc::clone(&self.response_times),
                active_ops: Arc::clone(&self.active_ops),
            }
        }
    }
}

use perf_mock::MetricsCollector;

// Simulate an API operation with monitoring
fn monitored_api_operation(collector: &MetricsCollector, work_duration_us: u64) {
    collector.increment_active_ops();
    collector.record_event();

    let start = Instant::now();

    // Simulate work
    std::thread::sleep(Duration::from_micros(work_duration_us));

    let elapsed = start.elapsed();
    collector.record_response_time(elapsed.as_micros() as u64);
    collector.decrement_active_ops();
}

fn bench_monitoring_overhead(c: &mut Criterion) {
    let mut group = c.benchmark_group("monitoring_overhead");

    // Baseline: no monitoring
    group.bench_function("no_monitoring", |b| {
        b.iter(|| {
            black_box(std::thread::sleep(Duration::from_micros(10)));
        });
    });

    // With monitoring
    group.bench_function("with_monitoring", |b| {
        let collector = MetricsCollector::new();
        b.iter(|| {
            monitored_api_operation(black_box(&collector), 10);
        });
    });

    group.finish();
}

fn bench_metrics_collection(c: &mut Criterion) {
    let mut group = c.benchmark_group("metrics_collection");

    group.bench_function("record_event", |b| {
        let collector = MetricsCollector::new();
        b.iter(|| {
            collector.record_event();
        });
    });

    group.bench_function("record_response_time", |b| {
        let collector = MetricsCollector::new();
        b.iter(|| {
            collector.record_response_time(black_box(1000));
        });
    });

    group.bench_function("increment_decrement_ops", |b| {
        let collector = MetricsCollector::new();
        b.iter(|| {
            collector.increment_active_ops();
            collector.decrement_active_ops();
        });
    });

    group.finish();
}

fn bench_concurrent_collection(c: &mut Criterion) {
    let mut group = c.benchmark_group("concurrent_collection");

    group.bench_function("parallel_event_recording", |b| {
        let collector = MetricsCollector::new();
        b.iter(|| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let collector = collector.clone();
                    std::thread::spawn(move || {
                        for _ in 0..100 {
                            collector.record_event();
                        }
                    })
                })
                .collect();

            for handle in handles {
                handle.join().unwrap();
            }
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_monitoring_overhead,
    bench_metrics_collection,
    bench_concurrent_collection
);
criterion_main!(benches);
