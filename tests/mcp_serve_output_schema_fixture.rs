//! `codeness mcp serve` → the `tools/list` rows carry legacy's captured
//! `outputSchema`, on the SHIPPED binary.
//!
//! Driven through `CARGO_BIN_EXE_codeness mcp serve` over stdio with
//! newline-delimited JSON-RPC (`initialize` → `notifications/initialized` →
//! `tools/list`), not through the in-process loop: `rust/mcp.rs`'s `serve_tests`
//! already cover `serve_advertise_tool` as a function, and what they cannot see
//! is the wiring that puts that row on this port's real frame. The claim under
//! test is the wire's, so the test reads the wire.
//!
//! # Why the capture is read out of the source text
//!
//! The captured bytes live in `rust/tools/mod.rs` — `TOOL_OUTPUT_SCHEMAS`
//! (`rust/tools/mod.rs:1671`) plus the eight `*_OUTPUT_SCHEMA` string constants
//! beside it (`:1603`, `:1616`, `:1635-1660`), served to `rust/mcp.rs:18796` via
//! `crate::tools::output_schema_for`. This package has no library target
//! (`Cargo.toml:17-19` declares `[[bin]] codeness` and nothing else), so an
//! integration test cannot `use codeness::tools::...`. The table is therefore
//! lifted from that file's own text with `include_str!` and parsed here, which
//! keeps the comparison against the shipped source's bytes rather than against a
//! second transcription that could drift from it.
//!
//! # What is asserted, and what is a known gap
//!
//! * a captured row (`Glob`, plus every other entry in `TOOL_OUTPUT_SCHEMAS`)
//!   carries an `outputSchema` whose serialised bytes are exactly the captured
//!   constant's bytes;
//! * `Read` — one of the four rows legacy declares no `outputSchema` for
//!   (with `Agent`, `TaskOutput`, `Skill`) — carries NO `outputSchema` key;
//! * every row still carries `name` / `description` / `inputSchema`, and the
//!   pool is legacy's 20 rows in legacy's order;
//! * an unknown method is still JSON-RPC `-32601` `Method not found`, and a
//!   notification still gets no reply at all.
//!
//! NOT asserted, because it is this port's own gap rather than legacy's
//! behaviour: eight rows legacy DOES document an output schema for (`Bash`,
//! `Edit`, `Write`, `WebFetch`, `WebSearch`, `TodoWrite`, `AskUserQuestion`,
//! `ExitPlanMode`) are not captured yet (`rust/tools/mod.rs:1664-1670`), so they
//! carry no key here. This file pins the capture table against the wire in both
//! directions — adding a capture or dropping one moves both sides together, and
//! a table entry that never reaches the frame still fails.
//!
//! # Hermetic
//!
//! Scratch cwd and scratch `CODENESS_CONFIG_DIR` under `target/`, with
//! `CLAUDE_CONFIG_DIR` / `HOME` / `USERPROFILE` / `CODENESS_MCP_CONFIG` pointed at
//! the same directory — the set `rust/mcp.rs`'s `FixtureHome` pins (`:21478`).
//! The env inputs that decide the advertised pool (`ENABLE_TOOL_SEARCH`,
//! `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS`,
//! `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS`, `CLAUDE_CODE_ENABLE_TASKS`,
//! `USER_TYPE`, `USE_POWERSHELL_TOOL`) are removed and then pinned explicitly,
//! so the child never inherits the host's gate verdicts. No network is touched:
//! `mcp serve` answers from the advertisement table and never calls a provider.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// `rust/tools/mod.rs` at compile time — see the module comment.
const TOOLS_SOURCE: &str = include_str!("../rust/tools/mod.rs");

/// The `tools/list` pool and its order: legacy's `getAllBaseTools()` order after
/// `getTools()` (`rust/mcp.rs:18892` `MCP_SERVE_ADVERTISEMENT_ORDER`), which is
/// what this port advertises for a non-interactive session with the ToolSearch
/// gate on. Captured from the shipped binary over stdio in the same pinned
/// environment this file sets up (20 rows, `ToolSearch` last).
const EXPECTED_ROWS: [&str; 20] = [
    "Agent",
    "TaskOutput",
    "Bash",
    "Glob",
    "Grep",
    "ExitPlanMode",
    "Read",
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "TodoWrite",
    "WebSearch",
    "TaskStop",
    "AskUserQuestion",
    "Skill",
    "EnterPlanMode",
    "EnterWorktree",
    "ExitWorktree",
    "ToolSearch",
];

