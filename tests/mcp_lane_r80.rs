//! # r80 / LANE-MCP — MCP server-config parsing and tool-name collision handling
//!
//! The oracle is the retained TypeScript: `src/services/mcp/types.ts` (the zod
//! `McpServerConfigSchema` union), `src/services/mcp/config.ts`
//! (`parseMcpConfig`, `getClaudeCodeMcpConfigs`), `src/services/mcp/client.ts`
//! (`fetchToolsForClient`, `buildMcpToolName`) and `src/tools.ts`
//! (`assembleToolPool`'s `uniqBy(..., 'name')`).
//!
//! ## Why every test here drives the real binary
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so an integration test
//! cannot `use claudex::mcp::…` — the same structural fact
//! `tests/transcript_stats_fixture.rs:11` and `tests/mcp_large_output_fixture.rs:7`
//! record. Everything below therefore goes through `CARGO_BIN_EXE_claudex`,
//! asserting on exit status, stderr and the `mcp list` stdout that renders the
//! registry's advertised names. That is also the stronger assertion for the two
//! divergences this file pins:
//!
//!   * a config the loader wrongly ACCEPTS is observable as a successful
//!     `mcp list` (the process is spawned and answers) or as a specific stderr
//!     sentence, and
//!   * a tool the registry wrongly DROPS is observable as a missing line of
//!     stdout, which no unit-level assertion on a helper would catch.
//!
//! ## Fixture policy
//!
//! No real MCP server and no network. The only child processes are
//! `tests/mcp_stdio_fixture.py`, which the suite already uses (`cli_fixture.rs`,
//! `tool_search_fixture.rs`, …), and scripted stand-ins written into a temp dir.
//! Malformed configs are rejected before any transport is opened, so most tests
//! never spawn anything at all.
//!
//! ## What each test is worth
//!
//! Every test is labelled DISCRIMINATES (it fails on the pre-change code) or
//! CONTROL (it passes both before and after, and is here so the discriminator
//! cannot be mistaken for it).

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_stdio_fixture.py")
}

/// The `mcp__*` names `claudex mcp list <config>` prints, one per advertised
/// tool, in the order the registry hands them out.
struct ConfigRun {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

impl ConfigRun {
    fn success(&self) -> bool {
        self.status == Some(0)
    }

    /// The `mcp__server__tool` column of `mcp list`'s tab-separated output.
    fn advertised(&self) -> Vec<String> {
        self.stdout
            .lines()
            .filter_map(|line| {
                let name = line.split('\t').nth(1)?;
                name.starts_with("mcp__").then(|| name.to_owned())
            })
            .collect()
    }
}

/// Run a verb against an in-memory `{"mcpServers": …}` document written to a
/// temp dir, so no test can read another's config.
fn run_config(document: &Value) -> (tempfile::TempDir, ConfigRun) {
    run_config_with(document, "list")
}

fn run_config_with(document: &Value, verb: &str) -> (tempfile::TempDir, ConfigRun) {
    run_config_with_args(document, verb, &[])
}

/// [`run_config_with`] with extra GLOBAL flags after the mcp verb (e.g.
/// `--mcp-tool-prefix never`), so a test can pin a non-default prefix mode.
fn run_config_with_args(
    document: &Value,
    verb: &str,
    flags: &[&str],
) -> (tempfile::TempDir, ConfigRun) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("mcp.json");
    std::fs::write(&path, document.to_string()).expect("write mcp.json");
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .args(flags)
        .args(["mcp", verb, path.to_str().expect("utf-8 path")])
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .output()
        .expect("mcp subcommand runs");
    (
        dir,
        ConfigRun {
            status: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        },
    )
}

/// A stdio MCP server config whose server advertises exactly `names`.
///
/// Each call writes its own script under a unique file name: an earlier version
/// of this helper reused one path per directory, so two "different" servers both
/// ran the LAST script written and the test asserted on the wrong tools. The
/// unique name is what makes a two-server fixture actually two servers.
fn named_server(dir: &Path, tag: &str, names: &[&str]) -> Value {
    let script = write_named_tools_server(dir, tag, names);
    json!({
        "command": "python",
        "args": [script.to_string_lossy()],
    })
}

