//! Wire-level pin for the `Agent` tool description the Rust binary ADVERTISES.
//!
//! ## Why a spawned binary and a mock provider
//!
//! `Cargo.toml` declares a `[[bin]]` and no `[lib]`, so `tests/` cannot
//! `use codeness::tools::…` to call the renderer; and an in-crate unit test on the
//! constant proves the constant, not the request. Legacy's advertised text is
//! `await tool.prompt({ agents, tools, … })` (`src/utils/api.ts:171-176`), and what
//! Rust sends is `ToolDefinition::description` forwarded by `providers.rs`. The only
//! comparison that spans both indirections is the `tools[]` array an in-process mock
//! provider actually received — the same method `tests/tool_description_fixture.rs`
//! uses, so this file reuses its shape rather than inventing a third.
//!
//! ## What is byte-equal here, and what is not
//!
//! Byte equality against a legacy capture is pinned in-crate, by
//! `rust/tools/agent_tool.rs::prompt_tests`, for the fixed five-agent roster in
//! `tests/golden/agent_roster_fixture.json` — because the roster is session state and a
//! spawned CLI resolves its own. THIS file pins what only a spawn can pin: that the
//! rendered prompt REACHES THE WIRE at all (the defect was that it never did), and that
//! the list-delivery gate is live on the binary rather than only in the port.
//!
//! ## Vacuity guards
//!
//! Every assertion is preceded by a check that the Agent row exists and is NOT the
//! 18-byte `description()` getter string, so a regression to the old behaviour fails
//! here naming `Agent` rather than silently comparing nothing.

use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[path = "support/agent_config_routes.rs"]
mod agent_routes;

#[path = "support/pty_lifecycle.rs"]
mod lifecycle;

mod agent_controls_wire {
    include!("support/agent_controls_wire.rs");

    #[test]
    fn a_tier_cannot_authorize_a_literal_deployment_by_expanding_its_name_again() {
        let mut call = args("general-purpose");
        call["model_tier"] = json!("fast");
        let settings = json!({
            "availableModels": [PARENT, "Lab/Allowed"],
            "modelSelection": {"fast":{"providerId":"lab", "model":"opus"}, "quality":"Lab/Allowed"}
        });
        chat_exchange_expect(&[], &[], call, settings, Some("not allowed"));
    }

    #[test]
    fn markdown_tier_reaches_the_child_without_expanding_a_compat_deployment_id() {
        let plugin = tempfile::tempdir().unwrap();
        let root = plugin.path();
        std::fs::create_dir(root.join(".claude-plugin")).unwrap();
        std::fs::write(
            root.join(".claude-plugin/plugin.json"),
            r#"{"name":"wire-probe"}"#,
        )
        .unwrap();
        std::fs::create_dir(root.join("agents")).unwrap();
        std::fs::write(
            root.join("agents/markdown-reviewer.md"),
            "---\nname: markdown-reviewer\ndescription: Check the deployment\nmodelTier: 'FAST' # capability, not a model ID\n---\nReview the task.",
        )
        .unwrap();
        let requests = chat_exchange_with_settings(
            &["--plugin-dir", root.to_str().unwrap()],
            &[("CLAUDE_CODE_SUBAGENT_MODEL", "Process/Default")],
            args("markdown-reviewer"),
            json!({"modelSelection": {
                "fast": {"providerId":"lab", "model":"opus"}, "quality":"Wrong/IfReexpanded"
            }}),
        );
        assert_eq!(requests[1]["model"], "opus");
    }
}

/// The 18-byte string that used to be advertised — legacy's `description()` GETTER
/// (`src/tools/AgentTool/AgentTool.tsx:230-232`), not what legacy sends.
const GETTER_STRING: &str = "Launch a new agent";

/// The first sentence of `getPrompt()`'s shared core (`prompt.ts:202`), identical in both
/// delivery arms, so it pins "this is the prompt" without depending on the roster.
const PROMPT_OPENING: &str = "Launch a new agent to handle complex, multi-step tasks autonomously.\n\nThe Agent tool \
     launches specialized agents (subprocesses) that autonomously handle complex tasks.";

fn accept_with_deadline(listener: &TcpListener, until: Instant) -> Option<TcpStream> {
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket
                    .set_read_timeout(Some(Duration::from_secs(15)))
                    .unwrap();
                return Some(socket);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= until {
                    return None;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("agent-description fixture accept: {error}"),
        }
    }
}

