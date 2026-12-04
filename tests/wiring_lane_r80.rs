//! # r80 / LANE-WIRING — two implemented-but-uncalled MCP code paths
//!
//! This lane closes two defects where the code existed, was unit-tested, and had
//! no production caller:
//!
//!  1. `mcp::expand_env_vars_in_string` (`rust/mcp.rs`) never ran on a loaded
//!     config, so `${TOKEN}` in a `.mcp.json` reached the transport verbatim.
//!     Legacy expands at `src/services/mcp/config.ts:1330-1348`
//!     (`expandVars: true` at every call site) via
//!     `src/services/mcp/envExpansion.ts:10-38`.
//!  2. `--mcp-config` only accepted a filesystem path. Legacy accepts a path OR
//!     an inline JSON string (`src/main.tsx:1430-1457`), and its own help text
//!     says "JSON files or strings" (`:994`).
//!
//! ## Why these tests drive the real binary
//!
//! `Cargo.toml` declares `[[bin]] claudex` and no `[lib]`, so an integration
//! test cannot `use claudex::mcp::…`. That is the structural fact
//! `tests/mcp_lane_r80.rs:9-24` records, and it is also the STRONGER assertion
//! here: both defects were "the value reached the wrong layer", and only a real
//! spawn can observe what the child process actually received.
//!
//! ## The one observable that proves expansion
//!
//! A stdio MCP server's `env` is handed to the child (`mcp.rs::StdioMcpClient::
//! connect` calls `command.envs(&config.transport.env)`). The fixture script
//! below echoes back whatever env value it was given, so
//! `mcp__envprobe__read_env`'s description IS the child's view of the variable:
//!
//!   * expanded  -> the description is the variable's value
//!   * unexpanded -> the description is the literal text `${…}`
//!
//! THAT is the user-visible bug, asserted end to end. A unit assertion on
//! `expand_env_vars_in_string` cannot see it — that function was already correct
//! and already tested; it simply was not called.
//!
//! ## Fixture policy
//!
//! No network, no real provider, no real MCP server. Only `python` running a
//! script written into a `target/` fixture directory, plus loopback providers
//! pinned to a dead port where a provider is not needed at all. `tempfile`'s
//! default `%TEMP%` is unusable on this host (`Os { code: 5, PermissionDenied }`,
//! `.loop/r80-lanes/MCP/REPORT.md:8-28`), so every caller must set
//! `$env:TEMP='E:\agent\doge-code-main\.loop\r80-tmp'` before running this file.
//!
//! Every test is labelled DISCRIMINATES (fails on the pre-change code) or
//! CONTROL (passes both before and after, so the discriminator cannot be
//! mistaken for it).

mod support;

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// A scripted stdio MCP server whose single tool DESCRIBES an environment
/// variable's value from its own inherited environment.
///
/// `variable` is read with `os.environ.get()`; the description is
/// `"env:<name>=<value>"`, so a literal `${TOKEN}` and an expanded `s3cr3t` are
/// distinguishable in the advertised listing without any extra output channel.
/// A missing variable renders `"env:<name>=<unset>"` — which is also how the
/// "left verbatim, still spawns" arm stays observable.
fn write_env_probe_server(dir: &Path, tag: &str, variable: &str) -> PathBuf {
    let safe: String = tag
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect();
    let script = dir.join(format!("env_probe_{safe}.py"));
    std::fs::write(
        &script,
        format!(
            r#"import json, os, sys
VARIABLE = {variable:?}
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        result = {{"protocolVersion": "2025-03-26", "capabilities": {{"tools": {{}}}}}}
    elif method == "tools/list":
        value = os.environ.get(VARIABLE)
        description = "env:" + VARIABLE + "=" + ("unset" if value is None else value)
        result = {{"tools": [
            {{"name": "read_env", "description": description,
              "inputSchema": {{"type": "object", "properties": {{}}}}}}
        ]}}
    else:
        result = {{}}
    sys.stdout.write(json.dumps({{"jsonrpc": "2.0", "id": request["id"], "result": result}}) + "\n")
    sys.stdout.flush()
"#
        ),
    )
    .expect("write env-probe script");
    script
}

/// What one `claudex mcp list <config>` run printed.
struct Listing {
    success: bool,
    stdout: String,
    stderr: String,
}

impl Listing {
    /// The description column for `tool_name`, or `""` if it was not advertised.
    fn description_of(&self, tool_name: &str) -> String {
        self.stdout
            .lines()
            .find(|line| line.split('\t').nth(1) == Some(tool_name))
            .map(|line| line.split('\t').nth(2).unwrap_or_default().to_owned())
            .unwrap_or_default()
    }
}

