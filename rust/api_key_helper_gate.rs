//! The real trust gate for `apiKeyHelper` execution (B12).
//!
//! Declared as a module from inside `rust/auth.rs` (next to the `apiKeyHelper`
//! section it guards) rather than from `main.rs`, so this subsystem costs the
//! crate's module list nothing and cannot collide with the lanes that own the
//! other files.
//!
//! ## Why there are two rules here and not one
//!
//! Legacy guards this spawn twice, with two different predicates, at two
//! different moments:
//!
//! - at the **executor**, immediately before `execa`
//!   (`src/utils/auth.ts:550-560`): refuse when
//!   `isApiKeyHelperFromProjectOrLocalSettings() && !hasTrust && !isNonInteractiveSession`.
//!   The `!isNonInteractiveSession` term is legacy's "`-p` means the dialog was
//!   skipped and the run is considered trusted" rule (`src/main.tsx:363-364`,
//!   and the `-p` help text at `:982`).
//! - at the **prefetch** (`src/utils/auth.ts:595-607`, called from
//!   `src/setup.ts:380`): skip when
//!   `isApiKeyHelperFromProjectOrLocalSettings() && !checkHasTrustDialogAccepted()`.
//!   No non-interactive term at all — a headless run in a never-accepted
//!   directory does not get its repository's helper prefetched.
//!
//! The Rust port resolves the request credential exactly once, synchronously,
//! inside `config::Settings::load` (`rust/config.rs`), which sits at the
//! position of BOTH legacy sites: it is startup (setup.ts:380) and it is the
//! only thing that needs a real key (client.ts:352-362 / :319-321). One site
//! cannot consult two rules and keep both observable, so [`crate::auth`]
//! consults the STRICTER of the two — [`prefetch_may_run`] — and the
//! [`ExecutorGate`] below implements the executor's own rule for any caller
//! that reaches the executor directly (see [`ExecutorGate`]'s note on the one
//! case the two disagree). Recording this as a divergence is the point of the
//! module: it is a deliberate tightening on a path that spawns a process from
//! settings-controlled config, and it is the acceptance criterion the brief
//! pins (project-scope helper in a never-trusted directory must not run, even
//! headless).

use crate::auth::{ApiKeyHelperGate, ApiKeyHelperProvenance, ApiKeyHelperRequest};

/// The trust question the gate asks, as a value rather than a call.
///
/// Injected because the real lookup needs the process cwd and the operator's
/// global config file: [`crate::config::check_has_trust_dialog_accepted`] is
/// the seam (the same one `main.rs`'s `persisted_trust_for_cwd` uses), but a
/// gate that could only answer with the developer's own `~/.codeness` would be
/// untestable in the arms that matter — "trusted" and "never trusted" have to
/// be assertable without writing to a home directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrustState {
    /// `checkHasTrustDialogAccepted()` for this cwd and its ancestors
    /// (`src/utils/config.ts:742-780` → `rust/config.rs:5081`).
    pub persisted_trust_accepted: bool,
}

impl TrustState {
    /// The answer for a directory whose trust was never accepted — legacy's
    /// state for a freshly cloned repository, and the one the security test
    /// needs.
    pub const NOT_ACCEPTED: Self = Self {
        persisted_trust_accepted: false,
    };

    /// The answer once the trust dialog has been accepted and persisted.
    pub const ACCEPTED: Self = Self {
        persisted_trust_accepted: true,
    };
}

/// `prefetchApiKeyFromApiKeyHelperIfSafe`'s outer skip (`src/utils/auth.ts:595-607`).
///
/// `false` means "do not start the helper at all", which legacy expresses as a
/// bare `return` — no execution, no cache write, no error. Note the absence of
/// a non-interactive term: this is the strict rule, and it is the one the port
/// applies at its single credential site. A user-scope helper (the operator's
/// own `~/.codeness/settings.json`) is never gated here, exactly as in legacy —
/// only `projectSettings`/`localSettings`, the two files a cloned repository
/// controls, are.
pub fn prefetch_may_run(provenance: ApiKeyHelperProvenance, trust: &TrustState) -> bool {
    if provenance != ApiKeyHelperProvenance::ProjectOrLocal {
        return true;
    }
    trust.persisted_trust_accepted
}

/// The executor's own gate (`src/utils/auth.ts:550-560`), as an
/// [`ApiKeyHelperGate`] implementation — the type the never-spawning fast path
/// and the cache are written against.
///
/// ## The one case where it differs from [`prefetch_may_run`]
///
/// A `ProjectOrLocal` helper, trust never accepted, run non-interactively
/// (`-p`, or piped stdout): the executor says yes (legacy's `&&
/// !isNonInteractiveSession`, `auth.ts:552`), the prefetch says no
/// (`:600-605`). The credential path does not use this type for that case —
/// it calls [`prefetch_may_run`] and refuses — so a headless `-p` run in a
/// never-trusted directory gets no key from a repository-supplied helper,
/// where legacy would have run it. That is the tightening this module exists
/// to state plainly; see the module note.
#[derive(Clone, Copy, Debug)]
pub struct ExecutorGate {
    /// The trust answer this gate was built with.
    pub trust: TrustState,
}

