//! Workspace-trust enforcement seam: **is this workspace trusted, and may this
//! trust-sensitive action run?**
//!
//! `config::resolve_workspace_trust` answers the *startup* question — should the
//! dialog be rendered, and what happened when it was. That verdict is not itself
//! a permission: legacy never asks "is the workspace trusted?" in the abstract,
//! it asks it at each place a settings-controlled value would cause the process
//! to **execute a command** or **reach the network with project-chosen
//! credentials**, and it always adds two qualifiers that a bare boolean loses
//! ([`WorkspaceTrust`] keeps them):
//!
//! 1. **which setting source** supplied the value — only `projectSettings` and
//!    `localSettings` are gated, because those are the two files a cloned
//!    repository controls. `isApiKeyHelperFromProjectOrLocalSettings`
//!    (`src/utils/auth.ts:370-382`), `isAwsAuthRefreshFromProjectSettings`
//!    (`:395-407`), `isAwsCredentialExportFromProjectSettings` (`:420-432`),
//!    `isGcpAuthRefreshFromProjectSettings` (`:886`), and
//!    `isMcpServerFromProjectOrLocalSettings` (`src/services/mcp/headersHelper.ts:44`)
//!    are all the same two-source test. A user-scope or managed helper is never
//!    gated — exactly as in legacy.
//! 2. **whether the session is headless** — `&& !getIsNonInteractiveSession()`.
//!    Most gates carry it (`src/utils/auth.ts:552`, `:627`, `:891`, `:1010`,
//!    `src/services/mcp/headersHelper.ts:45`), which is legacy's own documented
//!    "`-p` means the dialog was skipped and the run is considered trusted"
//!    rule (`src/main.tsx:363-364`, `-p` help text at `:982`).
//!    `otelHeadersHelper` is the exception and has **no** headless escape
//!    (`src/utils/auth.ts:1793-1799`: `if (!hasTrust) return {}`), which is why
//!    the requirement is a value and not a bool.
//!
//! This module is the single place those two qualifiers, the three trust states
//! and the per-action requirement are combined, so a call site cannot pick up
//! one qualifier and drop the other.
//!
//! Declared as a submodule of `rust/permissions.rs` via `#[path]` (the same
//! device `rust/auth.rs:3024` uses for `api_key_helper_gate`) rather than from
//! `main.rs`, so this lane does not edit the crate's module list and cannot
//! collide with a lane that owns `main.rs`.
//!
//! ## Relationship to `auth::api_key_helper_gate`
//!
//! `api_key_helper_gate` answers the same question for the one action that
//! spawns a credential helper, and it is already wired
//! (`rust/auth.rs:3797-3834`). It deliberately applies the **stricter** of
//! legacy's two apiKeyHelper rules. This module keeps both rules distinguishable
//! ([`TrustRequirement::WorkspaceTrustOrHeadless`] = the executor's rule,
//! `src/utils/auth.ts:550-560`; [`TrustRequirement::WorkspaceTrustStrict`] = the
//! prefetch's rule, `:595-607`) and its tests pin that the strict rule denies
//! exactly the case the loose one allows. Choosing the loose rule at a spawn
//! site is therefore a visible, reviewable decision rather than a default.

use crate::config::{self, SettingSource, TrustOutcome, TrustSkipReason};

