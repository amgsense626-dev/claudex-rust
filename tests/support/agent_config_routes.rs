use super::{accept_with_deadline, read_request};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    net::TcpListener,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn exchange(
    legacy: bool,
    config: impl FnOnce(&str) -> Value,
    settings: Value,
    agent: Option<Value>,
    child: bool,
    extra: &[&str],
) -> (bool, String, Vec<String>) {
    let root = tempfile::tempdir().unwrap();
    let native = root.path().join("config");
    let doge = root.path().join("legacy");
    fs::create_dir(&native).unwrap();
    fs::create_dir(&doge).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let config_file = if legacy {
        doge.join(".claude.json")
    } else {
        native.join("config.json")
    };
    fs::write(config_file, config(&url).to_string()).unwrap();
    fs::write(native.join("settings.json"), settings.to_string()).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let server = thread::spawn(move || {
        let mut models = Vec::new();
        while !stop.load(Ordering::Acquire) {
            let Some(mut socket) =
                accept_with_deadline(&listener, Instant::now() + Duration::from_millis(50))
            else {
                continue;
            };
            socket.set_nonblocking(false).unwrap();
            let Some(body) = read_request(&mut socket) else {
                continue;
            };
            models.push(body["model"].as_str().unwrap().to_owned());
            let call = child && models.len() == 1;
            let msg = if call {
                let args = json!({"description":"route probe", "prompt":"return a receipt", "subagent_type":"general-purpose", "model_tier":"fast"});
                json!({"role":"assistant", "tool_calls":[{"type":"function","id":"agent-route-id","function":{"name":"Agent","arguments":args.to_string()}}]})
            } else {
                json!({"role":"assistant", "content":"route-ok"})
            };
            let reply = json!({"choices":[{"index":0,"message":msg,"finish_reason":if call { "tool_calls" } else { "stop" }}]}).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        }
        models
    });
    let mut cmd = isolated_route_command(root.path(), &native, &doge);
    cmd.args([
        "-p",
        "probe",
        "--no-session-persistence",
        "--tools",
        "Agent",
        "--allowed-tools",
        "Agent",
    ]);
    if let Some(selection) = agent {
        let mut def = json!({"description":"local test", "prompt":"answer once"});
        def.as_object_mut()
            .unwrap()
            .extend(selection.as_object().unwrap().clone());
        cmd.args([
            "--agent",
            "reviewer",
            "--agents",
            &json!({"reviewer":def}).to_string(),
        ]);
    }
    let output = cmd.args(extra).output().unwrap();
    done.store(true, Ordering::Release);
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        server.join().unwrap(),
    )
}

fn isolated_route_command(
    root: &std::path::Path,
    native: &std::path::Path,
    doge: &std::path::Path,
) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codeness"));
    cmd.env_clear();
    for key in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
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
        cmd.env(key, root.join("home"));
    }
    cmd.current_dir(root)
        .env("CODENESS_CONFIG_DIR", native)
        .env("CLAUDE_CONFIG_DIR", doge)
        .env("CODENESS_API_KEY", "local-fixture")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("API_TIMEOUT_MS", "3000")
        .env("CODENESS_MAX_RETRIES", "0")
        .stdin(Stdio::null());
    cmd
}

#[test]
fn model_less_compatible_provider_waits_for_selection_but_never_posts_a_default_vendor_id() {
    let profile = |url: &str| json!({"current_provider_id":"lab", "providers":[{"id":"lab","api_format":"openai","base_url":url}]});
    for (agent, settings, expected) in [
        (None, json!({}), None),
        (Some(json!({"model":"inherit"})), json!({}), None),
        (Some(json!({"modelTier":"fast"})), json!({}), None),
        (
            Some(json!({"model":"Lab/Explicit"})),
            json!({}),
            Some("Lab/Explicit"),
        ),
        (
            Some(json!({"modelTier":"fast"})),
            json!({"modelSelection":{"fast":{"model":"Lab/Fast","providerId":"lab"}}}),
            Some("Lab/Fast"),
        ),
        (
            None,
            json!({"modelSelection":{"balance":{"model":"opus","providerId":"lab"}}}),
            Some("opus"),
        ),
    ] {
        let (ok, stderr, models) = exchange(false, profile, settings, agent, false, &[]);
        if let Some(id) = expected {
            assert!(ok, "{stderr}");
            assert_eq!(models, [id]);
        } else {
            assert!(!ok && stderr.contains("No model configured"), "{stderr}");
            assert!(models.is_empty(), "unexpected requests: {models:?}");
        }
    }
}