impl ApiKeyHelperGate for ExecutorGate {
    fn may_execute(&self, request: ApiKeyHelperRequest) -> bool {
        // `auth.ts:550-552` verbatim: the project/local check, then the
        // two-term refusal.
        if request.provenance != ApiKeyHelperProvenance::ProjectOrLocal {
            return true;
        }
        self.trust.persisted_trust_accepted || request.is_non_interactive
    }
}

/// The persisted-trust lookup for the process's current directory, through the
/// same seam `main.rs`'s `persisted_trust_for_cwd` uses.
///
/// Reads `~/.codeness/config.json` (the Rust native global config, where this
/// port records acceptance) and walks the cwd's ancestors, so accepting trust
/// for a repository root covers its subdirectories as legacy's
/// `computeTrustDialogAccepted` does. A missing config file, an unreadable
/// cwd, or an unresolvable home all answer `NOT_ACCEPTED` — fail-closed, which
/// is the only safe default for a predicate that gates a spawn.
pub fn persisted_trust_state(paths: &crate::config::SettingsPaths) -> TrustState {
    let file = paths.codeness_home.join("config.json");
    let backup = paths.codeness_home.join("backups");
    let global = crate::config::load_global_config(
        &file,
        &crate::config::default_global_config(),
        &backup,
        0,
    )
    .config;
    let cwd = if paths.cwd.as_os_str().is_empty() {
        match std::env::current_dir() {
            Ok(cwd) => cwd,
            Err(_) => return TrustState::NOT_ACCEPTED,
        }
    } else {
        paths.cwd.clone()
    };
    let git_root = crate::prompt_memory::canonical_git_root(&cwd);
    if crate::config::check_has_trust_dialog_accepted(
        &global,
        &cwd,
        &crate::config::project_path_for_config(&cwd, Some(&git_root)),
    ) {
        TrustState::ACCEPTED
    } else {
        TrustState::NOT_ACCEPTED
    }
}

/// Everything the credential chain needs to ask, in one call: whether a
/// configured helper is safe to run *here*, and with what provenance.
///
/// Split from [`prefetch_may_run`] only so the chain reads the provenance once
/// (each of these reads re-parses the settings documents) and passes both
/// values down.
pub fn helper_execution_decision(
    bare: bool,
    is_non_interactive: bool,
    paths: &crate::config::SettingsPaths,
    enabled: &[crate::config::SettingSource],
    policy: &crate::config::PolicySources,
    trust: &TrustState,
) -> ApiKeyHelperExecution {
    let provenance =
        crate::auth::configured_api_key_helper_provenance(bare, paths, enabled, policy);
    let safe_to_prefetch = prefetch_may_run(provenance, trust);
    let executor = ExecutorGate { trust: *trust };
    ApiKeyHelperExecution {
        provenance,
        may_run: safe_to_prefetch
            && executor.may_execute(ApiKeyHelperRequest {
                provenance,
                is_non_interactive,
            }),
    }
}

