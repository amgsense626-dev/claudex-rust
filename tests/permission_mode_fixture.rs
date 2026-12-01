//! Binary-surface coverage for the `settings.permissions.defaultMode` gap —
//! lane r57-defmode.
//!
//! ## What this file is for
//!
//! `permissions.defaultMode` is validated by the settings schema
//! (`rust/config.rs`, against `PERMISSION_MODES`, with its own tip in
//! `validation_tip`) and then read by nobody: `resolve_permission_mode`
//! (`rust/main.rs`) takes only `disableBypassPermissionsMode` out of the
//! `permissions` block. A user who writes `{"permissions":{"defaultMode":
//! "acceptEdits"}}` is schema-checked on that key and then silently ignored.
//!
//! That gap already had two disclosures elsewhere, and both of them state it as
//! a fact about the resolver — so this file's job is to keep the disclosure true,
//! and to say plainly what it would take to close the gap:
//!
//!   * `claudex permissions --help` (`rust/commands.rs`) says the key "is not
//!     applied by the resolver at all";
//!   * `tests/permissions_report_fixture.rs::
//!     settings_default_mode_is_not_reported_because_the_resolver_does_not_apply_it`
//!     asserts `plan mode: false` for a document that asks for plan.
//!
//! Those two are the reason this lane does NOT wire the key, and the reason is
//! measured, not argued. A probe that pushed the settings mode into the
//! resolver's ordered chain (first, via `PermissionMode::parse`) was run. It
//! turned the report test red — `permissions_report_fixture` failed with
//! `plan mode: true` against the asserted `false` — and it turned the help text
//! into a lie WITHOUT any test noticing, because the string at `commands.rs` is
//! pinned by `tests/cli_extension_help_fixture.rs` as TEXT, not as a claim about
//! behaviour, so it stays green while the sentence it quotes becomes false. That
//! asymmetry is the whole argument: half of a wrong wire's damage is invisible to
//! the suite. Landing it correctly means changing the resolver, the help text and
//! that report assertion in one commit. A settings-chosen mode that decides
//! whether edits auto-apply is a widening change, and per the wave rule the
//! narrow direction wins when the widening cannot be landed whole.
//!
//! ## Why these assertions are shaped the way they are
//!
//! The naive version of this file asserts `mode == default` and calls it a pin.
//! That test is vacuous twice over: it cannot tell "ignored" from "honoured and
//! the answer happened to be default", and it goes red the moment anyone fixes
//! the gap correctly, which teaches the next lane to delete it. So each test here
//! is anchored on a control that MOVES:
//!
//!   * `the_report_is_mode_sensitive_so_the_controls_below_are_not_vacuous`
//!     establishes that the surface these tests read is genuinely driven by the
//!     resolved permission mode — `--dangerously-skip-permissions` flips
//!     `write`/`process` from `ask` to `allow` and `Bash`/`Edit`/`Write` with
//!     them. Captured from the built binary, not derived from `apply_mode`.
//!     Without that, every "nothing moved" below would be meaningless.
//!   * `a_schema_default_mode_leaves_the_report_exactly_where_no_default_mode_left_it`
//!     then compares full stdout, all five schema spellings, against the control.
//!     Byte equality is the strongest available statement of "ignored": it also
//!     excludes the partial-wire failure where the mode changes but a count
//!     quietly moves too.
//!   * `the_project_scope_default_mode_is_ignored_like_the_inline_one` rules out
//!     the benign explanation — that only the `--settings` overlay is ignored
//!     while a real `.claude/settings.json` works. It is the documented user path.
//!   * `claude_code_remote_cannot_be_told_apart_from_local_on_this_key` pins the
//!     third item in the legacy chain (`permissionSetup.ts:748-759`): under
//!     `CLAUDE_CODE_REMOTE` a non-allowlisted settings mode is IGNORED, because
//!     `bypassPermissions` would otherwise silently grant full access in a remote
//!     environment. Today Rust agrees with legacy's OUTCOME for every mode —
//!     remote grants nothing that local withheld — but only because the key is
//!     unread. This test records that agreement and its actual cause, so the next
//!     lane cannot mistake it for a ported guard.
//!
//! ## What is NOT covered here, and why
//!
//! * Precedence (settings vs `--permission-mode` vs `--dangerously-skip-permissions`)
//!   is pinned in the resolver's own unit tests in `rust/main.rs`. It is not
//!   driven from here because the report surface reads `permissions`, and a
//!   session flag on a service command is IGNORED by the subcommand's action
//!   (legacy's shape — `--permission-mode acceptEdits permissions` dispatches the
//!   verb and never reaches the resolver), so the pairing cannot show precedence
//!   through that verb. `--dangerously-skip-permissions` is likewise inert there;
//!   the mode-sensitivity control below uses it only because it needs a flag that
//!   does not change parsing. Other verbs behave the same way — this says nothing
//!   about them, only that the report surface cannot show the pairing.
//! * "The value is validated" is NOT re-asserted as a working control. It is not
//!   one, on this path: `--settings` with a rejected document is refused WHOLE and
//!   silently — `effective_policy_settings` (`rust/commands.rs`) keeps
//!   `load_settings_with_errors(..).settings` and drops the `.errors`, so
//!   `{"permissions":{"defaultMode":"bogus"}}`, `{"permissions":{"allow":["not a
//!   rule!!!"]}}` and `{"permissions":{"disableBypassPermissionsMode":"bogus"}}`
//!   all exit 0 with zero bytes on stderr (measured). What IS asserted is the
//!   user-visible consequence, in
//!   `an_invalid_default_mode_silently_disables_its_own_sibling_deny_rule`: adding
//!   a rejected `defaultMode` takes a valid `deny:["Read"]` in the same document
//!   from `denied rules: 1` to `0`, quietly. That test pins the DEFECT and is
//!   meant to break when it is fixed; the validation logic itself is covered
//!   elsewhere by `config::tests::enum_errors_list_every_allowed_value_and_carry_a_tip`,
//!   so nothing here claims the validator is wrong — only that this one call site
//!   throws away what it produces.
//! * The `logEvent('tengu_ccr_unsupported_default_mode_ignored')` half of legacy's
//!   remote arm is deliberately not ported and not asserted: analytics is settled
//!   INERT BY PARITY, so an emitting side effect would be the divergence.

