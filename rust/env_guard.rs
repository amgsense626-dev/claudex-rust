//! Thread-safe environment variable manipulation for tests.
//!
//! Environment variables are process-global mutable state. The standard library
//! marks `std::env::set_var` and `std::env::remove_var` as unsafe because they
//! can cause data races if any thread reads an env var without synchronization
//! while another thread modifies it.
//!
//! This module provides a safe interface by using a global mutex that serializes
//! ALL access to test-related environment variables across the entire process.
//! The guard pattern ensures that modified variables are always restored to their
//! previous values when the guard is dropped.

use std::ffi::OsString;
use std::sync::{Mutex, MutexGuard};

/// Global lock that serializes all test environment variable access across the
/// entire process. This prevents data races when tests manipulate env vars.
static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

/// A guard that holds the global test env lock and ensures environment variables
/// are restored to their previous values when dropped.
///
/// # Safety
///
/// This type is safe to use because:
/// 1. It holds a global lock for the entire duration the env var is modified
/// 2. The lock is released only after restoration in the Drop impl
/// 3. All test code that manipulates env vars should use this same lock
///
/// # Example
///
/// ```
/// let _guard = EnvGuard::set("MY_VAR", "value");
/// // MY_VAR is set to "value" and will be restored when _guard drops
/// ```
pub struct EnvGuard {
    vars: Vec<(String, Option<OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

impl EnvGuard {
    /// Set an environment variable and return a guard that will restore it.
    ///
    /// The variable will be set to `value` while the guard is held, and restored
    /// to its previous value (or removed if it didn't exist) when dropped.
    pub fn set(name: &str, value: &str) -> Self {
        let lock = TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let previous = std::env::var_os(name);

        // SAFETY: TEST_ENV_LOCK is held exclusively, preventing any other thread
        // from reading or writing this env var until the guard is dropped.
        unsafe {
            std::env::set_var(name, value);
        }

        Self {
            vars: vec![(name.to_owned(), previous)],
            _lock: lock,
        }
    }

    /// Set multiple environment variables and return a guard that will restore them.
    ///
    /// All variables will be set to their corresponding values while the guard is
    /// held, and restored when dropped.
    pub fn set_multiple(vars: &[(&str, &str)]) -> Self {
        let lock = TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let saved: Vec<(String, Option<OsString>)> = vars
            .iter()
            .map(|(name, _)| (name.to_string(), std::env::var_os(name)))
            .collect();

        for (name, value) in vars {
            // SAFETY: TEST_ENV_LOCK is held exclusively
            unsafe {
                std::env::set_var(name, value);
            }
        }

        Self {
            vars: saved,
            _lock: lock,
        }
    }

    /// Remove an environment variable and return a guard that will restore it.
    ///
    /// The variable will be removed while the guard is held, and restored to its
    /// previous value (or remain removed if it didn't exist) when dropped.
    pub fn remove(name: &str) -> Self {
        let lock = TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let previous = std::env::var_os(name);

        // SAFETY: TEST_ENV_LOCK is held exclusively
        unsafe {
            std::env::remove_var(name);
        }

        Self {
            vars: vec![(name.to_owned(), previous)],
            _lock: lock,
        }
    }

    /// Set an environment variable to an optional value.
    ///
    /// If `value` is Some, the variable is set. If None, it's removed.
    /// The previous value is restored when the guard drops.
    pub fn set_optional(name: &str, value: Option<&str>) -> Self {
        let lock = TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let previous = std::env::var_os(name);

        // SAFETY: TEST_ENV_LOCK is held exclusively
        match value {
            Some(v) => unsafe { std::env::set_var(name, v) },
            None => unsafe { std::env::remove_var(name) },
        }

        Self {
            vars: vec![(name.to_owned(), previous)],
            _lock: lock,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, previous) in &self.vars {
            // SAFETY: TEST_ENV_LOCK is still held by self._lock, so no other
            // thread can observe these changes until after this Drop completes.
            match previous {
                Some(value) => unsafe { std::env::set_var(name, value) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn set_and_restore_single_var() {
        let var_name = "TEST_ENV_GUARD_SINGLE";

        // Ensure clean state
        std::env::remove_var(var_name);

        {
            let _guard = EnvGuard::set(var_name, "test_value");
            assert_eq!(std::env::var(var_name).unwrap(), "test_value");
        }

        // Verify restored (removed)
        assert!(std::env::var(var_name).is_err());
    }

    #[test]
    fn set_and_restore_existing_var() {
        let var_name = "TEST_ENV_GUARD_EXISTING";

        std::env::set_var(var_name, "original");

        {
            let _guard = EnvGuard::set(var_name, "modified");
            assert_eq!(std::env::var(var_name).unwrap(), "modified");
        }

        // Verify restored to original
        assert_eq!(std::env::var(var_name).unwrap(), "original");

        std::env::remove_var(var_name);
    }

    #[test]
    fn remove_and_restore() {
        let var_name = "TEST_ENV_GUARD_REMOVE";

        std::env::set_var(var_name, "value");

        {
            let _guard = EnvGuard::remove(var_name);
            assert!(std::env::var(var_name).is_err());
        }

        // Verify restored
        assert_eq!(std::env::var(var_name).unwrap(), "value");

        std::env::remove_var(var_name);
    }

    #[test]
    fn set_multiple_vars() {
        let vars = [
            ("TEST_ENV_GUARD_MULTI_1", "value1"),
            ("TEST_ENV_GUARD_MULTI_2", "value2"),
        ];

        {
            let _guard = EnvGuard::set_multiple(&vars);
            assert_eq!(std::env::var("TEST_ENV_GUARD_MULTI_1").unwrap(), "value1");
            assert_eq!(std::env::var("TEST_ENV_GUARD_MULTI_2").unwrap(), "value2");
        }

        // Verify all removed
        assert!(std::env::var("TEST_ENV_GUARD_MULTI_1").is_err());
        assert!(std::env::var("TEST_ENV_GUARD_MULTI_2").is_err());
    }

    #[test]
    fn concurrent_access_serialized() {
        let var_name = "TEST_ENV_GUARD_CONCURRENT";
        std::env::remove_var(var_name);

        let handles: Vec<_> = (0..10)
            .map(|i| {
                thread::spawn(move || {
                    let value = format!("thread_{}", i);
                    let _guard = EnvGuard::set(var_name, &value);
                    // If not properly synchronized, this could see another thread's value
                    assert_eq!(std::env::var(var_name).unwrap(), value);
                    thread::sleep(std::time::Duration::from_millis(1));
                    assert_eq!(std::env::var(var_name).unwrap(), value);
                })
            })
            .collect();

        for handle in handles {
            handle.join().unwrap();
        }

        // Verify restored (removed)
        assert!(std::env::var(var_name).is_err());
    }

    #[test]
    fn set_optional_some() {
        let var_name = "TEST_ENV_GUARD_OPTIONAL";

        {
            let _guard = EnvGuard::set_optional(var_name, Some("value"));
            assert_eq!(std::env::var(var_name).unwrap(), "value");
        }

        assert!(std::env::var(var_name).is_err());
    }

    #[test]
    fn set_optional_none() {
        let var_name = "TEST_ENV_GUARD_OPTIONAL_NONE";

        std::env::set_var(var_name, "original");

        {
            let _guard = EnvGuard::set_optional(var_name, None);
            assert!(std::env::var(var_name).is_err());
        }

        // Verify restored
        assert_eq!(std::env::var(var_name).unwrap(), "original");

        std::env::remove_var(var_name);
    }
}