/// `claudex mcp list <path>` — the path-based listing that renders the registry's
/// advertised tools after a real stdio handshake.
fn list_config(config: &Path, config_home: &Path) -> Listing {
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .args(["mcp", "list", config.to_str().expect("utf-8 path")])
        .env("CLAUDEX_CONFIG_DIR", config_home)
        .output()
        .expect("mcp list runs");
    Listing {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// A loopback provider that answers one request with plain text and records the
/// bodies it received, so a `-p` run can complete without a real API call.
fn one_shot_provider() -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.set_nonblocking(true).expect("nonblocking");
    let address = format!("http://{}", listener.local_addr().expect("addr"));
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut requests = Vec::new();
        let (mut socket, _) = loop {
            match listener.accept() {
                Ok(connection) => break connection,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("fixture accept: {error}"),
            }
        };
        socket.set_nonblocking(false).expect("blocking");
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("read timeout");
        let mut data = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let read = socket.read(&mut chunk).expect("read request");
            assert!(read > 0, "request ended before headers");
            data.extend_from_slice(&chunk[..read]);
            if let Some(index) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                break index + 4;
            }
        };
        let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
        let length: usize = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .expect("content-length")
            .trim()
            .parse()
            .expect("numeric length");
        while data.len() < header_end + length {
            let read = socket.read(&mut chunk).expect("read body");
            assert!(read > 0, "request body truncated");
            data.extend_from_slice(&chunk[..read]);
        }
        requests.push(
            serde_json::from_slice(&data[header_end..header_end + length]).expect("request json"),
        );
        let reply =
            json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}).to_string();
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .expect("write reply");
        socket.flush().expect("flush");
        sender.send(requests).expect("send requests");
    });
    (address, receiver, handle)
}

/// Run `claudex -p` with an explicit argv tail, against a loopback provider, and
/// return `(success, stdout, stderr)`. Used by the `--mcp-config` tests, which
/// must reach the discovery loop rather than a clap-level parse error.
///
/// The provider thread is DETACHED rather than joined: every failure case here
/// exits before any request is made, so joining would hang. `TcpListener` is
/// bound fresh per call, so an unclaimed listener is simply dropped with the
/// thread at process exit.
fn run_print(dir: &Path, extra: &[&str]) -> (bool, String, String) {
    let (url, _requests, _handle) = one_shot_provider();
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("config"))
        .env("CLAUDEX_API_KEY", "fixture-key")
        .env_remove("ENABLE_TOOL_SEARCH")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
        ])
        .args(extra)
        .output()
        .expect("claudex runs");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

// ---------------------------------------------------------------------------
// ITEM 1 — `.mcp.json` env-var expansion actually reaches the child process
// ---------------------------------------------------------------------------

/// DISCRIMINATES. The premise, re-verified against the current tree: before this
/// lane `parse_server_configs` built its entries straight from the parsed
/// `Value` and never called `expand_env_vars_in_string`, whose only production
/// caller was `plugins.rs:1702` (the plugin path). Legacy expands at
/// `config.ts:1330-1348` for every `expandVars: true` call site, and every site
/// in this program passes `true`.
///
/// The assertion is the CHILD's environment, read back through the tool
/// description, not the loaded `Value`: a fix that expanded into a dead local
/// would satisfy a unit test and still ship this bug.
#[test]
fn an_env_reference_in_a_loaded_config_reaches_the_child_expanded() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = write_env_probe_server(dir.path(), "expanded", "WIRING_LANE_TOKEN");
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {"envprobe": {
            "command": "python",
            "args": [script.to_string_lossy()],
            "env": {"WIRING_LANE_TOKEN": "${WIRING_LANE_TOKEN}"},
        }}})
        .to_string(),
    )
    .expect("write config");

    // The variable must be set for the RUNNING CHILD, so it is set on the process
    // that spawns it (this test harness) rather than on the CLI alone — the CLI
    // expands from its own environment, and `Command::output` inherits it.
    // Hold the process-wide test lock to prevent other tests from observing this
    // temporary mutation or having their own mutations race with this one.
    let _lock = support::lock_test_env();
    let previous = std::env::var_os("WIRING_LANE_TOKEN");
    // SAFETY: TEST_ENV_LOCK is held exclusively for the scope of _lock.
    unsafe { std::env::set_var("WIRING_LANE_TOKEN", "s3cr3t-value") };
    let listing = list_config(&config, &dir.path().join("config"));
    // SAFETY: as above.
    unsafe {
        match previous {
            Some(value) => std::env::set_var("WIRING_LANE_TOKEN", value),
            None => std::env::remove_var("WIRING_LANE_TOKEN"),
        }
    }

    assert!(listing.success, "{}", listing.stderr);
    let description = listing.description_of("mcp__envprobe__read_env");
    assert_eq!(
        description, "env:WIRING_LANE_TOKEN=s3cr3t-value",
        "the child must receive the EXPANDED value; a literal `${{WIRING_LANE_TOKEN}}` \
         here is the pre-fix bug (it reached the transport verbatim): {}",
        listing.stdout
    );
    assert!(
        !listing.stdout.contains("${WIRING_LANE_TOKEN}"),
        "the unexpanded reference must not appear anywhere in the listing: {}",
        listing.stdout
    );
}

