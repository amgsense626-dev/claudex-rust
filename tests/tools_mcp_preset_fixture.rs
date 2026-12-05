//! Process-level parity test for the `--tools` narrowing change (aa43dc2).
//!
//! aa43dc2 replaced the allow-list
//! `definitions.retain(|item| options.tools.contains(&item.name))`
//! (verified at `aa43dc2^:rust/main.rs:3000`) with deny-by-preset
//! `definitions.retain(|item| !tools_denied_by_base_tools(&options.tools, &preset))`,
//! matching legacy `permissionSetup.ts:902-909`, which disallows only
//! `getToolsForDefaultPreset()` members the base list omits.
//!
//! The unit tests in `rust/permissions.rs` pin the pure function only. They
//! cannot see the thing that regressed: WHICH names are in the vec at the
//! retain site. Both `ToolSearch` (`main.rs:2988`) and the MCP tool definitions
//! (`main.rs:~2940-2974`) are pushed BEFORE the narrowing site at 2996-3011, so
//! the old allow-list deleted them whenever `--tools` did not name them by
//! exact string — and neither is a preset member, so deny-by-preset leaves them
//! alone.
//!
//! Each test is labelled DISCRIMINATES or CONTROL, and states the tool-search
//! mode it needs, because that changes what is observable:
//!
//!   * `Tst` mode (the default) DEFERS every MCP tool into the `ToolSearch`
//!     pool, so MCP names never appear in the request's `tools` array. `Tst` is
//!     the mode that exposes the synthetic `ToolSearch` itself.
//!   * `Standard` mode advertises MCP tools directly, which is what the MCP
//!     assertions need.
//!
//! CONTROL cases pass under both implementations and are here to stop a future
//! reader re-proposing them as the discriminator. In particular, the input the
//! change notes point at — naming an MCP tool in `--tools` — does NOT separate
//! the two: the MCP name covers no preset member, so the new rule denies all 23
//! preset built-ins and the old rule keeps only the named tool. Both advertise
//! zero built-ins. Only a NON-PRESET name left UNNAMED separates them.

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

/// Tool-search mode to run the CLI in. See the module note.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Search {
    /// `ENABLE_TOOL_SEARCH=true` -> `Tst`: MCP tools deferred, `ToolSearch`
    /// advertised.
    Tst,
    /// `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS=1` -> `Standard`: MCP tools
    /// advertised directly and no `ToolSearch`.
    Standard,
}

/// Single-request fixture provider: answers with plain text and records the
/// request bodies, so the test can read the `tools` array the CLI actually
/// advertised. Same shape as `tests/cli_fixture.rs::fixture`.
fn fixture(replies: Vec<String>) -> (String, mpsc::Receiver<Vec<Value>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let deadline = std::time::Instant::now() + Duration::from_secs(12);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("fixture accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0, "request ended before headers");
                data.extend_from_slice(&chunk[..count]);
                if let Some(index) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            while data.len() < header_end + length {
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0, "request body truncated");
                data.extend_from_slice(&chunk[..count]);
            }
            requests.push(serde_json::from_slice(&data[header_end..header_end + length]).unwrap());
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.len(),
                reply
            )
            .unwrap();
            socket.flush().unwrap();
        }
        sender.send(requests).unwrap();
    });
    (address, receiver, handle)
}