#[test]
fn fallback_policy_checks_the_exact_deployment_before_install_and_before_replay() {
    const MAIN: &str = "Lab/Main";
    const BACKUP: &str = "Lab/Backup.v2";
    for (label, target, initial, revoke, expected) in [
        (
            "excluded",
            BACKUP,
            json!({"availableModels":[MAIN]}),
            false,
            vec![],
        ),
        (
            "empty",
            BACKUP,
            json!({"availableModels":[]}),
            false,
            vec![],
        ),
        (
            "wrong case",
            BACKUP,
            json!({"availableModels":[MAIN,"lab/backup.v2"]}),
            false,
            vec![],
        ),
        (
            "only prefix",
            "Lab/Backup-v2",
            json!({"availableModels":[MAIN,"Lab/Backup"]}),
            false,
            vec![],
        ),
        (
            "alias expansion is not authorization",
            "opus",
            json!({"availableModels":[MAIN,"Lab/Allowed"], "modelSelection":{"quality":"Lab/Allowed"}}),
            false,
            vec![],
        ),
        (
            "allowed",
            BACKUP,
            json!({"availableModels":[MAIN,BACKUP]}),
            false,
            vec![MAIN, MAIN, MAIN, BACKUP],
        ),
        (
            "no allowlist",
            BACKUP,
            json!({}),
            false,
            vec![MAIN, MAIN, MAIN, BACKUP],
        ),
        (
            "literal alias",
            "opus",
            json!({"availableModels":[MAIN,"opus"],"modelSelection":{"quality":"Wrong/IfExpanded"}}),
            false,
            vec![MAIN, MAIN, MAIN, "opus"],
        ),
        (
            "revoked during overload",
            BACKUP,
            json!({"availableModels":[MAIN,BACKUP]}),
            true,
            vec![MAIN, MAIN, MAIN],
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let native = root.path().join("native");
        let doge = root.path().join("doge");
        fs::create_dir(&native).unwrap();
        fs::create_dir(&doge).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        other.set_nonblocking(true).unwrap();
        fs::write(native.join("config.json"), json!({"current_provider_id":"active","providers":[
            {"id":"active","api_format":"openai","model":MAIN,"base_url":format!("http://{}",listener.local_addr().unwrap()),"api_key_env":"LOCAL_ROUTE_KEY"},
            {"id":"unselected","api_format":"openai","model":target,"base_url":format!("http://{}",other.local_addr().unwrap()),"api_key_env":"LOCAL_ROUTE_KEY"}
        ]}).to_string()).unwrap();
        let policy_file = native.join("settings.json");
        fs::write(&policy_file, initial.to_string()).unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let server = thread::spawn(move || {
            let mut models = Vec::new();
            while !stop.load(Ordering::Acquire) {
                let Some(mut socket) =
                    accept_with_deadline(&listener, Instant::now() + Duration::from_millis(50))
                else {
                    continue;
                };
                socket.set_nonblocking(false).unwrap();
                let Some(body) = read_request(&mut socket) else {
                    continue;
                };
                assert!(
                    body["messages"]
                        .to_string()
                        .contains("fallback policy receipt")
                );
                let model = body["model"].as_str().unwrap();
                models.push(model.to_owned());
                if revoke && models.len() == 3 {
                    fs::write(&policy_file, json!({"availableModels":[MAIN]}).to_string()).unwrap();
                }
                let (status, reply) = if model == MAIN {
                    (
                        "529 Overloaded",
                        json!({"error":{"type":"overloaded_error","message":"local overload"}}),
                    )
                } else {
                    (
                        "200 OK",
                        json!({"choices":[{"index":0,"message":{"role":"assistant","content":"fallback-ok"},"finish_reason":"stop"}]}),
                    )
                };
                let reply = reply.to_string();
                write!(socket, "HTTP/1.1 {status}\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
            }
            models
        });
        let output = isolated_route_command(root.path(), &native, &doge)
            .env("LOCAL_ROUTE_KEY", "fixture-only")
            .env("CODENESS_MAX_RETRIES", "3")
            .args([
                "-p",
                "fallback policy receipt",
                "--no-session-persistence",
                "--tools",
                "",
                "--fallback-model",
                target,
            ])
            .output()
            .unwrap();
        done.store(true, Ordering::Release);
        let models = server.join().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            matches!(other.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "{label}: connected to unselected provider"
        );
        assert_eq!(models, expected, "{label}: {stderr}");
        if expected.last() == Some(&target) {
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("fallback-ok"),
                "{label}: {stderr}"
            );
        } else {
            assert!(!output.status.success(), "{label} unexpectedly succeeded");
            if label != "empty" {
                assert!(
                    stderr.contains("not allowed by availableModels"),
                    "{label}: {stderr}"
                );
            }
        }
    }
}

#[test]
fn fallback_policy_preserves_native_family_rules_and_denies_empty_allowlists() {
    let root = tempfile::tempdir().unwrap();
    let native = root.path().join("native");
    let doge = root.path().join("doge");
    fs::create_dir(&native).unwrap();
    fs::create_dir(&doge).unwrap();
    for (model, entries, allowed) in [
        ("claude-opus-4-6", json!(["opus"]), true),
        ("opus", json!(["claude-opus-4-6"]), true),
        ("claude-haiku-4-5", json!(["opus"]), false),
        ("opus", json!(["opus", "opus-4-5"]), false),
        ("opus", json!([]), false),
    ] {
        fs::write(
            native.join("settings.json"),
            json!({"availableModels":entries}).to_string(),
        )
        .unwrap();
        let output = isolated_route_command(root.path(), &native, &doge)
            // This case is the legacy allowlist's family-narrowing rule: a
            // retired vendor-family name (`opus`) must still resolve to the
            // concrete first-party id the allowlist names. That vocabulary is
            // deliberately opt-in in the Rust runtime, so the fixture must
            // enable the migration boundary it is exercising.
            .env("CODENESS_LEGACY_MODEL_MIGRATION", "1")
            .args([
                "-p",
                "/cost",
                "--no-session-persistence",
                "--fallback-model",
                model,
            ])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), allowed, "{entries}: {stderr}");
        if !allowed {
            assert!(
                stderr.contains("not allowed by availableModels"),
                "{stderr}"
            );
        }
    }
}