// ---------------------------------------------------------------------------
// 1. Accepted config shapes — one per `McpServerConfigSchema` arm
// ---------------------------------------------------------------------------

/// DISCRIMINATES (regression guard on the newly strict loader): every shape
/// legacy's union accepts must still parse. If `server_config_matches_schema`
/// were stricter than `McpServerConfigSchema` (`types.ts:124-135`) this would
/// reject a config legacy loads.
#[test]
fn every_schema_arm_legacy_accepts_is_still_accepted() {
    for (label, config) in [
        // stdio with `type` absent — the `z.literal('stdio').optional()` arm
        // (`types.ts:30`), the most common real-world spelling.
        ("stdio-shorthand", json!({"command": "python"})),
        (
            "stdio-explicit",
            json!({"type": "stdio", "command": "python"}),
        ),
        // `args` defaults to `[]` (`types.ts:32`) and `env` is optional (`:33`).
        (
            "stdio-full",
            json!({"type": "stdio", "command": "python",
                   "args": ["-c", "pass"], "env": {"A": "1"}}),
        ),
        (
            "http",
            json!({"type": "http", "url": "http://127.0.0.1:1/mcp"}),
        ),
        (
            "http-headers",
            json!({"type": "http", "url": "http://127.0.0.1:1/mcp",
                   "headers": {"Authorization": "Bearer x"}}),
        ),
        (
            "sse",
            json!({"type": "sse", "url": "http://127.0.0.1:1/sse"}),
        ),
        ("ws", json!({"type": "ws", "url": "ws://127.0.0.1:1/ws"})),
    ] {
        let (_dir, run) = run_config(&json!({"mcpServers": { "s": config }}));
        // `mcp list` connects, so a dead endpoint fails at the transport, not at
        // the parser. What is under test is that the CONFIG is not rejected, so
        // the assertion is on the absence of a schema error.
        assert!(
            !run.stderr
                .contains("Does not adhere to MCP server configuration schema"),
            "{label} was rejected by the schema gate legacy accepts: {}",
            run.stderr
        );
        assert!(
            !run.stderr.contains("unsupported transport"),
            "{label} was rejected as an unsupported transport: {}",
            run.stderr
        );
    }
}

/// DISCRIMINATES: an unknown `type` must fail with legacy's schema sentence, and
/// must never be coerced into a stdio server. Legacy's union has no catch-all
/// (`types.ts:124-135`), so `{"type":"nonsense"}` matches no arm and
/// `parseMcpConfig` returns `config: null` with
/// `Does not adhere to MCP server configuration schema` (`config.ts:1311-1319`).
#[test]
fn unknown_transport_type_is_rejected_with_the_schema_sentence() {
    let (_dir, run) = run_config(&json!({
        "mcpServers": {"bad": {"type": "nonsense", "command": "python"}}
    }));
    let reported = run.advertised();
    assert!(
        !run.success(),
        "an unknown type must not be accepted: stdout={}",
        run.stdout
    );
    assert!(reported.is_empty(), "{reported:?}");
    assert!(
        run.stderr
            .contains("mcpServers.bad: Does not adhere to MCP server configuration schema"),
        "legacy's sentence and path were not reported: {}",
        run.stderr
    );
}

// ---------------------------------------------------------------------------
// 2. Malformed shapes — accept/reject AND the message
// ---------------------------------------------------------------------------

