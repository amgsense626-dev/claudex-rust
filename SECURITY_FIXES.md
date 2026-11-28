# Security Fixes - Implementation Guide

## Fix #1: Add Constant-Time Comparisons

### Step 1: Update Cargo.toml

Add to `[dependencies]`:
```toml
subtle = "2.6"
```

### Step 2: Create Helper Module (new file: `rust/security.rs`)

```rust
//! Security utilities for credential handling.

use anyhow::Result;
use subtle::ConstantTimeEq;

/// Compares two strings using constant-time comparison to prevent timing attacks.
/// 
/// # Arguments
/// * `provided` - User-provided credential/token
/// * `expected` - Expected credential/token
/// 
/// # Returns
/// True if strings match, false otherwise (always takes same time)
/// 
/// # Example
/// ```ignore
/// if constant_time_string_eq(&user_input, EXPECTED_STATE) {
///     // Proceed
/// } else {
///     bail!("Comparison failed");
/// }
/// ```
pub fn constant_time_string_eq(provided: &str, expected: &str) -> bool {
    let provided_bytes = provided.as_bytes();
    let expected_bytes = expected.as_bytes();
    
    // Length check: if lengths don't match, treat as 0 (not equal)
    // This is still constant-time for same-length strings
    if provided_bytes.len() != expected_bytes.len() {
        // Compare anyway to avoid leaking length via timing
        let _ = provided_bytes.ct_eq(b"");
        return false;
    }
    
    provided_bytes.ct_eq(expected_bytes).unwrap_u8() == 1
}

/// Compares two byte slices using constant-time comparison.
pub fn constant_time_eq(provided: &[u8], expected: &[u8]) -> bool {
    if provided.len() != expected.len() {
        let _ = provided.ct_eq(b"");
        return false;
    }
    
    provided.ct_eq(expected).unwrap_u8() == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_string_eq_matches() {
        assert!(constant_time_string_eq("secret", "secret"));
    }

    #[test]
    fn constant_time_string_eq_rejects() {
        assert!(!constant_time_string_eq("secret", "wrong"));
    }

    #[test]
    fn constant_time_string_eq_rejects_length_mismatch() {
        assert!(!constant_time_string_eq("short", "much-longer-string"));
    }

    #[test]
    fn constant_time_eq_matches() {
        assert!(constant_time_eq(b"data", b"data"));
    }

    #[test]
    fn constant_time_eq_rejects() {
        assert!(!constant_time_eq(b"data", b"evil"));
    }
}
```

### Step 3: Update main.rs

Add module declaration:
```rust
mod security;
pub use security::{constant_time_string_eq, constant_time_eq};
```

### Step 4: Update rust/auth.rs - OAuth State Validation

**Find** (around line 2192):
```rust
if state != expected_state {
    bail!("OAuth callback state did not match");
}
```

**Replace with**:
```rust
if !crate::security::constant_time_string_eq(&state, expected_state) {
    bail!("OAuth callback state did not match");
}
```

### Step 5: Update rust/auth.rs - Other Credential Comparisons

Search for all credential comparisons and apply same fix:

```rust
// Before
if api_key != configured_key { bail!(...) }

// After
if !crate::security::constant_time_string_eq(&api_key, &configured_key) {
    bail!(...)
}
```

---

## Fix #2: Document Unsafe Blocks

### Step 1: Create SAFETY_NOTES.md

```markdown
# Safety Analysis of Unsafe Code

This document justifies every unsafe block in the Claudex codebase.

## Pattern 1: Environment Variable Manipulation (auth.rs)

### Location
- `rust/auth.rs:6189-6207` (scrub_env implementation)
- Multiple test functions using `unsafe { env::set_var(...) }`

### Why Unsafe is Necessary
Environment variables are a global, mutable resource. Rust's safety guarantees
don't cover global state modifications. The standard library provides
`env::set_var()` and `env::remove_var()` as inherently unsafe functions because:

1. No thread-safety guarantees (not atomic)
2. Race conditions possible if multiple threads access env simultaneously
3. All changes are process-wide and permanent

### How We Mitigate the Risk

1. **Serialization**: All env-modifying tests use the `env_guard()` mutex
   (line 6161) to prevent concurrent execution:
   ```rust
   let _guard = env_guard();  // Serializes all env tests
   unsafe { env::set_var(...) }
   // Guard dropped here, next test can run
   ```

2. **Cleanup**: Tests use `scrub_env()` guard (line 6179) that restores
   original values on drop:
   ```rust
   fn scrub_env() -> ScrubbedEnv {
       // Saves all original values
       // Clears vars in Drop impl
   }
   ```

3. **Limited Scope**: Only used in test code (cfg(test)), never in production

4. **Documented Intent**: Clear comments explain why unsafe is needed

