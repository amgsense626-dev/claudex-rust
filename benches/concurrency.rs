use criterion::{black_box, criterion_group, criterion_main, Criterion};
use std::sync::{Arc, Mutex as StdMutex};
use parking_lot::Mutex as ParkingLotMutex;
use std::sync::atomic::{AtomicBool, Ordering};

fn bench_std_mutex_contention(c: &mut Criterion) {
    c.bench_function("std_mutex_10k_ops", |b| {
        let counter = Arc::new(StdMutex::new(0_u64));
        b.iter(|| {
            for _ in 0..10_000 {
                let mut guard = counter.lock().unwrap();
                *guard += 1;
                black_box(&*guard);
            }
        });
    });
}

fn bench_parking_lot_mutex_contention(c: &mut Criterion) {
    c.bench_function("parking_lot_mutex_10k_ops", |b| {
        let counter = Arc::new(ParkingLotMutex::new(0_u64));
        b.iter(|| {
            for _ in 0..10_000 {
                let mut guard = counter.lock();
                *guard += 1;
                black_box(&*guard);
            }
        });
    });
}

fn bench_mutex_bool_vs_atomic_bool(c: &mut Criterion) {
    let mut group = c.benchmark_group("bool_flag");

    group.bench_function("std_mutex_bool", |b| {
        let flag = Arc::new(StdMutex::new(false));
        b.iter(|| {
            for _ in 0..10_000 {
                *flag.lock().unwrap() = true;
                let val = *flag.lock().unwrap();
                black_box(val);
            }
        });
    });

    group.bench_function("atomic_bool", |b| {
        let flag = Arc::new(AtomicBool::new(false));
        b.iter(|| {
            for _ in 0..10_000 {
                flag.store(true, Ordering::SeqCst);
                let val = flag.load(Ordering::SeqCst);
                black_box(val);
            }
        });
    });

    group.finish();
}

fn bench_message_queue_patterns(c: &mut Criterion) {
    let mut group = c.benchmark_group("message_queue");

    group.bench_function("std_mutex_vec_push", |b| {
        let queue = Arc::new(StdMutex::new(Vec::<String>::new()));
        b.iter(|| {
            for i in 0..1_000 {
                queue.lock().unwrap().push(format!("msg{}", i));
            }
            queue.lock().unwrap().clear();
        });
    });

    group.bench_function("parking_lot_mutex_vec_push", |b| {
        let queue = Arc::new(ParkingLotMutex::new(Vec::<String>::new()));
        b.iter(|| {
            for i in 0..1_000 {
                queue.lock().push(format!("msg{}", i));
            }
            queue.lock().clear();
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_std_mutex_contention,
    bench_parking_lot_mutex_contention,
    bench_mutex_bool_vs_atomic_bool,
    bench_message_queue_patterns
);
criterion_main!(benches);
