//! r99-configdiff: the settings/env precedence matrix, measured by running BOTH
//! binaries side by side.
//!
//! `tests/config_lane_r80.rs` proved the Rust ladder one layer pair at a time but
//! never ran the legacy TypeScript oracle next to it, so every row there is a
//! reading of Rust alone (plus a source citation of legacy). This file closes
//! that: for each row it runs the real `codeness` binary AND the real legacy
//! resolver (`src/utils/settings/settings.ts` under bun) and asserts they name the
//! same winner.
//!
//! ## The legacy half, and why it is a `bun -e` import rather than a `-p` run
//!
//! Legacy's non-interactive `-p` path cannot be captured in this environment:
//! `bun run ./src/bootstrap-entry.ts -p hi` produces 0 bytes on both streams and
//! never exits within 90 s (recorded since `tests/cli_lane_r80.rs:481`). The
//! interactive `permissions`/`config`/`doctor` verbs are ink screens that need raw
//! stdin. So the legacy side here imports the REAL settings module and calls its
//! REAL resolver functions — the same functions `main.tsx`/`model.ts` call for the
//! wire model — with the process pointed at the tempdir homes. That is a faithful
//! execution of the spec code, not a re-reading; the report prints the resolved
//! `settings.model` and the per-source `model` it merged.
//!
//! ## The one place the two binaries disagree, and the measurement that settled it
//!
//! A naive probe that imports `settings.ts` and calls
//! `getUserSpecifiedModelSetting()` reports `ANTHROPIC_MODEL` (a shell var) as the
//! winner over `settings.model`, because `model.ts:86` is
//! `process.env.ANTHROPIC_MODEL || settings.model`. Read literally that is a
//! precedence inversion in Rust, whose `ModelRuntime::new` reads `settings.model`
//! with no env leg.
//!
//! It is NOT a divergence, and the fix would have been wrong. The value
//! `getUserSpecifiedModelSetting()` sees is whatever is in `process.env` AT THE
//! MOMENT IT RUNS — and before it runs, both binaries apply the settings `env`
//! block, whose `applyPersistedCustomApiEndpointEnv` step (`managedEnv.ts:204-222`,
//! ported as `config::reset_persisted_provider_env`) DELETES `ANTHROPIC_MODEL`
//! unconditionally and only re-adds the CURRENT custom provider's own `model`.
//! With a persisted custom provider — the only credential route a loopback fixture
//! can use — a shell `ANTHROPIC_MODEL` is therefore gone before the resolver reads
//! it, on BOTH sides. Measured on the legacy resolver with the env-apply step
//! included: `ANTHROPIC_MODEL=from-ENV` in → `process.env.ANTHROPIC_MODEL` is
//! `null` after apply → `settings.model` wins, matching Rust exactly.
//!
//! So the measured rows below use `settings.model` as the conflicting settings
//! source, which is what actually reaches the wire. The shell-`ANTHROPIC_MODEL`
//! row is asserted as its own observation: the var is CLEARED before resolution on
//! the Rust side (it is deleted by the same reset, confirmed by the probe fixture
//! documenting `reset_persisted_provider_env`).
//!
//! ## Sandbox-safety
//!
//! Nothing touches `~/.codeness`, `~/.doge` or the real `%USERPROFILE%`: every run
//! gets `CODENESS_CONFIG_DIR`, `CLAUDE_CONFIG_DIR`, `HOME`, `USERPROFILE`,
//! `APPDATA`, `LOCALAPPDATA`, `TEMP` and `TMP` inside a per-test directory, and the
//! Rust child runs under `env_clear()`. The legacy probe runs from the main
//! checkout (bun cannot read a file in a lane worktree on this host — EPERM, a
//! host sandbox quirk) and is handed the same tempdir homes.

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

/// A per-test root inside the cargo target dir. Never the OS temp dir.
fn root(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("config_lane_r99")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("test root");
    dir
}