use std::process::Command;

/// The five spellings the settings schema accepts — the list
/// `config::PERMISSION_MODES` holds, which mirrors legacy's
/// `EXTERNAL_PERMISSION_MODES` (`src/types/permissions.ts:16-22`). Not the CLI
/// parser's set: that one also takes `accept-edits`/`bypass-permissions`/`dont-ask`.
///
/// Restated rather than imported, because this crate is bin-only (no `[lib]` in
/// `Cargo.toml`), so an integration test has no path to `config::PERMISSION_MODES`.
/// The unit side (`main.rs::permission_mode_resolution_tests::settings_modes`) DOES
/// read the real constant, so a schema change is caught there; what this list can
/// drift into is a fixture that quietly tests five names the schema no longer has.
const SCHEMA_MODES: [&str; 5] = [
    "acceptEdits",
    "bypassPermissions",
    "default",
    "dontAsk",
    "plan",
];

/// Run the binary with both config scopes pointed at fresh empty directories.
///
/// `SettingsPaths::resolve` reads `CLAUDEX_CONFIG_DIR` for the user scope and
/// `CLAUDE_CONFIG_DIR` for the legacy scope, so an inherited value from the
/// developer's shell would silently add rules to the CONTROL arm and make every
/// comparison below vacuous. `NODE_ENV` is removed for the same reason.
///
/// `env` entries are appended last so a caller can add `CLAUDE_CODE_REMOTE`.
fn claudex(dir: &std::path::Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_claudex"));
    command
        .current_dir(dir)
        .env("CLAUDEX_CONFIG_DIR", dir.join("claudex-home"))
        .env("CLAUDE_CONFIG_DIR", dir.join("legacy-home"))
        .env_remove("NODE_ENV")
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let out = command.output().expect("the claudex binary runs");
    assert!(
        out.status.success(),
        "argv {args:?} env {env:?} exited {}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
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

/// The control that makes every "nothing moved" below meaningful.
///
/// The report's shape comes from `Permissions::apply_mode(resolved_mode)`
/// (`rust/main.rs`), so it IS a function of the resolved mode. Here that is shown
/// rather than assumed: bypass flips three baselines and three per-tool
/// decisions. These exact strings were captured from the built binary before the
/// assertion was written.
#[test]
fn the_report_is_mode_sensitive_so_the_controls_below_are_not_vacuous() {
    let dir = with_project_settings("{}");
    let plain = claudex(dir.path(), &["permissions"], &[]);
    let bypass = claudex(
        dir.path(),
        &["--dangerously-skip-permissions", "permissions"],
        &[],
    );

    assert_eq!(field(&plain, "write"), "write: ask");
    assert_eq!(field(&plain, "process"), "process: ask");
    assert_eq!(field(&bypass, "write"), "write: allow");
    assert_eq!(field(&bypass, "process"), "process: allow");
    assert_eq!(
        field(&bypass, "read"),
        field(&plain, "read"),
        "read is allow both ways"
    );
    for tool in ["Bash", "Edit", "Write"] {
        assert_eq!(field(&plain, tool), format!("{tool}: ask"));
        assert_eq!(field(&bypass, tool), format!("{tool}: allow"));
    }
    assert_ne!(plain, bypass, "the surface must be able to move");
}

/// Every schema mode leaves the report byte-identical to the control.
///
/// Byte equality, not a single field: a half-wire that set the mode but let a
/// count drift would pass a `plan mode:` check and fail this one. The modes are
/// chosen to include two that WOULD be visible if they were honoured — `plan`
/// (flips `plan mode:` and adds plan denials) and `dontAsk` (flips `dont ask:`) —
/// so this is not a test of a surface that cannot express the difference.
#[test]
fn a_schema_default_mode_leaves_the_report_exactly_where_no_default_mode_left_it() {
    let dir = with_project_settings("{}");
    let control = claudex(dir.path(), &["permissions"], &[]);
    assert_eq!(field(&control, "plan mode"), "plan mode: false");
    assert_eq!(field(&control, "dont ask"), "dont ask: false");

    for mode in SCHEMA_MODES {
        let settings = format!(r#"{{"permissions":{{"defaultMode":"{mode}"}}}}"#);
        let report = claudex(dir.path(), &["--settings", &settings, "permissions"], &[]);
        assert_eq!(
            report, control,
            "defaultMode {mode:?} moved the report, so the gap is partly closed and \
             every disclosure of it is now false"
        );
    }
}

/// The same answer through the file a user would actually edit.
///
/// This excludes the benign reading of the previous test — that only the
/// `--settings` overlay ignores the key while project settings work. A `deny`
/// rule in the very same document IS applied (`denied rules: 1`, `Read: deny`),
/// so the document is being read; only this one key is inert.
#[test]
fn the_project_scope_default_mode_is_ignored_like_the_inline_one() {
    let control_dir = with_project_settings(r#"{"permissions":{"deny":["Read"]}}"#);
    let control = claudex(control_dir.path(), &["permissions"], &[]);
    assert_eq!(field(&control, "denied rules"), "denied rules: 1");
    assert_eq!(field(&control, "Read"), "Read: deny");

    for mode in SCHEMA_MODES {
        let json = format!(r#"{{"permissions":{{"deny":["Read"],"defaultMode":"{mode}"}}}}"#);
        let dir = with_project_settings(&json);
        let report = claudex(dir.path(), &["permissions"], &[]);
        assert_eq!(
            report,
            control,
            "project-scope defaultMode {mode:?} moved the report (or the deny rule \
             stopped applying): {}",
            field(&report, "denied rules")
        );
    }
}

/// Remote agrees with legacy's outcome for every settings mode, and this says
/// why that is NOT the ported guard.
///
/// Legacy ignores a non-allowlisted settings `defaultMode` under
/// `CLAUDE_CODE_REMOTE` (`permissionSetup.ts:748-759`). The two arms of this test
/// are split because they are different kinds of pin, and mixing them would make
/// one of them a lie about a future wire:
///
///   * NOT allowlisted (`bypassPermissions`, `dontAsk`) — compared against the
///     no-settings control. Legacy's guard ignores these remotely, and Rust
///     ignores every mode while the key is unread, so the two agree today. This
///     assertion is written to survive a correct wire: honour the key WITHOUT
///     porting the guard and `bypassPermissions` reaches the report remotely,
///     which is precisely the hole legacy closed ("bypassPermissions would
///     otherwise silently grant full access in a remote environment").
///   * Allowlisted (`acceptEdits`, `plan`, `default`) — compared against the SAME
///     settings run locally, because legacy applies these remotely exactly as it
///     does locally. Asserting them against the no-settings control would be
///     wrong: it would go red for a correct wire, which is the mistake this split
///     exists to avoid.
#[test]
fn claude_code_remote_cannot_be_told_apart_from_local_on_this_key() {
    let dir = with_project_settings("{}");
    let local_control = claudex(dir.path(), &["permissions"], &[]);

    for mode in ["bypassPermissions", "dontAsk"] {
        let settings = format!(r#"{{"permissions":{{"defaultMode":"{mode}"}}}}"#);
        let remote = claudex(
            dir.path(),
            &["--settings", &settings, "permissions"],
            &[("CLAUDE_CODE_REMOTE", "1")],
        );
        assert_eq!(
            remote, local_control,
            "defaultMode {mode:?} under CLAUDE_CODE_REMOTE granted something local \
             withheld — the remote allowlist at permissionSetup.ts:748-759 must be \
             ported in the same commit that honours the key"
        );
    }

    for mode in ["acceptEdits", "plan", "default"] {
        let settings = format!(r#"{{"permissions":{{"defaultMode":"{mode}"}}}}"#);
        let remote = claudex(
            dir.path(),
            &["--settings", &settings, "permissions"],
            &[("CLAUDE_CODE_REMOTE", "1")],
        );
        let local = claudex(dir.path(), &["--settings", &settings, "permissions"], &[]);
        assert_eq!(
            remote, local,
            "defaultMode {mode:?} IS supported by CLAUDE_CODE_REMOTE, so remote and \
             local must resolve it identically"
        );
    }

    // The env var is not inert on this surface in general, so the equality above
    // is not a coincidence of a flag nothing reads: `CLAUDE_CODE_REMOTE` truthy
    // is consumed by the gate resolution in `rust/commands.rs`. Only the MODE
    // half has no consumer. Assert the variable itself is accepted (trim +
    // lowercase in {1,true,yes,on}) by checking a second truthy spelling behaves
    // the same as `1`.
    let second = claudex(
        dir.path(),
        &[
            "--settings",
            r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
            "permissions",
        ],
        &[("CLAUDE_CODE_REMOTE", " TRUE ")],
    );
    assert_eq!(second, local_control);
}

/// A `defaultMode` the schema rejects silently disables the VALID rules sitting
/// next to it in the same document, with nothing said anywhere.
///
/// This is a GAP pin, like `adding_a_settings_default_mode_changes_no_existing_outcome`
/// in `main.rs`, and it is meant to break when the defect is fixed: it asserts the
/// wrong behaviour that exists today, not a behaviour worth preserving. The
/// measurement is the whole point — `deny:["Read"]` works on its own
/// (`the_settings_overlay_itself_is_honoured`, `denied rules: 1`), and adding a
/// nonsense `defaultMode` to the same document takes it to `denied rules: 0` while
/// the run still exits 0 with **zero bytes on stderr** (measured).
///
/// The mechanism is two halves that only meet here:
///   * `load_settings_with_errors` (`config.rs:4188-4193`) validates the inline
///     `--settings` document and, on `Err`, pushes the errors and does NOT merge it.
///     Refusing a document that fails its own schema is defensible, and is what
///     legacy does.
///   * `effective_policy_settings` (`commands.rs:3966-3975`) then keeps
///     `load_settings_with_errors(..).settings` and drops the `.errors`, so the
///     refusal is never printed. Legacy surfaces validation as a warning.
/// The user-visible result is a deny rule that stops working because of a typo in a
/// different key — fail-silent, the same family as a path spelling that quietly
/// disables a rule. Both files are off-limits to this lane, so it is pinned here and
/// handed on in `.lane/next-site.md`.
#[test]
fn an_invalid_default_mode_silently_disables_its_own_sibling_deny_rule() {
    let dir = with_project_settings("{}");

    let valid = claudex(
        dir.path(),
        &[
            "--settings",
            r#"{"permissions":{"deny":["Read"]}}"#,
            "permissions",
        ],
        &[],
    );
    assert_eq!(field(&valid, "denied rules"), "denied rules: 1");
    assert_eq!(field(&valid, "Read"), "Read: deny");

    // Same document, plus a mode the schema rejects.
    let poisoned = claudex(
        dir.path(),
        &[
            "--settings",
            r#"{"permissions":{"deny":["Read"],"defaultMode":"bogus"}}"#,
            "permissions",
        ],
        &[],
    );
    assert_eq!(
        field(&poisoned, "denied rules"),
        "denied rules: 0",
        "the invalid document must still be refused whole, or this pin needs re-reading"
    );
    assert_eq!(
        field(&poisoned, "Read"),
        "Read: allow",
        "a deny rule the user can see in their settings file is inert here — which is \
         the defect this test exists to make loud when someone fixes it"
    );
}
/// The gap is confined to this one key: a sibling key in the same block, and a
/// rule array in the same block, both still work through `--settings`.
///
/// Without this, "defaultMode does nothing" could be read as "the overlay does
/// nothing", which would be a different — and much larger — defect.
#[test]
fn the_settings_overlay_itself_is_honoured() {
    let dir = with_project_settings("{}");
    let control = claudex(dir.path(), &["permissions"], &[]);

    let with_deny = claudex(
        dir.path(),
        &[
            "--settings",
            r#"{"permissions":{"deny":["Read"]}}"#,
            "permissions",
        ],
        &[],
    );
    assert_eq!(field(&with_deny, "denied rules"), "denied rules: 1");
    assert_eq!(field(&with_deny, "Read"), "Read: deny");
    assert_ne!(with_deny, control, "the overlay must be able to move it");

    // And the documented bypass disabler in the SAME block reaches the resolver:
    // it is the one key of `permissions` that `resolve_permission_mode` reads.
    let disabled = claudex(
        dir.path(),
        &[
            "--settings",
            r#"{"permissions":{"disableBypassPermissionsMode":"disable"}}"#,
            "--dangerously-skip-permissions",
            "permissions",
        ],
        &[],
    );
    assert_eq!(
        field(&disabled, "write"),
        "write: ask",
        "a disabled bypass must fall back to the default baselines"
    );
    // `permissions_command` uses only `mode.mode` and drops the resolver's
    // notification, so the observable difference of a disabled bypass is the
    // baseline itself — asserted above — and not a line on either stream.
    assert_eq!(
        field(&disabled, "Read"),
        field(&control, "Read"),
        "falling back to default must not also change the per-tool decision"
    );
}
