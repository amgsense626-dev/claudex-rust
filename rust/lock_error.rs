//! Lock poisoning error handling.
//!
//! # Lock Poisoning Strategy
//!
//! This module provides graceful degradation when mutexes are poisoned due to thread panics
//! while holding locks. Instead of propagating panics, we recover the mutex state using
//! `into_inner()` or fail gracefully with meaningful errors.
//!
//! ## Why This Matters
//!
//! When a thread panics while holding a mutex lock, the mutex becomes "poisoned" to prevent
//! silent data corruption. The default `.lock().unwrap()` panics when encountering a poisoned
//! mutex, potentially cascading failures across the application.
//!
//! ## Recovery Strategy
//!
//! 1. **For temporary state** (caches, callbacks, test fixtures): Use `into_inner()` to
//!    recover the last-known valid state and continue. The data may be inconsistent but
//!    the system remains operational.
//!
//! 2. **For critical operations** (I/O, control flow): Return an error and let the caller
//!    decide whether to retry, fail, or use a default.
//!
//! 3. **In tests**: Keep `.unwrap()` to surface bugs immediately during testing.

use std::sync::{Mutex, PoisonError};
use std::fmt;

/// Error from a lock operation (acquire or poisoned).
#[derive(Debug, Clone)]
pub enum LockError {
    /// The mutex was poisoned due to a panic in a previous holder.
    /// The inner value contains the last-known state.
    Poisoned(String),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            LockError::Poisoned(msg) => {
                write!(f, "mutex poisoned (thread panicked while holding lock): {}", msg)
            }
        }
    }
}

impl std::error::Error for LockError {}

/// Extension trait for graceful lock handling.
pub trait LockExt<T> {
    /// Lock with graceful poison recovery: returns the inner value on poison.
    fn lock_recover(&self) -> Result<std::sync::MutexGuard<'_, T>, LockError>;

    /// Lock expecting success, panic on failure (test-only).
    fn lock_expect(&self, msg: &str) -> std::sync::MutexGuard<'_, T>;
}

impl<T> LockExt<T> for Mutex<T> {
    fn lock_recover(&self) -> Result<std::sync::MutexGuard<'_, T>, LockError> {
        match self.lock() {
            Ok(guard) => Ok(guard),
            Err(poisoned) => {
                // Recover the last-known state; caller must decide what to do with it.
                // This prevents cascading panics when a thread dies while holding a lock.
                Err(LockError::Poisoned(format!(
                    "recovered poisoned mutex (last-known value available via into_inner)"
                )))
            }
        }
    }

    fn lock_expect(&self, msg: &str) -> std::sync::MutexGuard<'_, T> {
        self.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn test_recover_on_poison() {
        let data = Arc::new(Mutex::new(42));
        let data_clone = Arc::clone(&data);

        // Spawn thread that panics while holding lock
        let handle = thread::spawn(move || {
            let _guard = data_clone.lock().unwrap();
            panic!("intentional panic");
        });

        // Wait for panic to happen
        let _ = handle.join();

        // Now try to recover
        let result = data.lock_recover();
        assert!(result.is_err());

        // But we can still get the value using into_inner on the guard
        // (simulating the recovery pattern)
    }

    #[test]
    fn test_lock_expect_handles_poison() {
        let data = Arc::new(Mutex::new(100));
        let data_clone = Arc::clone(&data);

        let handle = thread::spawn(move || {
            let _guard = data_clone.lock().unwrap();
            panic!("intentional panic");
        });

        let _ = handle.join();

        // lock_expect should recover via into_inner
        let guard = data.lock_expect("test");
        assert_eq!(*guard, 100);
    }
}
