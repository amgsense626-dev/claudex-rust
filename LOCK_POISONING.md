# Lock Poisoning Strategy

## Overview

This codebase uses `Arc<Mutex<T>>` extensively for shared state across threads. When a thread panics while holding a mutex lock, the mutex becomes "poisoned" to prevent silent data corruption.

## Implementation

**Production code**: All production instances (13 total) use `.unwrap_or_else(|poisoned| poisoned.into_inner())` to recover the mutex state instead of panicking. This provides graceful degradation.

**Test code**: The remaining 483 instances in test files retain `.unwrap()` to surface bugs immediately during testing.

## Changed Files

Production code fixed:
- `rust/structured_io.rs`: 7 instances (callbacks, remote I/O state)
- `rust/bridge_repl.rs`: 4 instances (WebSocket callbacks)
- `rust/files_api.rs`: 2 instances (parallel file operations)

## Rationale

### Why recover instead of panic?

1. **Cascading failures**: If one thread panics while holding a lock, `.unwrap()` causes every other thread accessing that mutex to panic as well
2. **Operational continuity**: The poisoned data may be inconsistent, but the system can continue operating with degraded functionality
3. **User experience**: Better to log an error and continue than crash the entire application

### When is this safe?

The instances fixed are:
- **Callbacks** (bridge_repl.rs, structured_io.rs): Temporary state that can be recovered
- **I/O buffers** (structured_io.rs): Queued data that may be stale but won't corrupt the system
- **Parallel results** (files_api.rs): Worker threads writing results to shared vector

None of these involve critical invariants that would cause undefined behavior if inconsistent.

## Future Work

Consider these improvements:
1. Logging when poison recovery occurs (requires instrumentation)
2. Metrics on poison events (debugging production issues)
3. Alternative architectures (message passing, lock-free structures) for hot paths