#[cfg(windows)]
#[allow(dead_code)]
#[path = "../../rust/pty.rs"]
mod fallback_pty;

#[cfg(windows)]
#[test]
fn fallback_policy_is_revalidated_when_switching_provider_in_a_live_session() {
    use fallback_pty::{PtySession, PtySize, build_env_block};
    const BACKUP: &str = "Lab/Backup.V2";
    struct Endpoint {
        url: String,
        stop: Arc<AtomicBool>,
        events: std::sync::mpsc::Receiver<Value>,
        worker: Option<thread::JoinHandle<()>>,
    }
    impl Endpoint {
        fn start(overload: Option<&'static str>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let done = stop.clone();
            let (send, events) = std::sync::mpsc::channel();
            let worker = thread::spawn(move || {
                while !done.load(Ordering::Acquire) {
                    let Some(mut socket) =
                        accept_with_deadline(&listener, Instant::now() + Duration::from_millis(50))
                    else {
                        continue;
                    };
                    socket.set_nonblocking(false).unwrap();
                    let Some(body) = read_request(&mut socket) else {
                        continue;
                    };
                    let model = body["model"].as_str().unwrap();
                    let (status, msg) = if Some(model) == overload {
                        (
                            "529 Overloaded",
                            json!({"error":{"type":"overloaded_error","message":"local overload"}}),
                        )
                    } else {
                        (
                            "200 OK",
                            json!({"choices":[{"index":0,"message":{"role":"assistant","content":"switch-receipt"},"finish_reason":"stop"}]}),
                        )
                    };
                    let msg = msg.to_string();
                    write!(socket, "HTTP/1.1 {status}\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{msg}", msg.len()).unwrap();
                    send.send(body).unwrap();
                }
            });
            Self {
                url,
                stop,
                events,
                worker: Some(worker),
            }
        }
    }
    impl Drop for Endpoint {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.worker.take().unwrap().join().unwrap();
        }
    }
    fn wait(session: &mut PtySession, stage: &str, mut condition: impl FnMut(&[u8]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(25);
        let mut output = Vec::new();
        while !condition(&output) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {stage}; terminal output: {:?}",
                String::from_utf8_lossy(&output[output.len().saturating_sub(4000)..])
            );
            if let Some(n) = session.output_available().filter(|n| *n > 0) {
                let mut buf = vec![0; n.min(16384) as usize];
                let read = session.read_output(&mut buf).unwrap();
                output.extend_from_slice(&buf[..read]);
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    for revoke in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let native = root.path().join("native");
        let doge = root.path().join("doge");
        let cwd = root.path().join("work");
        for d in [&native, &doge, &cwd] {
            fs::create_dir(d).unwrap();
        }
        let a = Endpoint::start(None);
        let b = Endpoint::start(Some("Lab/Switched"));
        let config = native.join("config.json");
        let canonical = cwd
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .replace('\\', "/");
        fs::write(&config, json!({"current_provider_id":"a", "hasCompletedOnboarding":true,
            "projects":{(canonical):{"hasTrustDialogAccepted":true}},"providers":[
            {"id":"a","name":"Initial","model":"Lab/Initial","api_format":"openai","base_url":a.url,"api_key_env":"LOCAL_ROUTE_KEY"},
            {"id":"b","name":"Switched","model":"Lab/Switched","api_format":"openai","base_url":b.url,"api_key_env":"LOCAL_ROUTE_KEY"}]}).to_string()).unwrap();
        let policy = native.join("settings.json");
        fs::write(
            &policy,
            json!({"availableModels":["Lab/Initial","Lab/Switched",BACKUP]}).to_string(),
        )
        .unwrap();
        let mut cmd = isolated_route_command(root.path(), &native, &doge);
        cmd.env("LOCAL_ROUTE_KEY", "fixture-only")
            .env("CODENESS_MAX_RETRIES", "3")
            .env("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "0");
        let vars: Vec<_> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_string_lossy().into_owned(),
                    v?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        let command = format!(
            "\"{}\" --tools \"\" --fallback-model {BACKUP} warm-up",
            env!("CARGO_BIN_EXE_codeness")
        );
        let mut session = PtySession::spawn_with_env(
            &command,
            &cwd,
            PtySize::new(110, 28).unwrap(),
            Some(&build_env_block(&vars).unwrap()),
        )
        .unwrap();
        wait(&mut session, "initial request to provider a", |_| {
            a.events
                .try_recv()
                .is_ok_and(|body| body["model"] == "Lab/Initial")
        });
        if revoke {
            fs::write(
                &policy,
                json!({"availableModels":["Lab/Initial","Lab/Switched"]}).to_string(),
            )
            .unwrap();
        }
        session.write_input(b"/provider use b\r").unwrap();
        let current = || {
            fs::read(&config)
                .ok()
                .and_then(|s| serde_json::from_slice::<Value>(&s).ok())
                .and_then(|v| v["current_provider_id"].as_str().map(str::to_owned))
        };
        if revoke {
            wait(&mut session, "rejected provider switch", |output| {
                output
                    .windows(b"availableModels".len())
                    .any(|s| s == b"availableModels")
            });
            assert_eq!(
                current().as_deref(),
                Some("a"),
                "a rejected switch must not persist b"
            );
        } else {
            wait(&mut session, "accepted provider switch to b", |_| {
                current().as_deref() == Some("b")
            });
        }
        session.write_input(b"route-replay\r").unwrap();
        let (selected, silent, expected) = if revoke {
            (&a, &b, vec!["Lab/Initial"])
        } else {
            (
                &b,
                &a,
                vec!["Lab/Switched", "Lab/Switched", "Lab/Switched", BACKUP],
            )
        };
        let mut requests = Vec::new();
        wait(
            &mut session,
            if revoke {
                "main-provider request after rejected switch"
            } else {
                "fallback replay on newly selected provider"
            },
            |_| {
                requests.extend(selected.events.try_iter());
                requests.len() >= expected.len()
            },
        );
        assert_eq!(requests.len(), expected.len());
        for (request, model) in requests.iter().zip(expected) {
            assert_eq!(request["model"], model);
            let system = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|message| message["role"] == "system")
                .unwrap()["content"]
                .as_str()
                .unwrap();
            assert!(
                system.contains(&format!("You are powered by the model {model}.")),
                "the system prompt must follow /provider use and overload fallback to {model}"
            );
        }
        assert!(silent.events.try_recv().is_err());
        session.terminate();
    }
}

