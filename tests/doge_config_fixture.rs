//! Exercise provider read-through through the real CLI, with fake credentials
//! and loopback servers only. Legacy files must remain byte-for-byte unchanged.

#![cfg(not(target_os = "macos"))]

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

fn cli(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command.env_clear();
    // Keep only OS execution support, never inherited provider credentials.
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root)
        .env("CLAUDEX_CONFIG_DIR", root.join("rust"))
        .env("CLAUDE_CONFIG_DIR", root.join("doge"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .env("APPDATA", root.join("home"))
        .env("API_TIMEOUT_MS", "1000")
        // Tests here now supply the environment key via `settings.env`, and that
        // source is filtered when the host owns provider routing
        // (`src/utils/managedEnv.ts:46-60`). Clear it so an inherited shell value
        // cannot silently empty every `env` block the fixtures write.
        .env_remove("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST")
        .args([
            "--system-prompt",
            "Fixture system prompt",
            "--no-session-persistence",
            "-p",
        ]);
    command
}

fn write_store(root: &Path, global: Value, secure: Value) -> (Vec<u8>, Vec<u8>) {
    fs::create_dir_all(root.join("doge")).unwrap();
    fs::create_dir_all(root.join("rust")).unwrap();
    fs::create_dir_all(root.join("home")).unwrap();
    let global = serde_json::to_vec_pretty(&global).unwrap();
    let secure = serde_json::to_vec_pretty(&secure).unwrap();
    fs::write(root.join("doge/.claude.json"), &global).unwrap();
    fs::write(root.join("doge/.credentials.json"), &secure).unwrap();
    (global, secure)
}

fn unchanged(root: &Path, before: &(Vec<u8>, Vec<u8>)) {
    assert_eq!(fs::read(root.join("doge/.claude.json")).unwrap(), before.0);
    assert_eq!(
        fs::read(root.join("doge/.credentials.json")).unwrap(),
        before.1
    );
    assert!(!root.join("rust/config.json").exists());
}

fn fixture(reply: Value) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "provider fixture received no request"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("provider fixture accept failed: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut request = Vec::new();
        let mut chunk = [0_u8; 4096];
        let header_end = loop {
            let count = socket.read(&mut chunk).unwrap();
            assert!(count > 0);
            request.extend_from_slice(&chunk[..count]);
            if let Some(index) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                break index + 4;
            }
        };
        let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
        let length: usize = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        while request.len() < header_end + length {
            let count = socket.read(&mut chunk).unwrap();
            assert!(count > 0);
            request.extend_from_slice(&chunk[..count]);
        }
        let body = reply.to_string();
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ).unwrap();
        String::from_utf8(request).unwrap()
    });
    (address, handle)
}