/// One JSON request body off `socket`, or `None` if the peer sent nothing parseable.
///
/// `None` is not automatically a failure: a keep-alive socket the client abandons on exit
/// reads as a timeout. The caller treats it as fatal only when NO body ever arrived, which
/// means the CLI never advertised — exactly what this fixture exists to detect.
fn read_request(socket: &mut TcpStream) -> Option<Value> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = match socket.read(&mut chunk) {
            Ok(0) | Err(_) if data.is_empty() => return None,
            Ok(0) | Err(_) => return None,
            Ok(count) => count,
        };
        data.extend_from_slice(&chunk[..count]);
        if let Some(index) = data.windows(4).position(|part| part == b"\r\n\r\n") {
            break index + 4;
        }
    };
    let headers = String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .and_then(|value| value.trim().parse::<usize>().ok())?;
    while data.len() < header_end + length {
        let count = socket.read(&mut chunk).ok()?;
        if count == 0 {
            return None;
        }
        data.extend_from_slice(&chunk[..count]);
    }
    serde_json::from_slice(&data[header_end..header_end + length]).ok()
}

fn anthropic_reply(socket: &mut TcpStream) {
    let body = json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "model": "fixture",
        "content": [{"type": "text", "text": "agent description probe done"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 1, "output_tokens": 1},
    })
    .to_string();
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .unwrap();
    socket.flush().unwrap();
}

