//! `codeness permissions` must report the policy the resolver actually computes,
//! not a compiled-in constant — lane r56-perms.
//!
//! ## What the defect was
//!
//! `permissions_command` printed `Permissions::default().summary()`. Its entire
//! output was a security posture, and none of it had read a file: a user who wrote
//! `{"permissions":{"deny":["Read"]}}` saw a report unaffected by that rule.
//!
//! ## Why these assertions are shaped the way they are
//!
//! The fix wires the command to `crate::tool_permissions` — the same function whose
//! result `main.rs:426` binds and `main.rs:2169` prints for the interactive
//! `/permissions`. The thing that must not regress is therefore not "does the text
//! mention my rule" (a hand-rolled second loader could pass that) but "does the
//! report move exactly when the real resolver moves, and ONLY then". Each test
//! below pins one property of the real resolver that an independent
//! reimplementation would not reproduce:
//!
//!   * source selection (`--setting-sources ''` drops project rules);
//!   * legacy's step ordering, where a deny rule (step 1a) outranks a
//!     `--dangerously-skip-permissions` baseline (step 3) — a naive "bypass allows
//!     everything" reimplementation gets this backwards;
//!   * the resolver's OWN recorded divergence: `permissions.defaultMode` is not
//!     applied at all (`initialPermissionModeFromCLI` step 3, rust/main.rs), so the
//!     report must not honour it either. A "helpful" parallel loader that did would
//!     disagree with enforcement, which is the failure mode this lane exists to
//!     prevent.
//!
//! Every expected value here was captured by running the built binary before the
//! assertions were written, not derived from the source's intent.

use std::process::Command;

