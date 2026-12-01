//! Concurrency stress tests to verify lock safety and performance.
//!
//! These tests ensure that the concurrency primitives work correctly under
//! contention and that lock poisoning is properly handled.

#![cfg(test)]

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use parking_lot::Mutex as ParkingLotMutex;

#[test]
fn stress_test_std_mutex_contention() {
    let counter = Arc::new(Mutex::new(0_u64));
    let num_threads = 50;
    let increments_per_thread = 1000;

    let handles: Vec<_> = (0..num_threads)
        .map(|_| {
            let counter = Arc::clone(&counter);
            thread::spawn(move || {
                for _ in 0..increments_per_thread {
                    let mut guard = counter.lock().unwrap();
                    *guard += 1;
                }
            })
        })
        .collect();

    for handle in handles {
        handle.join().unwrap();
    }

    let final_count = *counter.lock().unwrap();
    assert_eq!(final_count, num_threads * increments_per_thread);
}

#[test]
fn stress_test_parking_lot_mutex_contention() {
    let counter = Arc::new(ParkingLotMutex::new(0_u64));
    let num_threads = 50;
    let increments_per_thread = 1000;

    let handles: Vec<_> = (0..num_threads)
        .map(|_| {
            let counter = Arc::clone(&counter);
            thread::spawn(move || {
                for _ in 0..increments_per_thread {
                    let mut guard = counter.lock();
                    *guard += 1;
                }
            })
        })
        .collect();

    for handle in handles {
        handle.join().unwrap();
    }

    let final_count = *counter.lock();
    assert_eq!(final_count, num_threads * increments_per_thread);
}

#[test]
fn test_lock_poisoning_recovery() {
    let data = Arc::new(Mutex::new(vec![1, 2, 3]));
    let data_clone = Arc::clone(&data);

    // Poison the lock by panicking while holding it
    let handle = thread::spawn(move || {
        let mut guard = data_clone.lock().unwrap();
        guard.push(4);
        panic!("intentional panic to poison lock");
    });

    // Wait for the thread to panic
    let _ = handle.join();

    // Verify lock is poisoned
    assert!(data.lock().is_err());

    // Test recovery with unwrap_or_else
    let recovered = data.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // Data should contain the update that happened before panic
    assert_eq!(*recovered, vec![1, 2, 3, 4]);
}

#[test]
fn test_parking_lot_no_poisoning() {
    let data = Arc::new(ParkingLotMutex::new(vec![1, 2, 3]));
    let data_clone = Arc::clone(&data);

    // Panic while holding parking_lot::Mutex
    let handle = thread::spawn(move || {
        let mut guard = data_clone.lock();
        guard.push(4);
        panic!("intentional panic");
    });

    // Wait for the thread to panic
    let _ = handle.join();

    // parking_lot::Mutex doesn't have poisoning - lock succeeds
    let guard = data.lock();
    assert_eq!(*guard, vec![1, 2, 3, 4]);
}

#[test]
fn test_atomic_bool_concurrent_access() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let flag = Arc::new(AtomicBool::new(false));
    let num_threads = 100;

    let handles: Vec<_> = (0..num_threads)
        .map(|_| {
            let flag = Arc::clone(&flag);
            thread::spawn(move || {
                // Try to set the flag
                flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            })
        })
        .collect();

    let successful_sets: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|&success| success)
        .collect();

    // Exactly one thread should have succeeded in setting the flag
    assert_eq!(successful_sets.len(), 1);
    assert!(flag.load(Ordering::SeqCst));
}

#[test]
fn test_rwlock_read_contention() {
    use std::sync::RwLock;

    let data = Arc::new(RwLock::new(vec![1, 2, 3, 4, 5]));
    let num_readers = 50;

    let handles: Vec<_> = (0..num_readers)
        .map(|_| {
            let data = Arc::clone(&data);
            thread::spawn(move || {
                for _ in 0..100 {
                    let guard = data.read().unwrap();
                    assert_eq!(guard.len(), 5);
                    // Simulate some read work
                    thread::sleep(Duration::from_micros(10));
                }
            })
        })
        .collect();

    for handle in handles {
        handle.join().unwrap();
    }
}

#[test]
fn test_rwlock_write_correctness() {
    use std::sync::RwLock;

    let data = Arc::new(RwLock::new(0_u64));
    let num_writers = 20;
    let writes_per_thread = 50;

    let handles: Vec<_> = (0..num_writers)
        .map(|_| {
            let data = Arc::clone(&data);
            thread::spawn(move || {
                for _ in 0..writes_per_thread {
                    let mut guard = data.write().unwrap();
                    *guard += 1;
                }
            })
        })
        .collect();

    for handle in handles {
        handle.join().unwrap();
    }

    let final_count = *data.read().unwrap();
    assert_eq!(final_count, num_writers * writes_per_thread);
}

#[test]
fn benchmark_mutex_lock_acquisition() {
    use std::time::Instant;

    // Benchmark std::sync::Mutex
    let std_mutex = Arc::new(Mutex::new(0_u64));
    let start = Instant::now();
    for _ in 0..10_000 {
        let mut guard = std_mutex.lock().unwrap();
        *guard += 1;
    }
    let std_duration = start.elapsed();

    // Benchmark parking_lot::Mutex
    let parking_mutex = Arc::new(ParkingLotMutex::new(0_u64));
    let start = Instant::now();
    for _ in 0..10_000 {
        let mut guard = parking_mutex.lock();
        *guard += 1;
    }
    let parking_duration = start.elapsed();

    println!("std::sync::Mutex: {:?}", std_duration);
    println!("parking_lot::Mutex: {:?}", parking_duration);

    // parking_lot should be faster (but don't assert in case of system variation)
    // Typical results: parking_lot is 2-3x faster
}

#[test]
fn test_concurrent_message_queue() {
    // Simulates the Vec<String> pattern in bridge_repl.rs
    let queue = Arc::new(Mutex::new(Vec::<String>::new()));
    let num_producers = 10;
    let messages_per_producer = 100;

    let handles: Vec<_> = (0..num_producers)
        .map(|id| {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                for i in 0..messages_per_producer {
                    let mut guard = queue.lock().unwrap();
                    guard.push(format!("producer-{}-msg-{}", id, i));
                }
            })
        })
        .collect();

    for handle in handles {
        handle.join().unwrap();
    }

    let final_queue = queue.lock().unwrap();
    assert_eq!(final_queue.len(), num_producers * messages_per_producer);
}

#[test]
#[should_panic(expected = "intentional panic")]
fn test_lock_unwrap_panics_on_poison() {
    let data = Arc::new(Mutex::new(0));
    let data_clone = Arc::clone(&data);

    // Poison the lock
    let _ = thread::spawn(move || {
        let _guard = data_clone.lock().unwrap();
        panic!("poison");
    })
    .join();

    // This should panic with .unwrap()
    let _guard = data.lock().unwrap();
}
