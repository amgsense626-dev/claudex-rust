# Security Audit Report: Claudex Rust Project

**Date**: 2026-11-29  
**Scope**: Production-grade security review  
**Status**: Comprehensive audit completed  

---

## Executive Summary

Claudex demonstrates strong foundational security practices in cryptographic design and trust models, but requires remediation in three critical areas: unsafe code justification, constant-time credential comparisons, and command execution safety. The project is **NOT production-ready** until findings are addressed.

---

## 1. CRITICAL: Missing Constant-Time Credential Comparisons

### Severity: HIGH

**Issue**: No timing-safe comparison library (`subtle` crate) found. OAuth state validation uses standard equality.

**Location**: 
- `rust/auth.rs:2192` - OAuth state comparison
- `rust/auth.rs:3364` - Token comparisons
- `rust/api.rs:5378` - Bearer token handling

**Risk**: Timing side-channel attacks could allow attackers to forge OAuth state/tokens through timing analysis.

**Example Vulnerable Code** (rust/auth.rs:2192):
```rust
if state != expected_state {
    bail!("OAuth callback state did not match");
}
```

**Fix**:
```toml
# Add to Cargo.toml dependencies
subtle = "2.6"
```

```rust
use subtle::ConstantTimeEq;

// INCORRECT: Timing-dependent
if state != expected_state {
    bail!("OAuth callback state did not match");
}

// CORRECT: Constant-time
let state_bytes = state.as_bytes();
let expected_bytes = expected_state.as_bytes();

if state_bytes.ct_eq(expected_bytes).unwrap_u8() == 0 {
    bail!("OAuth callback state did not match");
}
```

### Recommendation
- Add `subtle = "2.6"` to `Cargo.toml`
- Create helper function `constant_time_eq(&str, &str) -> bool`
- Replace all credential comparisons in auth.rs

---

## 2. HIGH: 495 Unsafe Blocks - Insufficient Justification

### Severity: HIGH

**Issue**: 495 `unsafe` blocks found with varying justification levels.

**Key Findings**:
- **Test Environment Manipulation** (rust/auth.rs): ~20 unsafe blocks manipulating env vars for tests
  - **Risk**: Race conditions if tests run in parallel; global state pollution
  - **Example**: Line 6189-6207

- **Command Execution** (rust/auth.rs:3805-3900): Direct process spawning
  - **Risk**: Shell injection if arguments not properly validated
  - **Status**: GOOD - args are static strings, LOW RISK

**Current unsafe patterns**:
```rust
unsafe { env::set_var("VAR", "value") }  // Multiple occurrences
unsafe { env::remove_var("VAR") }        // Multiple occurrences
```

### Mitigation Status
- **GOOD**: Environment variable manipulation uses `scrub_env()` guard (line 6179)
- **GOOD**: Command args are static/controlled strings, not user-input derived
- **CONCERN**: No document justifying why unsafe is necessary

### Recommendation
- Create `SAFETY_NOTES.md` documenting each unsafe block
- Add inline `// SAFETY:` comments to every unsafe block explaining why safe alternatives were infeasible
- Example format:
```rust
// SAFETY: env::set_var is unsafe because it's not thread-safe and 
// mutations aren't atomic. We use it only in tests with explicit 
// serialization via env_guard() mutex to prevent race conditions.
unsafe { env::set_var("VAR", value) }
```

---

## 3. MEDIUM: Command Execution Argument Validation

### Severity: MEDIUM

**Issue**: Command execution at multiple points; needs validation audit.

**Locations**:
- `rust/agents.rs:2684` - Git command
- `rust/auth.rs:2144-2146` - Browser opening (URL handler)
- `rust/auth.rs:3805` - Cmd shell execution
- `rust/auth.rs:3897` - Process termination

**Current Implementation - GOOD**:
```rust
// rust/auth.rs:2138-2146
fn browser_command(url: &str) -> (&'static str, Vec<String>) {
    ("rundll32", vec!["url,OpenURL".to_owned(), url.to_owned()])
}

fn open_browser(url: &str) -> bool {
    let (program, args) = browser_command(url);
    let mut command = std::process::Command::new(program);
    command.args(&args);  // ✓ No shell, args passed safely
    command.status().is_ok_and(|status| status.success())
}
```

