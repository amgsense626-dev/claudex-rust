//! The two permission reports must be ONE report, and this file is the only place
//! that compares them.
//!
//! ## What was wrong
//!
//! `codeness permissions` (`commands::permissions_command`) printed
//! `summary()` **and** `effective_report()`. The interactive `/permissions` arm
//! (`main.rs`, `handle_action`'s `slash::Action::Permissions`) printed
//! `summary()` alone — on a value built by the same `crate::tool_permissions`. So a
//! user who wrote `{"permissions":{"deny":["Read"]}}` and asked the question in the
//! session saw `read: allow` and `denied rules: 1` and nothing else: the shape
//! cannot express a name-scoped rule (the deny is answered at legacy's step 1a,
//! `permissions.ts:1078-1089`, long before the category baseline is consulted at
//! step 3), which is the entire reason `Permissions::effective_report`
//! (`permissions.rs:2933`) exists. Same policy, two renderings, and no test
//! comparing them — so they had already drifted once: `r58-secfix` (`24a243d`)
//! added refused-document reporting to the verb path only.
//!
//! ## This is not a parity fix, and cannot be
//!
//! Both surfaces are Rust inventions. `permissions` is one of the nine commands
//! r55c-verbs classified as invented, and legacy's interactive `/permissions` opens
//! a TUI dialog (`src/commands/permissions/index.ts`) rather than printing a report.
//! There is therefore **no legacy byte string to match on either side**, and
//! chasing one would be the wrong target. The right target is internal consistency:
//! one resolver, one report shape, everywhere the question is asked. That is what
//! this file pins.
//!
//! ## What is allowed to differ, and why it is not a rendering gap
//!
//! The two processes advertise different tool universes, because
//! `ToolRegistry::open` (`main.rs:4438`) gates on `!options.print`:
//!
//!   * `/permissions` is reachable in a piped run (`-p`), where legacy's
//!     `isTodoV2Enabled()` world removes the `TaskCreate`/`TaskGet`/`TaskList`/
//!     `TaskUpdate` quartet;
//!   * the verb never runs with `-p` — `validation.rs:299-334` refuses a service
//!     command combined with a session-operation flag — so its registry always has
//!     the quartet.
//!
//! So `known tools: 21` vs `25` and those four per-tool rows are the resolver's
//! *input* legitimately differing, not its output. Equalising them would make one
//! surface describe tools the session it belongs to cannot call, i.e. it would be a
//! report that reads safer or looser than enforcement. Every assertion below
//! therefore compares the two reports **modulo exactly that documented delta**, and
//! fails on any line outside it.
//!
//! The delta is a `-p` artefact: the same arm reached from a terminal
//! (`main.rs:783`, the other `dispatch_with_plugins` call site) has `options.print`
//! false, which is what the verb always has, so by that gate the two should agree
//! byte-for-byte. That is an INFERENCE from `main.rs:4438`, not a measurement — the
//! terminal route needs a pty this fixture cannot give it, so nothing here proves
//! it. What is measured is the `-p` route and the exact size of its delta.
//!
//! ## Anti-vacuity
//!
//! "Both reports match" is also what two identically-broken surfaces look like, so
//! [`a_settings_rule_moves_both_reports_the_same_way`] drives the SAME document
//! through both surfaces twice — with and without the rule — and requires the rule's
//! outcome to APPEAR, identically, on both. That test fails if either surface stops
//! reading settings, which is the failure mode the comparison alone cannot see.
//!
//! ## Mutation proof
//!
//! Revert the `main.rs` arm to a bare `println!("{}", permissions.summary())` and
//! [`the_slash_report_carries_the_per_tool_block_the_verb_reports`] goes red naming
//! `slash /permissions` as the surface missing the block; the byte comparison in
//! [`the_two_reports_differ_only_by_the_interactive_tool_gate`] goes red with the
//! whole `Effective per-tool decisions` block listed as an unexplained difference.

use std::process::Command;

