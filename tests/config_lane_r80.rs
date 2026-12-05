//! Config resolution precedence and damaged-config recovery, against the legacy
//! TypeScript oracle in `src/utils/`.
//!
//! ## The two defects this file was opened for — both measured on the binary
//!
//! ### 1. A missing model was a hard error; legacy has no such error
//!
//! `codeness -p "hi"` with no model anywhere exited 1 with
//! `set --model, CODENESS_MODEL, or model in the CodeNess settings file`.
//!
//! Legacy's `getMainLoopModel()` (`src/utils/model/model.ts:109-115`) is:
//!
//! ```js
//! const model = getUserSpecifiedModelSetting()
//! if (model !== undefined && model !== null) return parseUserSpecifiedModel(model)
//! return getDefaultMainLoopModel()
//! ```
//!
//! and `getDefaultMainLoopModelSetting()` (`:195-217`) ends in a default for
//! EVERY account shape — ant → `opus + '[1m]'`, Max and Team Premium → `opus`
//! (+`[1m]` when `isOpus1mMergeEnabled()`), everything else → Sonnet.
//! `grep -rn "set --model" src/` is 0 hits: the message was Rust-only, and it
//! fired before the layer that already knew the answer for the picker.
//!
//! **There is no "built-in default constant" in legacy and none was invented
//! here.** What changed is the *fall-through*: the resolver now runs the same
//! tier ladder instead of erroring.
//!
//! ### 2. A project-scoped `settings.model` was ignored
//!
//! Legacy reads `settings.model` from `getSettings_DEPRECATED()` — the MERGED
//! chain (`model.ts:85-86`), so `.claude/settings.json` carrying `model` is an
//! ordinary member and outranks the user files it merges over. This port read
//! the user source only. Measured before the fix: a project document with
//! `"model": "from-project"` still sent `claude-sonnet-4-6`.
//!
//! ### 3. A corrupt settings file aborted the run (found while writing these)
//!
//! `ModelRuntime::new` read the user settings file with a plain
//! `serde_json::from_str` and propagated the error, so
//! `~/.codeness/settings.json` containing `{oops` exited 1 with
//! `invalid settings JSON <path>: key must be a string` before any request.
//! Legacy's `parseSettingsFileUncached` (`settings.ts:201-231`) returns
//! `settings: null` plus a validation issue and carries on: the document
//! contributes nothing and a user-facing surface reports it.
//!
//! ## The precedence ladder itself
//!
//! `loadSettingsFromDisk` (`settings.ts:645-796`) merges lowest-to-highest
//! `userSettings → projectSettings → localSettings → flagSettings →
//! policySettings`, with `getEnabledSettingSources` (`constants.ts:159-167`)
//! appending policy then flag to whatever the allowed list already holds. The
//! precedence tests assert the observable winner one layer pair at a time.
//!
//! ## How the value is observed
//!
//! Every test runs the real binary with `-p` against a loopback HTTP listener and
//! reads `model` out of the request body it actually sent — the value the
//! provider would receive, not an intermediate the resolver exposes.
//!
//! ## Sandbox-safety
//!
//! Nothing here touches `~/.codeness`, `~/.doge` or the real `%USERPROFILE%`.
//! Every run gets `CODENESS_CONFIG_DIR`, `CLAUDE_CONFIG_DIR`, `HOME`,
//! `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `TEMP` and `TMP` inside a per-test
//! directory, and `env_clear()` drops the rest, so an inherited `ANTHROPIC_MODEL`
//! or `USER_TYPE` cannot decide a result. Roots live under
//! `CARGO_TARGET_TMPDIR`, not the OS temp dir: this host's sandbox denies
//! `std::env::temp_dir()`, and a `PermissionDenied` read as "config recovery
//! failed" is exactly the confusion this lane was warned about.
//!
//! `model` is asserted AFTER `strip_model_context_suffix`, which is what goes on
//! the wire (`model.ts:744-746`): the `[1m]` marker is not part of the id the
//! provider sees. The suffix rule is asserted where it lives, in
//! `rust/model_runtime.rs`.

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
        .join("config_lane_r80")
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

/// One loopback provider, plus the request it served.
struct Provider {
    handle: thread::JoinHandle<String>,
}

