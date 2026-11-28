//! Example integration of performance monitoring system

#[allow(dead_code)]
mod example {
    use crate::perf::{
        AlertingConfig, AlertingSystem, Dashboard, DiagnosticEngine, MetricsCollector,
        MetricsStore, PerformanceSnapshot, StorageConfig, SystemCollector,
    };
    use std::thread;
    use std::time::{Duration, Instant};

    /// Example: Basic monitoring setup
    pub fn basic_setup() {
        let collector = MetricsCollector::new();
        let system = SystemCollector::new(collector.clone());
        let store = MetricsStore::new(StorageConfig::default());
        let alerts = AlertingSystem::new(AlertingConfig::default());
        let dashboard = Dashboard::new();

        // Simulate some work
        for _ in 0..10 {
            collector.record_event();
            system.collect();

            let metrics = collector.collect();
            store.add(PerformanceSnapshot::now(metrics.clone()));

            let triggered = alerts.check(&metrics);
            if !triggered.is_empty() {
                eprintln!("Alerts triggered: {}", triggered.len());
            }

            thread::sleep(Duration::from_millis(100));
        }

        // Display dashboard
        let _ = dashboard.render(&store);
    }

    /// Example: Monitor an API operation
    pub fn monitor_api_operation<F, R>(
        collector: &MetricsCollector,
        operation: F,
    ) -> R
    where
        F: FnOnce() -> R,
    {
        collector.increment_active_ops();
        collector.record_event();

        let start = Instant::now();
        let result = operation();
        let elapsed = start.elapsed();

        collector.record_response_time(elapsed.as_micros() as u64);
        collector.decrement_active_ops();

        result
    }

    /// Example: Background metrics collection
    pub fn start_background_collector(
        collector: MetricsCollector,
        store: MetricsStore,
    ) -> thread::JoinHandle<()> {
        let system = SystemCollector::new(collector.clone());

        thread::spawn(move || {
            loop {
                system.collect();
                let metrics = collector.collect();
                store.add(PerformanceSnapshot::now(metrics));
                thread::sleep(Duration::from_secs(1));
            }
        })
    }

    /// Example: Generate diagnostic report
    pub fn generate_diagnostics(store: &MetricsStore) {
        let report = DiagnosticEngine::generate_report(store);
        println!("{}", report.summary());

        // Check for memory leaks
        if report.memory_analysis.potential_leak {
            eprintln!("⚠️  Memory leak detected!");
            eprintln!(
                "Growth rate: {:.2} MB/hour",
                report.memory_analysis.growth_rate_mb_per_hour
            );
        }
    }
}