/// The pool gates read from the process environment. Removed from the child and
/// then pinned, so a host with any of them set cannot move the row set.
const POOL_ENV: [&str; 6] = [
    "CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS",
    "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS",
    "CLAUDE_CODE_ENABLE_TASKS",
    "USER_TYPE",
    "USE_POWERSHELL_TOOL",
    "ENABLE_TOOL_SEARCH",
];

/// `{"jsonrpc":"2.0","id":…,"method":"initialize",…}` — the frame a client sends
/// first. The protocol version is the one the server answers with
/// (`rust/mcp.rs:18313`), so the handshake cannot silently rot.
fn initialize_request(id: u32) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "mcp-serve-output-schema-fixture", "version": "0.0.0"},
        },
    })
}

/// One scratch root under `target/` per test: `cwd/` for the child's working
/// directory, `home/` for every config-home variable.
fn fixture_root(name: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("mcp-serve-output-schema")
        .join(name);
    for sub in ["cwd", "home"] {
        let path = root.join(sub);
        std::fs::create_dir_all(&path)
            .unwrap_or_else(|error| panic!("cannot create {}: {error}", path.display()));
    }
    root
}

/// What one `mcp serve` process wrote back.
struct Session {
    /// One parsed frame per non-blank stdout line, in the order they were written.
    frames: Vec<Value>,
    /// The raw stdout lines, for failure messages.
    stdout: Vec<String>,
    stderr: String,
    success: bool,
}