/// Run the binary in a clean home with `cwd` as the working directory.
///
/// Both config-dir env vars are pointed at a fresh empty directory per run:
/// `SettingsPaths::resolve` (rust/config.rs:2192) reads `CODENESS_CONFIG_DIR` for
/// the user scope and `CLAUDE_CONFIG_DIR` for the legacy scope, so an inherited
/// value from the developer's shell would silently add rules to the "control" arm
/// and make every assertion below vacuous.
fn codeness(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("codeness-home"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-home"))
        .env_remove("NODE_ENV")
        .args(args)
        .output()
        .expect("the codeness binary runs")
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A temp directory with a project `.claude/settings.json` containing `json`.
fn with_project_settings(json: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join(".claude")).expect("project .claude dir");
    std::fs::write(dir.path().join(".claude/settings.json"), json).expect("write settings");
    dir
}

fn line(report: &str, key: &str) -> String {
    report
        .lines()
        .find(|line| line.strip_prefix(&format!("{key}:")).is_some())
        .unwrap_or_else(|| panic!("no `{key}:` line in report:\n{report}"))
        .to_owned()
}

/// THE acceptance test: a real settings document moves the report.
///
/// Restoring `Permissions::default().summary()` fails this, because the control
/// arm and the treatment arm would then print byte-identical output.
#[test]
fn a_deny_rule_in_settings_moves_the_report_that_previously_ignored_it() {
    let control = with_project_settings("{}");
    let treated = with_project_settings(r#"{"permissions":{"deny":["Read"]}}"#);

    let before = codeness(control.path(), &["permissions"]);
    assert!(
        before.status.success(),
        "{}",
        String::from_utf8_lossy(&before.stderr)
    );
    let before = stdout(&before);
    assert_eq!(line(&before, "denied rules"), "denied rules: 0");
    assert_eq!(line(&before, "Read"), "Read: allow");

    let after = codeness(treated.path(), &["permissions"]);
    assert!(
        after.status.success(),
        "{}",
        String::from_utf8_lossy(&after.stderr)
    );
    let after = stdout(&after);
    assert_eq!(line(&after, "denied rules"), "denied rules: 1");
    assert_eq!(line(&after, "Read"), "Read: deny");

    // The category baseline must NOT move: `read` is the baseline for the Read
    // *category* (`builtin_kind`, which also covers Glob/Grep/LSP), and a
    // name-scoped deny is answered before the baseline is consulted. This is why
    // the second block exists rather than the summary being trusted alone.
    assert_eq!(line(&after, "read"), "read: allow");
    // Only the two intended lines differ, so the report is not merely printing
    // the settings document back verbatim.
    let moved: Vec<&str> = before
        .lines()
        .zip(after.lines())
        .filter(|(left, right)| left != right)
        .map(|(_, right)| right)
        .collect();
    assert_eq!(
        moved,
        vec!["denied rules: 1", "Read: deny"],
        "exactly the deny rule's own count and outcome should move"
    );
}

/// All three rule buckets are read, not just `deny`.
#[test]
fn deny_ask_and_allow_each_move_their_own_tool() {
    let dir = with_project_settings(
        r#"{"permissions":{"deny":["Read"],"ask":["Bash"],"allow":["Write"]}}"#,
    );
    let out = codeness(dir.path(), &["permissions"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = stdout(&out);
    assert_eq!(line(&report, "denied rules"), "denied rules: 1");
    assert_eq!(line(&report, "ask rules"), "ask rules: 1");
    assert_eq!(line(&report, "grant rules"), "grant rules: 1");
    assert_eq!(line(&report, "Read"), "Read: deny");
    assert_eq!(line(&report, "Bash"), "Bash: ask");
    // A settings `allow` is a grant (legacy `alwaysAllowRules`), and the Read
    // category baseline is already allow, so this pins the grant COUNT as the
    // observable, not a change in `Write`'s word.
    assert_eq!(line(&report, "Write"), "Write: allow");
}

/// The report honours source selection, so it is reading through the settings
/// chain rather than grabbing a file directly.
///
/// `--setting-sources ''` restricts the enabled sources; `main.rs:222` applies
/// that selection to the process BEFORE `dispatch_command` at `main.rs:268`, so
/// this command sees it exactly as a session does.
#[test]
fn setting_source_isolation_drops_the_project_rule() {
    let dir = with_project_settings(r#"{"permissions":{"deny":["Read"]}}"#);
    let plain = stdout(&codeness(dir.path(), &["permissions"]));
    assert_eq!(line(&plain, "Read"), "Read: deny");

    let isolated = codeness(dir.path(), &["--setting-sources", "", "permissions"]);
    assert!(
        isolated.status.success(),
        "{}",
        String::from_utf8_lossy(&isolated.stderr)
    );
    let isolated = stdout(&isolated);
    assert_eq!(line(&isolated, "denied rules"), "denied rules: 0");
    assert_eq!(line(&isolated, "Read"), "Read: allow");
}

/// Mode resolution reaches the report, and legacy's step order survives it.
///
/// `--dangerously-skip-permissions` is one of the few session-operation flags
/// `validation.rs:299-334` permits alongside a subcommand, and it pushes
/// `BypassPermissions` into the resolver's ordered modes
/// (`permissionSetup.ts:725-727`), so the category baselines go to allow.
/// The deny rule must still win: `decide_rule` answers a step-1a whole-tool
/// deny (`permissions.ts:1078-1089`) long before step 3 consults the baseline,
/// so a bypass cannot rescue a denied tool. A parallel implementation that
/// treated "bypass" as "allow everything" would pass the other tests and fail
/// this one.
#[test]
fn a_deny_rule_outranks_bypass_mode_in_the_report() {
    let dir = with_project_settings(r#"{"permissions":{"deny":["Read"]}}"#);
    let out = codeness(
        dir.path(),
        &["--dangerously-skip-permissions", "permissions"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = stdout(&out);
    assert_eq!(line(&report, "write"), "write: allow");
    assert_eq!(line(&report, "process"), "process: allow");
    assert_eq!(line(&report, "Bash"), "Bash: allow");
    assert_eq!(line(&report, "Read"), "Read: deny");
    assert_eq!(line(&report, "denied rules"), "denied rules: 1");
}

/// Pins the shared divergence rather than papering over it.
///
/// `permissions.defaultMode` is NOT applied by `resolve_permission_mode` — the
/// port records this at rust/main.rs, `initialPermissionModeFromCLI` step 3
/// (`:743-773` unported). Because this command now calls that resolver, it must
/// inherit the gap: reporting a plan mode enforcement does not have would be a
/// label that reads safer than the executor. If the main.rs gap is ever closed,
/// this test is the one that has to change, deliberately, alongside it.
#[test]
fn settings_default_mode_is_not_reported_because_the_resolver_does_not_apply_it() {
    let dir = with_project_settings(r#"{"permissions":{"deny":["Read"],"defaultMode":"plan"}}"#);
    let out = codeness(dir.path(), &["permissions"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = stdout(&out);
    assert_eq!(line(&report, "plan mode"), "plan mode: false");
    assert_eq!(line(&report, "plan denials"), "plan denials: 0");
    // The deny rule in the same document IS applied, so this is not the
    // whole-file-is-ignored case wearing a different hat.
    assert_eq!(line(&report, "Read"), "Read: deny");
}

/// The user scope is read too, through the same chain, and the report stays
/// free of credential material (the guard the pre-existing
/// `cli_fixture::permissions_command_reports_safe_policy_summary` asserts).
#[test]
fn a_user_scope_rule_moves_the_report_and_no_secret_leaks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("codeness-home");
    std::fs::create_dir_all(&home).expect("user config dir");
    std::fs::write(
        home.join("settings.json"),
        r#"{"permissions":{"deny":["Grep"],"env":{"API_KEY":"sk-should-not-appear"}}}"#,
    )
    .expect("write user settings");
    let out = codeness(dir.path(), &["permissions"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = stdout(&out);
    assert_eq!(line(&report, "denied rules"), "denied rules: 1");
    assert_eq!(line(&report, "Grep"), "Grep: deny");
    assert_eq!(line(&report, "Read"), "Read: allow");
    assert!(
        !report.contains("sk-should-not-appear"),
        "a settings value leaked"
    );
    assert!(
        !report.contains("api_key"),
        "the report must not echo rule contents"
    );
}

/// The command still refuses the argument slot it never accepted.
#[test]
fn extra_positional_arguments_are_still_refused() {
    let dir = with_project_settings("{}");
    let out = codeness(dir.path(), &["permissions", "anything"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stdout(&out).contains("usage: codeness permissions")
            || String::from_utf8_lossy(&out.stderr).contains("usage: codeness permissions"),
        "expected the usage refusal, got {:?}",
        stdout(&out)
    );
}