/// Drop the first line containing `marker`, keeping every other line and its separator
/// intact. Used instead of a text `replace` because the thing being removed is a whole
/// bullet LINE, and a substring replace leaves its line break behind.
fn drop_line_containing(text: &str, marker: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut dropped = false;
    for line in text.split('\n') {
        if !dropped && line.contains(marker) {
            dropped = true;
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

/// Spawn the CLI against a loopback mock provider and return the `Agent` description it
/// advertised, plus the raw body for diagnostics.
///
/// `env_clear()` is load-bearing: the advertised SET and the Agent prompt are both
/// env-driven, and the config dir is pointed at a temp path so the roster is the built-in
/// set rather than whatever the developer has in `~/.codeness/agents`. Nothing here touches
/// `~/.doge` or `~/.codeness`.
///
/// Containment: `--base-url` is the loopback listener below, and BOTH base-URL names are
/// exported to a dead port on the parent process, so no code path can reach a real
/// provider. There is no key in this environment either way.
fn advertised_agent_description(extra_env: &[(&str, &str)]) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let (tx, rx) = mpsc::channel();
    let done = Arc::new(AtomicBool::new(false));
    let provider_done = done.clone();
    let handle = thread::spawn(move || {
        let mut first: Option<Value> = None;
        let hard_deadline = Instant::now() + Duration::from_secs(240);
        while Instant::now() < hard_deadline {
            let Some(mut socket) =
                accept_with_deadline(&listener, Instant::now() + Duration::from_millis(100))
            else {
                if first.is_some() && provider_done.load(Ordering::SeqCst) {
                    break;
                }
                continue;
            };
            if let Some(request) = read_request(&mut socket) {
                anthropic_reply(&mut socket);
                if first.is_none() {
                    first = Some(request);
                }
            }
            if provider_done.load(Ordering::SeqCst) {
                break;
            }
        }
        let request =
            first.expect("the CLI never sent a parseable request body, so it advertised nothing");
        tx.send(request).expect("send");
    });

    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(dir.path())
        .env("CODENESS_CONFIG_DIR", dir.path().join("config"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("legacy-unused"))
        .env("HOME", dir.path().join("home"))
        .env("USERPROFILE", dir.path().join("home"))
        .env("LOCALAPPDATA", dir.path().join("home"))
        .env("APPDATA", dir.path().join("home"))
        .env("CODENESS_API_KEY", "fixture")
        .env("API_TIMEOUT_MS", "20000")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "true")
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "true")
        // The gate this fixture varies. Cleared here so an inherited value cannot decide
        // which arm a test measures; each caller sets it explicitly or leaves it absent.
        .args([
            "--api-format",
            "anthropic",
            "--base-url",
            &url,
            "--model",
            "fixture",
        ])
        .args(["-p", "describe yourself"]);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let output: Output = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn codeness")
        .wait_with_output()
        .expect("wait codeness");
    done.store(true, Ordering::SeqCst);
    assert!(
        output.status.success(),
        "CLI failed: stderr = {}\nstdout = {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    handle.join().expect("provider thread panicked");
    let request = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("request body");
    let tools = request["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tools array in the advertised request: {request}"));
    let mut agent: Vec<&Value> = tools
        .iter()
        .filter(|tool| tool["name"].as_str() == Some("Agent"))
        .collect();
    assert_eq!(
        agent.len(),
        1,
        "expected exactly one Agent entry on the wire, found {}",
        agent.len()
    );
    let description = agent
        .pop()
        .and_then(|tool| tool["description"].as_str())
        .unwrap_or_else(|| panic!("the Agent entry carried no description"))
        .to_owned();
    description
}

/// The defect this lane exists for, caught at the layer the model sees: the advertised
/// `Agent` description must be `getPrompt()`'s rendered output, not legacy's
/// `description()` getter string.
#[test]
fn the_wire_carries_the_rendered_prompt_not_the_getter_string() {
    let description = advertised_agent_description(&[]);
    assert_ne!(
        description, GETTER_STRING,
        "Agent is back to advertising the 18-byte `description()` getter string; legacy \
         sends `tool.prompt()` (src/utils/api.ts:171-176)"
    );
    assert!(
        description.len() > 1_000,
        "Agent advertised {} bytes on the wire — an under-claim, not a rendered prompt",
        description.len()
    );
    assert!(
        description.starts_with(PROMPT_OPENING),
        "Agent's advertised text does not open with getPrompt()'s shared core: {description:?}"
    );
    // The roster is inline by default (shouldInjectAgentListInMessages() is false with
    // no env override and no reachable GrowthBook flag), and every entry carries legacy's
    // `(Tools: …)` suffix from formatAgentLine (prompt.ts:43-46).
    assert!(
        description.contains("Available agent types and the tools they have access to:\n- "),
        "the default arm must render the roster inline"
    );
    assert!(
        description.contains("(Tools: "),
        "no roster line carried the `(Tools: …)` suffix"
    );
    assert!(
        description.contains("- Launch multiple agents concurrently"),
        "the concurrency bullet belongs in the inline arm (prompt.ts:245-249)"
    );
}

/// The gate is live on the BINARY, not merely in the port: flipping
/// `CLAUDE_CODE_AGENT_LIST_IN_MESSAGES` changes the advertised text in exactly the two
/// ways `getPrompt()` says it should (`prompt.ts:196-197` swaps the list, `:245-249`
/// drops the bullet, which moves to the attachment message).
#[test]
fn the_list_delivery_gate_changes_the_wire_text() {
    let inline = advertised_agent_description(&[]);
    let attached = advertised_agent_description(&[("CLAUDE_CODE_AGENT_LIST_IN_MESSAGES", "true")]);

    assert!(
        attached.contains(
            "Available agent types are listed in <system-reminder> messages in the conversation."
        ),
        "with the gate on, the short static line must replace the roster (prompt.ts:197)"
    );
    assert!(
        !attached.contains("Available agent types and the tools they have access to:"),
        "with the gate on, the roster must NOT be inline"
    );
    assert!(
        !attached.contains("- Launch multiple agents concurrently"),
        "with the gate on, the concurrency note belongs to the attachment message instead \
         (prompt.ts:243-249)"
    );
    // Falsy override behaves like an explicit false, not like an unset value.
    let forced_off =
        advertised_agent_description(&[("CLAUDE_CODE_AGENT_LIST_IN_MESSAGES", "false")]);
    assert_eq!(
        forced_off, inline,
        "CLAUDE_CODE_AGENT_LIST_IN_MESSAGES=false must render the inline arm, exactly like \
         the unset default"
    );
    // Everything outside the list section is identical between the two arms — which is
    // what makes this a gate test and not a coincidence about two different strings.
    //
    // The bullet is removed as a whole LINE (marker match, then drop that line) rather
    // than by replacing a copy of its text: a literal splice has to get the leading
    // newline right as well, and the first version of this assertion did not — it left a
    // spurious blank line and compared an artifact instead of the gate.
    let tail = "\nWhen using the Agent tool";
    let inline_tail = inline
        .find(tail)
        .unwrap_or_else(|| panic!("inline arm lost its usage sentence"));
    let attached_tail = attached
        .find(tail)
        .unwrap_or_else(|| panic!("attachment arm lost its usage sentence"));
    assert!(
        inline_tail != attached_tail,
        "the two arms start their shared tail at the same offset, so the list section did \
         not actually differ"
    );
    let stripped = drop_line_containing(&inline[inline_tail..], "- Launch multiple agents");
    assert!(
        stripped != inline[inline_tail..],
        "the inline arm carried no concurrency bullet to drop, so this comparison is \
         vacuous — the gate's second effect (prompt.ts:245-249) is no longer observable"
    );
    assert_eq!(
        stripped,
        attached[attached_tail..],
        "the two arms differ by more than the roster line and the concurrency bullet"
    );
}