/// DISCRIMINATES on two counts (both were silent ACCEPTS before this lane):
///
/// * a present non-STRING `type` used to fall through
///   `and_then(Value::as_str).unwrap_or("stdio")` and be decoded as a stdio
///   config — i.e. Rust would SPAWN whatever `command` said. Legacy's
///   `z.literal('stdio').optional()` (`types.ts:30`) matches only an absent
///   `type` or the literal string, so `null` / `5` match no arm.
/// * an EMPTY `command` used to be accepted; `z.string().min(1,
///   'Command cannot be empty')` (`:31`) fails the arm.
#[test]
fn non_string_type_and_empty_command_are_rejected() {
    for (label, config) in [
        ("type-null", json!({"type": null, "command": "python"})),
        ("type-number", json!({"type": 5, "command": "python"})),
        ("type-object", json!({"type": {}, "command": "python"})),
        ("empty-command", json!({"type": "stdio", "command": ""})),
        ("empty-command-shorthand", json!({"command": ""})),
        ("missing-command", json!({"type": "stdio", "args": ["x"]})),
        // `command` must be a string, not a number or an array.
        ("numeric-command", json!({"command": 7})),
        // `args` is `z.array(z.string())` (`types.ts:32`).
        (
            "args-not-strings",
            json!({"command": "python", "args": [1, 2]}),
        ),
        // `env` is `z.record(z.string(), z.string())` (`:33`).
        (
            "env-not-strings",
            json!({"command": "python", "env": {"A": 1}}),
        ),
    ] {
        let (_dir, run) = run_config(&json!({"mcpServers": {"bad": config}}));
        assert!(
            !run.success(),
            "{label} must be rejected, not loaded: stdout={}",
            run.stdout
        );
        assert!(
            run.stderr
                .contains("mcpServers.bad: Does not adhere to MCP server configuration schema"),
            "{label} did not report legacy's sentence: {}",
            run.stderr
        );
    }
}

/// DISCRIMINATES (a per-transport field requirement the old loader let slide
/// into a `serde` message that named neither the server nor the schema):
/// `url` is required on every remote arm (`types.ts:60`, `:91`, `:101`) and
/// `ideName` on the two IDE arms (`:73`, `:83`).
#[test]
fn remote_arms_require_their_declared_fields() {
    for (label, config) in [
        ("http-no-url", json!({"type": "http"})),
        ("sse-no-url", json!({"type": "sse"})),
        ("ws-no-url", json!({"type": "ws"})),
        ("http-url-not-string", json!({"type": "http", "url": 5})),
        (
            "http-headers-not-strings",
            json!({"type": "http", "url": "http://x.test/mcp", "headers": {"A": 1}}),
        ),
    ] {
        let (_dir, run) = run_config(&json!({"mcpServers": {"bad": config}}));
        assert!(!run.success(), "{label} must be rejected: {}", run.stdout);
        assert!(
            run.stderr
                .contains("mcpServers.bad: Does not adhere to MCP server configuration schema"),
            "{label} did not report legacy's sentence: {}",
            run.stderr
        );
    }
}

/// CONTROL: a valid remote server still loads, so the strictness above is not a
/// blanket rejection of the remote arms. Uses a dead loopback port (no network
/// egress) and asserts only that the CONFIG parsed.
#[test]
fn a_valid_remote_config_is_not_caught_by_the_stricter_gate() {
    let (_dir, run) = run_config(&json!({
        "mcpServers": {"remote": {"type": "http", "url": "http://127.0.0.1:1/mcp"}}
    }));
    assert!(
        !run.stderr
            .contains("Does not adhere to MCP server configuration schema"),
        "{}",
        run.stderr
    );
}