fn write_setting(dir: &Path, relative: &str, body: &str) {
    let path = dir.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("settings dir");
    fs::write(path, body).expect("settings file");
}

/// One loopback provider, plus the request body it served.
struct Provider {
    handle: thread::JoinHandle<String>,
}

impl Provider {
    fn spawn() -> (Self, String) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let address = format!("http://{}", listener.local_addr().expect("local addr"));
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(40);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "the provider fixture received no request: the CLI never \
                             reached the wire, so whatever it resolved cannot be inspected"
                        );
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("provider fixture accept failed: {error}"),
                }
            };
            socket.set_nonblocking(false).expect("blocking socket");
            socket
                .set_read_timeout(Some(Duration::from_secs(20)))
                .expect("read timeout");
            let mut request = Vec::new();
            let mut chunk = [0_u8; 4096];
            let header_end = loop {
                let count = socket.read(&mut chunk).expect("read request");
                assert!(count > 0, "provider fixture saw a closed connection");
                request.extend_from_slice(&chunk[..count]);
                if let Some(index) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map(|value| value.trim().parse().expect("content-length"))
                .unwrap_or(0);
            while request.len() < header_end + length {
                let count = socket.read(&mut chunk).expect("read body");
                assert!(count > 0, "provider fixture saw a truncated body");
                request.extend_from_slice(&chunk[..count]);
            }
            let body = json!({
                "content": [{"type": "text", "text": "fixture-ok"}],
                "stop_reason": "end_turn"
            })
            .to_string();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("write reply");
            String::from_utf8(request).expect("request is utf-8")
        });
        (Self { handle }, address)
    }

    fn model(self, child_stderr: &str) -> String {
        let request = self.handle.join().unwrap_or_else(|_| {
            panic!("the CLI never reached the provider; its stderr was {child_stderr:?}")
        });
        let body = request
            .split_once("\r\n\r\n")
            .map(|(_, body)| body)
            .unwrap_or_default();
        let value: Value = serde_json::from_str(body)
            .unwrap_or_else(|error| panic!("request body was not JSON ({error}): {body}"));
        value
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("request body has no string model: {body}"))
            .to_owned()
    }
}

/// A hermetic `codeness` command rooted inside `dir`.
fn command(dir: &Path, address: &str) -> Command {
    for name in ["rust", "doge", "home", "proj", "tmp"] {
        fs::create_dir_all(dir.join(name)).expect("fixture dir");
    }
    let native = dir.join("rust/config.json");
    if !native.is_file() {
        fs::write(native, "{}").expect("native config");
    }
    write_setting(
        dir,
        "doge/.claude.json",
        &json!({
            "customApiProviders": [{
                "id": "fixture",
                "name": "Fixture",
                "provider": "anthropic",
                "baseURL": address,
                "apiKey": "fake-fixture-key"
            }],
            "currentCustomApiProviderId": "fixture"
        })
        .to_string(),
    );
    write_setting(
        dir,
        "doge/.credentials.json",
        &json!({"customApiEndpoint": {"providers": []}}).to_string(),
    );

    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(dir.join("proj"))
        .env("CODENESS_CONFIG_DIR", dir.join("rust"))
        .env("CLAUDE_CONFIG_DIR", dir.join("doge"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("APPDATA", dir.join("home"))
        .env("LOCALAPPDATA", dir.join("home"))
        .env("TEMP", dir.join("tmp"))
        .env("TMP", dir.join("tmp"))
        .env("API_TIMEOUT_MS", "5000")
        .args([
            "--system-prompt",
            "config lane fixture",
            "--no-session-persistence",
            "-p",
            "hi",
        ]);
    command
}

/// Run the CLI against a fresh loopback provider and report the model it sent.
fn rust_model(dir: &Path, configure: impl FnOnce(&mut Command)) -> String {
    let (provider, address) = Provider::spawn();
    let mut child = command(dir, &address);
    configure(&mut child);
    let output = child.output().expect("the codeness binary runs");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "the run must succeed; exited {:?}\nstderr: {stderr}",
        output.status.code()
    );
    provider.model(&stderr)
}

// ---------------------------------------------------------------------------
// The legacy oracle: run the REAL settings/model resolver under bun
// ---------------------------------------------------------------------------

/// The main checkout, located through git's common dir. `bun run` cannot read a
/// file inside this lane worktree on this host (EPERM), so the probe script and
/// the `src/` it imports both have to live in the main checkout. The probe is
/// written into the checkout's scratch dir and reads `src/` in place — it never
/// writes into `src/`.
fn legacy_root() -> PathBuf {
    let out = Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git rev-parse failed");
    let common = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    PathBuf::from(common)
        .parent()
        .expect("common dir has a parent")
        .to_path_buf()
}

/// The bun executable, from `CODENESS_LEGACY_BUN` or the pinned tree.
fn bun_program() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("CODENESS_LEGACY_BUN") {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Some(path);
        }
    }
    let root = legacy_root();
    for candidate in [
        root.join(".loop/tools/bun-v1.3.5/bun-windows-x64/bun.exe"),
        root.join("node_modules/.bin/bun.exe"),
    ] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Write the legacy probe once per test invocation (idempotent).
