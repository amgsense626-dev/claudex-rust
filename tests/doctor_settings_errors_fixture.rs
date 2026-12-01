//! `claudex doctor` must name the settings documents it refused — and
//! must be the ONLY surface on which that news appears.
//!
//! ## r83-doctor retarget (argv only; every assertion kept)
//!
//! This file used to drive `claudex doctor --details`. That flag had no legacy
//! counterpart — `grep -rn -- '--details' src/main.tsx src/commands/doctor/
//! src/screens/Doctor.tsx` is empty and `program.command('doctor')`
//! (`src/main.tsx:4352-4360`) declares no option at all — and lane r83-doctor
//! removed it. `--details` is now commander's `error: unknown option '--details'`
//! at rc 1, so this fixture's `run()` helper called the command with an argument
//! legacy's commander would have rejected.
//!
//! The retarget is argv ONLY: the helper now runs bare `claudex doctor`, which is
//! the surface legacy actually registers, and the mechanism under test is
//! unchanged — `doctor_report` reaches `SandboxSettingsViews::read` at the same
//! call site the old `doctor_details` did, and `report_sandbox_settings_refusals`
//! still prints from there. Re-measured after the retarget with the poison below:
//! rc 0, the two stderr lines, the refusals absent from stdout. No assertion was
//! relaxed, skipped or deleted; `tests/doctor_lane_r83.rs` pins the new argv
//! grammar and the report's own facts.
//!
//! ## The defect this file exists for
//!
//! `doctor_report` reaches the settings chain through
//! `SandboxSettingsViews::read`, which used to end in `.settings` and drop
//! `.errors`. A project `.claude/settings.json` containing
//! `{"permissions":{"deny":["Read"],"defaultMode":"bogus"}}` is therefore refused
//! whole-document by `config::load_settings_with_errors`, and the command the user
//! runs to ask "what is wrong with my setup" reported nothing: the document was
//! gone, and `doctor` — the one surface whose whole job is reporting problems —
//! was silent about it.
//!
//! r58-secfix closed the identical discard on the `permissions` path
//! (`commands::effective_policy_settings`, `rust/commands.rs:3974-3984`) and
//! identified this as its own second site, held unapplied
//! (`.loop/r58-lanes/SECFIX-NEXT-SITE.md` §4). This file is the gate that let it
//! be applied: it pins BOTH halves — that the doctor path now speaks, and that the
//! other consumers of the same `read` helper still say nothing.
//!
//! ## Why the doctor path is a legacy-parity site, not an extra
//!
//! Legacy's `/doctor` lists these refusals twice over, and it is the *only* place
//! outside the startup dialog where a user is told:
//!
//!   * `src/screens/Doctor.tsx:123` collects them (`const validationErrors =
//!     useSettingsErrors();`), `:134-136` filters them into
//!     `errorsExcludingMcp`, and `:351` renders
//!     `<Text bold>Invalid Settings</Text><ValidationErrorsList errors={…} />`.
//!   * `buildInstallationHealthDiagnostics` pushes
//!     ``Found invalid settings files: ${fileList}. They will be ignored.``
//!     (`src/utils/status.tsx:181-188`) — the health list `useSettingsErrors` is
//!     built on.
//!
//! All three re-read at this base rather than inherited from the handoff.
//!
//! ## Why the other three callers must stay mute, and which test holds each
//!
//! `SandboxSettingsViews::read` has four production callers, so "print from inside
//! `read`" is not a one-surface change:
//!
//!  1. `doctor_report` (reached from both `claudex doctor` and the `/doctor`
//!     slash command) — speaks now
//!     (`a_refused_document_is_named_on_doctor_details`).
//!   2. `sandbox_text_in` (`/sandbox`) — held shut.
//!   3. `sandbox_description` (`/help`, and `claudex completion`) — held shut, and
//!      this is the arm the binary can actually prove: `completion_entries` calls
//!      `command_registry::builtin_description` for every builtin, `"sandbox"`
//!      included (`command_registry.rs:107-108`), which calls `read`. That load
//!      carries the refusal, and `completion` must still emit zero bytes on stderr
//!      (`the_sandbox_and_completion_surfaces_stay_silent_about_a_refusal`).
//!   4. the session-start command catalog — `builtin_description` is also reached
//!      from `main.rs:3599` (`SystemInitFacts::collect` → `catalog_with_plugins`),
//!      i.e. inside an ordinary `-p` run. That is the same `read`, on the headless
//!      path that
//!      `tests/api_key_helper_trust_fixture.rs::a_corrupt_arm_is_indistinguishable_from_no_settings_at_all`
//!      (`:1037-1086`, stream comparison at `:1077-1083`) requires to be
//!      indistinguishable from a run with no settings at all. Surfacing from inside
//!      `read` would have broken that pin. The `completion` assertion above is the
//!      reachable proxy for it: same helper, same load, same carried `.errors`,
//!      driven through the binary without needing a mock endpoint.
//!
//! The corollary worth stating plainly: `SECFIX-NEXT-SITE.md` treats §1 (the
//! `main.rs` startup discard) and §4 (this one) as two collisions. They are one.
//! `main.rs:3599` reaches `read`, so the §4 hunk lands on the same `-p` silence that
//! §1 was rejected for. The field-carry + one-caller design exists because of that.
//!
//! ## Controls
//!
//! A valid document, an unknown top-level key (the schema is lenient/passthrough —
//! `validate_settings_for` skips keys it does not know, `rust/config.rs:3336-3339`),
//! a clean-run silence check, an exit-code check, a stdout-shape check, and a
//! once-per-run count. Without the silent arms, "print when there are errors" would
//! also be satisfied by printing always.