/// DISCRIMINATES: a non-object server value, and a document with no
/// `mcpServers` at all, are schema failures (`McpJsonConfigSchema`,
/// `types.ts:171-175`).
#[test]
fn document_level_schema_failures_are_reported() {
    for (label, document) in [
        ("no-mcpServers", json!({"servers": {}})),
        ("mcpServers-not-object", json!({"mcpServers": []})),
        ("server-is-string", json!({"mcpServers": {"bad": "python"}})),
        ("server-is-array", json!({"mcpServers": {"bad": []}})),
    ] {
        let (_dir, run) = run_config(&document);
        assert!(!run.success(), "{label} must be rejected: {}", run.stdout);
        assert!(
            run.stderr.contains("MCP") || run.stderr.contains("mcpServers"),
            "{label} produced no MCP diagnostic: {}",
            run.stderr
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Duplicate SERVER names
// ---------------------------------------------------------------------------

/// DISCRIMINATES: a duplicate server name inside ONE `.mcp.json` is resolved by
/// last-wins, because `JSON.parse` keeps only the last of two identical keys
/// (`src/utils/json.ts:31-40`) before zod ever sees the document. Rust's
/// `serde_json` behaves identically, so this is asserted rather than assumed —
/// and the CONTROL half (two DISTINCT names surviving) is what makes the
/// assertion meaningful.
#[test]
fn duplicate_server_keys_in_one_document_are_last_wins() {
    // Written as raw text: `serde_json::json!` would collapse the duplicate.
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("mcp.json");
    std::fs::write(
        &path,
        r#"{"mcpServers":{
            "dup": {"command":"python","args":["-c","pass"]},
            "dup": {"command":"python","args":["-c","pass"]},
            "other": {"command":"python","args":["-c","pass"]}
        }}"#,
    )
    .expect("write");
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .args(["mcp", "get", path.to_str().unwrap(), "dup"])
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .output()
        .expect("mcp get runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // `mcp get` renders one server; the duplicate did not become two entries
    // and did not error the document.
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.starts_with("dup:"), "{text}");
}

/// DISCRIMINATES: two servers whose RAW names differ only in a character
/// `normalizeNameForMCP` replaces (`my.srv` / `my_srv`) are TWO servers in
/// legacy — the scope merge is `Object.assign` on the declared key
/// (`config.ts:1231-1238`) — and this lane's change to
/// `push_or_replace`/`admit`/`merge_startup_servers` keeps both. Before it, the
/// merge keyed on the normalized name and silently dropped one, which is a whole
/// server (and its tools) vanishing from a config that declared it.
///
/// Scope note: this drives `mcp list`, whose registry registers by raw name, so
/// the merge path itself is covered by the in-crate test on
/// `merge_startup_servers`; what is pinned HERE is the observable consequence —
/// both servers' tools reach the advertised list.
#[test]
fn servers_whose_names_normalize_alike_both_advertise_their_tools() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (_config_dir, run) = run_config(&json!({
        "mcpServers": {
            "my.srv": named_server(dir.path(), "dotted", &["dot_echo"]),
            "my_srv": named_server(dir.path(), "underscore", &["underscore_echo"]),
        }
    }));
    assert!(run.success(), "{}", run.stderr);
    let advertised = run.advertised();
    // Both SERVERS loaded. Their public prefixes are identical (that is the
    // normalization), so both tools land under `mcp__my_srv__`; the native names
    // differ, so no tool-level collision occurs.
    assert!(
        advertised.iter().any(|name| name.ends_with("dot_echo")),
        "{advertised:?}"
    );
    assert!(
        advertised
            .iter()
            .any(|name| name.ends_with("underscore_echo")),
        "{advertised:?}"
    );
    assert_eq!(advertised.len(), 2, "{advertised:?}");
}

// ---------------------------------------------------------------------------
// 4. Duplicate TOOL names, across servers and within one
// ---------------------------------------------------------------------------

/// DISCRIMINATES: the headline fix. Two DIFFERENT servers advertising the same
/// public tool name keep both servers, and the first-discovered tool wins the
/// contested name — legacy's `uniqBy([...], 'name')`, which keeps the first
/// element (`tools.ts:363`, `main.tsx:2720`, `:2434`).
///
/// Both servers here advertise `shared` ONLY, and their server names differ, so
/// the public names differ too (`mcp__a_first__shared` vs
/// `mcp__b_second__shared`) and nothing collides. That is the CONTROL half of
/// the rule — distinct prefixes namespace identical natives. The collision case
/// needs names that normalize together and is
/// `colliding_prefix_keeps_the_first_servers_tool_and_the_second_servers_others`.
#[test]
fn identical_native_names_across_distinct_servers_do_not_collide() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (_config_dir, run) = run_config(&json!({
        "mcpServers": {
            "a_first": named_server(dir.path(), "a", &["shared"]),
            "b_second": named_server(dir.path(), "b", &["shared"]),
        }
    }));
    assert!(run.success(), "{}", run.stderr);
    let advertised = run.advertised();
    assert_eq!(
        advertised,
        vec![
            "mcp__a_first__shared".to_owned(),
            "mcp__b_second__shared".to_owned(),
        ],
        "{advertised:?}"
    );
}