/// The four tools the print-mode session removes and the verb never sees removed
/// (`tools::TODO_V2_TOOL_NAMES`). The whole tolerance of this file is this list
/// plus the one count line that reports it, so a new gate — or a removed one —
/// turns these tests red instead of quietly widening what is excused.
const PRINT_GATED_TOOLS: &[&str] = &["TaskCreate", "TaskGet", "TaskList", "TaskUpdate"];

/// Header of the block whose absence was the defect. Named by constant so the
/// assertions fail on the *data*, not on a string that drifted.
const EFFECTIVE_HEADER: &str = "Effective per-tool decisions";

/// A dead base URL, so nothing here can reach a provider even if the slash arm
/// stopped answering locally, and a fixture key, so startup completes far enough
/// to reach `handle_action` at all. `--api-format openai` keeps it off the
/// Anthropic route entirely.
const NEUTRAL_ARGS: &[&str] = &[
    "--api-format",
    "openai",
    "--base-url",
    "http://127.0.0.1:1",
    "--model",
    "render-parity-fixture",
];

/// Run the real binary. Both config scopes point at fresh empty directories
/// because `SettingsPaths::resolve` reads `CODENESS_CONFIG_DIR` for the user scope
/// and `CLAUDE_CONFIG_DIR` for the legacy scope: an inherited value would add the
/// developer's own rules — and their own validation errors — to every arm here.
/// `NODE_ENV` is removed rather than overridden; `context.rs` suppresses meta
/// context under `NODE_ENV=test`, which changes the request wire shape and is
/// irrelevant to these assertions but must not be an invisible input.
fn run(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_codeness"))
        .current_dir(dir)
        .env("CODENESS_CONFIG_DIR", dir.join("codeness-home"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-home"))
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("CODENESS_API_KEY", "render-parity-key")
        .env_remove("NODE_ENV")
        .env_remove("CLAUDE_CODE_ENABLE_TASKS")
        .args(args)
        .output()
        .expect("the codeness binary runs")
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The `permissions` verb: a standalone, non-session process.
fn verb(dir: &std::path::Path) -> String {
    let out = run(dir, &["permissions"]);
    assert!(
        out.status.success(),
        "`codeness permissions` exited {}: stderr {}",
        out.status,
        stderr(&out)
    );
    stdout(&out)
}

/// argv for the slash arm: the neutral provider flags plus `-p /permissions`.
///
/// `/permissions` is only reachable here through a piped session — the terminal
/// route (`main.rs:783`) needs a pty, which a test cannot give it.
fn slash_argv() -> Vec<&'static str> {
    let mut argv = NEUTRAL_ARGS.to_vec();
    argv.extend(["-p", "/permissions"]);
    argv
}

/// The slash arm: `/permissions` inside a piped (`-p`) session, which is the only
/// route to `handle_action` that a test can drive without a terminal.
///
/// Asserts the run printed a report at all. If the arm ever stopped resolving
/// locally, `/permissions` would fall through to the provider and this fixture
/// would otherwise be comparing an error message with a report.
fn slash(dir: &std::path::Path) -> String {
    let out = run(dir, &slash_argv());
    let text = stdout(&out);
    assert!(
        out.status.success() && text.contains("Permissions\n"),
        "`codeness -p /permissions` did not print the report (exit {}, stdout {text:?}, \
         stderr {}); the slash arm must answer locally, not fall through to the provider",
        out.status,
        stderr(&out)
    );
    text
}

/// A project directory whose `.claude/settings.json` contains `json` — the
/// document both surfaces load through the settings chain.
fn with_project_settings(json: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join(".claude")).expect("project .claude dir");
    std::fs::write(dir.path().join(".claude/settings.json"), json).expect("write settings");
    dir
}

fn field(report: &str, name: &str) -> String {
    report
        .lines()
        .find(|line| line.starts_with(&format!("{name}: ")))
        .unwrap_or_else(|| panic!("no {name:?} line in report:\n{report}"))
        .to_owned()
}

/// The verb's report with the print-gated tools removed, so it is comparable to a
/// `-p` session's. Returns the report and the names dropped — the latter so a test
/// can prove the tolerance was actually exercised rather than silently empty.
fn strip_print_gate(report: &str) -> (Vec<String>, Vec<String>) {
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for line in report.lines() {
        match PRINT_GATED_TOOLS
            .iter()
            .find(|tool| line.starts_with(&format!("{tool}: ")))
        {
            Some(tool) => dropped.push((*tool).to_owned()),
            None => kept.push(line.to_owned()),
        }
    }
    (kept, dropped)
}

/// THE COMPARISON. Everything the two reports say must be the same, except the
/// documented print-mode tool gate — and the `known tools:` count, which is that
/// same gate expressed as a number.
///
/// Anything else is a rendering divergence and this fails, naming both surfaces.
#[test]
fn the_two_reports_differ_only_by_the_interactive_tool_gate() {
    for (label, doc) in [
        ("no rules", r#"{}"#),
        (
            "a deny rule",
            r#"{"permissions":{"deny":["Read"],"ask":["Bash"],"allow":["Write"]}}"#,
        ),
        (
            // The r58-secfix refused-document case: the whole document is dropped
            // by the loader, so the report must show the rule as inert.
            "a refused document",
            r#"{"permissions":{"deny":["Read"],"defaultMode":"bogus"}}"#,
        ),
        (
            "restriction by flag-shaped settings",
            r#"{"permissions":{"deny":["Bash","PowerShell","Glob"]}}"#,
        ),
    ] {
        let dir = with_project_settings(doc);
        let verb_report = verb(dir.path());
        let slash_report = slash(dir.path());

        // Tolerance, stated as data: the four print-gated rows are removed from the
        // verb side, and the count that reports them is checked arithmetically below.
        // Nothing else is excused anywhere in this file.
        let (verb_body, dropped) = strip_print_gate(&verb_report);
        let slash_body: Vec<String> = slash_report.lines().map(str::to_owned).collect();
        assert!(
            !dropped.is_empty(),
            "[{label}] the print-gate tolerance excused nothing — either the gate \
             changed or these two surfaces now advertise the same universe, and this \
             file's header needs re-reading. Dropped tools: {dropped:?}"
        );
        assert_eq!(
            dropped.len(),
            PRINT_GATED_TOOLS.len(),
            "[{label}] expected exactly the {PRINT_GATED_TOOLS:?} quartet to be the \
             difference between a `-p` session and the verb, got {dropped:?}"
        );

        // `known tools:` is the gate expressed as a number, so it is not required to
        // match; the delta is pinned to the rows excluded instead, so a count that
        // moved for any other reason fails here rather than being papered over.
        let count = |report: &str| -> usize {
            field(report, "known tools")
                .split_once(": ")
                .and_then(|(_, value)| value.trim().parse().ok())
                .unwrap_or_else(|| panic!("[{label}] no parseable `known tools:` line"))
        };
        let without_count = |lines: &[String]| -> Vec<String> {
            lines
                .iter()
                .filter(|line| !line.starts_with("known tools: "))
                .cloned()
                .collect()
        };
        let verb_body = without_count(&verb_body);
        let slash_body = without_count(&slash_body);
        assert_eq!(
            count(&verb_report).checked_sub(count(&slash_report)),
            Some(dropped.len()),
            "[{label}] the `known tools:` delta is not exactly the \
             {PRINT_GATED_TOOLS:?} gate: verb {}, slash {}, {} row(s) excluded",
            count(&verb_report),
            count(&slash_report),
            dropped.len()
        );

        let diff: Vec<String> = verb_body
            .iter()
            .zip(slash_body.iter())
            .filter(|(left, right)| left != right)
            .map(|(left, right)| format!("verb: {left:?}  slash: {right:?}"))
            .collect();
        let tail: Vec<String> = if verb_body.len() != slash_body.len() {
            let (long, short, long_surface) = if verb_body.len() > slash_body.len() {
                (&verb_body, &slash_body, "codeness permissions")
            } else {
                (&slash_body, &verb_body, "slash /permissions")
            };
            long[short.len()..]
                .iter()
                .map(|line| format!("only in {long_surface}: {line:?}"))
                .collect()
        } else {
            Vec::new()
        };
        assert!(
            diff.is_empty() && tail.is_empty(),
            "[{label}] the two permission reports render differently:\n{}\n{}",
            diff.join("\n"),
            tail.join("\n"),
        );
    }
}

/// The defect, stated as the outcome it hid.
///
/// This is the assertion that fails if the `main.rs` arm goes back to a bare
/// `summary()`, and it names which surface is at fault.
#[test]
fn the_slash_report_carries_the_per_tool_block_the_verb_reports() {
    let dir = with_project_settings(r#"{"permissions":{"deny":["Read"]}}"#);
    let verb_report = verb(dir.path());
    let slash_report = slash(dir.path());

    assert!(
        verb_report.contains(EFFECTIVE_HEADER),
        "surface `codeness permissions` lost the per-tool block; the report is back to \
         shape-only: {verb_report:?}"
    );
    assert!(
        slash_report.contains(EFFECTIVE_HEADER),
        "surface `slash /permissions` (main.rs, `slash::Action::Permissions`) does not \
         print the per-tool block — it is rendering `summary()` alone again, which is \
         the under-report this fix removed: a `deny: [\"Read\"]` rule showed the user \
         `read: allow` and nothing else. Slash report: {slash_report:?}"
    );
    // And the block must say the thing the shape cannot.
    assert_eq!(
        field(&slash_report, "Read"),
        "Read: deny",
        "slash /permissions has the header but not the outcome"
    );
    assert_eq!(field(&verb_report, "Read"), "Read: deny");
    // The shape line that started the confusion is unchanged on BOTH surfaces, so
    // the fix reports the rule rather than correcting the baseline.
    assert_eq!(field(&slash_report, "read"), "read: allow");
    assert_eq!(field(&verb_report, "read"), "read: allow");
}

/// Anti-vacuity: the match is a match because both surfaces read the same settings
/// chain, not because both ignore it.
///
/// Removing `tool_permissions` from either call site makes one side's output stop
/// moving here, which also invalidates the byte comparison above.
#[test]
fn a_settings_rule_moves_both_reports_the_same_way() {
    let without = with_project_settings("{}");
    let with = with_project_settings(r#"{"permissions":{"deny":["Read"],"ask":["Bash"]}}"#);

    let baseline = (verb(without.path()), slash(without.path()));
    let treated = (verb(with.path()), slash(with.path()));

    for (surface, before, after) in [
        ("codeness permissions", &baseline.0, &treated.0),
        ("slash /permissions", &baseline.1, &treated.1),
    ] {
        assert_eq!(
            field(before, "Read"),
            "Read: allow",
            "{surface} starts denied"
        );
        assert_eq!(field(before, "Bash"), "Bash: ask", "{surface}");
        assert_eq!(
            field(after, "Read"),
            "Read: deny",
            "{surface} ignores the deny rule"
        );
        assert_eq!(field(after, "denied rules"), "denied rules: 1", "{surface}");
        // `Bash` is already `ask` from the mode baseline, so the grant/ask bucket
        // count is the observable that proves the `ask` rule was read at all.
        assert_eq!(field(after, "ask rules"), "ask rules: 1", "{surface}");
    }
    assert_ne!(
        field(&baseline.0, "Read"),
        field(&treated.0, "Read"),
        "the control is inert: the rule changed nothing on the verb surface, so every \
         comparison in this file is vacuous"
    );
}

/// [`slash_argv`] with the project source switched off, so the same document that
/// produced `Read: deny` must stop producing it on BOTH surfaces.
fn isolated_slash_argv() -> Vec<&'static str> {
    let mut argv = NEUTRAL_ARGS.to_vec();
    argv.extend(["--setting-sources", "", "-p", "/permissions"]);
    argv
}

/// Source selection reaches both surfaces identically, so neither is reading a
/// settings file directly instead of through the chain.
#[test]
fn setting_source_isolation_drops_the_rule_on_both_surfaces() {
    let dir = with_project_settings(r#"{"permissions":{"deny":["Read"]}}"#);
    let plain_verb = run(dir.path(), &["permissions"]);
    let plain_slash = run(dir.path(), &slash_argv());
    assert_eq!(field(&stdout(&plain_verb), "Read"), "Read: deny");
    assert_eq!(field(&stdout(&plain_slash), "Read"), "Read: deny");

    let isolated_verb = run(dir.path(), &["--setting-sources", "", "permissions"]);
    assert!(isolated_verb.status.success(), "{}", stderr(&isolated_verb));
    let isolated_slash = run(dir.path(), &isolated_slash_argv());
    assert!(
        isolated_slash.status.success(),
        "{}",
        stderr(&isolated_slash)
    );
    assert_eq!(
        field(&stdout(&isolated_verb), "Read"),
        "Read: allow",
        "the verb saw a project rule the enabled sources exclude"
    );
    assert_eq!(
        field(&stdout(&isolated_slash), "Read"),
        "Read: allow",
        "the slash arm saw a project rule the enabled sources exclude"
    );
    assert_eq!(
        field(&stdout(&isolated_verb), "denied rules"),
        field(&stdout(&isolated_slash), "denied rules"),
    );
}

/// The refused-document case, on the report rather than on stderr.
///
/// `r58-secfix` put the disclosure on the VERB's stderr and deliberately left
/// `-p` silent (legacy's headless mode reads settings errors nowhere, and
/// `tests/api_key_helper_trust_fixture.rs` pins that). Both halves survive here:
/// the shared REPORT is still identical — the whole document is inert on both
/// surfaces — and the news is still only on the verb's stderr, which is the one
/// thing about these two surfaces that is allowed to differ outside the report.
#[test]
fn a_refused_document_is_inert_on_both_surfaces_and_the_notice_stays_off_stdout() {
    let notice = "Files with errors are skipped entirely, not just the invalid settings.";
    let dir = with_project_settings(r#"{"permissions":{"deny":["Read"],"defaultMode":"bogus"}}"#);
    let verb_report = verb(dir.path());
    let slash_report = slash(dir.path());

    for (surface, report) in [
        ("codeness permissions", &verb_report),
        ("slash /permissions", &slash_report),
    ] {
        assert_eq!(
            field(report, "denied rules"),
            "denied rules: 0",
            "{surface} applied a rule from a document the loader refused"
        );
        assert_eq!(
            field(report, "Read"),
            "Read: allow",
            "{surface} enforced a deny rule out of a refused document"
        );
        assert!(
            !report.contains(notice),
            "{surface} moved the settings refusal into the report; a script parsing \
             this output must keep parsing the same bytes"
        );
    }

    let verb_err = stderr(&run(dir.path(), &["permissions"]));
    assert!(
        verb_err.contains("permissions.defaultMode") && verb_err.contains(notice),
        "the verb's refusal disclosure regressed: stderr was {verb_err:?}"
    );
}

/// Both surfaces must still answer the question they were built to answer after
/// the alignment, with no credential material in either report.
#[test]
fn neither_report_echoes_what_it_was_not_asked_about() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join(".claude")).expect("project .claude dir");
    std::fs::write(
        dir.path().join(".claude/settings.json"),
        r#"{"permissions":{"deny":["Grep"],"env":{"API_KEY":"sk-render-parity-secret"}}}"#,
    )
    .expect("write settings");
    let verb_report = verb(dir.path());
    let slash_report = slash(dir.path());
    for (surface, report) in [
        ("codeness permissions", &verb_report),
        ("slash /permissions", &slash_report),
    ] {
        assert_eq!(field(report, "Grep"), "Grep: deny", "{surface}");
        assert!(
            !report.contains("sk-render-parity-secret"),
            "{surface} leaked a value"
        );
        assert!(
            !report.contains("API_KEY"),
            "{surface} echoed rule contents"
        );
    }
}