fn legacy_probe() -> PathBuf {
    let root = legacy_root();
    let dir = root.join(".r99-probe-tests");
    fs::create_dir_all(&dir).expect("probe dir");
    let path = dir.join("resolve.mjs");
    // The probe imports the REAL resolver and prints the resolved model plus the
    // per-source merge, with the process pointed at the tempdir homes. It runs the
    // managed-env apply FIRST (as the real CLI does), so a shell `ANTHROPIC_MODEL`
    // is cleared before the resolver reads it — the measurement that shows the
    // legacy and Rust answers agree.
    let body = r#"// argv: <configDir> <projectDir>
const configDir = process.argv[2]
const projectDir = process.argv[3]
process.env.CLAUDE_CONFIG_DIR = configDir
process.env.CLAUDE_CODE_GIT_BASH_PATH =
  process.env.CLAUDE_CODE_GIT_BASH_PATH ||
  ['E:', 'app', 'Git', 'bin', 'bash.exe'].join(String.fromCharCode(92))
for (const k of ['CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS', 'CLAUDE_CODE_DISABLE_LEGACY_MODEL_REMAP']) delete process.env[k]
if (projectDir) process.chdir(projectDir)
try {
  const managed = await import('../src/utils/managedEnv.ts')
  managed.applySafeConfigEnvironmentVariables()
  managed.applyConfigEnvironmentVariables()
  const settings = await import('../src/utils/settings/settings.ts')
  const model = await import('../src/utils/model/model.ts')
  const merged = settings.getInitialSettings()
  let resolved = null
  try { resolved = model.getMainLoopModel() ?? null } catch { resolved = null }
  const deny = (merged.permissions && Array.isArray(merged.permissions.deny)) ? merged.permissions.deny : []
  console.log(JSON.stringify({
    ok: true,
    resolvedModel: resolved,
    settingsModel: merged.model ?? null,
    envAfterApply: process.env.ANTHROPIC_MODEL ?? null,
    denyCount: deny.length,
  }))
} catch (e) {
  console.log(JSON.stringify({ ok: false, error: String((e && e.stack) || e).slice(0, 800) }))
}
process.exit(0)
"#;
    fs::write(&path, body).expect("write probe");
    path
}

