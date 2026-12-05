//! The actual SessionStart prompt hook, UserPromptSubmit agent hook, and parent
//! request share a wire and credential, but never a mutable model override.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

const PARENT: &str = "Gateway/MainAgent.v2";
const FAST: &str = "Gateway/Quick.v2";
const OWNER: &str = "Only the main agent sees this instruction";
const START: &str = "prompt-route-probe";
const SUBMIT: &str = "agent-route-probe";

fn read_request(mut socket: &TcpStream) -> Option<Value> {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    let mut input = BufReader::new(socket);
    let mut line = String::new();
    if input.read_line(&mut line).unwrap() == 0 {
        return None;
    }
    let head = line.starts_with("HEAD ");
    if !head {
        assert!(
            line.starts_with("POST /proxy/v1/chat/completions "),
            "{line}"
        );
    }
    let (mut length, mut auth) = (None, false);
    loop {
        line.clear();
        assert_ne!(input.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.split_once(':').unwrap();
        if key.eq_ignore_ascii_case("authorization") {
            auth = value.trim() == "Bearer parent-fixture";
        }
        if key.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse::<usize>().ok();
        }
    }
    if head {
        socket
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .unwrap();
        return None;
    }
    assert!(
        auth,
        "hook used a credential other than the active profile's"
    );
    let mut body = vec![0; length.unwrap()];
    input.read_exact(&mut body).unwrap();
    Some(serde_json::from_slice(&body).unwrap())
}

fn exchange(tier: Value, explicit: [Option<&str>; 2], expected: [Option<&str>; 2], block: bool) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let config = dir.join("config");
    std::fs::create_dir(&config).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/proxy/v1", listener.local_addr().unwrap());
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let provider = json!({"current_provider_id":"lab", "providers":[
        {"id":"lab","name":"Lab","api_format":"openai","base_url":url,"model":"Initial/Model","api_key_env":"LAB_KEY"},
        {"id":"other","name":"Other","api_format":"openai","base_url":format!("http://{}/v1",other.local_addr().unwrap()),"model":"Other/Quick","api_key_env":"OTHER_KEY"}
    ]});
    std::fs::write(config.join("config.json"), provider.to_string()).unwrap();
    let hook = |kind, marker, model: Option<&str>| {
        let mut h = json!({"type":kind,"prompt":marker,"timeout":7});
        if let Some(model) = model {
            h["model"] = json!(model);
        }
        json!([{"hooks":[h]}])
    };
    let settings = json!({"availableModels":[PARENT,"Initial/Model",FAST,"opus","Vendor/Exact"],
        "modelSelection":{"fast":tier},
        "hooks":{"SessionStart":hook("prompt",START,explicit[0]),"UserPromptSubmit":hook("agent",SUBMIT,explicit[1])}});
    std::fs::write(config.join("settings.json"), settings.to_string()).unwrap();

    let (stop, done) = mpsc::channel::<()>();
    let server = thread::spawn(move || {
        let mut seen = Vec::new();
        loop {
            let (mut socket, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if !matches!(
                        done.recv_timeout(Duration::from_millis(3)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            let Some(body) = read_request(&socket) else {
                continue;
            };
            let messages = body["messages"].to_string();
            let (role, reply) = if messages.contains(START) {
                assert!(!messages.contains(SUBMIT) && !messages.contains(OWNER));
                ("prompt", r#"{"ok":true}"#)
            } else if messages.contains(SUBMIT) {
                assert!(!messages.contains(START) && !messages.contains(OWNER));
                (
                    "agent",
                    if block {
                        r#"{"ok":false,"reason":"deliberate hook verdict"}"#
                    } else {
                        r#"{"ok":true}"#
                    },
                )
            } else {
                assert!(messages.contains(OWNER));
                ("parent", "parent completed")
            };
            if role != "parent" {
                assert!(
                    body.get("tools")
                        .is_none_or(|t| t.is_null() || t.as_array().is_some_and(Vec::is_empty))
                );
            }
            seen.push((role, body["model"].as_str().unwrap().to_owned()));
            let event =
                json!({"choices":[{"index":0,"delta":{"content":reply},"finish_reason":"stop"}]});
            let wire = format!("data: {event}\n\ndata: [DONE]\n\n");
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{wire}",wire.len()).unwrap();
        }
        seen
    });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codeness"));
    cmd.env_clear();
    for key in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        cmd.env(key, dir.join("home"));
    }
    let agent = json!({"specialist":{"description":"fixture","prompt":OWNER,"model":PARENT}});
    let output = cmd
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", &config)
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy"))
        .env("LAB_KEY", "parent-fixture")
        .env("OTHER_KEY", "forbidden-fixture")
        .env("OPENAI_BASE_URL", &url)
        .env("CODENESS_TOOL_USE_SUMMARY_MODEL", "Not/Hook")
        .env("ANTHROPIC_SMALL_FAST_MODEL", "Also/NotHook")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1")
        .env("NO_PROXY", "localhost,127.0.0.1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("CODENESS_MAX_RETRIES", "0")
        .env("API_TIMEOUT_MS", "6000")
        .args([
            "-p",
            "a short question",
            "--agent",
            "specialist",
            "--agents",
            &agent.to_string(),
            "--tools",
            "Read",
            "--no-session-persistence",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let _ = stop.send(());
    let got = server.join().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.success(),
        !block,
        "stdout: {stdout}; stderr: {stderr}; requests: {got:?}"
    );
    let mut want: Vec<_> = ["prompt", "agent"]
        .into_iter()
        .zip(expected)
        .filter_map(|(r, m)| m.map(|s| (r, s.to_owned())))
        .collect();
    if block {
        assert!(stderr.contains("deliberate hook verdict"), "{stderr}");
    } else {
        want.push(("parent", PARENT.to_owned()));
        assert!(stdout.contains("parent completed"), "{stdout}");
    }
    assert_eq!(got, want, "{stderr}");
    assert!(matches!(other.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
}

#[test]
fn both_hooks_inherit_the_effective_main_agent_or_the_local_fast_mapping() {
    exchange(
        Value::Null,
        [None, None],
        [Some(PARENT), Some(PARENT)],
        false,
    );
    exchange(
        json!({"providerId":"lab","model":FAST}),
        [None, None],
        [Some(FAST), Some(FAST)],
        false,
    );
}

#[test]
fn explicit_hook_ids_stay_literal_and_do_not_change_the_parent() {
    exchange(
        json!(FAST),
        [Some("opus"), Some("Vendor/Exact")],
        [Some("opus"), Some("Vendor/Exact")],
        false,
    );
}

#[test]
fn foreign_tiers_and_disallowed_explicit_ids_do_not_send_hook_requests() {
    exchange(
        json!({"providerId":"other","model":"Other/Quick"}),
        [None, None],
        [None, None],
        false,
    );
    exchange(
        json!(FAST),
        [Some("Not/Allowed"), Some("Not/Allowed")],
        [None, None],
        false,
    );
}

#[test]
fn an_actual_negative_hook_verdict_still_blocks_the_parent() {
    exchange(json!(FAST), [None, None], [Some(FAST), Some(FAST)], true);
}