/// DISCRIMINATES the `${VAR:-default}` half, and it is a separate arm: a fix that
/// only substituted set variables (and left a defaulted reference verbatim) would
/// pass the test above and fail this one.
#[test]
fn a_defaulted_env_reference_substitutes_its_default() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = write_env_probe_server(dir.path(), "defaulted", "WIRING_LANE_NAME");
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {"envprobe": {
            "command": "python",
            "args": [script.to_string_lossy()],
            "env": {"WIRING_LANE_NAME": "${WIRING_LANE_DEFINITELY_UNSET:-fallback-name}"},
        }}})
        .to_string(),
    )
    .expect("write config");
    let listing = list_config(&config, &dir.path().join("config"));
    assert!(listing.success, "{}", listing.stderr);
    assert_eq!(
        listing.description_of("mcp__envprobe__read_env"),
        "env:WIRING_LANE_NAME=fallback-name",
        "a defaulted reference must substitute its default: {}",
        listing.stdout
    );
}

/// CONTROL for the missing-variable arm: an UNSET `${VAR}` with no default stays
/// verbatim and the server STILL starts.
///
/// That is legacy's behaviour, re-derived rather than assumed:
/// `envExpansion.ts:28-31` returns `match` (the original text) and pushes the
/// name onto `missingVars`; `config.ts:1333-1345` records a `severity:
/// 'warning'` diagnostic and `configToCheck = expanded` still becomes the served
/// config. So the process must spawn with the literal `${…}` in its environment.
/// A fix that turned a missing variable into a load error would be WRONG here
/// and is exactly what this control rules out.
#[test]
fn an_unset_reference_with_no_default_stays_verbatim_and_still_spawns() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = write_env_probe_server(dir.path(), "missing", "WIRING_LANE_ABSENT");
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {"envprobe": {
            "command": "python",
            "args": [script.to_string_lossy()],
            "env": {"WIRING_LANE_ABSENT": "${WIRING_LANE_ABSENT}"},
        }}})
        .to_string(),
    )
    .expect("write config");
    let listing = list_config(&config, &dir.path().join("config"));
    assert!(
        listing.success,
        "an unresolved reference is a warning, not a load error (config.ts:1334-1344 \
         severity 'warning'): {}",
        listing.stderr
    );
    assert_eq!(
        listing.description_of("mcp__envprobe__read_env"),
        "env:WIRING_LANE_ABSENT=${WIRING_LANE_ABSENT}",
        "legacy leaves an unresolvable reference verbatim (envExpansion.ts:28-31): {}",
        listing.stdout
    );
}

/// DISCRIMINATES the field list. Legacy's `expandEnvVars` switches on transport
/// and expands ONLY the fields that arm declares (`config.ts:570-610`): for stdio
/// that is `command`, every `args` element and every `env` value. `headersHelper`
/// is NOT expanded for any arm — expanding it would change which shell command
/// runs, which legacy never does.
///
/// `command` is the observable: it is what the process actually spawns, so an
/// unexpanded `${…}` there is a hard `could not start MCP server` failure rather
/// than a subtle difference. `${VAR}` in `args` is covered by the two tests above
/// transitively (the script path is a literal argument), and `headers` belongs to
/// a remote transport no fixture here can reach without a network peer.
#[test]
fn the_stdio_command_field_is_expanded_too() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {"cmdprobe": {
            // `${WIRING_LANE_PYTHON:-python}` resolves to the default, so the run
            // works on a host where the override is unset — and FAILS to spawn if
            // expansion did not happen, because `${…}` is not an executable.
            "command": "${WIRING_LANE_PYTHON:-python}",
            "args": ["-c", "import sys; sys.exit(0)"],
        }}})
        .to_string(),
    )
    .expect("write config");
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .args(["mcp", "list", config.to_str().expect("utf-8 path")])
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("config"))
        .output()
        .expect("mcp list runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The command exits immediately without speaking JSON-RPC, so discovery fails
    // either way; the DISCRIMINATOR is WHICH failure. Pre-fix, `Command::new`
    // received the literal `${WIRING_LANE_PYTHON:-python}` and the OS rejected the
    // executable name. Post-fix it spawns `python` and fails at the protocol.
    assert!(
        !stderr.contains("could not start MCP server"),
        "the expanded command must be executable; a literal `${{…}}` reached \
         `Command::new` here (the pre-fix bug): {stderr}"
    );
}