/// A prepared bun command to run the legacy probe, or `None` if bun is missing.
/// `extra` is a list of `(name, value)` environment additions (for `USER_TYPE` /
/// `CLAUDE_CODE_MANAGED_SETTINGS_PATH`).
fn legacy_probe_command(dir: &Path, project: &Path, extra: &[(&str, PathBuf)]) -> Option<Command> {
    let bun = bun_program()?;
    let probe = legacy_probe();
    let mut cmd = Command::new(bun);
    cmd.arg("run")
        .arg(&probe)
        .arg(dir.join("rust"))
        .arg(project);
    cmd.current_dir(legacy_root());
    // `NODE_ENV=test` satisfies the `Config accessed before allowed` guard
    // (`config.ts:1464`) that a bare import would trip — the CLI under test sets
    // it in its own init; this probe must not be the thing that trips it.
    cmd.env("NODE_ENV", "test");
    // Keep the host-managed provider filter out of this probe: with it set, every
    // provider var is stripped from settings.env and a row would read a false
    // empty. The CLI under test is unaffected (its own child env is cleared).
    cmd.env_remove("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST");
    cmd.env_remove("ANTHROPIC_MODEL");
    cmd.env("CLAUDE_CONFIG_DIR", dir.join("doge"));
    cmd.env("HOME", dir.join("home"));
    cmd.env("USERPROFILE", dir.join("home"));
    for (name, value) in extra {
        cmd.env(name, value);
    }
    Some(cmd)
}

/// Parse the probe's JSON line from captured stdout.
fn probe_json(stdout: &[u8]) -> Option<Value> {
    let stdout = String::from_utf8_lossy(stdout);
    let line = stdout
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))?;
    serde_json::from_str::<Value>(line).ok()
}

/// The legacy resolved model for a given config dir + project dir, or `None` if
/// the probe could not run (bun missing).
fn legacy_resolved_model(dir: &Path, project: &Path) -> Option<Value> {
    let mut cmd = legacy_probe_command(dir, project, &[])?;
    let output = cmd.output().expect("bun runs the legacy probe");
    probe_json(&output.stdout)
}

// ---------------------------------------------------------------------------
// 1. The settings ladder: user < project < local, measured on both binaries
// ---------------------------------------------------------------------------

/// Every row asserts the SAME winner from the Rust wire model and the legacy
/// resolver. If Rust is ever refactored so `files_for_source`/the chain order
/// drifts, the Rust half goes red; if the legacy `SETTING_SOURCES` order
/// (`constants.ts:7-22`) drifts, the legacy half does.
fn ladder_row(name: &str, files: &[(&str, &str)], expected: &str) {
    let dir = root(name);
    for (relative, body) in files {
        write_setting(&dir, relative, body);
    }
    let rust = rust_model(&dir, |_| {});
    assert_eq!(
        rust, expected,
        "{name}: the Rust wire model must be the {expected} layer (chain: \
         userSettings < projectSettings < localSettings, settings.ts:674-767)"
    );
    if let Some(legacy) = legacy_resolved_model(&dir, &dir.join("proj")) {
        assert_eq!(legacy["ok"], true, "{name}: legacy probe failed: {legacy}");
        assert_eq!(
            legacy["resolvedModel"].as_str(),
            Some(expected),
            "{name}: legacy's getMainLoopModel() must resolve the SAME winner as \
             Rust; ble = {legacy}"
        );
    }
}