/// The trust question as a value, with legacy's third case made explicit.
///
/// `bool` is not enough: a headless or demo run never asked, so "not trusted"
/// and "never asked" have to be distinguishable — the strict requirement below
/// fails closed on both, the loose one only on the second (`-p` is allowed by
/// legacy's own headless term, not by trust).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceTrust {
    /// Acceptance is on record: `checkHasTrustDialogAccepted()` answered true
    /// (`src/utils/config.ts:734-780`) or the session accepted the dialog
    /// (`getSessionTrustAccepted()`, consulted first at `:746`).
    Trusted,
    /// Trust was resolved and refused — legacy's `NeedsPrompt`, i.e. no session
    /// acceptance and no persisted entry for the project key or any ancestor
    /// (`src/utils/config.ts:742-780`). A caller that reaches this state in a
    /// running session is in a directory the user never trusted.
    Untrusted,
    /// No acceptance is available *and none was asked for in this process*:
    /// legacy's headless skip, the `IS_DEMO`/`CLUBBIT` skips, or a subsystem
    /// consulting the seam before startup resolved the dialog.
    ///
    /// Fail-closed by construction: [`TrustRequirement::WorkspaceTrustStrict`]
    /// denies it, and [`TrustRequirement::WorkspaceTrustOrHeadless`] allows it
    /// only through the explicit headless term. This matches
    /// `config::has_effective_trust`'s documented fail-closed divergence for
    /// demo/agent-harness runs (`rust/config.rs:6982-6990`).
    Unknown,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl WorkspaceTrust {
    /// Fold one startup verdict into the three states.
    ///
    /// `Skipped(NonInteractive)` is [`WorkspaceTrust::Unknown`] on purpose, not
    /// `Trusted`: legacy's headless term is a *separate disjunct* of the gate
    /// expression, not evidence of trust. Folding it into `Trusted` here would
    /// silently grant the `otelHeadersHelper` gate, which has no headless
    /// escape.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn from_outcome(outcome: &TrustOutcome) -> Self {
        match outcome {
            TrustOutcome::Trusted => Self::Trusted,
            TrustOutcome::NeedsPrompt { .. } => Self::Untrusted,
            TrustOutcome::Skipped(
                TrustSkipReason::NonInteractive
                | TrustSkipReason::DemoMode
                | TrustSkipReason::ClaudeBit,
            ) => Self::Unknown,
        }
    }

    /// Fold the *optional* startup verdict — `main.rs` holds
    /// `Option<config::TrustOutcome>` (`main.rs:1843-1862`) and answers `None`
    /// on the flows that return before the dialog, which is exactly
    /// [`WorkspaceTrust::Unknown`].
    pub fn from_resolved(outcome: Option<&TrustOutcome>) -> Self {
        match outcome {
            Some(outcome) => Self::from_outcome(outcome),
            None => Self::Unknown,
        }
    }

    /// Only a recorded acceptance counts. `Unknown` is not trust.
    pub const fn is_trusted(self) -> bool {
        matches!(self, Self::Trusted)
    }
}

/// What one gate needs before it may run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TrustRequirement {
    /// Not trust-sensitive at this source — legacy applies no check at all.
    None,
    /// `checkHasTrustDialogAccepted() || getIsNonInteractiveSession()`.
    WorkspaceTrustOrHeadless,
    /// `checkHasTrustDialogAccepted()` alone — no headless escape.
    WorkspaceTrustStrict,
}