/// The `(name, description)` pairs the CLI advertised to the provider on its
/// first request, for `--tools <spec>`.
///
/// The description is read out of the request body rather than out of any
/// internal helper, so a caller asserting on it pins the call site that built
/// the advertised definition and not merely `prompt_description()`.
fn advertised_tools(
    dir: &Path,
    mcp_config: Option<&Path>,
    tools_spec: &str,
    search: Search,
) -> Vec<(String, String)> {
    let reply =
        json!({"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}).to_string();
    let (url, requests, handle) = fixture(vec![reply]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("config"))
        .env("CODENESS_API_KEY", "fixture-key")
        // Pin both sides of the tool-search gate (`mcp.rs:8735-8761`): the
        // ambient environment may carry either variable, and which mode is in
        // effect decides which names are even observable.
        .env_remove("ENABLE_TOOL_SEARCH")
        .env_remove("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS");
    match search {
        Search::Tst => {
            command.env("ENABLE_TOOL_SEARCH", "true");
        }
        Search::Standard => {
            command.env("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "1");
        }
    }
    command.args([
        "--api-format",
        "openai",
        "--base-url",
        &url,
        "--model",
        "fixture",
    ]);
    if let Some(config) = mcp_config {
        command.args(["--mcp-config", config.to_str().unwrap()]);
    }
    command.args([
        "-p",
        "--no-session-persistence",
        "--tools",
        tools_spec,
        "--",
        "hello",
    ]);
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "--tools {tools_spec:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let received = requests.recv_timeout(Duration::from_secs(10)).unwrap();
    handle.join().unwrap();
    received[0]["tools"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .filter_map(|tool| {
            Some((
                tool["function"]["name"].as_str()?.to_owned(),
                tool["function"]["description"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            ))
        })
        .collect()
}

/// The names alone, for the callers that only care which tools are in the pool.
fn advertised_names(
    dir: &Path,
    mcp_config: Option<&Path>,
    tools_spec: &str,
    search: Search,
) -> Vec<String> {
    advertised_tools(dir, mcp_config, tools_spec, search)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// Legacy `MAX_MCP_DESCRIPTION_LENGTH` (`src/services/mcp/client.ts:214-218`)
/// plus the `… [truncated]` marker `prompt()` appends, which is 13 characters
/// (`…`, a space, and `[truncated]`).
const TRUNCATED_DESCRIPTION_CHARS: usize = 2048 + 13;

/// Register the oversized-description server used by
/// `mcp::tests::startup_servers_advertise_truncated_tool_descriptions`
/// (`tests/mcp_long_description_fixture.py`) and confirm it actually answers, so
/// a missing interpreter cannot masquerade as a missing tool. Its one tool is
/// named `fixture_echo`, so under this config it is `mcp__long__fixture_echo`.
fn long_description_fixture(dir: &Path) -> std::path::PathBuf {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_long_description_fixture.py");
    let config = dir.join("mcp-long.json");
    std::fs::write(
        &config,
        json!({"mcpServers":{"long":{"command":"python","args":[script]}}}).to_string(),
    )
    .unwrap();
    let listed = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .args(["mcp", "list", config.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        listed.status.success()
            && String::from_utf8_lossy(&listed.stdout).contains("mcp__long__fixture_echo"),
        "MCP long-description fixture server (python) unavailable: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    config
}

/// The `--mcp-config` block's own call site (`main.rs::ToolRegistry::discover`,
/// the `allowed_manual` loop): a dynamic server must advertise legacy's
/// truncated `prompt()` (`client.ts:1784-1789`, cap `:214-218`) exactly like the
/// same server found at startup, which
/// `mcp::tests::startup_servers_advertise_truncated_tool_descriptions` pins
/// separately.
///
/// DISCRIMINATES: this is the only fixture that loads a long-description server
/// through `--mcp-config` and reads the description back out of the provider
/// request body, so reverting that call site to `tool.description` lengthens
/// the observed value to the fixture's raw 5749 and fails the first assertion.
#[test]
fn mcp_config_server_advertises_truncated_tool_description() {
    let dir = tempfile::tempdir().unwrap();
    let config = long_description_fixture(dir.path());
    // `Tst` mode would defer the MCP tool out of the advertised array entirely,
    // leaving nothing to assert on; `Standard` advertises the schemas inline,
    // which is the surface this test is about.
    let tools = advertised_tools(dir.path(), Some(&config), "Read", Search::Standard);
    let description = tools
        .iter()
        .find(|(name, _)| name == "mcp__long__fixture_echo")
        .map(|(_, description)| description.clone())
        .unwrap_or_else(|| {
            panic!(
                "the long-description server's tool must be advertised, got {:?}",
                tools.iter().map(|(name, _)| name).collect::<Vec<_>>()
            )
        });
    assert_eq!(
        description.chars().count(),
        TRUNCATED_DESCRIPTION_CHARS,
        "the raw description reached the `--mcp-config` tool list ({} chars)",
        description.chars().count()
    );
    assert!(description.starts_with("OpenAPI endpoint docs"));
    assert!(description.ends_with("\u{2026} [truncated]"));
}

/// Register the existing python stdio MCP fixture and confirm it actually
/// answers, so a missing interpreter cannot masquerade as a tool-pool bug.
/// Reuses `tests/mcp_stdio_fixture.py` — the precedent set by
/// `cli_fixture::mcp_stdio_list_and_tool_execution_are_public`.
fn mcp_fixture(dir: &Path) -> std::path::PathBuf {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mcp_stdio_fixture.py");
    let config = dir.join("mcp.json");
    std::fs::write(
        &config,
        json!({"mcpServers":{"test":{"command":"python","args":[script]}}}).to_string(),
    )
    .unwrap();
    let listed = Command::new(env!("CARGO_BIN_EXE_codeness"))
        .args(["mcp", "list", config.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        listed.status.success()
            && String::from_utf8_lossy(&listed.stdout).contains("mcp__test__fixture_echo"),
        "MCP fixture server (python) unavailable: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    config
}

/// DISCRIMINATES (`Standard` mode, so the MCP tool is advertised directly).
/// `--tools Read` leaves the MCP tool unnamed. The MCP name is not a preset
/// member, so deny-by-preset cannot touch it; the old allow-list required exact
/// membership in `options.tools` and deleted it.
#[test]
fn mcp_tool_survives_when_only_a_builtin_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let config = mcp_fixture(dir.path());
    let names = advertised_names(dir.path(), Some(&config), "Read", Search::Standard);
    assert!(
        names.contains(&"mcp__test__fixture_echo".to_owned()),
        "an MCP tool left unnamed must survive `--tools Read`, got {names:?}"
    );
    assert!(
        names.contains(&"Read".to_owned()),
        "the named tool must stay advertised, got {names:?}"
    );
    // Old retained exactly the names in `options.tools` -- `Read` and nothing
    // else, since `Read` was the only advertised name matching. Anything beyond
    // that single name is direct evidence the allow-list is gone.
    assert!(
        names.len() > 1,
        "`--tools Read` must advertise more than the single named tool; exactly \
         one name is allow-list behaviour, got {names:?}"
    );
}

/// DISCRIMINATES (`Tst` mode, which advertises the synthetic tool at all).
/// `ToolSearch` is a member of `getToolsForDefaultPreset()` whenever its gate
/// is on — measured on this host 2026-11-09 with
/// `bun -e 'getToolsForDefaultPreset()'` under `ENABLE_TOOL_SEARCH=1`: 22 names
/// including `ToolSearch`. `permissionSetup.ts:902-909` denies every preset
/// member `--tools` leaves unnamed, so naming only `Read` must DENY it. The
/// earlier expectation ("outside the preset, must survive") described the era
/// when `ToolSearch` was pushed by `main.rs` after narrowing; that push is gone
/// and the gate now lives in `tools::definitions_for_session`.
#[test]
fn tool_search_is_denied_by_omission_like_any_other_preset_member() {
    let dir = tempfile::tempdir().unwrap();
    // The MCP server is what makes there be a search pool at all; without any
    // deferred tool the CLI drops `ToolSearch` regardless of `--tools`, which
    // would make this assertion vacuous rather than discriminating.
    let config = mcp_fixture(dir.path());
    // Control: named on the base list, the tool survives (it is advertised and
    // is a preset member), so the denial below is caused by omission alone.
    let named = advertised_names(dir.path(), Some(&config), "ToolSearch,Read", Search::Tst);
    assert!(
        named.contains(&"ToolSearch".to_owned()),
        "naming `ToolSearch` must keep it advertised, got {named:?}"
    );
    let names = advertised_names(dir.path(), Some(&config), "Read", Search::Tst);
    assert!(
        !names.contains(&"ToolSearch".to_owned()),
        "`ToolSearch` is a preset member when its gate is on, so `--tools Read`          must deny it by omission, got {names:?}"
    );
    assert!(
        names.contains(&"Read".to_owned()),
        "the named tool must stay advertised, got {names:?}"
    );
    // With `ToolSearch` denied, the session runs with tool search OFF, and
    // legacy then advertises every non-`ToolSearch` tool unfiltered:
    // `if (!useToolSearch) filteredTools = tools.filter(t => !toolMatchesName(t,
    // TOOL_SEARCH_TOOL_NAME))` (`src/services/api/claude.ts:1157-1162`). The MCP
    // tool is therefore advertised directly here, not deferred away.
    assert!(
        names.contains(&"mcp__test__fixture_echo".to_owned()),
        "with tool search off, MCP tools are advertised directly, got {names:?}"
    );
}

/// CONTROL — passes under BOTH. A preset member left unnamed is denied by the
/// new rule and was dropped by the old one, so it can never separate them. Here
/// only to show the narrowing still restricts.
#[test]
fn unnamed_preset_member_is_denied() {
    let dir = tempfile::tempdir().unwrap();
    let names = advertised_names(dir.path(), None, "Read", Search::Standard);
    assert!(
        !names.contains(&"Bash".to_owned()),
        "`Bash` is a preset member and must be denied when left unnamed, got {names:?}"
    );
    assert!(
        !names.contains(&"Glob".to_owned()),
        "`Glob` is a preset member and must be denied when left unnamed, got {names:?}"
    );
}

/// CONTROL — passes under BOTH. This is the input the change notes point at,
/// and it is NOT a discriminator: naming an MCP tool covers no preset member,
/// so `--tools mcp__test__fixture_echo` strips all the built-ins under the new
/// rule exactly as the old allow-list stripped all but that one name. Pinned so
/// the equivalence is recorded rather than re-litigated.
#[test]
fn naming_only_an_mcp_tool_strips_builtins_under_both() {
    let dir = tempfile::tempdir().unwrap();
    let config = mcp_fixture(dir.path());
    let names = advertised_names(
        dir.path(),
        Some(&config),
        "mcp__test__fixture_echo",
        Search::Standard,
    );
    assert!(
        names.contains(&"mcp__test__fixture_echo".to_owned()),
        "the named MCP tool must be advertised, got {names:?}"
    );
    assert!(
        !names.contains(&"Read".to_owned()) && !names.contains(&"Bash".to_owned()),
        "preset members must be stripped when an MCP-only base list names none \
         of them (identical under both implementations), got {names:?}"
    );
}