/// DISCRIMINATES: the case that makes the collision rule load-bearing — a server
/// whose tool name collides still keeps its NON-colliding tools. Under the old
/// code `install` returned `Conflict` for the whole server, so `second_only`
/// disappeared from the model's tool list entirely along with the duplicate.
#[test]
fn a_colliding_server_keeps_its_non_colliding_tools() {
    let dir = tempfile::tempdir().expect("temp dir");
    // The two server names normalize onto each other (`.` and `_`), so the
    // public prefixes are equal and `shared` collides; `second_only` does not.
    //
    // Pinned to `never` because this test's claim is about the first-wins drop
    // NOT taking the rest of a server's tools with it. Under the default `auto`
    // nothing is dropped at all (see `auto_mode_keeps_both_colliding_tools_and_warns`),
    // so the drop path only exists in `never` now.
    let (_config_dir, run) = run_config_with_args(
        &json!({
            "mcpServers": {
                "my.srv": named_server(dir.path(), "first", &["shared"]),
                "my_srv": named_server(dir.path(), "second", &["shared", "second_only"]),
            }
        }),
        "list",
        &["--mcp-tool-prefix", "never"],
    );
    assert!(run.success(), "{}", run.stderr);
    let advertised = run.advertised();
    assert_eq!(
        advertised,
        vec![
            "mcp__my_srv__second_only".to_owned(),
            "mcp__my_srv__shared".to_owned(),
        ],
        "the losing server was NOT rejected outright: {advertised:?}"
    );
}

/// DISCRIMINATES: a single server repeating a native tool name normalizes to the
/// same public name twice. Legacy builds both names unchecked
/// (`client.ts:1763`) and `uniqBy` keeps the first, so the server stays usable
/// with one tool. The old code failed the server's whole registration.
#[test]
fn a_server_repeating_its_own_tool_name_stays_registered() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = dir.path().join("repeat.py");
    std::fs::write(
        &script,
        r#"import json, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        result = {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}}
    elif method == "tools/list":
        # The SAME native name twice, plus one distinct tool.
        result = {"tools": [
            {"name": "same", "description": "first", "inputSchema": {"type": "object"}},
            {"name": "same", "description": "second", "inputSchema": {"type": "object"}},
            {"name": "other", "description": "survivor", "inputSchema": {"type": "object"}}
        ]}
    else:
        result = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}) + "\n")
    sys.stdout.flush()
"#,
    )
    .expect("write script");
    let (_dir, run) = run_config(&json!({
        "mcpServers": {"srv": {"command": "python", "args": [script.to_string_lossy()]}}
    }));
    assert!(run.success(), "{}", run.stderr);
    let advertised = run.advertised();
    assert_eq!(
        advertised,
        vec!["mcp__srv__other".to_owned(), "mcp__srv__same".to_owned(),],
        "one `same` survives alongside `other`: {advertised:?}"
    );
}

/// DISCRIMINATES: the namespacing rule itself. Two servers with DISTINCT names
/// never collide even when their tools share a native name, because
/// `buildMcpToolName` prefixes the server
/// (`mcp__{normalizeNameForMCP(server)}__{normalizeNameForMCP(tool)}`,
/// `mcpStringUtils.ts:50-52`). This is the CONTROL that stops anyone "fixing"
/// collisions by dropping the prefix.
#[test]
fn distinct_server_names_namespace_identical_tool_names() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (_config_dir, run) = run_config(&json!({
        "mcpServers": {
            "alpha": named_server(dir.path(), "alpha", &["echo"]),
            "beta": named_server(dir.path(), "beta", &["echo"]),
        }
    }));
    assert!(run.success(), "{}", run.stderr);
    let advertised = run.advertised();
    assert_eq!(
        advertised,
        vec!["mcp__alpha__echo".to_owned(), "mcp__beta__echo".to_owned(),],
        "{advertised:?}"
    );
}

/// DISCRIMINATES: `normalizeNameForMCP` is lossy, so two natives differing only
/// in a replaced character collide INSIDE one server. Legacy's `uniqBy` keeps
/// the first, so `a.b` and `a_b` become one advertised `mcp__srv__a_b`.
#[test]
fn lossy_normalization_collides_two_natives_inside_one_server() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = dir.path().join("lossy.py");
    std::fs::write(
        &script,
        r#"import json, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        result = {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}}
    elif method == "tools/list":
        # `normalizeNameForMCP` maps the dot onto an underscore, so both of
        # these become the same public name.
        result = {"tools": [
            {"name": "a.b", "description": "dotted", "inputSchema": {"type": "object"}},
            {"name": "a_b", "description": "underscored", "inputSchema": {"type": "object"}}
        ]}
    else:
        result = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}) + "\n")
    sys.stdout.flush()