fn reply(kind: &str) -> Value {
    match kind {
        "anthropic" => {
            json!({"content":[{"type":"text","text":"doge-ok"}],"stop_reason":"end_turn"})
        }
        "gemini" => {
            json!({"candidates":[{"content":{"parts":[{"text":"doge-ok"}]},"finishReason":"STOP"}]})
        }
        "responses" => json!({"status":"completed","output":[{"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"doge-ok"}]}]}),
        _ => json!({"choices":[{"message":{"content":"doge-ok"},"finish_reason":"stop"}]}),
    }
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "stderr={}\nstdout={}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "doge-ok");
}

#[test]
fn dual_store_selection_drives_all_four_wire_formats_without_writes() {
    for kind in ["anthropic", "openai", "responses", "gemini"] {
        let dir = tempfile::tempdir().unwrap();
        let (url, server) = fixture(reply(kind));
        let provider = if kind == "responses" { "openai" } else { kind };
        let before = write_store(
            dir.path(),
            json!({"currentCustomApiProviderId":"chosen","customApiProviders":[
                {"id":"other","provider":"anthropic","baseURL":"http://127.0.0.1:1","model":"wrong"},
                {"id":"chosen","name":"Public name","provider":"anthropic",
                 "baseURL":"http://127.0.0.1:1","model":"wrong","apiKey":"fake-public"}
            ]}),
            json!({"customApiEndpoint":{"currentProviderId":"other","providers":[
                {"id":"chosen","provider":provider,"baseURL":url,"model":"fixture-model",
                 "apiKey":"fake-secure","openaiCompatMode":if kind == "responses" {"responses"} else {"chat_completions"}}
            ]}}),
        );
        let output = cli(dir.path()).arg("hello").output().unwrap();
        let request = server.join().unwrap();
        success(&output);
        let path = match kind {
            "anthropic" => "/v1/messages?beta=true",
            "openai" => "/v1/chat/completions",
            "responses" => "/v1/responses",
            // R7 L7-I measured legacy's Gemini adapter: the primary request
            // uses streaming even when the CLI consumes a finished text turn.
            _ => "/models/fixture-model:streamGenerateContent?alt=sse",
        };
        assert!(
            request.starts_with(&format!("POST {path} HTTP/1.1")),
            "{request}"
        );
        let lower = request.to_ascii_lowercase();
        let expected_header = match kind {
            "anthropic" => "x-api-key: fake-secure",
            "gemini" => "x-goog-api-key: fake-secure",
            _ => "authorization: bearer fake-secure",
        };
        assert!(lower.contains(expected_header), "{request}");
        assert!(!request.contains("fake-public"));
        if kind != "gemini" {
            let body: Value =
                serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(body["model"], "fixture-model");
        }
        unchanged(dir.path(), &before);
    }
}

#[test]
fn old_single_endpoint_secure_store_is_used_in_a_fresh_process() {
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = fixture(reply("openai"));
    let before = write_store(
        dir.path(),
        json!({"customApiEndpoint":{"provider":"anthropic","baseURL":"http://127.0.0.1:1",
            "model":"wrong","apiKey":"fake-global"}}),
        json!({"customApiEndpoint":{"provider":"openai","baseURL":url,
            "model":"old-model","apiKey":"fake-old"}}),
    );
    let output = cli(dir.path()).arg("hello").output().unwrap();
    let request = server.join().unwrap();
    success(&output);
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer fake-old")
    );
    assert!(request.contains("old-model"));
    unchanged(dir.path(), &before);
}

#[test]
fn doge_key_precedence_matches_anthropic_and_compat_request_callers() {
    for kind in ["anthropic", "openai", "gemini"] {
        let dir = tempfile::tempdir().unwrap();
        let (url, server) = fixture(reply(kind));
        let before = write_store(
            dir.path(),
            json!({}),
            json!({"customApiEndpoint":{"provider":kind,"baseURL":url,
                "model":"fixture","apiKey":"fake-stored"}}),
        );
        // The key arrives as a process-env value through `settings.env` rather than
        // the inherited shell, because startup DELETES an inherited
        // `DOGE_API_KEY` (`src/utils/managedEnv.ts:207-209`,
        // `config::reset_persisted_provider_env`) and only then re-lays the trusted
        // sources. Legacy does the same — measured against real legacy under bun
        // (`.tmp-r51-lane12/probe-bare.ts`): a shell `DOGE_API_KEY` is `<deleted>`
        // and `getAnthropicApiKeyWithSource()` then returns `{key:null}`.
        // The value still ends up in the child's environment, so what this test
        // asserts (env key beats stored key on the Anthropic path, loses on the
        // compat paths) is unchanged.
        fs::write(
            dir.path().join("rust/settings.json"),
            json!({"env": {"DOGE_API_KEY": "fake-env"}}).to_string(),
        )
        .unwrap();
        let output = cli(dir.path()).arg("hello").output().unwrap();
        let request = server.join().unwrap();
        success(&output);
        assert!(request.contains(if kind == "anthropic" {
            "fake-env"
        } else {
            "fake-stored"
        }));
        assert!(!request.contains(if kind == "anthropic" {
            "fake-stored"
        } else {
            "fake-env"
        }));
        unchanged(dir.path(), &before);
    }
}

#[test]
fn explicit_native_key_and_cli_model_override_doge_values() {
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = fixture(reply("openai"));
    let before = write_store(
        dir.path(),
        json!({}),
        json!({"customApiEndpoint":{"provider":"openai","baseURL":url,
            "model":"old-model","apiKey":"fake-stored"}}),
    );
    let output = cli(dir.path())
        .env("CLAUDEX_API_KEY", "fake-native")
        .env("CLAUDEX_MODEL", "env-model")
        .args(["--model", "cli-model"])
        .arg("hello")
        .output()
        .unwrap();
    let request = server.join().unwrap();
    success(&output);
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer fake-native")
    );
    let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["model"], "cli-model");
    unchanged(dir.path(), &before);
}

#[test]
fn explicit_doge_environment_key_works_without_storage_in_bare_mode() {
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = fixture(reply("openai"));
    let before = write_store(dir.path(), json!({}), json!({}));
    // Same reason as in `doge_key_precedence_matches_…`: an INHERITED
    // `DOGE_API_KEY` is deleted during startup by both implementations, so the
    // environment value is supplied via `settings.env`, which is applied after the
    // delete and still lands in the process environment. Bare mode keeps its
    // contract — the key comes from the environment, not from storage or keychain.
    fs::write(
        dir.path().join("rust/settings.json"),
        json!({"env": {"DOGE_API_KEY": "fake-bare-env"}}).to_string(),
    )
    .unwrap();
    let output = cli(dir.path())
        .args([
            "--bare",
            "--api-format",
            "openai",
            "--base-url",
            &url,
            "--model",
            "fixture",
        ])
        .arg("hello")
        .output()
        .unwrap();
    let request = server.join().unwrap();
    success(&output);
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer fake-bare-env")
    );
    unchanged(dir.path(), &before);
}