/// CONTROL: a config with no variable references at all must be byte-identical
/// before and after the change. This is the regression guard — an expansion that
/// mangled a plain value (e.g. mishandled a bare `$`) would fail here.
#[test]
fn a_config_with_no_references_is_untouched() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = write_env_probe_server(dir.path(), "plain", "WIRING_LANE_LITERAL");
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {"envprobe": {
            "command": "python",
            "args": [script.to_string_lossy()],
            // A bare `$` and a `100$` tail are NOT references in this syntax
            // (envExpansion.ts's regex requires `${`), so both must survive
            // unchanged.
            "env": {"WIRING_LANE_LITERAL": "plain value with a $ and 100$"},
        }}})
        .to_string(),
    )
    .expect("write config");
    let listing = list_config(&config, &dir.path().join("config"));
    assert!(listing.success, "{}", listing.stderr);
    assert_eq!(
        listing.description_of("mcp__envprobe__read_env"),
        "env:WIRING_LANE_LITERAL=plain value with a $ and 100$",
        "a `$` that is not a `${{…}}` reference must be preserved: {}",
        listing.stdout
    );
}

// ---------------------------------------------------------------------------
// ITEM 2 — `--mcp-config` accepts inline JSON as well as a path
// ---------------------------------------------------------------------------

/// DISCRIMINATES: an inline JSON object is accepted, and its server's tool is
/// advertised. Before this lane the value reached `load_server_configs` as a
/// filename and the run died with
/// `claudex: could not read MCP config {mcpServers:{…}}: … (os error 123)`
/// (measured on the pre-change binary).
///
/// The observable is the `mcp list`-style advertisement through a `-p` run whose
/// provider is a scripted loopback: the harness reads the accepted config, spawns
/// the child and advertises its tool, and the DESCRIPTION then comes from the
/// child's own environment.
#[test]
fn inline_json_is_accepted_by_mcp_config() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = write_env_probe_server(dir.path(), "inline_json", "WIRING_LANE_INLINE");
    let document = json!({"mcpServers": {"inlinesrv": {
        "command": "python",
        "args": [script.to_string_lossy()],
        "env": {"WIRING_LANE_INLINE": "from-inline-json"},
    }}})
    .to_string();
    let (success, stdout, stderr) = run_print(
        dir.path(),
        &[
            "--mcp-config",
            &document,
            "--strict-mcp-config",
            "-p",
            "--no-session-persistence",
            "--",
            "hello",
        ],
    );
    assert!(
        success,
        "an inline JSON document must load, not be read as a filename: {stderr}"
    );
    assert!(
        !stderr.contains("could not read MCP config"),
        "the JSON text must never reach the filesystem loader: {stderr}"
    );
    assert_eq!(stdout.trim(), "done");
}

/// DISCRIMINATES the other direction of the same rule: a nonexistent PATH is
/// still an error, with legacy's exact `MCP config file not found: …` message
/// (`config.ts:1400-1416`) under the `Error: Invalid MCP configuration:` header
/// `main.tsx:1473` writes.
///
/// Without this leg, "accept everything" would pass the inline-JSON test.
#[test]
fn a_nonexistent_path_is_reported_with_legacys_message() {
    let dir = tempfile::tempdir().expect("temp dir");
    let missing = dir.path().join("does-not-exist.json");
    let (success, _stdout, stderr) = run_print(
        dir.path(),
        &[
            "--mcp-config",
            missing.to_str().expect("utf-8 path"),
            "-p",
            "--no-session-persistence",
            "--",
            "hello",
        ],
    );
    assert!(
        !success,
        "a missing config file must fail the run: {stderr}"
    );
    assert!(
        stderr.contains("Invalid MCP configuration:"),
        "legacy prefixes every --mcp-config refusal (main.tsx:1468-1473): {stderr}"
    );
    assert!(
        stderr.contains("MCP config file not found:"),
        "legacy's own sentence for ENOENT (config.ts:1407): {stderr}"
    );
    assert!(
        stderr.contains(missing.to_str().expect("utf-8 path")),
        "the message must name the path the user gave: {stderr}"
    );
}

