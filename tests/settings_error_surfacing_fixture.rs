//! A settings document that fails validation must never be refused *quietly*.
//!
//! ## The defect this file exists for
//!
//! `{"permissions":{"deny":["Read"],"defaultMode":"bogus"}}` passed to
//! `--settings` used to leave `codeness permissions` reporting
//! `denied rules: 0` / `Read: allow` with exit 0 and **zero bytes on stderr**.
//! Two halves made that shape (both measured, both pinned by
//! `tests/permission_mode_fixture.rs::an_invalid_default_mode_silently_disables_its_own_sibling_deny_rule`):
//!
//!   * `config::load_settings_with_errors` refuses a document that fails its own
//!     schema instead of merging it — for the inline `--settings` arm, and for a
//!     file via `parse_settings_file` returning `settings: None`.
//!   * `commands::effective_policy_settings` then kept `.settings` and dropped
//!     `.errors`, so the half of the system that knew about the refusal was
//!     unheard by the half that enforces it.
//!
//! That is fail-OPEN: a rule the user can see in their own file stops
//! protecting them because of a typo in an unrelated key, with nothing said.
//!
//! ## The contract asserted here, and its legacy authority
//!
//! **Refusal is kept; silence is what gets removed. Exit status does not
//! change.**
//!
//!   * Legacy refuses the whole document, not the bad key:
//!     `src/utils/settings/settings.ts:221-223` —
//!     `if (!result.success) { return { settings: null, errors: [...] } }` — and
//!     `settings.ts:760-766`, which merges only `if (settings)`.
//!     Its own dialog says so in terms: "Files with errors are skipped entirely,
//!     not just the invalid settings."
//!     (`src/components/InvalidSettingsDialog.tsx:51`).
//!   * Legacy is never mute about it at any surface where the user can reach
//!     the consequences: the startup dialog
//!     (`src/main.tsx:2331-2342` → `launchInvalidSettingsDialog`), the
//!     always-on notification "Found N settings issues · /doctor for details"
//!     (`src/hooks/notifs/useSettingsErrors.tsx:37-45`), and — the closest
//!     analogue to a read-only status report, which is exactly what
//!     `codeness permissions` is — `/status`'s health diagnostics,
//!     `src/utils/status.tsx:185-188`:
//!     `Found invalid settings files: ${fileList}. They will be ignored.`
//!   * Legacy does not abort on these errors automatically. Its hard startup
//!     exits are auth and org-policy failures (`src/main.tsx:2308-2311`);
//!     settings validation feeds a dialog where rc 1 is a *choice the user
//!     makes* — "Exit and fix manually" (`InvalidSettingsDialog.tsx:59-60`)
//!     wired to `onExit: () => gracefulShutdownSync(1)` (`src/main.tsx:2339`) —
//!     while "Continue without these settings" (`InvalidSettingsDialog.tsx:62-63`)
//!     continues at the normal exit code. rc 1 here would refuse the user's
//!     *valid* files' report over a stale key in one of them, and take away the
//!     half of the choice this CLI cannot present.
//!
//! The scope that falls out of those two facts: legacy's four consumers are all
//! gated on a TUI (`main.tsx:2331`, `!isNonInteractiveSession`), and
//! `src/cli/print.ts` reads settings errors nowhere — so legacy's headless mode
//! is silent about them too. This file therefore pins surfacing at
//! `codeness permissions`, which is a human reading a report about their own
//! permissions, and NOT at `-p`, which is legacy's silent mode and is pinned
//! silent by `tests/api_key_helper_trust_fixture.rs`,
//! `a_corrupt_arm_is_indistinguishable_from_no_settings_at_all` (`:1037-1086`, comparison at
//! `:1053-1083`).
//!
//! `codeness permissions` is the Rust surface where legacy's guard fires —
//! `/permissions` is an interactive slash command, so reaching it in legacy
//! means the session already started and already showed the dialog. The Rust
//! verb answers the same question outside a TUI, where a dialog is not on
//! offer, so stderr carries the news (the same channel this CLI already uses
//! for the resolver's own notification, `rust/main.rs:412`).
//!
//! ## Why each control is here
//!
//! The refusal assertions alone would still pass if the fix merged the
//! poisoned document, so the sibling controls below pin the parts of the
//! behaviour that must NOT move: an unrelated valid document keeps working, an
//! unknown top-level key still merges (the schema is lenient/passthrough —
//! `validate_settings_for` skips keys it does not know,
//! `rust/config.rs:3336-3339`), and the notice is one line per piece of news
//! however many times the loader runs.