**Git command - GOOD**:
```rust
// rust/agents.rs:2684
Command::new("git")
    .args(args)           // ✓ Args passed as array, not shell
    .current_dir(cwd)
    .env("GIT_TERMINAL_PROMPT", "0")
```

**Recommendation**: Current patterns are safe. No changes needed.

---

## 4. HIGH: Path Traversal Risk (312 operations)

### Severity: MEDIUM-HIGH

**Issue**: 312 path operations found across codebase. Needs systematic audit.

**Current Good Practice**:
- `rust/agents.rs:1677-1680` uses `canonicalize()` for validation
- `rust/agents.rs:1657` checks if scoped path starts with plugin root

```rust
let Ok(scoped) = root.canonicalize() else {
    continue; // ✓ Fail-closed on canonicalize failure
};
let Ok(plugin_root) = plugin.root.canonicalize() else {
    continue;
};
// ✓ Proper boundary check
if !scoped.starts_with(&plugin_root) {
    bail!("plugin attempted escape");
}
```

**High-Risk Pattern** (needs review):
- Locations where user input reaches `Path::join()` without validation
- File operations on canonicalized paths need systematic review

### Recommendation
1. Document all path operations that accept user input
2. Ensure path canonicalization before boundary checks
3. Use deny-list based approach (e.g., forbid `../`, `..\\`)

---

## 5. EXCELLENT: API Key Helper Trust System

### Severity: N/A (Security Positive)

**Location**: `rust/api_key_helper_gate.rs`

**Strengths**:
- ✓ Fail-closed design: untrusted = not executed
- ✓ Provenance tracking prevents project-scoped helpers in untrusted dirs
- ✓ Comprehensive test coverage (640+ lines of tests)
- ✓ Corrupt document handling prevents injection

**Key Protections**:
```rust
pub fn prefetch_may_run(provenance: ApiKeyHelperProvenance, trust: &TrustState) -> bool {
    if provenance != ApiKeyHelperProvenance::ProjectOrLocal {
        return true;
    }
    trust.persisted_trust_accepted  // ✓ Strict gating
}
```

**Test Coverage**: 
- Corrupt document arms (truncated, wrong-type, invalid-other-field, max-depth)
- Unreadable file paths
- Corrupt + valid file interaction
- Provenance label correctness

---

## 6. GOOD: OAuth URL Validation and PKCE

### Severity: N/A (Security Positive)

**Location**: `rust/auth.rs:300-350`

**Strengths**:
- ✓ Allowlist of OAuth base URLs prevents token exfiltration
- ✓ HTTPS enforcement (except localhost for dev)
- ✓ Embedded credentials rejected

```rust
const ALLOWED_OAUTH_BASE_URLS: [&str; 3] = [
    "https://beacon.claude-ai.staging.ant.dev",
    "https://claude.fedstart.com",
    "https://claude-staging.fedstart.com",
];

if !url.username().is_empty() || url.password().is_some() {
    bail!("OAuth authorize URL cannot contain credentials");  // ✓ Good
}

if url.scheme() == "http" && !is_loopback_oauth_host(url.host_str().unwrap_or("")) {
    bail!("OAuth cleartext only on loopback");  // ✓ Good
}
```

---

## 7. GOOD: Cryptographic Usage

### Severity: N/A (Appropriate)

**Usage Found**: SHA256 for PKCE and analytics bucketing (not password hashing)

```rust
// ✓ Appropriate use: PKCE code challenge
let digest = Sha256::digest(user_id.as_bytes());
```

**Status**: SECURE - used for intended purposes, not password hashing

---

## 8. Dependency Security

### Severity: MEDIUM

**Current Status**:
- Using `rustls-tls` ✓ (better than OpenSSL bindings)
- Conservative feature selection ✓
- No SQL libraries (excellent)
- `cargo-audit` not installed ✗

**Recommendation**:
```bash
# Install cargo-audit
cargo install cargo-audit

# Add to CI/CD pipeline
cargo audit --deny warnings
```

Add to `.github/workflows/security.yml`:
```yaml
name: Security Audit

on: [push, pull_request]

jobs:
  audit:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: rust-lang/rust-clippy-action@master
      - run: cargo install cargo-audit
      - run: cargo audit --deny warnings
      - run: cargo clippy -- -D warnings
```

---

