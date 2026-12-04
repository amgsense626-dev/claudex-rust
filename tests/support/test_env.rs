//! TestEnv fixture for isolated test environments.
//!
//! Provides process-wide isolation of environment variables and temporary
//! directories, allowing tests to run in parallel without interference.
//!
//! # Example
//!
//! ```ignore
//! #[test]
//! fn test_with_env_isolation() {
//!     let env = TestEnv::new();
//!     unsafe { std::env::set_var("MY_VAR", "value") };
//!     // On drop, MY_VAR is restored to its previous state
//! }
//! ```

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::MutexGuard;

/// Isolated test environment with exclusive process lock.
///
/// Holds a process-wide lock that serializes access to global state (env vars,
/// cwd). Provides a temporary directory and automatically restores environment
/// variables on drop.
pub struct TestEnv {
    /// Saved environment variables: (name, previous_value)
    saved_env: HashMap<&'static str, Option<OsString>>,
    /// Temporary directory for the test
    temp_dir: tempfile::TempDir,
    /// Process-wide lock held for the lifetime of this guard
    _lock: MutexGuard<'static, ()>,
}

impl TestEnv {
    /// Create a new isolated test environment.
    ///
    /// Takes the process-wide lock and creates a temporary directory.
    /// Call this at the start of a test that needs environment isolation.
    pub fn new() -> Self {
        let _lock = super::lock_test_env();
        let temp_dir = super::tempdir();
        Self {
            saved_env: HashMap::new(),
            temp_dir,
            _lock,
        }
    }

    /// Get the isolated temporary directory path.
    pub fn temp_dir(&self) -> &std::path::Path {
        self.temp_dir.path()
    }

    /// Set an environment variable and save its previous value for restoration.
    ///
    /// # Safety
    ///
    /// This modifies the process environment. It is safe to call because this
    /// fixture holds the process-wide lock, preventing concurrent modifications.
    pub fn set_var(&mut self, name: &'static str, value: impl Into<OsString>) {
        // Save the previous value if not already saved
        if !self.saved_env.contains_key(name) {
            self.saved_env.insert(name, std::env::var_os(name));
        }
        // SAFETY: This fixture holds the process-wide test lock
        unsafe { std::env::set_var(name, value.into()) };
    }

    /// Remove an environment variable and save its previous value.
    ///
    /// # Safety
    ///
    /// This modifies the process environment. It is safe to call because this
    /// fixture holds the process-wide lock.
    pub fn remove_var(&mut self, name: &'static str) {
        // Save the previous value if not already saved
        if !self.saved_env.contains_key(name) {
            self.saved_env.insert(name, std::env::var_os(name));
        }
        // SAFETY: This fixture holds the process-wide test lock
        unsafe { std::env::remove_var(name) };
    }

    /// Get a saved environment variable value (the original before this fixture modified it).
    pub fn get_saved(&self, name: &'static str) -> Option<OsString> {
        self.saved_env.get(name).and_then(|v| v.clone())
    }

    /// Create a file in the temp directory.
    pub fn create_file(&self, name: &str, content: &[u8]) -> std::io::Result<PathBuf> {
        let path = self.temp_dir.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, content)?;
        Ok(path)
    }

    /// Create a directory in the temp directory.
    pub fn create_dir(&self, name: &str) -> std::io::Result<PathBuf> {
        let path = self.temp_dir.path().join(name);
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        // Restore all saved environment variables in reverse order
        for (name, value) in self.saved_env.drain() {
            match value {
                Some(v) => {
                    // SAFETY: Still holding the process-wide lock
                    unsafe { std::env::set_var(name, v) };
                }
                None => {
                    // SAFETY: Still holding the process-wide lock
                    unsafe { std::env::remove_var(name) };
                }
            }
        }
        // Temp dir is automatically cleaned up
        // Lock is automatically released
    }
}

impl Default for TestEnv {
    fn default() -> Self {
        Self::new()
    }
}