use std::process::Command;

/// The sentence legacy shows under its error list, verbatim
/// (`InvalidSettingsDialog.tsx:57`). Quoted rather than paraphrased so that a
/// Rust notice which fades into "some settings had problems" — which is exactly
/// as misleading as silence, because it reads like one key was tidied up — fails
/// here instead of passing a fuzzy `contains`.
const SKIPPED_NOTICE: &str =
    "Files with errors are skipped entirely, not just the invalid settings.";

/// Run the binary with both config scopes pointed at fresh empty directories.
///
/// `SettingsPaths::resolve` reads `CODENESS_CONFIG_DIR` for the user scope and
/// `CLAUDE_CONFIG_DIR` for the legacy scope, so an inherited value would silently
/// add the developer's own rules — and, worse, their own validation errors — to
/// every arm below. `NODE_ENV` is removed for the same reason.
fn run(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeness"));
    command
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("codeness-home"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-home"))
        .env_remove("NODE_ENV")
        .args(args);
    command.output().expect("the codeness binary runs")
}

/// stdout of a successful `codeness permissions` run, with stderr kept for the
/// caller to assert on. `asserts success` deliberately: the contract is that a
/// refused document is a warning, not a failure, so a move to rc 1 must turn
/// THIS helper red on every test in the file rather than quietly re-tint one
/// assertion.
fn permissions(dir: &std::path::Path, settings: &str) -> (String, String) {
    let out = run(dir, &["--settings", settings, "permissions"]);
    assert!(
        out.status.success(),
        "a settings refusal must not change the exit code: argv {:?} exited {} (stderr {})",
        [&"--settings", settings, "permissions"],
        out.status,
        String::from_utf8_lossy(&out.stderr),
    );
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A temp directory with a project `.claude/settings.json` containing `json`.
fn with_project_settings(json: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join(".claude")).expect("project .claude dir");
    std::fs::write(dir.path().join(".claude/settings.json"), json).expect("write settings");
    dir
}

/// One-line `field: value` lookup in the report, as
/// `tests/permissions_report_fixture.rs` does.
fn field(report: &str, name: &str) -> String {
    report
        .lines()
        .find(|line| line.starts_with(&format!("{name}: ")))
        .unwrap_or_else(|| panic!("report has no {name:?} line:\n{report}"))
        .to_owned()
}

/// The poison document, in both forms the loader refuses.
const BOGUS_INLINE: &str = r#"{"permissions":{"deny":["Read"],"defaultMode":"bogus"}}"#;
/// An enum value the schema rejects: `permissions.defaultMode` must be one of
/// `config::PERMISSION_MODES` (`rust/config.rs:3464-3475`).
const BOGUS_FIELD_PATH: &str = "permissions.defaultMode";

/// THE HEADLINE ASSERTION — the defect, in the exact shape it was measured.
///
/// The poisoned document is still refused (deny inert, rc 0), and now the reason
/// is on stderr: which document was refused, which field caused it, and the
/// sentence that says the whole document went, not just the bad key.
///
/// Delete `config::report_settings_errors` from
/// `commands::effective_policy_settings` and the two stderr assertions fail
/// naming the mechanism — that the collector was discarded — which is the
/// mutation proof this fix was asked for.
#[test]
fn a_refused_document_names_the_document_the_field_and_the_scope_of_the_loss() {
    let dir = with_project_settings("{}");
    let (report, stderr) = permissions(dir.path(), BOGUS_INLINE);

    // Half one: the refusal itself, unchanged from before the fix. Pinned so a
    // later "merge the valid keys after all" has to come here and say why.
    assert_eq!(
        field(&report, "denied rules"),
        "denied rules: 0",
        "legacy refuses the whole document (settings.ts:221-225); if this moved, the \
         merge policy changed and every disclosure of it needs re-reading"
    );
    assert_eq!(field(&report, "Read"), "Read: allow");

    // Half two: the news, which is what this fix adds.
    assert!(
        stderr.contains(BOGUS_FIELD_PATH),
        "the refusal was collected by the loader and discarded again: stderr was \
         {stderr:?}, which does not name the field ({BOGUS_FIELD_PATH}) that caused it"
    );
    assert!(
        stderr.contains("--settings"),
        "stderr must say WHICH document went missing, not just that something is \
         wrong; got {stderr:?}"
    );
    assert!(
        stderr.contains(SKIPPED_NOTICE),
        "a list of field errors reads like one key was fixed up; legacy's own words \
         about the scope of the loss ({SKIPPED_NOTICE:?}) must be there. Got {stderr:?}"
    );
    assert!(
        !report.contains(SKIPPED_NOTICE),
        "the refusal belongs on stderr, not in the report's own output: a script \
         parsing `codeness permissions` stdout must keep parsing the same bytes"
    );
}

/// Same loss, through the file a user would actually have edited.
///
/// The inline `--settings` arm and the file arm reach the loader by different
/// code paths (`Err` from `validate_settings_for` vs `settings: None` from
/// `parse_settings_file`), so a fix at one of them could leave the other mute.
#[test]
fn a_refused_settings_file_is_named_on_stderr_too() {
    let dir = with_project_settings(BOGUS_INLINE);
    let out = run(dir.path(), &["permissions"]);
    assert!(out.status.success(), "exit {}", out.status);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let report = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(field(&report, "denied rules"), "denied rules: 0");
    assert!(
        stderr.contains(BOGUS_FIELD_PATH),
        "a file-scoped refusal said nothing: {stderr:?}"
    );
    assert!(
        stderr.contains("settings.json"),
        "the notice must carry the path, so the user can go and fix the file — \
         legacy's /status lists the invalid files by name (status.tsx:186-189); got {stderr:?}"
    );
    assert!(stderr.contains(SKIPPED_NOTICE));
}

/// CONTROL — a document that validates applies, and says nothing.
///
/// Without this, "print when there are errors" could be satisfied by printing
/// unconditionally, which would train the user to ignore the notice.
#[test]
fn a_valid_document_still_applies_and_stays_out_of_stderr() {
    let dir = with_project_settings("{}");
    let (report, stderr) = permissions(dir.path(), r#"{"permissions":{"deny":["Read"]}}"#);
    assert_eq!(field(&report, "denied rules"), "denied rules: 1");
    assert_eq!(field(&report, "Read"), "Read: deny");
    assert!(
        !stderr.contains("invalid settings"),
        "a clean run complained: {stderr:?}"
    );
    assert!(
        !stderr.contains(SKIPPED_NOTICE),
        "a clean run announced a skip: {stderr:?}"
    );
}

/// CONTROL — the measured asymmetry: an unknown TOP-LEVEL key is NOT an error
/// and does NOT cost the document anything.
///
/// `validate_settings_for` only checks keys it knows (`SETTINGS_FIELD_KINDS`)
/// plus `permissions`/`env`/`hooks`/a few constrained ones, i.e. legacy's
/// passthrough schema. So a forward-compatible key from a newer build must keep
/// merging; making unknown keys fatal would turn this document into a refusal
/// and would be a much bigger behaviour change than this fix.
#[test]
fn an_unknown_top_level_key_still_merges_and_still_earns_no_complaint() {
    let dir = with_project_settings("{}");
    let (report, stderr) = permissions(
        dir.path(),
        r#"{"someFutureKey":{"a":1},"permissions":{"deny":["Read"]}}"#,
    );
    assert_eq!(
        field(&report, "denied rules"),
        "denied rules: 1",
        "the lenient/passthrough arm of the schema was tightened: {stderr:?}"
    );
    assert_eq!(field(&report, "Read"), "Read: deny");
    assert!(
        !stderr.contains(SKIPPED_NOTICE),
        "an unknown top-level key is not a validation error; refusing to be quiet \
         about it is how a warning becomes noise: {stderr:?}"
    );
}

/// CONTROL — one bad file must not cost the user their OTHER settings.
///
/// This is the "unrelated valid documents keep working" half of the chosen
/// contract, and it is what distinguishes refusing narrowly from a
/// refuse-everything-on-first-error loader. The poisoned document is the project
/// file; the user file stays valid and must keep enforcing.
#[test]
fn one_poisoned_file_does_not_disarm_a_valid_one() {
    let dir = with_project_settings(BOGUS_INLINE);
    std::fs::create_dir_all(dir.path().join("codeness-home")).expect("user scope dir");
    std::fs::write(
        dir.path().join("codeness-home/settings.json"),
        r#"{"permissions":{"deny":["Edit"]}}"#,
    )
    .expect("write user settings");

    let out = run(dir.path(), &["permissions"]);
    assert!(out.status.success(), "exit {}", out.status);
    let report = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        field(&report, "denied rules"),
        "denied rules: 1",
        "the valid user-scope deny must survive the poisoned project file: {report}"
    );
    assert_eq!(
        field(&report, "Edit"),
        "Edit: deny",
        "the surviving rule must still be the one the user wrote"
    );
    assert_eq!(
        field(&report, "Read"),
        "Read: allow",
        "the refused file's rule is still inert — refusing narrowly is not merging \
         what failed validation"
    );
    // And the pass above must be for the reason this file exists: the project
    // document was READ and REFUSED, not skipped because the harness never
    // reached it. Without this, the two assertions above would also pass in a
    // world where project settings are ignored entirely, which is a different
    // (and much larger) defect than the one being fixed.
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.contains(BOGUS_FIELD_PATH) && stderr.contains(SKIPPED_NOTICE),
        "the poisoned project file must have been read and refused, and the refusal \
         said so; stderr was {stderr:?} — silent here means the file was never \
         reached, so the test above proves nothing"
    );
}