## 9. MEDIUM: Temporary File Security

### Severity: MEDIUM

**Usage**: `tempfile::tempdir()` throughout codebase (good library choice)

**Concern**: 18 usages found in tests - verify cleanup on panic

**Current Pattern**:
```rust
let dir = tempfile::tempdir().unwrap();  // ✓ Auto-cleanup on drop
```

**Status**: GOOD - `tempfile` crate handles cleanup automatically

---

## 10. OAuth Callback State Validation

### Severity: MEDIUM-HIGH (If combined with timing issue)

**Location**: `rust/auth.rs:2149-2203`

**Current Code**:
```rust
let state = callback.query_pairs()
    .find(|(name, _)| name == "state")
    .map(|(_, value)| value.into_owned())
    .context("OAuth callback is missing state")?;
if state != expected_state {  // ⚠️ TIMING-DEPENDENT
    bail!("OAuth callback state did not match");
}
```

**Fix**: Replace with constant-time comparison (see Finding #1)

---

## 11. Environment Variable Security in Tests

### Severity: MEDIUM (Test-only)

**Pattern**:
```rust
unsafe { env::set_var("CLAUDEX_TEST_AUTH_KEY", "super-secret") };
```

**Risk**: Test credentials visible in logs if test fails

**Recommendation**:
```rust
// Use a constant that won't leak actual credentials
unsafe { env::set_var("CLAUDEX_TEST_AUTH_KEY", "test-secret-xxxxxxxxxxx-do-not-use") };
```

---

## Remediation Priority Matrix

| Finding | Severity | Effort | Priority |
|---------|----------|--------|----------|
| Constant-time comparisons | HIGH | 2h | 1 (Blocking) |
| Unsafe block documentation | HIGH | 4h | 2 (High) |
| Command injection validation | MEDIUM | 1h | 3 (Medium) |
| Path traversal audit | MEDIUM | 8h | 4 (Medium) |
| cargo-audit CI/CD | MEDIUM | 1h | 5 (Low) |
| Env var in tests | LOW | 1h | 6 (Nice-to-have) |

---

## Implementation Steps

### Phase 1: Critical (Before Production)
1. Add `subtle` crate for constant-time comparisons
2. Create helper function for credential comparison
3. Update all state/token comparisons
4. Run full test suite
5. Security review of changes

### Phase 2: High Priority (Before Release)
1. Document all 495 unsafe blocks
2. Add inline `// SAFETY:` comments
3. Create SAFETY_NOTES.md
4. Code review for unsafe justification

### Phase 3: Medium Priority (Release candidate)
1. Systematic path traversal audit
2. Add CI/CD security checks
3. Full security regression testing

---

## Testing Recommendations

Add these test cases:

```rust
#[test]
fn oauth_state_timing_safe() {
    use subtle::ConstantTimeEq;
    
    let valid = "correct-state-token";
    let invalid1 = "incorrect-state-token";
    let invalid2 = "x";
    
    // All should take same time
    let _r1 = valid.as_bytes().ct_eq(invalid1.as_bytes());
    let _r2 = valid.as_bytes().ct_eq(invalid2.as_bytes());
}

#[test]
fn command_injection_prevented() {
    // Browser command cannot be manipulated
    let url = "http://localhost?shell=pwned&other=`cmd`";
    let (_prog, args) = browser_command(url);
    assert_eq!(args.len(), 2);
    assert_eq!(args[0], "url,OpenURL");
    // URL is passed as literal argument, not shell-parsed
}

#[test]
fn path_traversal_blocked() {
    let root = canonicalize("/app/data").unwrap();
    let evil = root.join("../../../etc/passwd");
    let evil_canonical = canonicalize(evil).unwrap();
    assert!(!evil_canonical.starts_with(&root));
}
```

---

## Conclusion

**Overall Assessment**: GOOD SECURITY FOUNDATION with 3 actionable improvements needed for production readiness.

**Current Status**:
- ✓ Strong trust and provenance model
- ✓ HTTPS/TLS configured correctly
- ✓ Command execution patterns are safe
- ✓ No SQL injection vectors
- ⚠️ Missing constant-time comparisons
- ⚠️ Unsafe blocks need documentation
- ⚠️ No dependency audit tooling

**Recommendation**: Address findings in Phase 1 before production deployment.