#[test]
fn doge_bound_tier_checks_the_resolved_profile_for_both_main_and_child() {
    for (target, duplicate, other_endpoint, child, ok_expected) in [
        ("lab", false, false, false, true),
        ("lab", false, false, true, true),
        ("other", false, false, false, false),
        ("lab", true, false, false, false),
        ("lab", false, true, false, false),
    ] {
        let config = |url: &str| {
            let mut rows = vec![
                json!({"id":"lab","provider":"openai","baseURL":url,"model":"Lab/Parent","apiKey":"local-fixture"}),
            ];
            rows.push(json!({"id":"other","provider":"openai","baseURL":if duplicate { url } else { "http://127.0.0.1:1" },"model":"Other/Parent"}));
            json!({"currentCustomApiProviderId":"lab", "customApiProviders":rows})
        };
        let settings = json!({"modelSelection":{"fast":{"providerId":target, "model":"Lab/Fast"}}});
        let extra: &[&str] = if other_endpoint {
            &["--api-format", "openai", "--base-url", "http://127.0.0.1:1"]
        } else {
            &[]
        };
        let agent = (!child).then(|| json!({"modelTier":"fast"}));
        let (ok, stderr, models) = exchange(true, config, settings, agent, child, extra);
        if ok_expected {
            assert!(ok, "{stderr}");
            assert_eq!(
                models,
                if child {
                    vec!["Lab/Parent", "Lab/Fast", "Lab/Parent"]
                } else {
                    vec!["Lab/Fast"]
                }
            );
        } else {
            assert!(
                !ok && stderr.contains("different or unverified provider"),
                "{stderr}"
            );
            assert!(models.is_empty(), "unexpected requests: {models:?}");
        }
    }
}