/// The notice is one line per piece of news, not one per loader call.
///
/// The settings chain is read repeatedly inside one command (`SettingsPaths`
/// resolution, the sandbox/env passes, this report), so a report that printed
/// per call would put the same three lines on stderr several times over and make
/// the surface unreadable — which is the same reason
/// `config::report_config_messages` deduplicates.
#[test]
fn a_refusal_is_reported_once_per_run() {
    let dir = with_project_settings("{}");
    let (_, stderr) = permissions(dir.path(), BOGUS_INLINE);
    let count = stderr.matches(SKIPPED_NOTICE).count();
    assert_eq!(
        count, 1,
        "the skip notice fired {count} times in one run; stderr was:\n{stderr}"
    );
    let field_lines = stderr.matches(BOGUS_FIELD_PATH).count();
    assert_eq!(
        field_lines, 1,
        "the same field error was repeated {field_lines} times; stderr was:\n{stderr}"
    );
}

/// The report's own bytes are not the channel for this news.
///
/// `permissions_report_fixture.rs` compares stdout against captured shapes; if
/// the notice were printed there, every one of those tests would drift on a
/// refusal, and a script that reads the report would see lines it cannot parse
/// as `field: value`.
#[test]
fn the_report_stdout_shape_is_untouched_by_a_refusal() {
    let dir = with_project_settings("{}");
    let (clean, _) = permissions(dir.path(), r#"{"permissions":{"deny":["Read"]}}"#);
    let (poisoned, _) = permissions(dir.path(), BOGUS_INLINE);
    let lines = |report: &str| report.lines().count();
    assert_eq!(
        lines(&clean),
        lines(&poisoned),
        "a refusal changed the number of report lines — the two runs differ only in \
         whether a document was merged, so the shape must be identical:\nCLEAN\n{clean}\nPOISONED\n{poisoned}"
    );
    // Every line the report *values* on is `field: value`; the only lines without
    // a colon are its two headers, and a refusal must not add a third.
    fn headers(report: &str) -> Vec<&str> {
        report.lines().filter(|line| !line.contains(": ")).collect()
    }
    assert_eq!(
        headers(&clean),
        headers(&poisoned),
        "a refusal changed the report's non-`field: value` lines"
    );
}