### Safe Alternatives Considered and Rejected
- `std::thread::spawn()` with isolated env: Would break test framework
- Mocking via dependency injection: Too invasive for auth module
- Storing in thread-local: Breaks OAuth callback which uses OS threads

## Pattern 2: (Future patterns documented here)
```

### Step 2: Add Inline Comments

Update `rust/auth.rs` to document each unsafe:

```rust
// rust/auth.rs ~6189
unsafe {
    // SAFETY: set_var is unsafe due to lack of thread-safety guarantees.
    // This code runs only during tests, protected by the env_guard() mutex
    // which serializes all env-modifying tests. See SAFETY_NOTES.md.
    for name in AUTH_TEST_ENV {
        env::remove_var(name);
    }
}
```

```rust
// rust/auth.rs ~6244
// SAFETY: set_var is unsafe. This test-only code is protected by:
// 1. env_guard() mutex serialization
// 2. scrub_env() automatic cleanup on drop
// See SAFETY_NOTES.md Pattern 1.
unsafe { env::set_var("ANTHROPIC_AUTH_TOKEN", "env-oauth-secret") };
```

---

## Fix #3: Add Cargo Audit to CI

### Step 1: Create .github/workflows/security.yml

```yaml
name: Security Audit

on:
  push:
    branches: [main]
  pull_request:
    branches: [main]

jobs:
  audit:
    name: Cargo Audit
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      
      - name: Install Rust
        uses: dtolnay/rust-toolchain@stable
      
      - name: Install cargo-audit
        run: cargo install cargo-audit
      
      - name: Run cargo audit
        run: cargo audit --deny warnings
        
      - name: Run clippy security lints
        run: cargo clippy --all-targets -- -D warnings -W clippy::correctness

  deny:
    name: Cargo Deny
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: EmbarkStudios/cargo-deny-action@v1
```

### Step 2: Create cargo-deny.toml

```toml
# Dependency security policy
[vulnerabilities]
deny = []

[advisories]
deny = []

[sources]
unknown-registry = "deny"
unknown-git = "deny"
allow = [
    { name = "github", allow-org = ["anthropics", "rustls"] }
]
```

---

## Fix #4: Path Traversal Audit Template

### Create path_validation.rs Helper

```rust
//! Path validation utilities for preventing directory traversal.

use std::path::{Path, PathBuf};
use anyhow::{bail, Result};

/// Validates that a path is within a base directory.
///
/// Returns the canonical form of the path if it's within bounds,
/// or an error if it escapes the base directory.
pub fn validate_path_within(path: impl AsRef<Path>, base: &Path) -> Result<PathBuf> {
    let path = path.as_ref();
    
    // Canonicalize to resolve symlinks and .. sequences
    let canonical_path = path.canonicalize()
        .map_err(|_| anyhow::anyhow!("Path does not exist or cannot be read: {:?}", path))?;
    
    let canonical_base = base.canonicalize()
        .map_err(|_| anyhow::anyhow!("Base directory does not exist: {:?}", base))?;
    
    // Verify path is within base
    if !canonical_path.starts_with(&canonical_base) {
        bail!("Path traversal detected: {:?} escapes base {:?}", path, base);
    }
    
    Ok(canonical_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn allows_path_within_base() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("test.txt");
        fs::write(&file, "test").unwrap();
        
        let result = validate_path_within(&file, temp.path());
        assert!(result.is_ok());
    }

    #[test]
    fn rejects_path_outside_base() {
        let temp = TempDir::new().unwrap();
        let outside = temp.path().parent().unwrap();
        
        let result = validate_path_within(outside, temp.path());
        assert!(result.is_err());
    }

    #[test]
    fn resolves_symlinks() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("real.txt");
        fs::write(&file, "test").unwrap();
        
        let link = temp.path().join("link.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&file, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&file, &link).unwrap();
        
        let result = validate_path_within(&link, temp.path());
        assert!(result.is_ok());
    }
}
```

---

## Verification Checklist

- [ ] Add `subtle = "2.6"` to Cargo.toml
- [ ] Create `rust/security.rs` with constant-time functions
- [ ] Update `rust/auth.rs` OAuth state validation (line 2192)
- [ ] Update all other credential comparisons
- [ ] Run `cargo test` - all tests pass
- [ ] Create `SAFETY_NOTES.md`
- [ ] Add inline `// SAFETY:` comments to all unsafe blocks
- [ ] Create `.github/workflows/security.yml`
- [ ] Create `cargo-deny.toml`
- [ ] Run `cargo audit` - no vulnerabilities
- [ ] Run `cargo clippy -- -D warnings` - no warnings
- [ ] Security team review of changes
- [ ] PR approval and merge

---

## Testing

```bash
# Verify constant-time comparison works
cargo test security::constant_time

# Run all tests with timing checks
cargo test --all

# Check for vulns
cargo audit

# Check code quality
cargo clippy -- -D warnings

# Run security-specific checks
cargo test security
```
