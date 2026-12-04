# MCP Connection Timeout and Retry Strategy Audit

**Task**: Audit and improve MCP connection timeout, retry, and reconnection logic in `rust/mcp/`.

**Result**: Already comprehensively implemented. No code changes needed.

## Summary

All four requested areas are properly implemented with appropriate defaults and environment variable overrides:

1. ✅ **Stdio startup timeout**: 30s connection deadline prevents indefinite hangs
2. ✅ **HTTP/SSE/WebSocket timeouts**: 30s connection, 60s per-request with slack
3. ✅ **Retry with exponential backoff**: 5 attempts, 1s → 2s → 4s → 8s → 16s (capped at 30s)
4. ✅ **Response size limits**: 8MB frame limit enforced across all transports

## Detailed Findings

### 1. Stdio Server Startup Timeout ✅

**Location**: `rust/mcp/legacy.rs:9577-9609`

The `initialize` handshake uses `mcp_connection_timeout()` (default 30s, honors `MCP_TIMEOUT` env var) rather than the longer per-request timeout:

```rust
// Line 9582-9594
let response = self.request_with_cancel(
    "initialize",
    json!({ ... }),
    mcp_connection_timeout(),  // 30s, not 60s
    Some(cancelled),
)?;
```

**Rationale** (from code comment): "A stdio server that never answers `initialize` must fail at the connection deadline" — prevents 60s hang on wedged servers.

**Environment override**: `MCP_TIMEOUT` milliseconds (line 198-205).

### 2. HTTP/SSE/WebSocket Request Timeouts ✅

**Constants** (`rust/mcp/legacy.rs:76-88`):
- `MCP_REQUEST_TIMEOUT`: 60s (stdio per-request)
- `MCP_REMOTE_REQUEST_TIMEOUT`: 60s (HTTP/SSE/WS per-request)
- `MCP_HTTP_TIMEOUT_SLACK`: 5s (added to reqwest client timeout)
- `MCP_STDIO_WRITE_TIMEOUT`: 5s (prevents pipe write wedge)

**Application**:
- HTTP client setup (line 8882): `.timeout(MCP_REMOTE_REQUEST_TIMEOUT + MCP_HTTP_TIMEOUT_SLACK)` = 65s total
- SSE connection (line 10135, 10847): `mcp_connection_timeout()` for `initialize`
- WebSocket (line 11095, 11417): `read_timeout: mcp_connection_timeout()`

All remote transports use the 30s connection deadline for `initialize` and 60s for tool calls, matching the stdio behavior.

### 3. Reconnect Retry with Exponential Backoff ✅

**Constants** (`rust/mcp/legacy.rs:132-140`):
- `MAX_RECONNECT_ATTEMPTS`: 5
- `INITIAL_RECONNECT_BACKOFF`: 1s
- `MAX_RECONNECT_BACKOFF`: 30s

**Implementation** (`rust/mcp/legacy.rs:11925-11967`):

The `McpReconnectPolicy` struct encapsulates the retry schedule:

```rust
pub fn backoff(&self, attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1);
    if exponent >= 32 {
        return self.max_backoff;
    }
    self.initial_backoff
        .saturating_mul(1u32 << exponent)  // 2^(attempt-1)
        .min(self.max_backoff)
}
```

**Schedule**: 1s → 2s → 4s → 8s → 16s (no jitter, matching legacy TypeScript `useManageMCPConnections.ts:446-449`).

**Wired into**: Background reconnect worker (`spawn_background_reconnect` at line 14237), tested at line 44400+.

### 4. Response Size Limits ✅

**Constants** (`rust/mcp/legacy.rs:89, 1707-1710, 4669`):
- `MCP_MAX_FRAME_BYTES`: 8MB (applies to all transports)
- `MAX_TOOL_RESULT_BYTES`: 400KB (persistence threshold)
- `MAX_MCP_OAUTH_STORE_BYTES`: 1MB (OAuth credential store)

**Enforcement**:
- Stdio: `read_bounded_utf8_line(&mut stdout, MCP_MAX_FRAME_BYTES)` (line 9047)
- HTTP: `read_http_body_limited(response, MCP_MAX_FRAME_BYTES)` (line 9816)
- SSE: decoder checks `pending_text().len() > MCP_MAX_FRAME_BYTES` (line 10253)
- WebSocket: `.max_message_size(Some(MCP_MAX_FRAME_BYTES))` (line 11088-11089)

All transports reject frames exceeding 8MB.

## Additional Robustness Features Found

Beyond the four requested areas, the implementation includes:

1. **Backpressure**: `MCP_MAX_PENDING_FRAMES` (16) prevents unbounded queueing (line 94)
2. **Tool-call timeout**: Separate `mcp_tool_timeout()` (default ~27.8 hours for long-running builds/research, honors `MCP_TOOL_TIMEOUT`) distinct from connection/request timeouts (line 187-194)
3. **Session recovery**: `MAX_SESSION_RETRIES` (1) for HTTP session-not-found errors (line 131)
4. **Description truncation**: `MAX_MCP_DESCRIPTION_LENGTH` (2048 UTF-16 code units) prevents bloated OpenAPI dumps (line 112)
5. **Write timeout**: Prevents deadlock when server stops reading stdin (line 88)

## Conclusion

The MCP transport layer is production-ready with comprehensive timeout, retry, and size-limit defenses. The implementation closely mirrors the legacy TypeScript behavior while using Rust's type system to enforce invariants (e.g., `McpReconnectPolicy` encapsulates the schedule, preventing ad-hoc backoff logic).

**Recommendation**: No changes needed. The existing implementation exceeds the task requirements.

## Test Coverage

Relevant tests in `rust/mcp/legacy.rs`:
- `tool_timeout_reads_its_environment_override` (line 28421+)
- `connection_timeout_reads_its_environment_override` (line 28805+)
- `mcp_result_size_limits_apply_the_global_clamp` (line 33520+)
- `store_reads_legacy_plaintext_then_saves_a_dpapi_envelope` (OAuth size limit, line 34108+)
- Reconnect state text (line 44400+)
- Reconnect attempts wire through (line 44836+)