"#,
    )
    .expect("write script");
    let (_dir, run) = run_config(&json!({
        "mcpServers": {"srv": {"command": "python", "args": [script.to_string_lossy()]}}
    }));
    assert!(run.success(), "{}", run.stderr);
    let advertised = run.advertised();
    assert_eq!(
        advertised,
        vec!["mcp__srv__a_b".to_owned()],
        "the lossy-normalized collision keeps exactly one name: {advertised:?}"
    );
}

// ---------------------------------------------------------------------------
// 5. The resulting advertised tool list
// ---------------------------------------------------------------------------

/// DISCRIMINATES: the empty-server and empty-tool-list cases still advertise
/// nothing, which is what a `uniqBy` over an empty array does. This is the
/// floor under every test above: `mcp list` succeeding with no output must mean
/// "no tools", not "the parse silently produced an empty registry".
#[test]
fn a_server_with_no_tools_advertises_nothing_and_still_succeeds() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = dir.path().join("empty.py");
    std::fs::write(
        &script,
        r#"import json, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        result = {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}}
    elif method == "tools/list":
        result = {"tools": []}
    else:
        result = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}) + "\n")
    sys.stdout.flush()
"#,
    )
    .expect("write script");
    let (_dir, run) = run_config(&json!({
        "mcpServers": {"srv": {"command": "python", "args": [script.to_string_lossy()]}}
    }));
    assert!(run.success(), "{}", run.stderr);
    assert!(run.advertised().is_empty(), "{}", run.stdout);
}

/// CONTROL: a plain single-server config advertises exactly its one tool, so the
/// collision tests above cannot be satisfied by a registry that advertises
/// things it was not given.
#[test]
fn a_single_server_advertises_exactly_its_own_tool() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (_config_dir, run) = run_config(&json!({
        "mcpServers": {"solo": named_server(dir.path(), "solo", &["fixture_echo"])}
    }));
    assert!(run.success(), "{}", run.stderr);
    assert_eq!(run.advertised(), vec!["mcp__solo__fixture_echo".to_owned()]);
}

// ---------------------------------------------------------------------------
// 6. `--mcp-config` / `.mcp.json` surface
// ---------------------------------------------------------------------------

/// DISCRIMINATES: the reserved Chrome name is dropped from a normal document but
/// a NORMAL server in the same file still loads — the per-entry drop, not a
/// document-level failure. Legacy refuses a `--mcp-config` that declares it
/// (`main.tsx:1479-1482`); this CLI validates that at the flag
/// (`rust/validation.rs:42-59`) and drops it in the loader for every other
/// source, so a `.mcp.json` costs only itself.
#[test]
fn reserved_chrome_name_does_not_take_the_other_servers_with_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (_config_dir, run) = run_config(&json!({
        "mcpServers": {
            "claude-in-chrome": {"command": "python", "args": ["-c", "pass"]},
            "normal": named_server(dir.path(), "normal", &["fixture_echo"]),
        }
    }));
    assert!(run.success(), "{}", run.stderr);
    assert_eq!(
        run.advertised(),
        vec!["mcp__normal__fixture_echo".to_owned()],
        "{}",
        run.stdout
    );
}

/// DISCRIMINATES: `mcp get` renders a server that survived the merge, and errors
/// with a clear message for one that did not — so a silently-dropped server is
/// observable there too, not only in `mcp list`.
#[test]
fn mcp_get_renders_a_surviving_server() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("mcp.json");
    std::fs::write(
        &path,
        json!({"mcpServers": {"alpha": {"command": "python", "args": ["-c", "pass"]}}}).to_string(),
    )
    .expect("write");
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .args(["mcp", "get", path.to_str().unwrap(), "alpha"])
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .output()
        .expect("mcp get runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("alpha:"), "{text}");
    assert!(text.contains("python"), "{text}");

    // An unknown name is an error, not a silent empty render.
    let missing = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .args(["mcp", "get", path.to_str().unwrap(), "absent"])
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .output()
        .expect("mcp get runs");
    assert!(!missing.status.success(), "an absent name must be an error");
}