#[test]
fn explicit_routes_and_settings_never_borrow_stored_doge_credentials() {
    for scenario in [
        "cli-url",
        "cli-format",
        "cli-provider",
        "env-url",
        "env-format",
        "env-provider",
        "native-file",
        "explicit-settings",
        "bare",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let target = format!("http://{}", listener.local_addr().unwrap());
        let before = write_store(
            dir.path(),
            json!({}),
            json!({"customApiEndpoint":{"provider":"openai","baseURL":"http://127.0.0.1:1",
                "model":"old-model","apiKey":"fake-must-not-leak"}}),
        );
        let mut command = cli(dir.path());
        command.args(["--model", "explicit-model"]);
        match scenario {
            "cli-url" => {
                command.args(["--base-url", &target]);
            }
            "cli-format" => {
                command.args(["--api-format", "openai"]);
            }
            "cli-provider" => {
                command.args(["--provider", "openai"]);
            }
            "env-url" => {
                command.env("CLAUDEX_BASE_URL", &target);
            }
            "env-format" => {
                command.env("CLAUDEX_API_FORMAT", "openai");
            }
            "env-provider" => {
                command.env("CLAUDEX_PROVIDER", "openai");
            }
            "native-file" => {
                fs::write(
                    dir.path().join("rust/config.json"),
                    json!({"base_url":target,"api_format":"openai"}).to_string(),
                )
                .unwrap();
            }
            "explicit-settings" => {
                command.args(["--settings", r#"{"model":"explicit"}"#]);
            }
            "bare" => {
                command.arg("--bare");
            }
            _ => unreachable!(),
        }
        let output = command.arg("hello").output().unwrap();
        assert!(
            !output.status.success(),
            "{scenario}: unexpectedly succeeded"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("set CLAUDEX_API_KEY"),
            "{scenario}: {stderr}"
        );
        assert!(
            !stderr.contains("fake-must-not-leak"),
            "{scenario}: {stderr}"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(
            fs::read(dir.path().join("doge/.claude.json")).unwrap(),
            before.0
        );
        assert_eq!(
            fs::read(dir.path().join("doge/.credentials.json")).unwrap(),
            before.1
        );
    }
}

#[test]
fn explicit_settings_file_never_reads_a_native_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let target = format!("http://{}", listener.local_addr().unwrap());
    let before = write_store(dir.path(), json!({}), json!({}));
    // The default Rust home holds a key for the SAME profile id the named
    // document selects. Legacy's secure store is always the config home
    // (`plainTextStorage.ts:15-19`), so this run must not borrow it.
    let home_sidecar = json!({"customApiEndpoint":{"providers":[
        {"id":"imported","apiKey":"fake-default-home-key"}
    ]}})
    .to_string();
    fs::write(dir.path().join("rust/.credentials.json"), &home_sidecar).unwrap();
    let named = dir.path().join("named");
    fs::create_dir_all(&named).unwrap();
    let settings_path = named.join("selected.json");
    let settings_text = json!({
        "current_provider_id":"imported",
        "providers":[{"id":"imported","api_format":"anthropic",
            "base_url":target,"model":"fixture-model"}]
    })
    .to_string();
    fs::write(&settings_path, &settings_text).unwrap();
    // Nor is a `.credentials.json` beside the named document a storage root.
    let sibling_sidecar = json!({"customApiEndpoint":{"providers":[
        {"id":"imported","apiKey":"fake-sibling-key"}
    ]}})
    .to_string();
    fs::write(named.join(".credentials.json"), &sibling_sidecar).unwrap();

    let output = cli(dir.path())
        .args(["--settings", settings_path.to_str().unwrap()])
        .arg("hello")
        .output()
        .unwrap();
    assert!(!output.status.success(), "unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("set CLAUDEX_API_KEY"), "{stderr}");
    assert!(!stderr.contains("fake-default-home-key"), "{stderr}");
    assert!(!stderr.contains("fake-sibling-key"), "{stderr}");
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("rust/.credentials.json")).unwrap(),
        home_sidecar
    );
    assert_eq!(
        fs::read_to_string(named.join(".credentials.json")).unwrap(),
        sibling_sidecar
    );
    assert_eq!(fs::read_to_string(&settings_path).unwrap(), settings_text);
    unchanged(dir.path(), &before);
}

#[test]
fn settings_file_run_reads_oauth_from_the_rust_home_not_the_files_directory() {
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = fixture(reply("anthropic"));
    let before = write_store(dir.path(), json!({}), json!({}));
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    // `auth.rs` persists `oauth.json` in the Rust home (`auth::config_dir()`),
    // and legacy keeps OAuth in the config home too (`src/utils/auth.ts:1327`).
    // A `--settings` file therefore must not move the credential source.
    fs::write(
        dir.path().join("rust/oauth.json"),
        json!({"access_token":"fake-home-oauth","expires_at":expires}).to_string(),
    )
    .unwrap();
    let named = dir.path().join("named");
    fs::create_dir_all(&named).unwrap();
    // A token record beside the named document is not a credential source.
    fs::write(
        named.join("oauth.json"),
        json!({"access_token":"fake-sibling-oauth","expires_at":expires}).to_string(),
    )
    .unwrap();
    let settings_path = named.join("selected.json");
    fs::write(
        &settings_path,
        json!({"api_format":"anthropic","base_url":url,"model":"fixture-model"}).to_string(),
    )
    .unwrap();

    let output = cli(dir.path())
        .args(["--settings", settings_path.to_str().unwrap()])
        .arg("hello")
        .output()
        .unwrap();
    let request = server.join().unwrap();
    success(&output);
    let lower = request.to_ascii_lowercase();
    assert!(
        lower.contains("authorization: bearer fake-home-oauth"),
        "{request}"
    );
    assert!(!request.contains("fake-sibling-oauth"));
    unchanged(dir.path(), &before);
}

/// The settings file's directory is never an OAuth source, not even when the
/// Rust home's token is expired: a stale home token must fail resolution rather
/// than silently borrow a fresher token stored beside the document. The CLI is a
/// fresh process, so `auth::config_dir()` is exercised through the environment
/// (`CLAUDEX_CONFIG_DIR`) exactly as in production — its unit-test thread-local
/// override is not involved and cannot leak across test threads.
#[test]
fn expired_home_oauth_never_falls_back_to_a_token_beside_the_settings_file() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let target = format!("http://{}", listener.local_addr().unwrap());
    let before = write_store(dir.path(), json!({}), json!({}));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    fs::write(
        dir.path().join("rust/oauth.json"),
        json!({"access_token":"fake-expired-home-oauth","expires_at":now - 60}).to_string(),
    )
    .unwrap();
    let named = dir.path().join("named");
    fs::create_dir_all(&named).unwrap();
    fs::write(
        named.join("oauth.json"),
        json!({"access_token":"fake-sibling-oauth","expires_at":now + 3600}).to_string(),
    )
    .unwrap();
    let settings_path = named.join("selected.json");
    fs::write(
        &settings_path,
        json!({"api_format":"anthropic","base_url":target,"model":"fixture-model"}).to_string(),
    )
    .unwrap();

    let output = cli(dir.path())
        .args(["--settings", settings_path.to_str().unwrap()])
        .arg("hello")
        .output()
        .unwrap();
    assert!(!output.status.success(), "unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("OAuth bearer token"), "{stderr}");
    assert!(!stderr.contains("fake-sibling-oauth"), "{stderr}");
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("fake-sibling-oauth"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    unchanged(dir.path(), &before);
}

#[test]
fn native_config_wins_and_keeps_its_own_key_source() {
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = fixture(reply("openai"));
    let before = write_store(
        dir.path(),
        json!({}),
        json!({"customApiEndpoint":{"provider":"anthropic","baseURL":"http://127.0.0.1:1",
            "model":"wrong","apiKey":"fake-old"}}),
    );
    fs::write(
        dir.path().join("rust/config.json"),
        json!({
            "current_provider_id":"native",
            "providers":[{"id":"native","api_format":"openai","base_url":url,
                "model":"native-model","api_key_env":"FIXTURE_NATIVE_KEY"}]
        })
        .to_string(),
    )
    .unwrap();
    let output = cli(dir.path())
        .env("FIXTURE_NATIVE_KEY", "fake-native-profile")
        .arg("hello")
        .output()
        .unwrap();
    let request = server.join().unwrap();
    success(&output);
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer fake-native-profile")
    );
    assert!(request.contains("native-model"));
    assert!(!request.contains("fake-old"));
    assert_eq!(
        fs::read(dir.path().join("doge/.claude.json")).unwrap(),
        before.0
    );
    assert_eq!(
        fs::read(dir.path().join("doge/.credentials.json")).unwrap(),
        before.1
    );
}

/// A run of the explicit import verb. No prompt and no provider flags: the verb
/// is a standalone operation, and the source is named with `--from` so the
/// isolated-home guard permits a pinned `CLAUDEX_CONFIG_DIR`.
fn import_cli(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(root)
        .env("CLAUDEX_CONFIG_DIR", root.join("rust"))
        .env("CLAUDE_CONFIG_DIR", root.join("doge"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .env("APPDATA", root.join("home"))
        .args(["--import-legacy-providers", "--yes", "--from"])
        .arg(root.join("doge"));
    command
}

const LEGACY_SESSION_ID: &str = "4f6f8a2e-11c2-4b3a-8f01-9d2e7a5c6b10";

/// Legacy `sanitize_path`: every non-alphanumeric character becomes `-`.
fn sanitized_project_name(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect()
}

/// Lay one legacy transcript under every plausible spelling of the sanitized
/// project directory. The binary derives the name from its own
/// `current_dir()`, which on Windows can expand an 8.3-short temp path
/// differently from the string `tempfile` handed us; at most one spelling can
/// match, and the others are inert copies used by the read-only assertions.
fn write_legacy_transcript(root: &Path, contents: &str) -> Vec<std::path::PathBuf> {
    let mut names = vec![sanitized_project_name(root)];
    if let Ok(expanded) = root.canonicalize() {
        let expanded = expanded
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_owned();
        names.push(sanitized_project_name(Path::new(&expanded)));
    }
    let mut written = Vec::new();
    for name in names.iter().filter(|name| !name.is_empty()) {
        let project = root.join("doge/projects").join(name);
        fs::create_dir_all(&project).unwrap();
        let path = project.join(format!("{LEGACY_SESSION_ID}.jsonl"));
        fs::write(&path, contents).unwrap();
        written.push(path);
    }
    written
}

/// The explicit-import round trip: read the two legacy `.doge` stores, write
/// `.claudex` native documents, read those back field by field, and prove the
/// imported profile is actually usable — the request must reach the legacy
/// endpoint with the imported key.
#[test]
fn legacy_import_round_trips_profiles_and_keys_through_the_native_home() {
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = fixture(reply("responses"));
    let before = write_store(
        dir.path(),
        json!({
            "currentCustomApiProviderId": "legacy-b",
            "customApiProviders": [
                {"id": "legacy-a", "name": " A name ", "provider": "anthropic",
                 "baseURL": "http://127.0.0.1:1", "model": "a-model"},
                {"id": "legacy-b", "name": "B name", "provider": "openai",
                 "openaiCompatMode": "responses"}
            ],
            "theme": "dark"
        }),
        json!({"customApiEndpoint":{"currentProviderId":"legacy-b","providers":[
            {"id": "legacy-a", "apiKey": "fake-legacy-a", "savedModels": [" a1 ", "a1", "a2"]},
            {"id": "legacy-b", "apiKey": "fake-legacy-b", "baseURL": url, "model": "fixture-model"}
        ]}}),
    );

    let output = import_cli(dir.path()).output().unwrap();
    assert!(
        output.status.success(),
        "import failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Imported 2 providers (2 keys) into"),
        "unexpected import summary: {stdout}"
    );

    // Field-by-field mapping of the two stores into the native document.
    let native: Value =
        serde_json::from_slice(&fs::read(dir.path().join("rust/config.json")).unwrap()).unwrap();
    assert_eq!(native["current_provider_id"], "legacy-b");
    assert_eq!(
        native["providers"],
        json!([
            {"id": "legacy-a", "name": "A name", "saved_models": ["a1", "a2"],
             "provider": "anthropic", "api_format": "anthropic",
             "base_url": "http://127.0.0.1:1", "model": "a-model"},
            {"id": "legacy-b", "name": "B name", "saved_models": [],
             "provider": "openai", "api_format": "openai_responses",
             "base_url": url, "model": "fixture-model"}
        ])
    );
    let native_text = fs::read_to_string(dir.path().join("rust/config.json")).unwrap();
    assert!(!native_text.contains("apiKey"), "{native_text}");
    assert!(!native_text.contains("fake-legacy-a"), "{native_text}");
    assert!(!native_text.contains(r#""theme":"dark""#), "{native_text}");

    // The secure half stays keys-only and keeps the legacy sidecar shape.
    let sidecar: Value =
        serde_json::from_slice(&fs::read(dir.path().join("rust/.credentials.json")).unwrap())
            .unwrap();
    assert_eq!(
        sidecar["customApiEndpoint"]["providers"],
        json!([
            {"id": "legacy-a", "apiKey": "fake-legacy-a"},
            {"id": "legacy-b", "apiKey": "fake-legacy-b"}
        ])
    );

    // Legacy files are read-only through the whole operation.
    assert_eq!(
        fs::read(dir.path().join("doge/.claude.json")).unwrap(),
        before.0
    );
    assert_eq!(
        fs::read(dir.path().join("doge/.credentials.json")).unwrap(),
        before.1
    );

    // A second import is a fixpoint, so the round trip is stable.
    let first_config = fs::read(dir.path().join("rust/config.json")).unwrap();
    let first_sidecar = fs::read(dir.path().join("rust/.credentials.json")).unwrap();
    let output = import_cli(dir.path()).output().unwrap();
    assert!(output.status.success(), "second import failed");
    assert_eq!(
        fs::read(dir.path().join("rust/config.json")).unwrap(),
        first_config,
        "a repeated import must not change the native config"
    );
    assert_eq!(
        fs::read(dir.path().join("rust/.credentials.json")).unwrap(),
        first_sidecar,
        "a repeated import must not change the native sidecar"
    );

    // Read the written `.claudex` documents back through the real provider
    // resolution: the imported key must authenticate the request. Before the
    // native sidecar reader existed this run failed with
    // `selected provider has no API key`.
    // Hermeticity self-check: every home variable points inside the tempdir, so
    // the operator's real `~/.claude` is unreachable. A sentinel memory file in
    // the PINNED home must still not reach the request body.
    fs::create_dir_all(dir.path().join("home/.claude")).unwrap();
    fs::write(
        dir.path().join("home/.claude/CLAUDE.md"),
        "W5-HOME-SENTINEL",
    )
    .unwrap();
    let output = cli(dir.path()).arg("hello").output().unwrap();
    let request = server.join().unwrap();
    success(&output);
    assert!(
        !request.contains("W5-HOME-SENTINEL"),
        "the pinned home's memory must not be injected: {request}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("W5-HOME-SENTINEL"),
        "stderr leaked memory content"
    );
    assert!(
        request.starts_with("POST /v1/responses HTTP/1.1"),
        "{request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer fake-legacy-b"),
        "{request}"
    );
    assert!(!request.contains("fake-legacy-a"), "{request}");
    let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["model"], "fixture-model");
    assert_eq!(
        fs::read(dir.path().join("doge/.claude.json")).unwrap(),
        before.0
    );
}

/// A combined minimal legacy home: a `.doge` provider store plus an old-format
/// session JSONL with one damaged line. The provider comes from the explicit
/// import (no provider flags on the resume run), so both halves are exercised in
/// one scenario, and every legacy byte is asserted unchanged.
#[test]
fn legacy_doge_config_and_damaged_session_resume_through_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = fixture(reply("responses"));
    let before = write_store(
        dir.path(),
        json!({
            "currentCustomApiProviderId": "legacy",
            "customApiProviders": [{"id": "legacy", "name": "Legacy", "provider": "openai",
                "openaiCompatMode": "responses"}]
        }),
        json!({"customApiEndpoint":{"currentProviderId":"legacy","providers":[
            {"id": "legacy", "apiKey": "fake-legacy-key", "baseURL": url, "model": "fixture-model"}
        ]}}),
    );
    let cwd = dir.path().to_string_lossy().into_owned();
    // Build the lines as JSON values so Windows path separators are escaped;
    // `format!` would turn `C:\Users` into an invalid `\U` escape.
    let transcript = format!(
        "{}\n{{broken}}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
        json!({
            "type": "user", "uuid": "u1", "parentUuid": null,
            "sessionId": LEGACY_SESSION_ID, "cwd": cwd, "gitBranch": "main",
            "version": "9.9.9", "userType": "external",
            "message": {"role": "user", "content": "keep me"}
        }),
        json!({"type": "custom-title", "sessionId": LEGACY_SESSION_ID, "customTitle": "Legacy title"}),
        json!({"type": "tag", "sessionId": LEGACY_SESSION_ID, "tag": "legacy-tag"}),
        json!({"type": "agent-name", "sessionId": LEGACY_SESSION_ID, "agentName": "fixture-agent"}),
        json!({"type": "agent-color", "sessionId": LEGACY_SESSION_ID, "agentColor": "blue"}),
        json!({"type": "agent-setting", "sessionId": LEGACY_SESSION_ID, "agentSetting": "fixture-setting"}),
        json!({"type": "mode", "sessionId": LEGACY_SESSION_ID, "mode": "coordinator"}),
        json!({
            "type": "assistant", "uuid": "a1", "parentUuid": "u1",
            "sessionId": LEGACY_SESSION_ID, "gitBranch": "feature/win",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "answer"}]}
        })
    );
    let transcripts = write_legacy_transcript(dir.path(), &transcript);
    assert!(!transcripts.is_empty());

    let output = import_cli(dir.path()).output().unwrap();
    assert!(
        output.status.success(),
        "import failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = Command::new(env!("CARGO_BIN_EXE_claudex"))
        .env_clear()
        .current_dir(dir.path())
        // Windows needs `SystemRoot`/`WINDIR`/`TEMP` even for a CLI that only
        // talks to loopback: without them startup blocks before the request.
        // This mirrors `cli()`'s allowlist so the resume branch gets the same
        // minimal OS environment.
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env(
            "SystemRoot",
            std::env::var_os("SystemRoot").unwrap_or_default(),
        )
        .env("WINDIR", std::env::var_os("WINDIR").unwrap_or_default())
        .env("TEMP", std::env::var_os("TEMP").unwrap_or_default())
        .env("TMP", std::env::var_os("TMP").unwrap_or_default())
        .env("CLAUDEX_CONFIG_DIR", dir.path().join("rust"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("doge"))
        .env("HOME", dir.path().join("home"))
        .env("USERPROFILE", dir.path().join("home"))
        .env("LOCALAPPDATA", dir.path().join("home"))
        .env("APPDATA", dir.path().join("home"))
        .env("API_TIMEOUT_MS", "1000")
        .args(["-p", "--resume", LEGACY_SESSION_ID, "hello"])
        .output()
        .unwrap();
    let request = server.join().unwrap();
    assert!(
        output.status.success(),
        "resume failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "doge-ok");

    // The quarantined line goes through the existing warning path.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let warnings: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("claudex: migration warning:"))
        .collect();
    assert_eq!(warnings.len(), 1, "stderr={stderr:?}");
    assert!(
        warnings[0].contains("legacy JSONL line 2 was quarantined"),
        "{warnings:?}"
    );
    assert!(warnings[0].contains("invalid JSON"), "{warnings:?}");

    // The imported conversation reached the provider through the imported
    // profile, and its metadata mappings survived the native save.
    assert!(
        request.starts_with("POST /v1/responses HTTP/1.1"),
        "{request}"
    );
    let saved: Value = serde_json::from_slice(
        &fs::read(
            dir.path()
                .join("rust/data/sessions")
                .join(format!("{LEGACY_SESSION_ID}.json")),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(saved["name"], "Legacy title");
    assert_eq!(saved["metadata"]["cwd"], cwd);
    assert_eq!(saved["metadata"]["git_branch"], "feature/win");
    assert_eq!(saved["metadata"]["tag"], "legacy-tag");
    assert_eq!(saved["metadata"]["agent_name"], "fixture-agent");
    assert_eq!(saved["metadata"]["agent_color"], "blue");
    assert_eq!(saved["metadata"]["agent_setting"], "fixture-setting");
    assert_eq!(saved["metadata"]["mode"], "coordinator");
    assert!(
        saved["metadata"]["migration_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap_or("").contains("line 2")),
        "{saved}"
    );
    assert_eq!(saved["transcript"][0]["version"], "9.9.9");
    assert_eq!(saved["transcript"][0]["user_type"], "external");
    let texts: Vec<&str> = saved["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_str())
        .collect();
    // The imported history is persisted, then the resumed run appends its own
    // user turn and reply before saving.
    assert_eq!(texts, ["keep me", "answer", "hello", "doge-ok"]);

    // Neither legacy half was modified, and the transcript that was imported
    // came from the `.doge` project store.
    assert_eq!(
        fs::read(dir.path().join("doge/.claude.json")).unwrap(),
        before.0
    );
    assert_eq!(
        fs::read(dir.path().join("doge/.credentials.json")).unwrap(),
        before.1
    );
    for path in transcripts {
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            transcript,
            "legacy transcript must stay byte-identical: {}",
            path.display()
        );
    }
}