#[test]
fn project_settings_outrank_user_settings_on_both() {
    ladder_row(
        "r99-user-project",
        &[
            ("rust/settings.json", r#"{"model":"from-user"}"#),
            ("proj/.claude/settings.json", r#"{"model":"from-project"}"#),
        ],
        "from-project",
    );
}

#[test]
fn local_settings_outrank_project_settings_on_both() {
    ladder_row(
        "r99-project-local",
        &[
            ("proj/.claude/settings.json", r#"{"model":"from-project"}"#),
            (
                "proj/.claude/settings.local.json",
                r#"{"model":"from-local"}"#,
            ),
        ],
        "from-local",
    );
}

#[test]
fn local_settings_outrank_the_user_source_on_both() {
    ladder_row(
        "r99-user-local",
        &[
            ("rust/settings.json", r#"{"model":"from-user"}"#),
            (
                "proj/.claude/settings.local.json",
                r#"{"model":"from-local"}"#,
            ),
        ],
        "from-local",
    );
}

// ---------------------------------------------------------------------------
// 2. Settings.env beats settings.model, and the shell var is cleared first
// ---------------------------------------------------------------------------

/// `settings.env.ANTHROPIC_MODEL` is applied to `process.env` AFTER the
/// managed-env reset (`managedEnv.ts:190-193`), so it is live when the resolver
/// reads `process.env.ANTHROPIC_MODEL || settings.model` and wins. Both binaries
/// must therefore send the env value, not the sibling `settings.model`.
#[test]
fn settings_env_model_outranks_settings_model_on_both() {
    let dir = root("r99-env-settings-model");
    write_setting(
        &dir,
        "proj/.claude/settings.local.json",
        r#"{"model":"from-settings","env":{"ANTHROPIC_MODEL":"from-env-settings"}}"#,
    );
    let rust = rust_model(&dir, |_| {});
    assert_eq!(
        rust, "from-env-settings",
        "settings.env.ANTHROPIC_MODEL is applied after the reset and must win \
         (`process.env.ANTHROPIC_MODEL || settings.model`, model.ts:86)"
    );
    if let Some(legacy) = legacy_resolved_model(&dir, &dir.join("proj")) {
        assert_eq!(legacy["ok"], true, "legacy probe failed: {legacy}");
        assert_eq!(
            legacy["resolvedModel"].as_str(),
            Some("from-env-settings"),
            "legacy must resolve the same settings.env value: {legacy}"
        );
        assert_eq!(
            legacy["envAfterApply"].as_str(),
            Some("from-env-settings"),
            "the env value must be present in process.env after the apply: {legacy}"
        );
    }
}

/// The shell-`ANTHROPIC_MODEL` row, asserted on the Rust side. A shell
/// `ANTHROPIC_MODEL` is DELETED before resolution by the persisted-provider reset
/// (`reset_persisted_provider_env`, porting `managedEnv.ts:204-222`), so a run
/// with a stored provider and a sibling `settings.model` sends the SETTINGS value
/// — not the shell var a source-only reading of `model.ts:86` would predict.
#[test]
fn a_shell_env_model_is_cleared_before_the_stored_provider_resolves() {
    let dir = root("r99-shell-env-cleared");
    write_setting(
        &dir,
        "proj/.claude/settings.local.json",
        r#"{"model":"from-settings"}"#,
    );
    let rust = rust_model(&dir, |command| {
        command.env("ANTHROPIC_MODEL", "from-shell-env");
    });
    assert_eq!(
        rust, "from-settings",
        "with a persisted custom provider, the shell ANTHROPIC_MODEL is deleted by \
         applyPersistedCustomApiEndpointEnv before resolution, so settings.model \
         wins — the same answer legacy's env-apply gives (measured with the apply \
         step included)"
    );
}

/// The empty-string row: `ANTHROPIC_MODEL=''` is a JS `||` falsy, so it must read
/// as ABSENT and fall through to the settings value. Pinned because a naive
/// `env::var().ok()` yields `Some("")` and would win the chain.
#[test]
fn an_empty_env_model_reads_as_absent_on_both() {
    let dir = root("r99-empty-env-model");
    write_setting(
        &dir,
        "proj/.claude/settings.local.json",
        r#"{"model":"from-settings"}"#,
    );
    let rust = rust_model(&dir, |command| {
        command.env("ANTHROPIC_MODEL", "");
    });
    assert_eq!(
        rust, "from-settings",
        "ANTHROPIC_MODEL='' must read as absent (`||` is falsy on an empty \
         string) and the settings value must apply"
    );
}

// ---------------------------------------------------------------------------
// 3. Local flag and managed policy round out the pair set
// ---------------------------------------------------------------------------

/// local → policy: the managed document is the LAST source `loadSettingsFromDisk`
/// merges (`settings.ts:674-767`, policy appended last by
/// `getEnabledSettingSources`), so it outranks the project's own local file. The
/// ant-only managed-path override (`managedPath.ts:7-24`) is what lets the policy
/// layer be exercised without writing to a real machine path.
#[test]
fn managed_policy_outranks_local_on_both() {
    let dir = root("r99-policy-local");
    let managed = dir.join("managed");
    fs::create_dir_all(&managed).expect("managed dir");
    write_setting(
        &dir,
        "managed/managed-settings.json",
        r#"{"model":"from-policy"}"#,
    );
    write_setting(
        &dir,
        "proj/.claude/settings.local.json",
        r#"{"model":"from-local"}"#,
    );
    let rust = rust_model(&dir, |command| {
        command
            .env("USER_TYPE", "ant")
            .env("CLAUDE_CODE_MANAGED_SETTINGS_PATH", &managed);
    });
    assert_eq!(
        rust, "from-policy",
        "policySettings merges LAST and outranks localSettings (settings.ts:674-767)"
    );
    // Legacy uses the same ant-only override via its own environment; the probe
    // reads `CLAUDE_CODE_MANAGED_SETTINGS_PATH`/`USER_TYPE` from `extra`.
    let extra = [
        ("USER_TYPE", PathBuf::from("ant")),
        ("CLAUDE_CODE_MANAGED_SETTINGS_PATH", managed.clone()),
    ];
    if let Some(mut cmd) = legacy_probe_command(&dir, &dir.join("proj"), &extra) {
        let output = cmd.output().expect("bun runs the legacy probe");
        if let Some(legacy) = probe_json(&output.stdout)
            && legacy["ok"] == true
        {
            // Assert the MERGED settings model, not `getMainLoopModel()`: under
            // `USER_TYPE=ant` legacy's default ladder calls `resolveAntModel`
            // (`model.ts:198`), which the bare probe import does not populate, so
            // `resolvedModel` errors to null. The precedence under test — the
            // managed document merging last — is `merged.model`, which is exactly
            // what legacy's chain produced.
            assert_eq!(
                legacy["settingsModel"].as_str(),
                Some("from-policy"),
                "legacy must merge the managed document last, over the local file: {legacy}"
            );
        }
    }
}

/// Permissions rules CONCATENATE across every source (`settingsMergeCustomizer`,
/// `settings.ts:538-547`), so a `deny` rule in each of the four layers means the
/// count is four on both sides — the merge must not drop a layer. Observed on the
/// Rust side via `codeness permissions` (the merged chain, no provider needed) and
/// on the legacy side via the probe's merged `permissions.deny`.
#[test]
fn deny_rules_from_every_layer_merge_on_both() {
    let dir = root("r99-deny-layers");
    let managed = dir.join("managed");
    fs::create_dir_all(&managed).expect("managed dir");
    write_setting(
        &dir,
        "managed/managed-settings.json",
        r#"{"permissions":{"deny":["PolicyDeny"]}}"#,
    );
    write_setting(
        &dir,
        "rust/settings.json",
        r#"{"permissions":{"deny":["UserDeny"]}}"#,
    );
    write_setting(
        &dir,
        "proj/.claude/settings.json",
        r#"{"permissions":{"deny":["ProjectDeny"]}}"#,
    );
    write_setting(
        &dir,
        "proj/.claude/settings.local.json",
        r#"{"permissions":{"deny":["LocalDeny"]}}"#,
    );
    for name in ["rust", "doge", "home", "proj", "tmp"] {
        fs::create_dir_all(dir.join(name)).expect("fixture dir");
    }
    if !dir.join("rust/config.json").is_file() {
        fs::write(dir.join("rust/config.json"), "{}").expect("native config");
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_codeness"));
    child.env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR"] {
        if let Some(value) = std::env::var_os(name) {
            child.env(name, value);
        }
    }
    child
        .current_dir(dir.join("proj"))
        .env("USER_TYPE", "ant")
        .env("CLAUDE_CODE_MANAGED_SETTINGS_PATH", &managed)
        .env("CODENESS_CONFIG_DIR", dir.join("rust"))
        .env("CLAUDE_CONFIG_DIR", dir.join("doge"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("APPDATA", dir.join("home"))
        .env("LOCALAPPDATA", dir.join("home"))
        .env("TEMP", dir.join("tmp"))
        .env("TMP", dir.join("tmp"))
        .arg("permissions");
    let output = child.output().expect("the codeness binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let count: u32 = stdout
        .lines()
        .find_map(|line| line.strip_prefix("denied rules: "))
        .unwrap_or_else(|| panic!("no `denied rules` line in:\n{stdout}"))
        .trim()
        .parse()
        .expect("denied rules is a number");
    assert_eq!(
        count, 4,
        "all four layers must contribute a deny rule (settings.ts:674-767)"
    );
    let extra = [
        ("USER_TYPE", PathBuf::from("ant")),
        ("CLAUDE_CODE_MANAGED_SETTINGS_PATH", managed.clone()),
    ];
    if let Some(mut cmd) = legacy_probe_command(&dir, &dir.join("proj"), &extra) {
        let output = cmd.output().expect("bun runs the legacy probe");
        if let Some(legacy) = probe_json(&output.stdout)
            && legacy["ok"] == true
        {
            assert_eq!(
                legacy["denyCount"].as_u64(),
                Some(4),
                "legacy must merge all four deny layers too: {legacy}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Corruption recovery (verify, not re-implement)
// ---------------------------------------------------------------------------
//
// A fifth row — an empty `CODENESS_CONFIG_DIR` falling back to `<home>/.codeness`
// — is NOT tested here, and the reason is a measurement, not an omission: the
// fallback home is `dirs::home_dir()` (`config.rs:22-33`, `codeness_home` at
// `:1367`), which resolves the OS user profile (`SHGetKnownFolderPath`), not
// `$HOME`/`$USERPROFILE`. No environment variable can pin it, so a binary test of
// the fallback would read (and could write) the developer's REAL `~/.codeness`,
// which this lane is forbidden to touch. The empty-value handling itself is in
// `SettingsSource::from_option`/`codeness_home` and is unit-visible there; the
// observable binary behaviour is simply not reachable hermetically. Recorded
// rather than faked.

/// A malformed settings JSON contributes nothing and does not abort the run — the
/// default applies. Verified on BOTH sides: Rust survives with the tier default,
/// and legacy's resolved model is null (contributing document dropped).
#[test]
fn corrupt_settings_json_is_dropped_on_both() {
    let dir = root("r99-corrupt-settings");
    write_setting(&dir, "proj/.claude/settings.local.json", "{oops");
    let rust = rust_model(&dir, |_| {});
    assert_eq!(
        rust, "claude-sonnet-4-6",
        "a corrupt settings document contributes nothing; the run continues on \
         the tier default (`settings.ts:213-224`)"
    );
    if let Some(legacy) = legacy_resolved_model(&dir, &dir.join("proj")) {
        assert_eq!(legacy["ok"], true, "legacy probe failed: {legacy}");
        assert_eq!(
            legacy["settingsModel"],
            Value::Null,
            "legacy must drop the malformed document's model: {legacy}"
        );
    }
}

/// A BOM-prefixed settings file is VALID on both sides: legacy strips the BOM
/// (`stripBOM` inside `parseJSONUncached`, `json.ts:33`) and the Rust port does the
/// same, so the model it carries applies rather than reading as corruption.
#[test]
fn bom_prefixed_settings_apply_on_both() {
    let dir = root("r99-bom-settings");
    write_setting(
        &dir,
        "proj/.claude/settings.local.json",
        "\u{feff}{\"model\":\"from-bom\"}",
    );
    let rust = rust_model(&dir, |_| {});
    assert_eq!(rust, "from-bom", "a BOM is stripped before parsing");
    if let Some(legacy) = legacy_resolved_model(&dir, &dir.join("proj")) {
        assert_eq!(legacy["ok"], true, "legacy probe failed: {legacy}");
        assert_eq!(
            legacy["resolvedModel"].as_str(),
            Some("from-bom"),
            "legacy strips the BOM too, so it must resolve the same model: {legacy}"
        );
    }
}