impl Provider {
    /// Binds, and returns the address to point the CLI at.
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

    /// The `model` the CLI put in the request body. `child_stderr` is folded
    /// into the failure message so a run that never reached the wire explains
    /// itself instead of only reporting its absence.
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

/// Everything one run needs, set up inside `dir` for a given provider.
///
/// The credential and endpoint come from the stored Doge row, which is what
/// `tests/doge_config_fixture.rs` uses and the only route that works on this
/// host: an environment-only credential (`ANTHROPIC_BASE_URL` +
/// `ANTHROPIC_API_KEY`) is routed through the machine's system proxy, so the
/// loopback fixture never sees it — measured, and unrelated to config
/// resolution. The store route reaches loopback directly, so it is what these
/// precedence assertions ride on.
///
/// The stored row deliberately carries NO `model`: every test here is about where
/// the model comes from.
fn command(dir: &Path, address: &str) -> Command {
    for name in ["rust", "doge", "home", "proj", "tmp"] {
        fs::create_dir_all(dir.join(name)).expect("fixture dir");
    }
    // A starting `{}` only when the test has not written its own damaged
    // document — the damaged-config fixtures must survive this setup.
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
    // OS execution support only; `env_clear` is what keeps an inherited
    // `ANTHROPIC_MODEL`/`USER_TYPE` out, which would decide these assertions.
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

/// A completed run: the child's output and the model that reached the wire.
struct Run {
    stdout: String,
    stderr: String,
    success: bool,
    exit: Option<i32>,
    model: String,
}

/// Run the CLI against a fresh loopback provider and report what it sent.
fn run(dir: &Path, configure: impl FnOnce(&mut Command)) -> Run {
    let (provider, address) = Provider::spawn();
    let mut child = command(dir, &address);
    configure(&mut child);
    let output = child.output().expect("the codeness binary runs");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Run {
        model: provider.model(&stderr),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr,
        success: output.status.success(),
        exit: output.status.code(),
    }
}

/// [`run`] for the ordinary case, asserting the run succeeded.
fn resolved_model(dir: &Path, configure: impl FnOnce(&mut Command)) -> String {
    let result = run(dir, configure);
    assert!(
        result.success,
        "the run must succeed; exited {:?}\nstderr: {}\nstdout: {}",
        result.exit, result.stderr, result.stdout
    );
    result.model
}

// ---------------------------------------------------------------------------
// 1. The default model — legacy's tier ladder, never an error
// ---------------------------------------------------------------------------

fn default_model_for_tier(
    name: &str,
    user_type: Option<&str>,
    account: Option<&str>,
    expected: &str,
) {
    let dir = root(name);
    if let Some(record) = account {
        write_setting(&dir, "rust/oauth.json", record);
    }
    let result = run(&dir, |command| {
        if let Some(value) = user_type {
            command.env("USER_TYPE", value);
        }
    });
    assert!(
        result.success,
        "{name}: no model configured must not be an error — legacy falls through \
         to getDefaultMainLoopModel() (model.ts:109-115). exited {:?}, stderr {}",
        result.exit, result.stderr
    );
    assert_eq!(
        result.model, expected,
        "{name}: getDefaultMainLoopModelSetting() (model.ts:195-217) picks a \
         different default for this account shape"
    );
}

#[test]
fn no_model_anywhere_resolves_the_tier_default_instead_of_failing() {
    // PAYG / API key, and every subscriber tier that is not Max or Team Premium,
    // get Sonnet (`model.ts:214-216`).
    default_model_for_tier("default-payg", None, None, "claude-sonnet-4-6");
}

#[test]
fn max_subscribers_default_to_opus() {
    // `isMaxSubscriber()` (`auth.ts:1683-1685`): subscriptionType === 'max'.
    // `opus_1m_merge_enabled()` is true here and the `[1m]` marker is stripped
    // for the wire (`model.ts:744-746`), so the id stays the bare opus id.
    default_model_for_tier(
        "default-max",
        None,
        Some(r#"{"accessToken":"fixture","subscriptionType":"max"}"#),
        "claude-opus-4-6",
    );
}

#[test]
fn team_premium_defaults_to_opus_and_team_standard_to_sonnet() {
    // `isTeamPremiumSubscriber()` (`auth.ts:1691-1696`) is
    // `subscriptionType === 'team' && rateLimitTier === 'default_claude_max_5x'`
    // — BOTH halves. The second case is the control that keeps the first
    // non-vacuous: same `team` type, different rate-limit tier, Sonnet.
    default_model_for_tier(
        "default-team-premium",
        None,
        Some(
            r#"{"accessToken":"fixture","subscriptionType":"team","rateLimitTier":"default_claude_max_5x"}"#,
        ),
        "claude-opus-4-6",
    );
    default_model_for_tier(
        "default-team-standard",
        None,
        Some(
            r#"{"accessToken":"fixture","subscriptionType":"team","rateLimitTier":"default_claude_5x"}"#,
        ),
        "claude-sonnet-4-6",
    );
}

#[test]
fn pro_and_ant_follow_their_own_branches() {
    // Pro is named in the Sonnet tail (`model.ts:214-216`).
    default_model_for_tier(
        "default-pro",
        None,
        Some(r#"{"accessToken":"fixture","subscriptionType":"pro"}"#),
        "claude-sonnet-4-6",
    );
    // `USER_TYPE=ant` is the FIRST branch (`model.ts:197-202`) and outranks any
    // subscription tier — a Max record is attached so the ant branch cannot pass
    // merely by being the only input present.
    default_model_for_tier(
        "default-ant",
        Some("ant"),
        Some(r#"{"accessToken":"fixture","subscriptionType":"max"}"#),
        "claude-opus-4-6",
    );
}

/// `process.env.ANTHROPIC_MODEL || settings.model` (`model.ts:86`) is a JS `||`,
/// which reads a PRESENT-BUT-EMPTY variable as ABSENT. A naive `.ok()` yields
/// `Some("")` and lets the empty value win the whole chain, which then trips the
/// `model cannot be empty` guard — turning legacy's fall-through into the exact
/// fatal error this lane removed. Pinned because it is how the original report
/// was misdiagnosed.
#[test]
fn a_present_but_empty_model_variable_is_treated_as_absent() {
    for name in ["ANTHROPIC_MODEL", "CODENESS_MODEL"] {
        let dir = root(&format!(
            "empty-env-{}",
            name.to_ascii_lowercase().replace('_', "-")
        ));
        let result = run(&dir, |command| {
            command.env(name, "");
        });
        assert!(
            result.success,
            "{name}='' must read as absent (`||` is falsy on an empty string), so \
             the tier default applies. exited {:?}, stderr {}",
            result.exit, result.stderr
        );
        assert_eq!(
            result.model, "claude-sonnet-4-6",
            "{name}='' must not become the model, and must not fail the run"
        );
    }
}

#[test]
fn an_explicit_model_still_outranks_every_default() {
    let dir = root("explicit-model-wins");
    // A Max record would otherwise resolve Opus, so this proves `--model` is
    // consulted before the ladder rather than after it.
    write_setting(
        &dir,
        "rust/oauth.json",
        r#"{"accessToken":"fixture","subscriptionType":"max"}"#,
    );
    write_setting(&dir, "rust/settings.json", r#"{"model":"from-settings"}"#);
    let model = resolved_model(&dir, |command| {
        command.args(["--model", "claude-haiku-4-5-20251001"]);
    });
    assert_eq!(
        model, "claude-haiku-4-5-20251001",
        "--model must win over the settings chain AND the tier default \
         (`getMainLoopModelOverride()` is consulted first, model.ts:81-83)"
    );
}

// ---------------------------------------------------------------------------
// 2. The allowlist — a rejected model falls back, it does not error
// ---------------------------------------------------------------------------

/// `getUserSpecifiedModelSetting()` ends with
/// `if (specifiedModel && !isModelAllowed(specifiedModel)) return undefined`
/// (`model.ts:89-92`), and `getMainLoopModel()` then takes its default branch.
/// `validateModel`'s "not in the list of available models" is a *picker* message
/// (`validateModel.ts:34-39`), never a resolution failure.
#[test]
fn a_model_rejected_by_the_allowlist_falls_back_to_the_default() {
    let dir = root("allowlist-rejects");
    // An allowlist that does not contain the model named on the command line.
    write_setting(
        &dir,
        "rust/settings.json",
        r#"{"availableModels":["claude-opus-4-6"]}"#,
    );
    let result = run(&dir, |command| {
        command.args(["--model", "claude-haiku-4-5-20251001"]);
    });
    assert!(
        result.success,
        "an allowlist rejection must not abort the run: legacy returns \
         `undefined` from getUserSpecifiedModelSetting() and takes the default \
         branch (model.ts:89-92, :109-115). exited {:?}, stderr {}",
        result.exit, result.stderr
    );
    assert_eq!(
        result.model, "claude-sonnet-4-6",
        "the rejected model must be replaced by getDefaultMainLoopModel(), not \
         sent anyway and not turned into an error"
    );
}

/// The other direction, so the test above is about the allowlist and not about
/// `--model` being ignored: the same flag with a PERMITTED model is honoured.
#[test]
fn a_model_accepted_by_the_allowlist_is_used() {
    let dir = root("allowlist-accepts");
    write_setting(
        &dir,
        "rust/settings.json",
        r#"{"availableModels":["claude-opus-4-6"]}"#,
    );
    let model = resolved_model(&dir, |command| {
        command.args(["--model", "claude-opus-4-6"]);
    });
    assert_eq!(model, "claude-opus-4-6");
}

// ---------------------------------------------------------------------------
// 3. Precedence, one layer pair at a time
// ---------------------------------------------------------------------------

/// local → flag, and flag → policy, observed on a surface that can read BOTH
/// layers without a network round trip.
///
/// `--settings` cannot be combined with a `-p` run that must reach the wire: it
/// is an explicit route, so `SettingsResolver::doge_root`'s isolation contract
/// refuses the stored credential and the run needs an environment credential —
/// which this host's sandbox denies egress for. `codeness permissions` reads the
/// same `load_settings_with_errors` chain with no provider involved, so the
/// merge order is asserted there instead. `permissions.deny` is used as the probe
/// key because every layer's rules CONCATENATE (`settingsMergeCustomizer`,
/// `settings.ts:538-547`), so the resolved `denied rules` count is the number of
/// layers that contributed — which is exactly what an ordering bug changes.
fn deny_rule_count(dir: &Path, configure: impl FnOnce(&mut Command)) -> u32 {
    let mut child = permissions_command(dir);
    configure(&mut child);
    let output = child.output().expect("the codeness binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "a settings refusal must not change the exit code; exited {:?}\nstderr: {stderr}",
        output.status.code()
    );
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("denied rules: "))
        .unwrap_or_else(|| panic!("no `denied rules` line in:\n{stdout}"))
        .trim()
        .parse()
        .expect("denied rules is a number")
}

/// A `codeness permissions` command rooted inside `dir`, with the same hermetic
/// home as [`command`].
fn permissions_command(dir: &Path) -> Command {
    for name in ["rust", "doge", "home", "proj", "tmp"] {
        fs::create_dir_all(dir.join(name)).expect("fixture dir");
    }
    let native = dir.join("rust/config.json");
    if !native.is_file() {
        fs::write(native, "{}").expect("native config");
    }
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
        .env("TMP", dir.join("tmp"));
    command
}

/// local → flag → policy is the merge order `getEnabledSettingSources` builds
/// (`constants.ts:159-167` appends policy, then flag, to the allowed list). Each
/// layer contributes one distinct `deny` rule, so the count proves all three
/// merged and none was dropped. The default (unfiltered) selection already
/// contains every source, which is what makes policy the last — and therefore
/// highest-priority — layer here.
///
/// The managed directory is admin-owned and fixed per platform; legacy allows an
/// ant-only override for it (`managedPath.ts:7-24`), which this test uses with
/// `USER_TYPE=ant`. Until this lane the override was not ported, so the policy
/// layer could not be exercised without writing to a real machine path.
#[test]
fn local_flag_and_policy_rules_all_merge() {
    let dir = root("precedence-all-layers");
    let managed = dir.join("managed");
    fs::create_dir_all(&managed).expect("managed dir");
    write_setting(
        &dir,
        "managed/managed-settings.json",
        r#"{"permissions":{"deny":["ManagedDeny"]}}"#,
    );
    write_setting(
        &dir,
        "proj/.claude/settings.local.json",
        r#"{"permissions":{"deny":["LocalDeny"]}}"#,
    );
    let count = deny_rule_count(&dir, |command| {
        command
            .env("USER_TYPE", "ant")
            .env("CLAUDE_CODE_MANAGED_SETTINGS_PATH", &managed)
            // `--settings` must PRECEDE the subcommand: `permissions` takes no
            // arguments, so anything after it is a usage error (`codeness
            // permissions --settings …` exits 1 with "usage:").
            .args(["--settings", r#"{"permissions":{"deny":["FlagDeny"]}}"#])
            .arg("permissions");
    });
    assert_eq!(
        count, 3,
        "localSettings, flagSettings AND policySettings must all reach the chain \
         (settings.ts:674-767); a lower number means a layer was dropped, and the \
         policy layer only merges at all because managedPath.ts's ant override is \
         now ported"
    );
}

/// The control for the test above: without the flag and the managed override,
/// only the local layer contributes — so `3` is not a constant this suite would
/// report for any input.
#[test]
fn only_the_local_layer_contributes_when_the_others_are_absent() {
    let dir = root("precedence-local-only");
    write_setting(
        &dir,
        "proj/.claude/settings.local.json",
        r#"{"permissions":{"deny":["LocalDeny"]}}"#,
    );
    let count = deny_rule_count(&dir, |command| {
        command.arg("permissions");
    });
    assert_eq!(count, 1, "only localSettings wrote a deny rule");
}

/// A project-scoped `model` is merged into the chain and outranks the user file.
/// This is the pair that was BROKEN before this lane: the port read only the user
/// source, so the project value never arrived. Observed on the wire, which is the
/// only place the resolved model is visible.
///
/// `loadSettingsFromDisk` merges in `getEnabledSettingSources()` order
/// (`settings.ts:674-767`); `projectSettings` follows `userSettings`
/// (`constants.ts:7-22`).
#[test]
fn project_settings_outrank_user_settings() {
    let dir = root("precedence-user-project");
    write_setting(&dir, "rust/settings.json", r#"{"model":"from-user"}"#);
    write_setting(
        &dir,
        "proj/.claude/settings.json",
        r#"{"model":"from-project"}"#,
    );
    assert_eq!(resolved_model(&dir, |_| {}), "from-project");
}

/// project → local. `settings.local.json` is the gitignored per-developer layer
/// and merges after the shared project file (`constants.ts:14-16`).
#[test]
fn local_settings_outrank_project_settings() {
    let dir = root("precedence-project-local");
    write_setting(
        &dir,
        "proj/.claude/settings.json",
        r#"{"model":"from-project"}"#,
    );
    write_setting(
        &dir,
        "proj/.claude/settings.local.json",
        r#"{"model":"from-local"}"#,
    );
    assert_eq!(resolved_model(&dir, |_| {}), "from-local");
}

/// local → the whole user source. The deepest project layer outranks every user
/// file, which is the property a "user settings win" regression would break.
#[test]
fn local_settings_outrank_the_user_source() {
    let dir = root("precedence-user-local");
    write_setting(&dir, "rust/settings.json", r#"{"model":"from-user"}"#);
    write_setting(
        &dir,
        "rust/config.json",
        r#"{"model":"from-native-config"}"#,
    );
    write_setting(
        &dir,
        "proj/.claude/settings.local.json",
        r#"{"model":"from-local"}"#,
    );
    assert_eq!(resolved_model(&dir, |_| {}), "from-local");
}

/// The file precedence WITHIN the user source, which is this port's own shape:
/// `files_for_source(User)` is legacy `~/.doge/settings.json` < native
/// `~/.codeness/config.json` < native `~/.codeness/settings.json`.
///
/// Legacy has one user file, so this is a compatibility ladder for the fork's two
/// homes rather than a legacy row — asserted so a later reordering has to come
/// here and say why. `config.rs`'s
/// `model_resolves_from_every_settings_document_at_the_measured_precedence` is
/// the in-process twin.
#[test]
fn native_settings_outrank_native_config_which_outranks_the_legacy_fork_file() {
    let dir = root("precedence-user-files");
    write_setting(&dir, "doge/settings.json", r#"{"model":"from-legacy"}"#);
    write_setting(
        &dir,
        "rust/config.json",
        r#"{"model":"from-native-config"}"#,
    );
    assert_eq!(resolved_model(&dir, |_| {}), "from-native-config");

    let dir = root("precedence-user-files-canonical");
    write_setting(&dir, "doge/settings.json", r#"{"model":"from-legacy"}"#);
    write_setting(
        &dir,
        "rust/config.json",
        r#"{"model":"from-native-config"}"#,
    );
    write_setting(
        &dir,
        "rust/settings.json",
        r#"{"model":"from-native-settings"}"#,
    );
    assert_eq!(resolved_model(&dir, |_| {}), "from-native-settings");
}

// ---------------------------------------------------------------------------
// 4. Damaged documents
// ---------------------------------------------------------------------------
//
// Legacy's four damage cases, and the answer differs by family:
//
// * **The global config** (`getConfig`, `config.ts:1458-1621`) never throws for
//   a damaged file. A parse failure becomes `ConfigParseError`; the outer catch
//   (`:1481-1620`) writes `Claude configuration file at … is corrupted: …`,
//   backs the bytes up content-addressed, and returns `createDefault()`. A
//   missing file (ENOENT, `:1488-1500`) returns the same defaults, with a note
//   only when a backup exists.
// * **A settings file** (`parseSettingsFileUncached`, `settings.ts:201-231`)
//   treats an EMPTY file as `{}` (`:209-211`), and any other failure —
//   unreadable, unparseable, wrong-typed, literal `null` — as
//   `{ settings: null, errors: […] }`: the document contributes nothing and the
//   problem is recorded for a user-facing surface.
//
// Neither family aborts the run, and neither silently applies the good half of a
// bad document.

/// Corrupt JSON in the global config: the run continues on defaults, a warning
/// names the file, and the damaged bytes are preserved in `backups/`.
#[test]
fn corrupt_global_config_is_reported_backed_up_and_survived() {
    let dir = root("damage-global-corrupt");
    write_setting(&dir, "rust/config.json", "{not json at all");
    let result = run(&dir, |_| {});
    assert!(
        result.success,
        "a corrupt global config must not abort the CLI (`getConfig` recovers, \
         config.ts:1540-1621); exited {:?}, stderr {}",
        result.exit, result.stderr
    );
    assert!(
        result.stderr.contains("is corrupted"),
        "the damage must be reported, not swallowed: {}",
        result.stderr
    );
    assert_eq!(result.model, "claude-sonnet-4-6");
    let backups = fs::read_dir(dir.join("rust/backups"))
        .expect("a backup directory")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(
        backups
            .iter()
            .any(|name| name.starts_with("config.json.corrupted.")),
        "the corrupted bytes must be preserved (`getConfig` copies them before \
         resetting): {backups:?}"
    );
}

/// A TRUNCATED document — the kill-during-write shape the legacy comments call
/// out (`config.ts:1250-1252`) — takes the same arm as any other parse failure.
#[test]
fn truncated_global_config_takes_the_same_recovery_path() {
    let dir = root("damage-global-truncated");
    write_setting(&dir, "rust/config.json", r#"{"model":"half-writ"#);
    let result = run(&dir, |_| {});
    assert!(
        result.success,
        "exited {:?}, stderr {}",
        result.exit, result.stderr
    );
    assert!(
        result.stderr.contains("is corrupted"),
        "stderr was {}",
        result.stderr
    );
    assert_eq!(result.model, "claude-sonnet-4-6");
}

/// A WRONG-TYPED field. `"providers": 5` cannot be represented by the typed
/// document, so the whole document is refused — the same answer
/// `read_native_settings_file` gives, and the same answer legacy gives a shape it
/// cannot apply. It must NOT silently apply the sibling `model`: that would be
/// the salvage behaviour legacy's dialog explicitly denies ("Files with errors
/// are skipped entirely", `InvalidSettingsDialog.tsx:51`).
#[test]
fn a_wrong_typed_global_field_refuses_the_whole_document() {
    let dir = root("damage-global-wrong-type");
    write_setting(
        &dir,
        "rust/config.json",
        r#"{"providers": 5, "model": "must-not-apply"}"#,
    );
    let result = run(&dir, |_| {});
    assert!(
        result.success,
        "a wrong-typed field must not abort the CLI; exited {:?}, stderr {}",
        result.exit, result.stderr
    );
    assert_eq!(
        result.model, "claude-sonnet-4-6",
        "the sibling `model` of a document the typed read refused must not be \
         applied: legacy drops the whole document, never the bad key alone"
    );
}

/// A MISSING global config is not damage: defaults, no backup, no complaint.
/// (Legacy adds a note only when a backup exists — `config.ts:1490-1499`.)
#[test]
fn a_missing_global_config_is_silent_and_defaults() {
    let dir = root("damage-global-missing");
    let result = run(&dir, |_| {});
    assert!(
        result.success,
        "exited {:?}, stderr {}",
        result.exit, result.stderr
    );
    assert!(
        !result.stderr.contains("is corrupted"),
        "a missing file is not corruption: {}",
        result.stderr
    );
    assert_eq!(result.model, "claude-sonnet-4-6");
}

/// Corrupt JSON in a SETTINGS file: no settings from that document, the run
/// continues, the default applies. Legacy's `safeParseJSON` returns `null`, the
/// schema then rejects it, and `parseSettingsFile` yields `settings: null` with
/// an `Invalid or malformed JSON` issue (`settings.ts:213-224`,
/// `validation.ts:146-151`).
///
/// This is the case that used to exit 1 — see the file header, defect 3.
#[test]
fn corrupt_settings_json_is_dropped_without_aborting() {
    let dir = root("damage-settings-corrupt");
    write_setting(&dir, "rust/settings.json", "{oops");
    assert_eq!(resolved_model(&dir, |_| {}), "claude-sonnet-4-6");
}

/// An EMPTY settings file is `{}` — valid, contributes nothing
/// (`settings.ts:209-211` returns `{ settings: {}, errors: [] }`), so this must
/// not be reported as damage.
#[test]
fn an_empty_settings_file_is_valid_and_empty() {
    let dir = root("damage-settings-empty");
    write_setting(&dir, "rust/settings.json", "");
    assert_eq!(resolved_model(&dir, |_| {}), "claude-sonnet-4-6");
}

/// A WRONG-TYPED settings field (`"model": 5`) is refused at the field, so the
/// document contributes nothing and the default applies. It must not be coerced
/// into a usable model.
#[test]
fn a_wrong_typed_settings_field_drops_the_document() {
    let dir = root("damage-settings-wrong-type");
    write_setting(&dir, "rust/settings.json", r#"{"model": 5}"#);
    assert_eq!(resolved_model(&dir, |_| {}), "claude-sonnet-4-6");
}

/// A settings file that does not exist is the ordinary case: no settings, no
/// error, default applies.
#[test]
fn a_missing_settings_file_is_silent() {
    let dir = root("damage-settings-missing");
    assert_eq!(resolved_model(&dir, |_| {}), "claude-sonnet-4-6");
}

/// The settings-file BOM arm. PowerShell 5.x writes UTF-8 with a BOM; legacy
/// strips it (`stripBOM` inside `parseJSONUncached`, `json.ts:33`), so a
/// BOM-prefixed settings file is VALID there. `serde_json` rejects a leading BOM,
/// so without the same strip this file would be dropped and its model lost.
#[test]
fn a_bom_prefixed_settings_file_is_not_corruption() {
    let dir = root("damage-settings-bom");
    write_setting(
        &dir,
        "rust/settings.json",
        "\u{feff}{\"model\":\"from-bom\"}",
    );
    assert_eq!(
        resolved_model(&dir, |_| {}),
        "from-bom",
        "a BOM must be stripped before parsing, as legacy's stripBOM does"
    );
}

/// The BOM arm for the GLOBAL config, whose recovery would otherwise be a warning
/// plus a reset — the loudest possible response to a file that is perfectly valid
/// to legacy.
#[test]
fn a_bom_prefixed_global_config_is_not_corruption() {
    let dir = root("damage-global-bom");
    write_setting(&dir, "rust/config.json", "\u{feff}{\"model\":\"from-bom\"}");
    let result = run(&dir, |_| {});
    assert!(
        result.success,
        "exited {:?}, stderr {}",
        result.exit, result.stderr
    );
    assert!(
        !result.stderr.contains("is corrupted"),
        "a BOM is stripped by legacy, not treated as damage: {}",
        result.stderr
    );
    assert_eq!(result.model, "from-bom");
}