/// Spawn the shipped binary as `mcp serve`, write `requests` as
/// newline-delimited JSON-RPC, close stdin (which is what ends the serve loop)
/// and collect every frame it answered with.
fn serve_session(home: &Path, cwd: &Path, requests: &[Value]) -> Session {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .arg("mcp")
        .arg("serve")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in POOL_ENV {
        command.env_remove(name);
    }
    command
        .env("CODENESS_CONFIG_DIR", home)
        .env("CLAUDE_CONFIG_DIR", home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("CODENESS_MCP_CONFIG", home)
        // The ToolSearch gate: `getToolSearchMode() != 'standard'`
        // (`rust/mcp.rs:18852`) — "1" is `Tst`, i.e. the gate the captured pool
        // has `ToolSearch` under.
        .env("ENABLE_TOOL_SEARCH", "1")
        // `USE_POWERSHELL_TOOL=false` is `isEnvDefinedFalsy`
        // (`rust/tools/mod.rs:2403`), so the PowerShell row stays out on Windows
        // exactly as it does with the variable unset.
        .env("USE_POWERSHELL_TOOL", "false");

    let mut child = command.spawn().unwrap_or_else(|error| {
        panic!(
            "cannot spawn {} mcp serve: {error}",
            env!("CARGO_BIN_EXE_codeness")
        )
    });
    {
        let mut stdin = child.stdin.take().expect("the child's stdin is piped");
        for request in requests {
            writeln!(stdin, "{request}").expect("write one JSON-RPC frame");
        }
        stdin.flush().expect("flush the request frames");
    }
    let output = child.wait_with_output().expect("wait for `mcp serve`");

    let stdout_text = String::from_utf8(output.stdout).expect("`mcp serve` writes UTF-8");
    let stdout: Vec<String> = stdout_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect();
    let frames = stdout
        .iter()
        .enumerate()
        .map(|(index, line)| {
            serde_json::from_str::<Value>(line).unwrap_or_else(|error| {
                panic!("stdout line {index} is not one JSON-RPC frame ({error}): {line}")
            })
        })
        .collect();
    Session {
        frames,
        stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        success: output.status.success(),
    }
}

/// The raw JSON text of one `*_OUTPUT_SCHEMA` constant, exactly as
/// `rust/tools/mod.rs` holds it.
fn captured_bytes(constant: &str) -> String {
    let marker = format!("pub const {constant}: &str = r#\"");
    let start = TOOLS_SOURCE.find(&marker).unwrap_or_else(|| {
        panic!(
            "rust/tools/mod.rs no longer declares `{constant}` as a raw string literal; this \
             fixture reads the capture from there (see this file's module comment) rather than \
             keeping a second copy of the bytes"
        )
    });
    let rest = &TOOLS_SOURCE[start + marker.len()..];
    let end = rest
        .find("\"#;")
        .unwrap_or_else(|| panic!("`{constant}`'s raw string literal is unterminated"));
    rest[..end].to_owned()
}

/// `TOOL_OUTPUT_SCHEMAS` as (advertised tool name, constant name), in source
/// order — `rust/tools/mod.rs:1671-1680`.
fn captured_rows() -> Vec<(String, String)> {
    let start = TOOLS_SOURCE
        .find("pub const TOOL_OUTPUT_SCHEMAS")
        .expect("rust/tools/mod.rs must still declare TOOL_OUTPUT_SCHEMAS");
    let rest = &TOOLS_SOURCE[start..];
    let end = rest
        .find("];")
        .expect("TOOL_OUTPUT_SCHEMAS must still be an array literal");
    let mut rows = Vec::new();
    for line in rest[..end].lines() {
        let line = line.trim();
        if line.starts_with("//") {
            continue;
        }
        let Some(entry) = line.strip_prefix("(\"") else {
            continue;
        };
        let (name, entry) = entry
            .split_once('"')
            .unwrap_or_else(|| panic!("unnamed entry in TOOL_OUTPUT_SCHEMAS: {line}"));
        // `entry` is what follows the name's closing quote:
        // `, ENTER_PLAN_MODE_OUTPUT_SCHEMA),`.
        let constant = entry
            .trim()
            .trim_start_matches(',')
            .trim()
            .trim_end_matches(|c: char| c == ')' || c == ',')
            .trim();
        assert!(
            !constant.is_empty(),
            "TOOL_OUTPUT_SCHEMAS entry has no constant name: {line}"
        );
        rows.push((name.to_owned(), constant.to_owned()));
    }
    assert!(
        !rows.is_empty(),
        "TOOL_OUTPUT_SCHEMAS parsed as empty, so every assertion below would be vacuous"
    );
    rows
}

/// The whole row-set claim in one place: 20 rows in legacy's order, `outputSchema`
/// exactly on the captured rows and byte-equal to the capture, the other three
/// required keys on every row.
#[test]
fn tools_list_carries_each_captured_output_schema() {
    let root = fixture_root("captured-rows");
    let session = serve_session(
        &root.join("home"),
        &root.join("cwd"),
        &[
            initialize_request(1),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        ],
    );

    assert!(
        session.success,
        "`mcp serve` must exit 0 when stdin closes; stderr: {}",
        session.stderr
    );
    assert!(
        !session.stderr.contains("Failed to start MCP server"),
        "the serve loop must not fail after starting: {}",
        session.stderr
    );
    assert_eq!(
        session.stdout.len(),
        2,
        "one reply per request and none for the notification; stdout: {:?}",
        session.stdout
    );

    let initialized = &session.frames[0];
    assert_eq!(initialized["id"], json!(1));
    assert!(
        initialized["result"]["capabilities"]["tools"].is_object(),
        "initialize must still advertise the tools capability: {initialized}"
    );

    let list = &session.frames[1];
    assert_eq!(list["jsonrpc"], json!("2.0"));
    assert_eq!(list["id"], json!(2));
    let tools = list["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list must answer with result.tools as an array: {list}"));
    let names: Vec<&str> = tools
        .iter()
        .map(|row| {
            row["name"]
                .as_str()
                .unwrap_or_else(|| panic!("every tool row carries a string name: {row}"))
        })
        .collect();
    assert_eq!(
        names, EXPECTED_ROWS,
        "tools/list must advertise legacy's pool in legacy's order"
    );

    let captured = captured_rows();
    for row in tools {
        let name = row["name"].as_str().expect("checked above");
        assert!(
            row["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "{name}: every row still carries a non-empty description: {row}"
        );
        assert!(
            row["inputSchema"]
                .as_object()
                .is_some_and(|schema| !schema.is_empty()),
            "{name}: every row still carries a non-empty inputSchema object: {row}"
        );
        match captured.iter().find(|(tool, _)| tool == name) {
            Some((_, constant)) => {
                let expected = captured_bytes(constant);
                let schema = row.get("outputSchema").unwrap_or_else(|| {
                    panic!(
                        "{name}: legacy declares an outputSchema (`{constant}` in rust/tools/mod.rs) \
                         and the advertised row must carry it: {row}"
                    )
                });
                let wire =
                    serde_json::to_string(schema).expect("the row's outputSchema serialises");
                assert_eq!(
                    wire, expected,
                    "{name}: the advertised outputSchema is not the captured `{constant}` bytes"
                );
            }
            None => assert!(
                row.get("outputSchema").is_none(),
                "{name}: legacy declares no outputSchema for this row (or it is not captured yet), \
                 so the key must be absent rather than an empty object: {row}"
            ),
        }
    }

    // The captured rows are exactly the rows carrying the key — no capture may be
    // silently dropped, and no uncaptured row may grow one.
    let mut on_the_wire: Vec<&str> = tools
        .iter()
        .filter(|row| row.get("outputSchema").is_some())
        .map(|row| row["name"].as_str().expect("checked above"))
        .collect();
    let mut in_the_table: Vec<&str> = captured.iter().map(|(name, _)| name.as_str()).collect();
    on_the_wire.sort_unstable();
    in_the_table.sort_unstable();
    assert_eq!(
        on_the_wire, in_the_table,
        "the rows carrying `outputSchema` must be exactly the rows TOOL_OUTPUT_SCHEMAS captures"
    );

    // The two named rows the brief calls out, checked on their own so a failure
    // names the row instead of a set difference.
    let glob = tools
        .iter()
        .find(|row| row["name"] == json!("Glob"))
        .expect("Glob is advertised");
    let glob_wire = serde_json::to_string(
        glob.get("outputSchema")
            .expect("Glob: legacy declares an outputSchema, so the row must carry it"),
    )
    .expect("Glob's outputSchema serialises");
    assert_eq!(
        glob_wire,
        captured_bytes("GLOB_OUTPUT_SCHEMA"),
        "Glob's outputSchema must be the captured legacy bytes"
    );
    assert_eq!(
        glob_wire.len(),
        563,
        "the captured Glob outputSchema is 563 bytes (rust/tools/mod.rs:1600)"
    );

    let read = tools
        .iter()
        .find(|row| row["name"] == json!("Read"))
        .expect("Read is advertised");
    assert!(
        read.get("outputSchema").is_none(),
        "Read: legacy declares no outputSchema for this tool, so the row must not carry the key \
         (an empty object is not acceptable either): {read}"
    );
}

/// The negative case: the tool-list work above must not have changed how the
/// server treats a method it does not implement. `-32601` `Method not found`,
/// id echoed, no `result` — and a notification is still never answered.
#[test]
fn an_unknown_method_is_still_a_method_not_found_error() {
    let root = fixture_root("unknown-method");
    let session = serve_session(
        &root.join("home"),
        &root.join("cwd"),
        &[
            initialize_request(1),
            json!({"jsonrpc": "2.0", "id": 7, "method": "no/such/method"}),
            json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
        ],
    );

    assert!(
        session.success,
        "`mcp serve` must exit 0 when stdin closes; stderr: {}",
        session.stderr
    );
    assert_eq!(
        session.stdout.len(),
        2,
        "initialize and the unknown method are answered; the notification is not; stdout: {:?}",
        session.stdout
    );

    let unknown = &session.frames[1];
    assert_eq!(unknown["jsonrpc"], json!("2.0"));
    assert_eq!(
        unknown["id"],
        json!(7),
        "the error must echo the request id"
    );
    assert_eq!(
        unknown["error"]["code"],
        json!(-32601),
        "an unimplemented method is JSON-RPC MethodNotFound: {unknown}"
    );
    assert_eq!(
        unknown["error"]["message"],
        json!("Method not found"),
        "legacy's message text is verbatim `Method not found`: {unknown}"
    );
    assert!(
        unknown.get("result").is_none(),
        "an error frame carries no result: {unknown}"
    );
}