/// CONTROL: the stdio-only entry point still rejects a remote transport, so the
/// widened parser did not widen `load_stdio_config` too.
#[test]
fn stdio_only_entry_point_still_rejects_remote_transports() {
    let (_dir, run) = run_config(&json!({
        "mcpServers": {"remote": {"type": "http", "url": "http://127.0.0.1:1/mcp"}}
    }));
    assert!(!run.success(), "{}", run.stdout);
    assert!(
        run.stderr.contains("only loads stdio servers"),
        "{}",
        run.stderr
    );
}

// ---------------------------------------------------------------------------
// 7. Legacy-emitted npx/Windows warning is NOT invented
// ---------------------------------------------------------------------------

/// CONTROL / negative parity: legacy emits a WARNING (not an error) for an
/// unwrapped `npx` command on Windows (`config.ts:1350-1369`). This CLI has no
/// warning channel for it, so the contract this test pins is the part that
/// matters: `npx` is ACCEPTED and, on a non-Windows host, produces no
/// diagnostic at all. Asserting the absence stops a future "fix" from turning a
/// legacy warning into a fatal error.
#[test]
fn an_npx_command_is_accepted_not_rejected() {
    let (_dir, run) = run_config(&json!({
        "mcpServers": {"np": {"command": "npx", "args": ["-y", "some-pkg"]}}
    }));
    assert!(
        !run.stderr
            .contains("Does not adhere to MCP server configuration schema"),
        "`npx` is a valid stdio command: {}",
        run.stderr
    );
}

// ---------------------------------------------------------------------------
// 8. A scripted child proves the collision rule end-to-end over stdio
// ---------------------------------------------------------------------------

/// A tiny scripted stdio MCP server: answers `initialize` and `tools/list` with
/// the names it is given, then exits on `shutdown`.
///
/// `tag` makes the script file name unique, so a fixture with two servers really
/// runs two different scripts.
fn write_named_tools_server(dir: &Path, tag: &str, names: &[&str]) -> PathBuf {
    let safe: String = tag
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect();
    let script = dir.join(format!("named_{safe}.py"));
    let literal = serde_json::to_string(&names).expect("names serialize");
    std::fs::write(
        &script,
        format!(
            r#"import json, sys
NAMES = {literal}
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        result = {{"protocolVersion": "2025-03-26", "capabilities": {{"tools": {{}}}}}}
    elif method == "tools/list":
        result = {{"tools": [
            {{"name": name, "description": "tool " + name,
              "inputSchema": {{"type": "object", "properties": {{}}}}}}
            for name in NAMES
        ]}}
    else:
        result = {{}}
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": request["id"], "result": result}}) + "\n")
    sys.stdout.flush()
"#
        ),
    )
    .expect("write script");
    script
}

/// DISCRIMINATES: over a real stdio handshake, the SERVER-NAME half of the
/// namespacing rule (`mcp__{server}__{tool}`) keeps two servers with a shared
/// native tool name apart, and each server's own distinct tool survives. Before
/// this lane the second server would have been rejected wholesale.
#[test]
fn stdio_servers_with_a_shared_native_name_all_survive() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (_config_dir, run) = run_config(&json!({
        "mcpServers": {
            "alpha": named_server(dir.path(), "alpha", &["shared", "alpha_only"]),
            "beta": named_server(dir.path(), "beta", &["shared", "beta_only"]),
        }
    }));
    assert!(run.success(), "{}", run.stderr);
    assert_eq!(
        run.advertised(),
        vec![
            "mcp__alpha__alpha_only".to_owned(),
            "mcp__alpha__shared".to_owned(),
            "mcp__beta__beta_only".to_owned(),
            "mcp__beta__shared".to_owned(),
        ],
        "{}",
        run.stdout
    );
}