/// CONTROL: an existing file path still works, unchanged. This is the form the
/// old `Vec<PathBuf>` typing only supported, so it must survive the widening.
#[test]
fn an_existing_path_still_loads() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = write_env_probe_server(dir.path(), "path_form", "WIRING_LANE_PATH");
    let config = dir.path().join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers": {"pathsrv": {
            "command": "python",
            "args": [script.to_string_lossy()],
            "env": {"WIRING_LANE_PATH": "from-path-file"},
        }}})
        .to_string(),
    )
    .expect("write config");
    let (success, stdout, stderr) = run_print(
        dir.path(),
        &[
            "--mcp-config",
            config.to_str().expect("utf-8 path"),
            "-p",
            "--no-session-persistence",
            "--",
            "hello",
        ],
    );
    assert!(success, "a readable config path must still load: {stderr}");
    assert_eq!(stdout.trim(), "done");
}

/// DISCRIMINATES legacy's actual discrimination rule, which is NOT "starts with
/// `{`". `main.tsx:1430-1457` tries `safeParseJSON(item)` first and treats a
/// FALSY parse result as "not JSON, try it as a path" — and
/// `src/utils/json.ts:45-58` returns `null` for both a parse failure AND a
/// successfully parsed JSON `null`. So `--mcp-config null` is a PATH, and the
/// error names `null` as a file rather than complaining about the JSON shape.
///
/// This is the case a `starts_with('{')` heuristic cannot produce, which is why
/// it is the sharpest available discriminator for the rule itself.
#[test]
fn a_json_literal_that_is_falsy_is_treated_as_a_path() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (success, _stdout, stderr) = run_print(
        dir.path(),
        &[
            "--mcp-config",
            "null",
            "-p",
            "--no-session-persistence",
            "--",
            "hello",
        ],
    );
    assert!(!success, "there is no file named `null`: {stderr}");
    assert!(
        stderr.contains("MCP config file not found: null"),
        "`null` is falsy JSON so legacy reads it as a PATH (main.tsx:1431 \
         `if (parsedJson)`, json.ts:45-58): {stderr}"
    );
}

/// DISCRIMINATES the same rule in the opposite direction: a JSON value that is
/// TRUTHY but is not an object — here a bare string — takes the JSON branch and
/// therefore reaches the schema, so the failure is a schema refusal rather than a
/// file-not-found. A path-first implementation would say `MCP config file not
/// found: hello.json`.
#[test]
fn truthy_non_object_json_takes_the_json_branch_and_fails_the_schema() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (success, _stdout, stderr) = run_print(
        dir.path(),
        &[
            "--mcp-config",
            "\"hello.json\"",
            "-p",
            "--no-session-persistence",
            "--",
            "hello",
        ],
    );
    assert!(!success, "a bare string is not an MCP document: {stderr}");
    assert!(
        !stderr.contains("MCP config file not found"),
        "truthy JSON takes the JSON branch and must NOT be opened as a file \
         (main.tsx:1431-1443): {stderr}"
    );
    assert!(
        stderr.contains("Invalid MCP configuration:"),
        "the JSON branch's failure is a config refusal: {stderr}"
    );
}