/// The settings-controlled actions legacy gates on workspace trust.
///
/// Every variant names a value a repository can set in `.doge/settings.json` or
/// `.doge/settings.local.json` and whose effect is to run a command or send
/// project-chosen credentials to the network — the exact list
/// `TrustDialog` warns the user about
/// (`src/components/TrustDialog/utils.ts:29-212`: hooks, statusLine,
/// fileSuggestion, apiKeyHelper, awsAuthRefresh/awsCredentialExport,
/// gcpAuthRefresh, otelHeadersHelper).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TrustSensitiveAction {
    /// `_executeApiKeyHelper` — `src/utils/auth.ts:550-560`.
    ApiKeyHelper,
    /// `runAwsAuthRefresh` — `src/utils/auth.ts:624-635`.
    AwsAuthRefresh,
    /// The `awsCredentialExport` sibling, prefetch-gated together with
    /// `awsAuthRefresh` at `src/utils/auth.ts:1037-1047`.
    AwsCredentialExport,
    /// `refreshGcpCredentialsIfNeeded` — `src/utils/auth.ts:886-899`, prefetched
    /// through the same rule at `:1006-1014`.
    GcpAuthRefresh,
    /// `runOtelHeadersHelper` — `src/utils/auth.ts:1793-1799`. No headless
    /// escape.
    OtelHeadersHelper,
    /// `getMcpHeadersFromHelper` — `src/services/mcp/headersHelper.ts:42-57`.
    McpHeadersHelper,
    /// `shouldSkipHookDueToTrust` — `src/utils/hooks.ts:286-296`, the
    /// centralized gate whose own comment calls it RCE protection.
    HookCommand,
    /// `statusLine` — same predicate, consulted at `hooks.ts:294` for the
    /// `statusLine`/`fileSuggestion` keys.
    StatusLine,
    /// `fileSuggestion` — as [`TrustSensitiveAction::StatusLine`].
    FileSuggestion,
    /// Plugin startup checks — `src/utils/plugins/performStartupChecks.tsx:28`.
    PluginCommand,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl TrustSensitiveAction {
    /// The gate legacy applies to this action *when it is project-scoped*.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const fn requirement(self) -> TrustRequirement {
        match self {
            // No headless escape (`src/utils/auth.ts:1793-1799`).
            Self::OtelHeadersHelper => TrustRequirement::WorkspaceTrustStrict,
            // The hook gate is `shouldSkipHookDueToTrust`
            // (`src/utils/hooks.ts:286-296`), which is
            // `!isNonInteractiveSession && !checkHasTrustDialogAccepted()` —
            // the same shape as the auth helpers.
            Self::ApiKeyHelper
            | Self::AwsAuthRefresh
            | Self::AwsCredentialExport
            | Self::GcpAuthRefresh
            | Self::McpHeadersHelper
            | Self::HookCommand
            | Self::StatusLine
            | Self::FileSuggestion
            | Self::PluginCommand => TrustRequirement::WorkspaceTrustOrHeadless,
        }
    }

    /// `true` when honouring this setting runs a command. Legacy gates the whole
    /// family for the same reason — a file the repository controls decides what
    /// the process executes — and the predicate exists so a caller that must
    /// refuse a spawn even where legacy only warns can say so.
    pub const fn is_command_executing(self) -> bool {
        matches!(
            self,
            Self::ApiKeyHelper
                | Self::AwsAuthRefresh
                | Self::AwsCredentialExport
                | Self::GcpAuthRefresh
                | Self::OtelHeadersHelper
                | Self::McpHeadersHelper
                | Self::HookCommand
                | Self::StatusLine
                | Self::FileSuggestion
                | Self::PluginCommand
        )
    }

    /// The legacy anchor this variant's rule comes from, cited in refusals.
    pub const fn anchor(self) -> &'static str {
        match self {
            Self::ApiKeyHelper => "src/utils/auth.ts:550-560",
            Self::AwsAuthRefresh => "src/utils/auth.ts:624-635",
            Self::AwsCredentialExport => "src/utils/auth.ts:1037-1047",
            Self::GcpAuthRefresh => "src/utils/auth.ts:886-899",
            Self::OtelHeadersHelper => "src/utils/auth.ts:1793-1799",
            Self::McpHeadersHelper => "src/services/mcp/headersHelper.ts:42-57",
            Self::HookCommand => "src/utils/hooks.ts:286-296",
            Self::StatusLine => "src/utils/hooks.ts:294",
            Self::FileSuggestion => "src/utils/hooks.ts:294",
            Self::PluginCommand => "src/utils/plugins/performStartupChecks.tsx:28",
        }
    }
}

/// Why a trust-sensitive action was refused. Separate variants so a refusal can
/// say which of the two cases it hit — a silent boolean would report "untrusted"
/// for a directory nobody ever asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TrustDenyReason {
    /// `checkHasTrustDialogAccepted()` said false for a resolved workspace.
    WorkspaceUntrusted,
    /// No acceptance is on record and the process never asked.
    WorkspaceTrustUnknown,
}

/// The seam's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TrustDecision {
    Allow,
    Deny(TrustDenyReason),
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl TrustDecision {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allow)
    }

    /// For callers holding a `bool`-shaped gate (`hooks_may_run`,
    /// `HeadersHelperContext`), so they cannot invert the test by accident.
    pub const fn allows(self) -> bool {
        self.is_allowed()
    }
}