use std::process::Command;

/// The sentence legacy shows under its error list, verbatim
/// (`src/components/InvalidSettingsDialog.tsx:51`, re-exported as
/// `config::SETTINGS_FILE_SKIPPED_NOTICE`). Quoted rather than paraphrased so that
/// a notice which fades into "some settings had problems" fails here: that reads
/// like one key was tidied up, which is exactly as misleading as silence.
const SKIPPED_NOTICE: &str =
    "Files with errors are skipped entirely, not just the invalid settings.";

/// The poison, and the field whose value the schema rejects (`permissions.defaultMode`
/// must be one of `config::PERMISSION_MODES`, `rust/config.rs:3464-3475`).
const BOGUS_INLINE: &str = r#"{"permissions":{"deny":["Read"],"defaultMode":"bogus"}}"#;
const BOGUS_FIELD_PATH: &str = "permissions.defaultMode";

/// Run the binary with both config scopes pointed at fresh empty subdirectories of
/// `dir`, and `NODE_ENV` removed.
///
/// `SettingsPaths::resolve` reads `CLAUDEX_CONFIG_DIR` for the user scope and
/// `CLAUDE_CONFIG_DIR` for the legacy scope, so an inherited value would silently
/// add the developer's own settings — and their own validation errors — to every
/// arm below, which would make the silent arms fail for reasons that have nothing
/// to do with this fix. Same reasoning as `tests/settings_error_surfacing_fixture.rs`.
fn run(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("claudex-home"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-home"))
        .env_remove("NODE_ENV")
        .args(args);
    command.output().expect("the claudex binary runs")
}

/// A temp directory whose project `.claude/settings.json` contains `json`.
fn with_project_settings(json: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join(".claude")).expect("project .claude dir");
    std::fs::write(dir.path().join(".claude/settings.json"), json).expect("write settings");
    dir
}