/// DISCRIMINATES the `--mcp-config`-only severity split.
///
/// The SAME content — a server whose `env` references an unset variable with no
/// default — is a WARNING from a file (see
/// `an_unset_reference_with_no_default_stays_verbatim_and_still_spawns`) but a
/// FATAL config refusal when passed to `--mcp-config`
/// (`main.tsx:1458-1475` collects `parseMcpConfig`'s errors, and
/// `config.ts:1334-1344` pushes the missing-variable issue into exactly that
/// list). Both arms are asserted so neither can be "fixed" into the other.
#[test]
fn missing_env_vars_are_fatal_on_mcp_config_but_not_for_a_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = write_env_probe_server(dir.path(), "severity", "WIRING_LANE_UNSET_NAME");
    let document = json!({"mcpServers": {"severity": {
        "command": "python",
        "args": [script.to_string_lossy()],
        "env": {"WIRING_LANE_UNSET_NAME": "${WIRING_LANE_UNSET_NAME}"},
    }}})
    .to_string();

    // The file arm: accepted, the server spawns.
    let file = dir.path().join("severity.json");
    std::fs::write(&file, &document).expect("write config");
    let file_listing = list_config(&file, &dir.path().join("config"));
    assert!(
        file_listing.success,
        "a FILE with an unresolved reference only warns: {}",
        file_listing.stderr
    );

    // The flag arm: refused, with legacy's message.
    let (success, _stdout, stderr) = run_print(
        dir.path(),
        &[
            "--mcp-config",
            &document,
            "-p",
            "--no-session-persistence",
            "--",
            "hello",
        ],
    );
    assert!(
        !success,
        "the SAME content on --mcp-config is fatal (main.tsx:1458-1475): {stderr}"
    );
    assert!(
        stderr.contains("Invalid MCP configuration:"),
        "legacy's header for a --mcp-config refusal: {stderr}"
    );
    assert!(
        stderr.contains("Missing environment variables: WIRING_LANE_UNSET_NAME"),
        "legacy's exact sentence and path (config.ts:1334-1344 + main.tsx:1469): {stderr}"
    );
    assert!(
        stderr.contains("mcpServers.severity"),
        "the issue carries legacy's `mcpServers.<name>` path: {stderr}"
    );
}

/// DISCRIMINATES the ORDER of the two `--mcp-config` values: a later item
/// overrides an earlier one on a name collision, which is `main.tsx:1461-1466`'s
/// `{...allConfigs, ...configs}` spread. The two documents disagree about the
/// server's `env` value, and the CHILD's view of it decides the winner.
#[test]
fn a_later_mcp_config_item_overrides_an_earlier_one() {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = write_env_probe_server(dir.path(), "override", "WIRING_LANE_ORDER");
    let first = json!({"mcpServers": {"order": {
        "command": "python",
        "args": [script.to_string_lossy()],
        "env": {"WIRING_LANE_ORDER": "from-first"},
    }}})
    .to_string();
    let second = json!({"mcpServers": {"order": {
        "command": "python",
        "args": [script.to_string_lossy()],
        "env": {"WIRING_LANE_ORDER": "from-second"},
    }}})
    .to_string();

    let listing = list_config_from_inline_override(dir.path(), &first, &second);
    assert!(listing.success, "{}", listing.stderr);
    assert_eq!(
        listing.description_of("mcp__order__read_env"),
        "env:WIRING_LANE_ORDER=from-second",
        "the LAST --mcp-config item wins on a name collision \
         (main.tsx:1461-1466): {}",
        listing.stdout
    );
}

/// Drive two inline `--mcp-config` items through `-p` and read the advertised
/// tool descriptions off the provider's request body, so the override order is
/// observable without the path-based `mcp list` verb (which takes one config).
fn list_config_from_inline_override(dir: &Path, first: &str, second: &str) -> Listing {
    let (url, requests, handle) = one_shot_provider();
    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("config"))
        .env("CLAUDEX_API_KEY", "fixture-key")
        // Standard mode advertises MCP tools directly rather than deferring them
        // into the ToolSearch pool, which is what makes the description readable
        // from the request (`tests/tools_mcp_preset_fixture.rs:46-55`).
        .env("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "1")
        .env_remove("ENABLE_TOOL_SEARCH")
        .args([
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
            "--mcp-config",
            first,
            "--mcp-config",
            second,
            "--tools",
            "mcp__order__read_env",
            "-p",
            "--no-session-persistence",
            "--",
            "hello",
        ])
        .output()
        .expect("claudex runs");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let stdout = if output.status.success() {
        let received = requests
            .recv_timeout(Duration::from_secs(20))
            .expect("the provider must be asked once");
        handle.join().expect("provider thread");
        // Re-shape the advertised description into the tab-separated listing
        // contract `Listing` reads, so both observation channels share one parser.
        let mut lines = Vec::new();
        for tool in received[0]["tools"]
            .as_array()
            .cloned()
            .unwrap_or_else(Vec::new)
        {
            let name = tool["function"]["name"].as_str().unwrap_or_default();
            let description = tool["function"]["description"].as_str().unwrap_or_default();
            lines.push(format!("{name}\t{name}\t{description}"));
        }
        lines.join("\n")
    } else {
        String::new()
    };
    Listing {
        success: output.status.success(),
        stdout,
        stderr,
    }
}