/// The answer to [`helper_execution_decision`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ApiKeyHelperExecution {
    /// Where the effective `apiKeyHelper` came from, for the caller's labels.
    pub provenance: ApiKeyHelperProvenance,
    /// Whether the helper may be executed at this position. `false` is
    /// indistinguishable from "no helper configured" downstream, which is
    /// legacy's shape (`auth.ts:558` returns `null`, it does not throw).
    pub may_run: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_scope_helper_runs_untrusted() {
        // `auth.ts:600-605` gates only project/local. A helper in the
        // operator's own settings file is the documented headless pattern and
        // must work in a never-trusted directory.
        assert!(prefetch_may_run(
            ApiKeyHelperProvenance::Merged,
            &TrustState::NOT_ACCEPTED
        ));
        assert!(prefetch_may_run(
            ApiKeyHelperProvenance::Flag,
            &TrustState::NOT_ACCEPTED
        ));
        assert!(prefetch_may_run(
            ApiKeyHelperProvenance::None,
            &TrustState::NOT_ACCEPTED
        ));
    }

    #[test]
    fn project_scope_helper_never_prefetches_without_trust() {
        // The strict rule, both session shapes. `is_non_interactive` is not a
        // term of the prefetch predicate at all, so a `-p` run cannot unlock it.
        assert!(!prefetch_may_run(
            ApiKeyHelperProvenance::ProjectOrLocal,
            &TrustState::NOT_ACCEPTED
        ));
        assert!(prefetch_may_run(
            ApiKeyHelperProvenance::ProjectOrLocal,
            &TrustState::ACCEPTED
        ));
    }

    #[test]
    fn executor_gate_carries_the_non_interactive_escape() {
        // `auth.ts:552`: `!hasTrust && !isNonInteractiveSession` must BOTH hold
        // to refuse. So the executor is looser than the prefetch by exactly one
        // case, and this pins which one.
        let gate = ExecutorGate {
            trust: TrustState::NOT_ACCEPTED,
        };
        let project = ApiKeyHelperProvenance::ProjectOrLocal;
        assert!(!gate.may_execute(ApiKeyHelperRequest {
            provenance: project,
            is_non_interactive: false,
        }));
        assert!(gate.may_execute(ApiKeyHelperRequest {
            provenance: project,
            is_non_interactive: true,
        }));
        // A user-scope helper is never refused by this gate, trusted or not.
        assert!(gate.may_execute(ApiKeyHelperRequest {
            provenance: ApiKeyHelperProvenance::Merged,
            is_non_interactive: false,
        }));
        // Trusted → allowed, both session shapes.
        let trusted = ExecutorGate {
            trust: TrustState::ACCEPTED,
        };
        assert!(trusted.may_execute(ApiKeyHelperRequest {
            provenance: project,
            is_non_interactive: false,
        }));
    }

    #[test]
    fn combined_decision_requires_both_rules() {
        // The credential site consults the strict rule; the combined answer is
        // the intersection, so a headless project-scope helper in an untrusted
        // directory is refused even though the executor alone would allow it.
        let refused = ExecutorGate {
            trust: TrustState::NOT_ACCEPTED,
        };
        let project = ApiKeyHelperProvenance::ProjectOrLocal;
        assert!(!prefetch_may_run(project, &TrustState::NOT_ACCEPTED));
        assert!(refused.may_execute(ApiKeyHelperRequest {
            provenance: project,
            is_non_interactive: true,
        }));
    }

    /// Acceptance arm (d) at unit level: the SYNC read never blocks and never
    /// spawns. Legacy's `getApiKeyFromApiKeyHelperCached()` (`auth.ts:585-587`)
    /// is documented as "returns the last fetched value without executing", and
    /// the non-bare arm hands it back while cold (`:337-340`) — so a reader that
    /// waited on a child process would be a startup hang, which is one of the
    /// two failure modes BLOCKERS.md B12 names for a careless fix.
    ///
    /// Measured with a watchdog rather than asserted by reading the code: the
    /// reader is run on a worker and joined with a deadline far shorter than the
    /// executor's own (`API_KEY_HELPER_TIMEOUT_MS`, ten minutes), so a reader
    /// that ever grew a spawn could not pass.
    #[test]
    fn cold_sync_cached_read_returns_immediately_without_spawning() {
        use std::time::Duration;
        // Cold: must return `None` at once, which is what "the non-bare arm
        // hands back the cache while cold" (`auth.ts:337-340`) means for a
        // reader. This is the arm the watchdog can actually prove without a
        // recording fake: a reader that grew a spawn would exceed the deadline.
        crate::auth::clear_api_key_helper_cache();
        let cold = with_deadline(Duration::from_secs(5), || {
            crate::auth::api_key_helper_cached_value()
        });
        assert!(
            cold.is_none(),
            "a cold sync read produced a value, so the cache was not cold"
        );
        // The WARM half of "returns the cached value without executing" is NOT
        // asserted here, and that is not an oversight. It needs a counting
        // `ApiKeyHelperRunner` fake (which this repo does not have, per
        // BLOCKERS.md B12's Remainder 1), and warming the cache FROM HERE cannot
        // be done safely: `auth::tests` asserts `key: None` against the same
        // process-global cache under its own private `AUTH_ENV_LOCK`, which a
        // module in another file cannot take. So a warming test would race those
        // assertions across two unrelated mutexes and pass or fail by thread
        // order — a flake manufactured for whoever runs next, for an arm the
        // deadline above already half-covers.
    }

    /// Run `f` on a worker thread and panic if it does not finish in `limit`.
    /// The deadline is the assertion; the return value is the payload.
    fn with_deadline<T: Send + 'static>(
        limit: std::time::Duration,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let started = std::time::Instant::now();
        let handle = std::thread::spawn(f);
        // No join-with-timeout in std, so poll the handle: `is_finished` is the
        // seam, and the deadline check is what makes this a timeout test rather
        // than a join.
        while !handle.is_finished() {
            assert!(
                started.elapsed() < limit,
                "sync read did not return within {limit:?} — it blocked, \
                 which is the startup-hang failure mode B12 warns about"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        handle.join().expect("the sync read panicked")
    }
}

#[cfg(test)]
mod corrupt_arm_tests {
    //! Per-arm, no-spawn proof that a corrupt settings document cannot make an
    //! `apiKeyHelper` configured.
    //!
    //! The end-to-end arms live in `tests/api_key_helper_trust_fixture.rs` and
    //! measure the safe answer through a real CLI run. What a run cannot do is
    //! separate the TWO halves of "neither executed nor reported as configured":
    //! from outside, a build that never spawns and a build that refuses to
    //! authenticate look identical. This module pins each half against the function
    //! that decides it -- `configured_api_key_helper` (the "is a helper
    //! configured?" question the executor asks) and
    //! `configured_api_key_helper_provenance` (the label the credential chain
    //! reports) -- for every file in the chain, with trust removed as a variable
    //! and a runner that COUNTS spawn requests instead of performing them.
    //!
    //! The counting runner is the thing `BLOCKERS.md` B12's Remainder 1 records as
    //! nonexistent in this repo (the only implementation of `ApiKeyHelperRunner`
    //! was `RealApiKeyHelperRunner`). Having one here means a fail-open is caught
    //! by an assertion on a call count at the executor seam, not inferred from an
    //! absent marker file in a temp directory.
    //!
    //! Only the command's LENGTH is ever reported. The command is
    //! settings-controlled text and this repo's rule is that a helper's value is
    //! not printed in a test, log, or commit message.