/// `(stdout, stderr)` of a bare `claudex doctor` run, asserting the exit code.
///
/// The assert-success is the contract, not convenience: legacy's only rc-1 path for
/// these errors is a *human choice* in the startup dialog
/// (`InvalidSettingsDialog.tsx:59-60` → `main.tsx:2339`), which this command has no
/// analogue for. A move to rc 1 must turn THIS helper red on every test in the file
/// rather than quietly re-tint one assertion.
///
/// r83-doctor: argv is bare. It used to be `["doctor", "--details"]`, a flag
/// legacy never had; see the file header for why only the argv moved.
fn doctor(dir: &std::path::Path) -> (String, String) {
    let out = run(dir, &["doctor"]);
    assert!(
        out.status.success(),
        "a settings refusal must not change doctor's exit code: {}",
        out.status
    );
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// THE HEADLINE ASSERTION — the defect, in the shape it was measured.
///
/// MUTATION PROOF: delete the `report_sandbox_settings_refusals(&views)` call from
/// `doctor_report` (`rust/commands.rs`, in the `.map(|views| { … })` arm that feeds
/// `sandbox_enabled`) and the three `stderr` assertions below fail naming the
/// mechanism — the refusals were loaded and discarded again — which is the red this
/// fix was asked to earn.
#[test]
fn a_refused_document_is_named_on_doctor_details() {
    let dir = with_project_settings(BOGUS_INLINE);
    let (report, stderr) = doctor(dir.path());

    assert!(
        stderr.contains(BOGUS_FIELD_PATH),
        "doctor read the settings chain, refused the document, and said \
         nothing: stderr was {stderr:?}, which does not name the field \
         ({BOGUS_FIELD_PATH}) that caused the refusal"
    );
    assert!(
        stderr.contains("settings.json"),
        "the notice must carry the document, so the user can go and fix it — legacy's \
         health list names the invalid files (`status.tsx:186-188`); got {stderr:?}"
    );
    assert!(
        stderr.contains(SKIPPED_NOTICE),
        "a list of field errors reads like one key was fixed up; legacy's own words \
         about the scope of the loss ({SKIPPED_NOTICE:?}) must be there. Got {stderr:?}"
    );
    // The report itself is a machine-readable status listing; the news belongs on
    // stderr, the same split `tests/settings_error_surfacing_fixture.rs` pins for
    // `permissions`.
    assert!(
        !report.contains(SKIPPED_NOTICE),
        "the refusal leaked into doctor's stdout"
    );
}

/// CONTROL — and the collision guard. `/sandbox` and `claudex completion` must gain
/// nothing from a refusal.
///
/// With `/sandbox` hidden from human-facing advertisers (see
/// `.loop/24h-100/decisions/W2-D-sandbox.md`), `completion` no longer carries the
/// entry, so this test now proves the **structural** silence: no human-facing path
/// from `/help`/`completion` reaches `SandboxSettingsViews::read` on this host.
/// The refusal proof stays on `doctor`, which still reads the settings. `/sandbox`
/// is asserted for the `-p` dispatch arm: the platform gate returns before the
/// settings chain is read, so no new bytes are emitted.
///
/// The `builtin_description("sandbox")` getter is still exercised by
/// `command_registry::sandbox_entry_carries_the_live_status_description`, which
/// resolves the entry through the unfiltered catalog; hiding only removes the
/// human-facing advertisers.
#[test]
fn the_sandbox_and_completion_surfaces_stay_silent_about_a_refusal() {
    let dir = with_project_settings(BOGUS_INLINE);

    // NON-VACUITY, proved in this test rather than inherited from the one above.
    // `completion` and `doctor` are run by the same `run` helper — same cwd, same
    // `CLAUDEX_CONFIG_DIR`/`CLAUDE_CONFIG_DIR` — so they resolve the same
    // `SettingsPaths` and `SandboxSettingsViews::read` performs the same load. If
    // this control says the document was NOT refused here, then the silent arm below
    // would be proving nothing about a refusal, and this test fails loudly instead of
    // passing on an empty load.
    let (_, refusal_proof) = doctor(dir.path());
    assert!(
        refusal_proof.contains(SKIPPED_NOTICE),
        "the poisoned document was not refused on this path, so the silence asserted \
         below would be vacuous; doctor's stderr was {refusal_proof:?}"
    );

    let out = run(dir.path(), &["completion", "bash"]);
    assert!(out.status.success(), "completion exit {}", out.status);
    let script = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        script.contains("claudex"),
        "completion stopped emitting a script: {script:?}"
    );
    assert!(
        stderr.is_empty(),
        "`claudex completion` reaches SandboxSettingsViews::read via \
         builtin_description(\"sandbox\"), and reported the refusal from there. That \
         is the -p / /sandbox / /help blast radius SECFIX-NEXT-SITE.md §4 held back: \
         stderr was {stderr:?}"
    );
    // `/sandbox` is hidden from human-facing advertisers, so the completion
    // script must not carry it. The `builtin_description("sandbox")` reachability
    // proof now lives on the SDK init wire (see the doc comment).
    assert!(
        !script.contains("sandbox"),
        "the completion script still advertises the hidden /sandbox entry: {script:?}"
    );

    // /sandbox, same poison: no new bytes. (Platform-gated before the read on this
    // host — see the doc comment for why the arm above is the one that proves it.)
    let out = run(dir.path(), &["-p", "/sandbox"]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !stderr.contains(SKIPPED_NOTICE) && !stderr.contains(BOGUS_FIELD_PATH),
        "`/sandbox` announced a settings refusal: {stderr:?}"
    );
}