/// `projectSettings` / `localSettings` — the two sources a cloned repository
/// controls, and the only ones legacy trust-gates
/// (`src/utils/auth.ts:370-382`, `:401-406`, `:426-431`,
/// `src/services/mcp/headersHelper.ts:44`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const fn is_project_scoped(source: SettingSource) -> bool {
    matches!(source, SettingSource::Project | SettingSource::Local)
}

/// The requirement for one action at one setting source: a user-scope or
/// managed value is never gated, whatever the action.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const fn requirement_for(
    action: TrustSensitiveAction,
    source: SettingSource,
) -> TrustRequirement {
    if is_project_scoped(source) {
        action.requirement()
    } else {
        TrustRequirement::None
    }
}

/// Evaluate a requirement against the trust state and the session's
/// interactivity. Total — every combination has an answer.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn may_run(
    requirement: TrustRequirement,
    trust: WorkspaceTrust,
    is_non_interactive: bool,
) -> TrustDecision {
    match requirement {
        // Legacy applies no check at all at this source.
        TrustRequirement::None => TrustDecision::Allow,
        // `checkHasTrustDialogAccepted() || getIsNonInteractiveSession()`.
        TrustRequirement::WorkspaceTrustOrHeadless => {
            if trust.is_trusted() || is_non_interactive {
                TrustDecision::Allow
            } else {
                TrustDecision::Deny(deny_reason(trust))
            }
        }
        // `checkHasTrustDialogAccepted()` with no escape hatch.
        TrustRequirement::WorkspaceTrustStrict => {
            if trust.is_trusted() {
                TrustDecision::Allow
            } else {
                TrustDecision::Deny(deny_reason(trust))
            }
        }
    }
}

/// The one call a consumer needs: action + source + trust + interactivity.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn may_run_trust_sensitive(
    action: TrustSensitiveAction,
    source: SettingSource,
    trust: WorkspaceTrust,
    is_non_interactive: bool,
) -> TrustDecision {
    may_run(requirement_for(action, source), trust, is_non_interactive)
}