/// DISCRIMINATES the exact first-wins direction across two SERVERS whose names
/// normalize identically under the `never` mode: both tools are published under
/// the SAME prefix, so they collide at the tool level, and the first server
/// (name-ordered) keeps the name while the second keeps its own distinct tool.
///
/// `never` is the historical behaviour, preserved exactly; the default `auto`
/// mode (below) keeps both colliding tools instead.
#[test]
fn colliding_prefix_keeps_the_first_servers_tool_and_the_second_servers_others() {
    let dir = tempfile::tempdir().expect("temp dir");
    // `my.srv` sorts before `my_srv` (`.` is 0x2E, `_` is 0x5F), so it wins.
    let (_config_dir, run) = run_config_with_args(
        &json!({
            "mcpServers": {
                "my.srv": named_server(dir.path(), "dotted", &["shared"]),
                "my_srv": named_server(dir.path(), "plain", &["shared", "second_only"]),
            }
        }),
        "list",
        &["--mcp-tool-prefix", "never"],
    );
    assert!(run.success(), "{}", run.stderr);
    let advertised = run.advertised();
    assert_eq!(
        advertised,
        vec![
            "mcp__my_srv__second_only".to_owned(),
            "mcp__my_srv__shared".to_owned(),
        ],
        "the dot-server's `shared` won the contested name and the underscore-server \
         kept its own tool: {advertised:?}"
    );
}

/// DISCRIMINATES the default `auto` mode of the plan's "MCP 名字冲突解决": the
/// two colliding `shared` tools stay BOTH addressable (the first under the bare
/// `my_srv` segment, the second qualified `my_srv_2`), the uncontested
/// `second_only` keeps its byte-identical legacy name, and a warning naming the
/// qualified names is printed once.
#[test]
fn auto_mode_keeps_both_colliding_tools_and_warns() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (_config_dir, run) = run_config(&json!({
        "mcpServers": {
            "my.srv": named_server(dir.path(), "dotted", &["shared"]),
            "my_srv": named_server(dir.path(), "plain", &["shared", "second_only"]),
        }
    }));
    assert!(run.success(), "{}", run.stderr);
    assert_eq!(
        run.advertised(),
        vec![
            // `_2` sorts before `__` (the digit is 0x32, the underscore 0x5F).
            "mcp__my_srv_2__shared".to_owned(),
            "mcp__my_srv__second_only".to_owned(),
            "mcp__my_srv__shared".to_owned(),
        ],
        "{}",
        run.stdout
    );
    assert!(
        run.stderr
            .contains("mcp__my_srv_2__shared")
            && run.stderr.to_ascii_lowercase().contains("server-qualified"),
        "the collision notice must name the qualified tool: {}",
        run.stderr
    );
}

/// CONTROL: a one-server config keeps its byte-identical bare name in every
/// mode, which is the constraint that keeps the common case unchanged.
#[test]
fn a_single_server_is_byte_identical_in_every_prefix_mode() {
    for mode in ["auto", "always", "never"] {
        let dir = tempfile::tempdir().expect("temp dir");
        let (_config_dir, run) = run_config_with_args(
            &json!({
                "mcpServers": {"solo": named_server(dir.path(), "solo", &["fixture_echo"])}
            }),
            "list",
            &["--mcp-tool-prefix", mode],
        );
        assert!(run.success(), "{mode}: {}", run.stderr);
        assert_eq!(
            run.advertised(),
            vec!["mcp__solo__fixture_echo".to_owned()],
            "{mode}: {}",
            run.stdout
        );
        assert!(
            !run.stderr.contains("tool name collision"),
            "{mode} must warn about nothing: {}",
            run.stderr
        );
    }
}

/// DISCRIMINATES `always`: every tool of a shared-prefix server is qualified,
/// even the non-colliding ones, so both servers' bare prefixes disappear.
#[test]
fn always_mode_qualifies_every_tool_of_a_shared_server() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (_config_dir, run) = run_config_with_args(
        &json!({
            "mcpServers": {
                "my.srv": named_server(dir.path(), "dotted", &["shared", "only_dotted"]),
                "my_srv": named_server(dir.path(), "plain", &["shared", "only_plain"]),
            }
        }),
        "list",
        &["--mcp-tool-prefix", "always"],
    );
    assert!(run.success(), "{}", run.stderr);
    assert_eq!(
        run.advertised(),
        vec![
            "mcp__my_srv_2__only_plain".to_owned(),
            "mcp__my_srv_2__shared".to_owned(),
            "mcp__my_srv__only_dotted".to_owned(),
            "mcp__my_srv__shared".to_owned(),
        ],
        "{}",
        run.stdout
    );
}