/// CONTROL — a document that validates applies and says nothing.
///
/// Without this, "print when there are errors" could be satisfied by printing
/// unconditionally, which is how a warning stops being one.
#[test]
fn a_valid_document_leaves_doctor_silent() {
    let dir = with_project_settings(r#"{"permissions":{"deny":["Read"]}}"#);
    let (report, stderr) = doctor(dir.path());
    assert!(
        report.contains("Claudex doctor: Rust CLI core is available."),
        "doctor stopped reporting: {report:?}"
    );
    assert!(
        !stderr.contains("invalid settings"),
        "a clean run complained: {stderr:?}"
    );
    assert!(
        !stderr.contains(SKIPPED_NOTICE),
        "a clean run announced a skip: {stderr:?}"
    );
}

/// CONTROL — an unknown top-level key is not an error and earns no complaint.
///
/// `validate_settings_for` only checks keys it knows, i.e. legacy's passthrough
/// schema. Making unknown keys fatal would be a far larger behaviour change than
/// surfacing a refusal, and would break forward compatibility with newer builds.
#[test]
fn an_unknown_top_level_key_earns_no_complaint_on_doctor() {
    let dir = with_project_settings(r#"{"someFutureKey":{"a":1},"permissions":{"deny":["Read"]}}"#);
    let (_report, stderr) = doctor(dir.path());
    assert!(
        !stderr.contains(SKIPPED_NOTICE),
        "an unknown top-level key was treated as a refusal: {stderr:?}"
    );
}

/// The report's own bytes do not move, whether or not a document was refused.
///
/// A refusal changes what merged, not what doctor reports about. Two lines of the
/// report echo the run's own paths (`working directory:` and `config directory:`,
/// the latter from `CLAUDEX_CONFIG_DIR`), and the two arms run in different temp
/// directories, so those two are normalised and EVERYTHING ELSE is compared exactly
/// — including the sandbox lines, which on this host do not appear at all
/// (`sandbox_doctor_section` returns `None` on an unsupported platform; cf.
/// `newest_capabilities_fixture::doctor_reports_no_sandbox_section_with_sandbox_settings_absent`).
/// So this test does not prove the doctor sandbox section behaves; it proves the
/// news stayed off stdout.
#[test]
fn the_doctor_stdout_shape_is_untouched_by_a_refusal() {
    let clean = with_project_settings(r#"{"permissions":{"deny":["Read"]}}"#);
    let poisoned = with_project_settings(BOGUS_INLINE);
    let (clean_out, _) = doctor(clean.path());
    let (poison_out, _) = doctor(poisoned.path());
    // Normalise ONLY the two path-echoing lines, so a refusal that added, removed or
    // reworded any other line still fails here.
    let normalised = |text: &str| -> Vec<String> {
        text.lines()
            .map(|line| {
                for prefix in ["working directory: ", "config directory: "] {
                    if line.starts_with(prefix) {
                        return format!("{prefix}<temp>");
                    }
                }
                line.to_owned()
            })
            .collect()
    };
    assert_eq!(
        normalised(&clean_out),
        normalised(&poison_out),
        "a refusal changed doctor's own report; the news must be stderr-only"
    );
    assert_eq!(
        clean_out.lines().count(),
        poison_out.lines().count(),
        "line counts differ though the bodies matched — trailing newline drift"
    );
}

/// One refusal is one piece of news per run, not one per loader call.
///
/// The doctor path reads the settings chain more than once (`SettingsPaths::resolve`
/// plus the sandbox views), and `report_settings_errors` deduplicates per distinct
/// set of lines for exactly that reason (`config.rs:4295-4317`).
#[test]
fn a_refusal_is_reported_once_per_doctor_run() {
    let dir = with_project_settings(BOGUS_INLINE);
    let (_, stderr) = doctor(dir.path());
    let count = stderr.matches(SKIPPED_NOTICE).count();
    assert_eq!(
        count, 1,
        "the skip notice fired {count} times in one doctor run; stderr was:\n{stderr}"
    );
    let field_lines = stderr.matches(BOGUS_FIELD_PATH).count();
    assert_eq!(
        field_lines, 1,
        "the same field error was repeated {field_lines} times; stderr was:\n{stderr}"
    );
}