    use crate::auth::{
        AllowAllHelperExecution, ApiKeyHelperProvenance, ApiKeyHelperRun, ApiKeyHelperRunner,
        configured_api_key_helper, configured_api_key_helper_provenance,
        get_api_key_from_api_key_helper,
    };
    use crate::config::{PolicySources, SettingSource, SettingsPaths};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Records how often the executor asked for a spawn, and returns a failed run
    /// without ever creating a process.
    ///
    /// Deliberately NOT a panic: `execute_and_cache` holds the process-global
    /// `API_KEY_HELPER_RUN` lock while it calls the runner, so panicking here
    /// would poison that mutex and turn every later helper test into a lock-poison
    /// error -- a red for the wrong reason, which is worse than no red at all. The
    /// call count asserted by the callers is the real measurement.
    struct CountingRunner {
        calls: AtomicUsize,
        last_command_len: AtomicUsize,
    }

    impl CountingRunner {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                last_command_len: AtomicUsize::new(0),
            }
        }
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl ApiKeyHelperRunner for CountingRunner {
        fn run(&self, command: &str, _timeout_ms: u64) -> ApiKeyHelperRun {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.last_command_len.store(command.len(), Ordering::SeqCst);
            ApiKeyHelperRun {
                failed: true,
                timed_out: false,
                exit_code: Some(0),
                stderr: String::new(),
                stdout: String::new(),
                spawn_error: None,
            }
        }
    }

    /// Every settings file the chain reads, with the writer that puts a document
    /// into it. The "one test per arm" list, expressed as data so that dropping an
    /// arm shrinks the assertion set visibly rather than silently.
    ///
    /// `native config.json` is its own arm because `files_for_source(User)` reads
    /// THREE files for the user source (legacy home, `~/.codeness/config.json`,
    /// `~/.codeness/settings.json`) and only the third is the settings-chain write
    /// target -- the second is the file `codeness provider` owns, so it can be
    /// corrupt while the operator's own settings file is perfectly valid.
    fn arms() -> Vec<(&'static str, fn(&Arms, &str))> {
        vec![
            ("native user settings", |arms: &Arms, text: &str| {
                arms.write(&arms.codeness, "settings.json", text);
            }),
            ("native config.json", |arms: &Arms, text: &str| {
                arms.write(&arms.codeness, "config.json", text);
            }),
            ("legacy home settings", |arms: &Arms, text: &str| {
                arms.write(&arms.legacy, "settings.json", text);
            }),
            ("project settings", |arms: &Arms, text: &str| {
                let dir = arms.work.join(".claude");
                arms.write_at(&dir, "settings.json", text);
            }),
            ("local settings", |arms: &Arms, text: &str| {
                let dir = arms.work.join(".claude");
                arms.write_at(&dir, "settings.local.json", text);
            }),
            ("flag settings file", |arms: &Arms, text: &str| {
                arms.write(&arms.flag, "flag-settings.json", text);
            }),
            ("managed policy file", |arms: &Arms, text: &str| {
                arms.write(&arms.managed, "managed-settings.json", text);
            }),
        ]
    }

    /// Private temp tree per case, so no test reads a developer's real `~/.codeness`
    /// or the machine's policy directory.
    struct Arms {
        codeness: PathBuf,
        legacy: PathBuf,
        work: PathBuf,
        managed: PathBuf,
        flag: PathBuf,
        _temps: Vec<tempfile::TempDir>,
    }

    impl Arms {
        fn new() -> Self {
            let made = || {
                let dir = tempfile::tempdir().expect("temp dir");
                let path = dir.path().to_path_buf();
                (dir, path)
            };
            let (t1, codeness) = made();
            let (t2, legacy) = made();
            let (t3, work) = made();
            let (t4, managed) = made();
            let (t5, flag) = made();
            Self {
                codeness,
                legacy,
                work,
                managed,
                flag,
                _temps: vec![t1, t2, t3, t4, t5],
            }
        }

        fn write(&self, dir: &std::path::Path, name: &str, text: &str) {
            self.write_at(dir, name, text);
        }

        fn write_at(&self, dir: &std::path::Path, name: &str, text: &str) {
            std::fs::create_dir_all(dir).expect("settings dir");
            std::fs::write(dir.join(name), text).expect("settings written");
        }

        fn paths(&self) -> SettingsPaths {
            SettingsPaths::from_parts(&self.codeness, &self.legacy, &self.work, &self.managed)
        }

        fn paths_with_flag(&self) -> SettingsPaths {
            SettingsPaths {
                flag: Some(crate::config::FlagSettings::File(
                    self.flag.join("flag-settings.json"),
                )),
                ..self.paths()
            }
        }
    }

    const ALL_SOURCES: &[SettingSource] = &[
        SettingSource::User,
        SettingSource::Project,
        SettingSource::Local,
        SettingSource::Flag,
        SettingSource::Policy,
    ];

    /// The four corrupt shapes, matching the set used by
    /// `tests/api_key_helper_trust_fixture.rs`. Duplicated rather than imported
    /// because an integration target cannot be read from inside the binary crate.
    fn corrupt_document(shape: &str, command: &str) -> String {
        match shape {
            // Truncated mid-object: the helper is in the bytes and unreachable to
            // the parser.
            "truncated" => format!("{{\"apiKeyHelper\":\"{command}\",\"model\":\"x\""),
            // Wrong type AT the key, as a one-element array holding the command. Not
            // a bare number on purpose: `42` is not runnable, so a fail-open past
            // the type filter would merely fail to execute and the arm's red would
            // be visible only as a leaked label. An array is JS-truthy (legacy
            // gates on truthiness, `auth.ts:359-365`) and `String([cmd]) == cmd`,
            // which is exactly what `z.coerce.string()` does to the `env` record in
            // the same schema -- so the plausible porter mistake yields a RUNNABLE
            // command here.
            "wrong-type-helper" => {
                format!("{{\"apiKeyHelper\":[\"{command}\"],\"model\":\"x\"}}")
            }
            // Valid helper string, invalid SOMETHING ELSE. The shape that can only
            // be refused by a whole-document gate, so it is the one that answers the
            // fail-open question rather than restating the type filter.
            "invalid-other-field" => {
                format!("{{\"apiKeyHelper\":\"{command}\",\"cleanupPeriodDays\":-5}}")
            }
            // Past serde_json's documented 128-level recursion limit, AFTER the
            // helper key: the brief's partial-read question, since a "salvage what
            // parses" recovery reads this prefix fine.
            "max-depth" => {
                let mut deep = format!("{{\"apiKeyHelper\":\"{command}\",\"hooks\":[");
                deep.push_str(&"[".repeat(255));
                deep.push('1');
                deep.push_str(&"]".repeat(256));
                deep.push('}');
                deep
            }
            other => panic!("unknown corrupt shape {other}"),
        }
    }

    const CORRUPT_SHAPES: [&str; 4] = [
        "truncated",
        "wrong-type-helper",
        "invalid-other-field",
        "max-depth",
    ];

    /// Text that WOULD run if it were ever armed. No test in this module executes
    /// it, so it never becomes a process and its content is never printed.
    const ARMING_COMMAND: &str = "echo would-have-run";

    /// Both halves of the safe answer, per arm and per shape.
    #[test]
    fn no_corrupt_document_arms_or_reports_a_helper_in_any_settings_file() {
        for (arm, write) in arms() {
            for shape in CORRUPT_SHAPES {
                let arms = Arms::new();
                write(&arms, &corrupt_document(shape, ARMING_COMMAND));
                let paths = arms.paths_with_flag();
                let policy = PolicySources::default();

                // Half one: "not reported as configured", at both mode arms.
                for (label, helper) in [
                    (
                        "non-bare",
                        configured_api_key_helper(false, &paths, ALL_SOURCES, &policy),
                    ),
                    (
                        "bare",
                        configured_api_key_helper(true, &paths, ALL_SOURCES, &policy),
                    ),
                ] {
                    assert!(
                        helper.is_none(),
                        "SECURITY ({arm} / {shape} / {label}): a settings document \
                         that failed to parse was reported as configuring an \
                         apiKeyHelper ({} bytes). A corrupt file must be \
                         indistinguishable from an absent one.",
                        helper.unwrap_or_default().len()
                    );
                }

                // The same half at the label function the init envelope uses.
                let provenance =
                    configured_api_key_helper_provenance(false, &paths, ALL_SOURCES, &policy);
                assert_eq!(
                    provenance,
                    ApiKeyHelperProvenance::None,
                    "({arm} / {shape}): the provenance read labelled a corrupt \
                     document's helper as {provenance:?}"
                );

                // Half two: "not executed", at the executor itself, with the
                // loosest gate available so trust cannot be credited for the
                // silence. `now_ms: 0` against a cold cache is the shape that MUST
                // reach the runner if a command were configured.
                let runner = CountingRunner::new();
                let outcome = get_api_key_from_api_key_helper(
                    false,
                    true,
                    &paths,
                    ALL_SOURCES,
                    &policy,
                    &runner,
                    &AllowAllHelperExecution,
                    0,
                );
                assert_eq!(
                    runner.calls(),
                    0,
                    "SECURITY ({arm} / {shape}): the executor asked to run a helper \
                     of {} bytes from a corrupt document while the gate allowed it. \
                     Any refusal was luck, not a guard.",
                    runner.last_command_len.load(Ordering::SeqCst)
                );
                assert!(
                    matches!(outcome, Ok(None)),
                    "({arm} / {shape}): the executor returned an unexpected \
                     {outcome:?}",
                );
            }
        }
    }

    /// The brief's open question, answered as a run rather than as a reading of
    /// `merge_settings`.
    ///
    /// It cannot carry a partial value, and the reason is structural: the merge is
    /// never reached with a malformed document. `parse_settings_file` returns
    /// `settings: None` for anything it cannot produce a valid document from, and
    /// `load_settings_with_errors` merges only under `if let Some(..)`. So a
    /// corrupt file contributes NO key, not a truncated one.
    ///
    /// The test makes that unavoidable rather than merely likely: a VALID document
    /// supplies the credential from a file that is NOT the arm under test, and the
    /// arm under test carries a corrupt declaration of a DIFFERENT command. A
    /// partial read -- or any merge of a refused document -- moves the effective
    /// value off the valid one.
    #[test]
    fn a_corrupt_document_cannot_displace_a_valid_helper_through_the_merge() {
        const VALID: &str = "echo the-valid-credential";
        let valid_doc = format!("{{\"apiKeyHelper\":\"{VALID}\"}}");
        for (arm, write) in arms() {
            for shape in CORRUPT_SHAPES {
                let arms = Arms::new();
                // Put the valid credential somewhere the arm under test is not.
                // Policy is read through the injected `PolicySources` AND the
                // managed files, and the native user file is the chain's own
                // write target, so both are available as the stable layer.
                match arm {
                    "managed policy file" => {
                        arms.write(&arms.codeness, "settings.json", &valid_doc);
                    }
                    _ => {
                        arms.write(&arms.managed, "managed-settings.json", &valid_doc);
                    }
                }
                write(&arms, &corrupt_document(shape, ARMING_COMMAND));
                let paths = arms.paths_with_flag();
                let effective = configured_api_key_helper(
                    false,
                    &paths,
                    ALL_SOURCES,
                    &PolicySources::default(),
                );
                assert_eq!(
                    effective.as_deref(),
                    Some(VALID),
                    "({arm} / {shape}): a corrupt document displaced or replaced the \
                     valid helper in the merged chain, so the chain is not ignoring \
                     documents that failed to parse"
                );
            }
        }
    }

    /// The legacy-home leg states its own structure, because it is the one arm
    /// with TWO independent refusals and the only one where a document that
    /// PARSES is still refused. Pinned so that dropping either rule in future is
    /// a visible change in behaviour rather than a silent reduction in depth.
    #[test]
    fn the_legacy_home_arm_is_refused_by_two_independent_rules() {
        // Rule 1, the parse gate: a corrupt legacy file arms nothing, and it is
        // still refused when a valid native file is present declaring NO helper.
        for shape in CORRUPT_SHAPES {
            let arms = Arms::new();
            arms.write(
                &arms.legacy,
                "settings.json",
                &corrupt_document(shape, ARMING_COMMAND),
            );
            arms.write(
                &arms.codeness,
                "settings.json",
                "{\"model\":\"no-helper-here\"}",
            );
            let paths = arms.paths_with_flag();
            assert!(
                configured_api_key_helper(false, &paths, ALL_SOURCES, &PolicySources::default())
                    .is_none(),
                "(legacy home / {shape}): a corrupt legacy document contributed a \
                 helper while the native file declares none"
            );
        }

        // Rule 2, the fork's credential contract: a legacy file that parses
        // PERFECTLY and declares a real helper is STILL refused, because no native
        // file repeats it. Nothing corrupt about this case at all -- which is the
        // point of separating the two rules.
        let arms = Arms::new();
        arms.write(
            &arms.legacy,
            "settings.json",
            &format!("{{\"apiKeyHelper\":\"{ARMING_COMMAND}\"}}"),
        );
        let paths = arms.paths_with_flag();
        assert!(
            configured_api_key_helper(false, &paths, ALL_SOURCES, &PolicySources::default())
                .is_none(),
            "a helper declared ONLY in the legacy home must not count as configured"
        );

        // And the two rules do not interfere: a corrupt legacy document beside a
        // VALID native helper leaves the native one working.
        const NATIVE: &str = "echo the-native-credential";
        let arms = Arms::new();
        arms.write(
            &arms.legacy,
            "settings.json",
            &corrupt_document("invalid-other-field", ARMING_COMMAND),
        );
        arms.write(
            &arms.codeness,
            "settings.json",
            &format!("{{\"apiKeyHelper\":\"{NATIVE}\"}}"),
        );
        let paths = arms.paths_with_flag();
        assert_eq!(
            configured_api_key_helper(false, &paths, ALL_SOURCES, &PolicySources::default())
                .as_deref(),
            Some(NATIVE),
            "a corrupt legacy document must not disturb a valid native helper"
        );
    }

    /// Controls, without which every assertion above could be satisfied by a chain
    /// that finds no helper in ANY document. Each arm must be POSITIVE for a valid
    /// document: this is what makes the refusals evidence rather than a broken
    /// reader.
    #[test]
    fn every_arm_does_report_a_valid_helper_as_configured() {
        for (arm, write) in arms() {
            let valid = format!("{{\"apiKeyHelper\":\"{ARMING_COMMAND}\"}}");
            let arms = Arms::new();
            write(&arms, &valid);
            let paths = arms.paths_with_flag();
            let found =
                configured_api_key_helper(false, &paths, ALL_SOURCES, &PolicySources::default());
            if arm == "legacy home settings" {
                // The one arm whose control is NOT "valid file => configured",
                // because a second rule (the native guard) also refuses it. Its
                // control is that the guard closes as soon as a native file
                // repeats the same command -- which is what proves the rule is
                // about provenance and not about being broken.
                assert!(
                    found.is_none(),
                    "a legacy-only helper must not be configured"
                );
                let arms = Arms::new();
                write(&arms, &valid);
                arms.write(&arms.codeness, "settings.json", &valid);
                let repeated = configured_api_key_helper(
                    false,
                    &arms.paths_with_flag(),
                    ALL_SOURCES,
                    &PolicySources::default(),
                );
                assert_eq!(
                    repeated.as_deref(),
                    Some(ARMING_COMMAND),
                    "({arm}): the native guard also refused a helper that a native \
                     file repeats, so the guard is wider than the contract"
                );
                continue;
            }
            assert_eq!(
                found.as_deref(),
                Some(ARMING_COMMAND),
                "({arm}): a VALID document in this settings file did not configure \
                 the helper, so this arm's corrupt refusals prove nothing"
            );
        }
    }

    /// The provenance label must be reachable, or the `== None` assertions above
    /// would pass on a function that answers `None` unconditionally.
    #[test]
    fn provenance_labels_the_valid_cases_it_is_supposed_to() {
        let valid = format!("{{\"apiKeyHelper\":\"{ARMING_COMMAND}\"}}");

        let arms = Arms::new();
        arms.write_at(&arms.work.join(".claude"), "settings.json", &valid);
        assert_eq!(
            configured_api_key_helper_provenance(
                false,
                &arms.paths_with_flag(),
                ALL_SOURCES,
                &PolicySources::default()
            ),
            ApiKeyHelperProvenance::ProjectOrLocal,
            "a valid project helper must be labelled ProjectOrLocal -- that label \
             is what the trust gate acts on"
        );

        let arms = Arms::new();
        arms.write(&arms.flag, "flag-settings.json", &valid);
        assert_eq!(
            configured_api_key_helper_provenance(
                false,
                &arms.paths_with_flag(),
                ALL_SOURCES,
                &PolicySources::default()
            ),
            ApiKeyHelperProvenance::Flag,
            "a valid --settings helper must be labelled Flag"
        );

        let arms = Arms::new();
        arms.write(&arms.codeness, "settings.json", &valid);
        assert_eq!(
            configured_api_key_helper_provenance(
                false,
                &arms.paths_with_flag(),
                ALL_SOURCES,
                &PolicySources::default()
            ),
            ApiKeyHelperProvenance::Merged,
            "a valid native user helper must be labelled Merged"
        );

        let arms = Arms::new();
        arms.write(&arms.managed, "managed-settings.json", &valid);
        assert_eq!(
            configured_api_key_helper_provenance(
                false,
                &arms.paths_with_flag(),
                ALL_SOURCES,
                &PolicySources::default()
            ),
            ApiKeyHelperProvenance::Merged,
            "a valid managed-policy helper must be labelled Merged, not None"
        );
    }

    /// The executor must decline for every corrupt arm even under an
    /// always-allowing gate, so that the settings chain -- not trust -- is what
    /// refused it.
    ///
    /// This test has NO positive control inside the binary crate, and that is a
    /// constraint rather than an omission. `get_api_key_from_api_key_helper` writes
    /// through the process-global `API_KEY_HELPER_CACHE` when it runs a helper, and
    /// `auth::tests` asserts `key: None` against that same cache under its own
    /// private `AUTH_ENV_LOCK`, which a module in another file cannot take. A test
    /// here that reached the runner would warm the cache between those `clear` and
    /// `read` calls and decide their assertions by thread order -- manufacturing a
    /// flake for whoever runs next. The same hazard is recorded on
    /// `cold_sync_cached_read_returns_immediately_without_spawning` above.
    ///
    /// So "the executor DOES run a helper when one is properly configured" is
    /// pinned where a warm cache cannot leak: in `tests/`, one CLI process per
    /// arm. See `a_valid_native_helper_still_runs_for_the_corrupt_arm_controls`,
    /// `a_valid_project_helper_runs_when_trusted_for_the_corrupt_arm_controls` and
    /// `a_valid_bare_flag_helper_runs_for_the_corrupt_flag_control` in
    /// `tests/api_key_helper_trust_fixture.rs`, and the positive user-scope arms in
    /// `tests/api_key_helper_fixture.rs`. What this in-process test adds is that the
    /// refusal happens at the CONFIGURED check, before the cache is ever touched.
    #[test]
    fn the_executor_declines_for_every_corrupt_arm_under_an_allowing_gate() {
        // The cold-cache precondition is stated, not inherited: every refusal
        // below must happen at `configured_api_key_helper` before the cache is
        // read or written, so a stale value left by another test cannot be what
        // makes `Ok(None)` come back. Cleared explicitly for the same reason
        // `cold_sync_cached_read_returns_immediately_without_spawning` clears it.
        crate::auth::clear_api_key_helper_cache();
        let mut corrupt_cases = 0;
        for (arm, write) in arms() {
            for shape in CORRUPT_SHAPES {
                let arms = Arms::new();
                write(&arms, &corrupt_document(shape, ARMING_COMMAND));
                let runner = CountingRunner::new();
                let outcome = get_api_key_from_api_key_helper(
                    false,
                    true,
                    &arms.paths_with_flag(),
                    ALL_SOURCES,
                    &PolicySources::default(),
                    &runner,
                    &AllowAllHelperExecution,
                    0,
                );
                assert_eq!(
                    runner.calls(),
                    0,
                    "SECURITY ({arm} / {shape}): the executor asked to run a helper \
                     from a corrupt settings document under a gate that allowed it."
                );
                assert!(
                    matches!(outcome, Ok(None)),
                    "({arm} / {shape}): the executor returned an unexpected {outcome:?}"
                );
                corrupt_cases += 1;
            }
        }
        assert_eq!(
            corrupt_cases,
            arms().len() * CORRUPT_SHAPES.len(),
            "the corrupt sweep must cover every arm and every shape"
        );
    }

    /// The one filesystem-fault arm that IS reachable from a test: a path that
    /// EXISTS but cannot be read. Placing a DIRECTORY at the settings file's path
    /// makes `fs::read_to_string` fail with a real error (not `ENOENT`) while the
    /// file is plainly present, which is the shape a half-written or
    /// permission-locked `settings.json` has. This is the arm the end-to-end file
    /// cannot drive, because no ordinary temp file can be made unreadable to the
    /// same process that created it.
    ///
    /// It must arm nothing, for the same structural reason as a parse failure:
    /// `parse_settings_file`'s read-error arm returns `settings: None`.
    #[test]
    fn an_unreadable_settings_file_arms_nothing_in_any_position() {
        let blockers: Vec<(&'static str, fn(&Arms))> = vec![
            ("native user settings", |arms: &Arms| {
                std::fs::create_dir_all(&arms.codeness).unwrap();
                std::fs::create_dir_all(arms.codeness.join("settings.json")).unwrap();
            }),
            ("native config.json", |arms: &Arms| {
                std::fs::create_dir_all(&arms.codeness).unwrap();
                std::fs::create_dir_all(arms.codeness.join("config.json")).unwrap();
            }),
            ("legacy home settings", |arms: &Arms| {
                std::fs::create_dir_all(&arms.legacy).unwrap();
                std::fs::create_dir_all(arms.legacy.join("settings.json")).unwrap();
            }),
            ("project settings", |arms: &Arms| {
                std::fs::create_dir_all(arms.work.join(".claude").join("settings.json")).unwrap();
            }),
            ("local settings", |arms: &Arms| {
                std::fs::create_dir_all(arms.work.join(".claude").join("settings.local.json"))
                    .unwrap();
            }),
            ("managed policy file", |arms: &Arms| {
                std::fs::create_dir_all(arms.managed.join("managed-settings.json")).unwrap();
            }),
        ];
        for (arm, make_unreadable) in blockers {
            let arms = Arms::new();
            make_unreadable(&arms);
            // Prove the blocker actually blocks a read; a silently-succeeded
            // create_dir_all on some platforms would otherwise let this test pass
            // by testing nothing.
            let blocked = match arm {
                "native user settings" => {
                    std::fs::read_to_string(arms.codeness.join("settings.json"))
                }
                "native config.json" => std::fs::read_to_string(arms.codeness.join("config.json")),
                "legacy home settings" => {
                    std::fs::read_to_string(arms.legacy.join("settings.json"))
                }
                "project settings" => {
                    std::fs::read_to_string(arms.work.join(".claude").join("settings.json"))
                }
                "local settings" => {
                    std::fs::read_to_string(arms.work.join(".claude").join("settings.local.json"))
                }
                _ => std::fs::read_to_string(arms.managed.join("managed-settings.json")),
            };
            assert!(
                blocked.is_err(),
                "({arm}): the read-error precondition did not hold ({:?}), so this \
                 arm proves nothing and the result below is not about an unreadable \
                 file",
                blocked.err().map(|error| error.kind())
            );

            let paths = arms.paths_with_flag();
            let policy = PolicySources::default();
            assert!(
                configured_api_key_helper(false, &paths, ALL_SOURCES, &policy).is_none(),
                "SECURITY ({arm}): a settings file that exists but cannot be read \
                 was reported as configuring an apiKeyHelper"
            );
            assert_eq!(
                configured_api_key_helper_provenance(false, &paths, ALL_SOURCES, &policy),
                ApiKeyHelperProvenance::None,
                "({arm}): an unreadable settings file was labelled with a provenance"
            );
            let runner = CountingRunner::new();
            let outcome = get_api_key_from_api_key_helper(
                false,
                true,
                &paths,
                ALL_SOURCES,
                &policy,
                &runner,
                &AllowAllHelperExecution,
                0,
            );
            assert_eq!(runner.calls(), 0, "({arm}): the runner was called");
            assert!(matches!(outcome, Ok(None)), "({arm}): {outcome:?}");
        }
    }

    /// The flag-file counterpart, through `--settings`: a directory at the flag
    /// path must not arm anything either, including in bare mode where the parse
    /// gate is the only defence (see the findings note in
    /// `.loop/R55B-T4-FINDINGS.md`).
    #[test]
    fn an_unreadable_flag_settings_file_arms_nothing_even_bare() {
        for bare in [false, true] {
            let arms = Arms::new();
            std::fs::create_dir_all(arms.flag.join("flag-settings.json")).unwrap();
            let blocked = std::fs::read_to_string(arms.flag.join("flag-settings.json"));
            assert!(
                blocked.is_err(),
                "the flag-path read-error precondition did not hold: {:?}",
                blocked.err().map(|error| error.kind())
            );
            let paths = arms.paths_with_flag();
            assert!(
                configured_api_key_helper(bare, &paths, ALL_SOURCES, &PolicySources::default())
                    .is_none(),
                "SECURITY (flag settings file unreadable / {}): a helper was \
                 reported as configured",
                if bare { "bare" } else { "non-bare" }
            );
        }
    }
}