/// The `apiKeyHelper` gate the task brief names, in legacy's executor form
/// (`src/utils/auth.ts:550-560`): refuse when the helper is project/local
/// sourced, trust is not established, and the session is interactive.
///
/// This is the LOOSE of legacy's two rules. A caller about to spawn the helper
/// must use [`TrustRequirement::WorkspaceTrustStrict`] instead — see
/// [`may_run`] and `crate::auth::api_key_helper_gate::prefetch_may_run`, which
/// is the rule the port's single credential site already applies.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn api_key_helper_may_run(
    source: SettingSource,
    trust: WorkspaceTrust,
    is_non_interactive: bool,
) -> TrustDecision {
    may_run_trust_sensitive(
        TrustSensitiveAction::ApiKeyHelper,
        source,
        trust,
        is_non_interactive,
    )
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const fn deny_reason(trust: WorkspaceTrust) -> TrustDenyReason {
    match trust {
        WorkspaceTrust::Untrusted => TrustDenyReason::WorkspaceUntrusted,
        // `Trusted` is unreachable here (the callers above return first), and
        // mapping it to `Unknown` rather than inventing a third refusal keeps
        // the function total without a panic in a security predicate.
        WorkspaceTrust::Trusted | WorkspaceTrust::Unknown => TrustDenyReason::WorkspaceTrustUnknown,
    }
}

/// The live persisted-trust lookup, mirroring `main.rs`'s
/// `persisted_trust_for_cwd` (`main.rs:11744-11761`) so a wiring site has a
/// seam with an implementation rather than a predicate it must re-derive.
///
/// Reads the Rust native global config — `$CODENESS_CONFIG_DIR/config.json` —
/// and asks `config::check_has_trust_dialog_accepted` for the git-root project
/// key plus the cwd's ancestor chain (`src/utils/config.ts:742-780`).
///
/// `Unknown` covers "no home", "unreadable config", "no cwd": this port keeps no
/// `getSessionTrustAccepted()` state (`main.rs:11741-11743`), so a
/// home-directory acceptance — which legacy records in memory only
/// (`TrustDialog.tsx:174-178`) — is indistinguishable here from never having
/// asked. A caller that holds the in-memory `TrustOutcome` must use
/// [`WorkspaceTrust::from_outcome`] instead, which is what the startup path
/// does.
pub fn persisted_trust_for_cwd() -> WorkspaceTrust {
    let Ok(paths) = config::SettingsPaths::resolve() else {
        return WorkspaceTrust::Unknown;
    };
    let file = paths.codeness_home.join("config.json");
    let backup = paths.codeness_home.join("backups");
    let global =
        config::load_global_config(&file, &config::default_global_config(), &backup, 0).config;
    let Ok(cwd) = std::env::current_dir() else {
        return WorkspaceTrust::Unknown;
    };
    let git_root = crate::prompt_memory::canonical_git_root(&cwd);
    let accepted = config::check_has_trust_dialog_accepted(
        &global,
        &cwd,
        &config::project_path_for_config(&cwd, Some(&git_root)),
    );
    if accepted {
        WorkspaceTrust::Trusted
    } else {
        // The lookup ran and found nothing, and no session acceptance exists,
        // so the honest answer is "not accepted" — legacy's own false.
        WorkspaceTrust::Untrusted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The four startup verdicts, once each.
    fn all_outcomes() -> Vec<TrustOutcome> {
        vec![
            TrustOutcome::Trusted,
            TrustOutcome::NeedsPrompt { is_home_dir: false },
            TrustOutcome::NeedsPrompt { is_home_dir: true },
            TrustOutcome::Skipped(TrustSkipReason::NonInteractive),
            TrustOutcome::Skipped(TrustSkipReason::DemoMode),
            TrustOutcome::Skipped(TrustSkipReason::ClaudeBit),
        ]
    }

    #[test]
    fn trusted_state_is_the_startup_trusted_outcome() {
        assert_eq!(
            WorkspaceTrust::from_outcome(&TrustOutcome::Trusted),
            WorkspaceTrust::Trusted
        );
        assert!(WorkspaceTrust::from_outcome(&TrustOutcome::Trusted).is_trusted());
        // Every trust-sensitive action at a project source is allowed.
        for action in ALL_ACTIONS {
            for source in [SettingSource::Project, SettingSource::Local] {
                assert_eq!(
                    may_run_trust_sensitive(action, source, WorkspaceTrust::Trusted, false),
                    TrustDecision::Allow,
                    "{action:?} at {} must run in a trusted workspace",
                    source.as_str()
                );
            }
        }
    }

    #[test]
    fn untrusted_state_is_the_needs_prompt_outcome_and_denies_as_untrusted() {
        for home in [false, true] {
            let outcome = TrustOutcome::NeedsPrompt { is_home_dir: home };
            assert_eq!(
                WorkspaceTrust::from_outcome(&outcome),
                WorkspaceTrust::Untrusted
            );
        }
        assert_eq!(
            may_run_trust_sensitive(
                TrustSensitiveAction::HookCommand,
                SettingSource::Project,
                WorkspaceTrust::Untrusted,
                false
            ),
            TrustDecision::Deny(TrustDenyReason::WorkspaceUntrusted)
        );
    }

    #[test]
    fn unknown_state_covers_no_verdict_and_every_skip() {
        // `None` = the flow returned before the dialog (`main.rs:1860-1861`).
        assert_eq!(WorkspaceTrust::from_resolved(None), WorkspaceTrust::Unknown);
        for outcome in all_outcomes() {
            let mapped = WorkspaceTrust::from_outcome(&outcome);
            let expected = match outcome {
                TrustOutcome::Trusted => WorkspaceTrust::Trusted,
                TrustOutcome::NeedsPrompt { .. } => WorkspaceTrust::Untrusted,
                TrustOutcome::Skipped(_) => WorkspaceTrust::Unknown,
            };
            assert_eq!(mapped, expected, "{outcome:?}");
        }
        // Headless is Unknown, NOT Trusted — otherwise the strict rule below
        // would be granted by a flag that legacy never treats as trust.
        assert_eq!(
            WorkspaceTrust::from_outcome(&TrustOutcome::Skipped(TrustSkipReason::NonInteractive)),
            WorkspaceTrust::Unknown
        );
        assert!(!WorkspaceTrust::Unknown.is_trusted());
    }

    #[test]
    fn api_key_helper_is_blocked_when_untrusted() {
        // Legacy's executor rule (`src/utils/auth.ts:550-560`) for both
        // project-controlled sources, interactive session.
        for source in [SettingSource::Project, SettingSource::Local] {
            assert_eq!(
                api_key_helper_may_run(source, WorkspaceTrust::Untrusted, false),
                TrustDecision::Deny(TrustDenyReason::WorkspaceUntrusted),
                "{}",
                SettingSource::Project.as_str()
            );
        }
        // The same refusal through the general entry point.
        assert_eq!(
            may_run_trust_sensitive(
                TrustSensitiveAction::ApiKeyHelper,
                SettingSource::Local,
                WorkspaceTrust::Untrusted,
                false
            ),
            TrustDecision::Deny(TrustDenyReason::WorkspaceUntrusted)
        );
        // ...and through the strict rule the credential site actually uses
        // (`crate::auth::api_key_helper_gate::prefetch_may_run`), which is the
        // case that must also refuse headless.
        assert_eq!(
            may_run(
                TrustRequirement::WorkspaceTrustStrict,
                WorkspaceTrust::Unknown,
                true
            ),
            TrustDecision::Deny(TrustDenyReason::WorkspaceTrustUnknown)
        );
    }

    #[test]
    fn api_key_helper_keeps_legacys_headless_escape_and_the_strict_rule_does_not() {
        // The documented divergence between legacy's two rules: `-p` in a
        // never-trusted directory runs the executor
        // (`src/utils/auth.ts:552`'s `&& !isNonInteractiveSession`) but the
        // prefetch skips it (`:600-605`).
        assert_eq!(
            may_run_trust_sensitive(
                TrustSensitiveAction::ApiKeyHelper,
                SettingSource::Project,
                WorkspaceTrust::Untrusted,
                true
            ),
            TrustDecision::Allow
        );
        assert_eq!(
            may_run(
                TrustRequirement::WorkspaceTrustStrict,
                WorkspaceTrust::Untrusted,
                true
            ),
            TrustDecision::Deny(TrustDenyReason::WorkspaceUntrusted)
        );
    }

    #[test]
    fn non_trust_sensitive_actions_are_unaffected() {
        // A user-scope or managed value is never gated, in any trust state and
        // in either interactivity mode — `isApiKeyHelperFromProjectOrLocalSettings`
        // (`src/utils/auth.ts:370-382`) only ever tests the two project sources.
        for action in ALL_ACTIONS {
            for source in [
                SettingSource::User,
                SettingSource::Flag,
                SettingSource::Policy,
            ] {
                for trust in [
                    WorkspaceTrust::Trusted,
                    WorkspaceTrust::Untrusted,
                    WorkspaceTrust::Unknown,
                ] {
                    for headless in [false, true] {
                        assert_eq!(
                            may_run_trust_sensitive(action, source, trust, headless),
                            TrustDecision::Allow,
                            "{action:?} at {} in {trust:?} (headless={headless}) must be ungated",
                            source.as_str()
                        );
                    }
                }
            }
        }
        // And a requirement of `None` short-circuits regardless of state.
        assert_eq!(
            may_run(TrustRequirement::None, WorkspaceTrust::Unknown, false),
            TrustDecision::Allow
        );
    }

    #[test]
    fn otel_headers_helper_has_no_headless_escape() {
        // `src/utils/auth.ts:1793-1799`: `if (!hasTrust) return {}`, with no
        // `getIsNonInteractiveSession()` term — unlike every other action.
        assert_eq!(
            TrustSensitiveAction::OtelHeadersHelper.requirement(),
            TrustRequirement::WorkspaceTrustStrict
        );
        for headless in [false, true] {
            assert_eq!(
                may_run_trust_sensitive(
                    TrustSensitiveAction::OtelHeadersHelper,
                    SettingSource::Project,
                    WorkspaceTrust::Untrusted,
                    headless
                ),
                TrustDecision::Deny(TrustDenyReason::WorkspaceUntrusted)
            );
        }
        for action in ALL_ACTIONS {
            if action == TrustSensitiveAction::OtelHeadersHelper {
                continue;
            }
            assert_eq!(
                action.requirement(),
                TrustRequirement::WorkspaceTrustOrHeadless,
                "{action:?} carries legacy's non-interactive escape"
            );
        }
    }

    #[test]
    fn mcp_headers_helper_matches_legacys_two_qualifiers() {
        // `src/services/mcp/headersHelper.ts:42-57`: project/local only, and
        // `!getIsNonInteractiveSession()` before the trust check.
        assert_eq!(
            may_run_trust_sensitive(
                TrustSensitiveAction::McpHeadersHelper,
                SettingSource::Project,
                WorkspaceTrust::Untrusted,
                false
            ),
            TrustDecision::Deny(TrustDenyReason::WorkspaceUntrusted)
        );
        assert_eq!(
            may_run_trust_sensitive(
                TrustSensitiveAction::McpHeadersHelper,
                SettingSource::User,
                WorkspaceTrust::Untrusted,
                false
            ),
            TrustDecision::Allow
        );
    }

    #[test]
    fn every_action_cites_a_legacy_anchor() {
        for action in ALL_ACTIONS {
            assert!(
                action.anchor().starts_with("src/"),
                "{action:?} must cite its legacy anchor"
            );
            assert!(action.is_command_executing(), "{action:?}");
        }
    }

    /// The constant list, kept beside the enum so a new variant is a one-line
    /// edit that the exhaustive loops above immediately cover.
    const ALL_ACTIONS: [TrustSensitiveAction; 10] = [
        TrustSensitiveAction::ApiKeyHelper,
        TrustSensitiveAction::AwsAuthRefresh,
        TrustSensitiveAction::AwsCredentialExport,
        TrustSensitiveAction::GcpAuthRefresh,
        TrustSensitiveAction::OtelHeadersHelper,
        TrustSensitiveAction::McpHeadersHelper,
        TrustSensitiveAction::HookCommand,
        TrustSensitiveAction::StatusLine,
        TrustSensitiveAction::FileSuggestion,
        TrustSensitiveAction::PluginCommand,
    ];

    /// The live lookup, against a tempdir config home — no real home, no
    /// developer state, no network.
    #[test]
    fn persisted_trust_for_cwd_reads_the_pinned_config_home() {
        let root = std::env::temp_dir().join(format!(
            "codeness-workspace-trust-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|since| since.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).expect("temp config home");
        let previous = std::env::var_os("CODENESS_CONFIG_DIR");
        // SAFETY: single-threaded test run (`--test-threads=1`, the crate's
        // convention for env-mutating tests, see rust/config.rs:13687-13745),
        // and the previous value is restored below.
        unsafe { std::env::set_var("CODENESS_CONFIG_DIR", &root) };

        // 1. Empty config home: the lookup runs and finds no acceptance.
        assert_eq!(persisted_trust_for_cwd(), WorkspaceTrust::Untrusted);

        // 2. Record acceptance for this process's own cwd under the git-root
        //    project key, then re-read.
        let cwd = std::env::current_dir().expect("cwd");
        let git_root = crate::prompt_memory::canonical_git_root(&cwd);
        let key = config::project_path_for_config(&cwd, Some(&git_root));
        let document = serde_json::json!({
            "projects": { key.as_str(): { "hasTrustDialogAccepted": true } }
        });
        std::fs::write(
            root.join("config.json"),
            serde_json::to_vec_pretty(&document).expect("serialize"),
        )
        .expect("write config");

        let observed = persisted_trust_for_cwd();
        // Restore the environment BEFORE asserting so a failure cannot leak the
        // pinned home into another test.
        match previous {
            Some(value) => unsafe { std::env::set_var("CODENESS_CONFIG_DIR", value) },
            None => unsafe { std::env::remove_var("CODENESS_CONFIG_DIR") },
        }
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(observed, WorkspaceTrust::Trusted);
    }
}
