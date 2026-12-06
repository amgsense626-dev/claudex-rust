//! Permission policy primitives for tool calls.
//!
//! CLI parsing and interactive prompting stay outside this module.  Callers get
//! a structured outcome and can decide whether an Ask outcome is interactive,
//! non-interactive, or a mode-specific denial.
//!
//! This module also owns the permission *mode* state machine, because entering
//! and leaving plan mode is a policy transition: [`PlanModeState`] tracks the
//! mode and the plan file, and [`Permissions::apply_mode`] rebuilds the base
//! decisions for a mode.
use crate::tools::{ResolvedPathCheckResult, ToolCall};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

// The two PowerShell AST consumers live under `tools/` beside their TypeScript
// counterparts, but are declared here rather than in `tools/mod.rs` because
// this lane must not edit that file. `#[path]` keeps the file location intact;
// the conventional placement is two `mod` lines in `tools/mod.rs`. They read
// the AST's JSON form (`PsParsed` serialises to the shape legacy consumes)
// because `tools::powershell_ast` is private to `tools`.
#[path = "tools/powershell_mode_validation.rs"]
mod powershell_mode_validation;
#[path = "tools/powershell_path_validation.rs"]
mod powershell_path_validation;

// The workspace-trust enforcement seam ("is this workspace trusted, and may
// this trust-sensitive action run?") lives in its own file for the same reason
// the two consumers above do, and is declared here rather than in `main.rs`
// because this lane must not edit the crate's module list. `#[path]` keeps the
// conventional placement — one `mod workspace_trust;` line in `main.rs` —
// available to whoever owns that file; until then the seam answers at
// `crate::permissions::workspace_trust`. `rust/auth.rs:3024` uses the identical
// device for `api_key_helper_gate`.
#[path = "workspace_trust.rs"]
pub mod workspace_trust;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
    Ask,
}

/// The plain outcome of a permission check.
///
/// This is the part of a [`PermissionDecision`] that is compared; the
/// decision's message carrier rides alongside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionOutcome {
    Allow,
    Deny,
    NeedsApproval,
    Unknown,
}

/// What the policy matched — the *message carrier* on a
/// [`PermissionDecision`].
///
/// The carrier records which rule, mode or fallback produced a deny/ask
/// outcome so [`PermissionDecision::message`] (and a future interactive ask
/// site) can render the exact legacy text instead of a generic one. Every
/// variant names the legacy site it reproduces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionReason {
    /// 1a: a whole-tool deny rule matched (`permissions.ts:1080-1088`):
    /// `Permission to use {tool} has been denied.`
    DenyRule,
    /// The `--tools` restrict list. Legacy deny-expands it into rules
    /// (`permissionSetup.ts:900-909`), so it renders the deny-rule text.
    Restricted,
    /// Plan mode's implicit denial of a mutating tool.
    PlanMode,
    /// don't-ask mode folded an ask into a denial and substitutes its own text
    /// (`permissions.ts:505-517`).
    DontAsk,
    /// The approver reported that no prompt could be shown
    /// (`permissions.ts:932-951`, `shouldAvoidPermissionPrompts`).
    PromptsUnavailable,
    /// The user rejected the prompt (`PermissionContext.ts:154-173`); the
    /// legacy model-facing answer is [`REJECT_MESSAGE`].
    UserRejected,
    /// A per-tool `ask` override — the tool's own `checkPermissions` ask
    /// (`permissions.ts:1208-1236`) or a whole-tool ask rule
    /// (`permissions.ts:1184-1206`). A whole-tool ask rule renders the default
    /// `createPermissionRequestMessage` text; the built-in per-tool overrides
    /// render the tool's own ask message where it has one ([`tool_ask_message`]).
    AskRule,
    /// The mode baseline asks. Legacy's generic ask is the
    /// `createPermissionRequestMessage` default (`permissions.ts:1299-1310`).
    ModeBaseline,
    /// An MCP tool's passthrough (`MCPTool.ts:56-61`, `client.ts:1809-1827`).
    /// The carrier keeps the passthrough message; the final ask text is the
    /// step-3 conversion, i.e. the default one (`permissions.ts:1299-1310`).
    McpPassthrough(&'static str),
    /// A file subject the legacy path-safety pre-blocks refuse *before* the rule
    /// matcher runs. Carries which block fired and which access produced it, so
    /// [`PermissionDecision::message`] can render legacy's exact prose.
    PathSafety(PathSafetyBlock),
    /// The tool's own `checkPermissions` asked — legacy step 1c
    /// (`permissions.ts:1208-1236`). For `Bash` that is
    /// `bashToolHasPermission` (`BashTool.tsx:538-540`): its read-only
    /// auto-allow, the `bashCommandIsSafe_DEPRECATED` battery and the path
    /// constraints, whichever of them produced the ask.
    ///
    /// Distinct from [`DecisionReason::ModeBaseline`] because the ask does not
    /// come from the mode at all: it survives a mode whose baseline would have
    /// allowed the call, which is exactly the distinction legacy draws between
    /// step 1c's result and the step-3 passthrough conversion.
    ///
    /// KNOWN GAP: legacy carries the tool's own ask *text* here
    /// (`createPermissionRequestMessage(tool.name, toolPermissionResult
    /// .decisionReason)`), so a path ask renders e.g. `rm in '…' was blocked.`
    /// This carrier is fieldless — `PermissionDecision` is `Copy` and 96 call
    /// sites outside this module depend on that — so
    /// [`PermissionDecision::message`] renders the generic ask text instead.
    ProcessCheck,
    /// Auto mode's classifier blocked the action (`permissions.ts:903-911`).
    ///
    /// Legacy returns `{ behavior: 'deny', decisionReason: { type: 'classifier',
    /// classifier: 'auto-mode', reason } , message: buildYoloRejectionMessage(
    /// reason) }`, and the model-facing tool_result is that `message`
    /// (`toolExecution.ts:1023-1036`). The classifier's reason is the only
    /// dynamic part of the text, so the carrier keeps it: the variant stays
    /// `Copy` (the payload is `&'static str` because this build's verdicts are
    /// caller-injected — see [`crate::tools::AutoModeVerdict`]) and
    /// [`PermissionDecision::message`] rebuilds the exact legacy bytes.
    ClassifierDenial(&'static str),
    /// Auto mode's classifier was unreachable and the iron gate denied
    /// (`permissions.ts:845-868`): `buildClassifierUnavailableMessage(
    /// tool.name, classifierResult.model)`. Carries the model name, the only
    /// variable in that text.
    ClassifierUnavailable(&'static str),
}

/// Which legacy path-safety block refused a file subject, and for which access.
///
/// These are *detection*, never *resolution*: legacy documents that it will not
/// normalize these spellings (TOCTOU, plus the difficulty of a correct Windows
/// normalization — `filesystem.ts:505-533`) and routes them to a human instead.
/// Reproducing the refusal is what stops a non-canonical spelling from silently
/// matching zero deny rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathSafetyBlock {
    /// Which legacy caller's wording to use: the read path says `read from`,
    /// the write path `write to` (`filesystem.ts:1057`/`:1071` vs `:635`).
    pub access: PathAccess,
    /// The block that fired.
    pub pattern: PathSafetyPattern,
}

/// The two legacy entry points a file subject can arrive through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathAccess {
    /// `checkReadPermissionForTool` (`filesystem.ts:1030`).
    ReadFrom,
    /// `checkWritePermissionForTool` (`filesystem.ts:1205`), whose safety block is
    /// step 1.7 via `checkPathSafetyForAutoEdit` (`:620`).
    WriteTo,
}

impl PathAccess {
    fn wording(self) -> &'static str {
        match self {
            Self::ReadFrom => "read from",
            Self::WriteTo => "write to",
        }
    }
}

/// The refused shape. Which one is reported matters: legacy renders a different
/// sentence per site, and this repo pins those strings byte-for-byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathSafetyPattern {
    /// A leading `\\` or `//` on a READ subject, tested before the battery
    /// (`filesystem.ts:1050-1064`).
    UncPath,
    /// Anything `hasSuspiciousWindowsPathPattern` names (`filesystem.ts:537-602`).
    SuspiciousWindowsPattern,
    /// A Claude settings file (`isClaudeSettingsPath`, `filesystem.ts:200-222`)
    /// or a file under a project `.claude/{commands,agents,skills}` /
    /// `.codeness/{commands,agents,skills}` directory (`isClaudeConfigFilePath`,
    /// `:225-241`), caught by the middle loop of `checkPathSafetyForAutoEdit`
    /// (`:641-650`).
    ClaudeConfig,
    /// A leading `\\` or `//` on a WRITE subject, caught by
    /// `isDangerousFilePathToAutoEdit` (`filesystem.ts:440-444`, reported by the
    /// dangerous-file loop of `checkPathSafetyForAutoEdit` at `:653-660`).
    ///
    /// This carrier covers the WHOLE of `isDangerousFilePathToAutoEdit`
    /// (`:435-488`): the leading-shape test, the `DANGEROUS_DIRECTORIES` segment
    /// loop with its `.claude/worktrees` exception, and the `DANGEROUS_FILES`
    /// final-segment loop. Legacy collapses all three reasons into this one
    /// sentence at `:657` — there is no per-reason message to distinguish — so
    /// one carrier is faithful, not lossy. See
    /// [`is_dangerous_file_path_to_auto_edit`] for the branch-by-branch port.
    DangerousFile,
}

impl PathSafetyBlock {
    /// The legacy `message` verbatim, with the subject interpolated where legacy
    /// interpolates `tool.getPath(input)` — the RAW subject, not an expanded one
    /// (`filesystem.ts:1041`, `:1057`, `:635`).
    fn message(self, path: &str) -> String {
        match self.pattern {
            PathSafetyPattern::UncPath => format!(
                "Claude requested permissions to {} {path}, which appears to be a UNC path that could access network resources.",
                self.access.wording()
            ),
            PathSafetyPattern::SuspiciousWindowsPattern => format!(
                "Claude requested permissions to {} {path}, which contains a suspicious Windows path pattern that requires manual approval.",
                self.access.wording()
            ),
            // The config sentence always says `write to`: the block lives in
            // `checkPathSafetyForAutoEdit`, which only the write pipeline
            // reaches (`filesystem.ts:646`).
            PathSafetyPattern::ClaudeConfig => format!(
                "Claude requested permissions to write to {path}, but you haven't granted it yet."
            ),
            // The dangerous-file sentence says `edit` and `is a sensitive
            // file`, not the access wording the other two share
            // (`filesystem.ts:657`).
            PathSafetyPattern::DangerousFile => {
                format!("Claude requested permissions to edit {path} which is a sensitive file.")
            }
        }
    }
}

/// The outcome of a permission check together with the reason carrier.
///
/// The four legacy outcomes stay reachable by their old spellings
/// (`PermissionDecision::Allow`, `::Deny`, …) as associated constants, and
/// equality is deliberately *outcome-based*: the carrier is auxiliary
/// information, so every pre-existing comparison keeps its old meaning.
#[derive(Clone, Copy, Debug)]
pub struct PermissionDecision {
    outcome: PermissionOutcome,
    reason: Option<DecisionReason>,
}

impl PartialEq for PermissionDecision {
    fn eq(&self, other: &Self) -> bool {
        self.outcome == other.outcome
    }
}

impl Eq for PermissionDecision {}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl PermissionDecision {
    #[allow(non_upper_case_globals)]
    pub const Allow: Self = Self {
        outcome: PermissionOutcome::Allow,
        reason: None,
    };
    #[allow(non_upper_case_globals)]
    pub const Deny: Self = Self {
        outcome: PermissionOutcome::Deny,
        reason: None,
    };
    #[allow(non_upper_case_globals)]
    pub const NeedsApproval: Self = Self {
        outcome: PermissionOutcome::NeedsApproval,
        reason: None,
    };
    #[allow(non_upper_case_globals)]
    pub const Unknown: Self = Self {
        outcome: PermissionOutcome::Unknown,
        reason: None,
    };
    // Aliases for updated call sites
    #[allow(non_upper_case_globals)]
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const NEEDS_APPROVAL: Self = Self {
        outcome: PermissionOutcome::NeedsApproval,
        reason: None,
    };
    #[allow(non_upper_case_globals)]
    pub const UNKNOWN: Self = Self {
        outcome: PermissionOutcome::Unknown,
        reason: None,
    };

    pub fn outcome(self) -> PermissionOutcome {
        self.outcome
    }

    /// The carrier: which rule, mode or fallback produced this outcome.
    pub fn reason(self) -> Option<DecisionReason> {
        self.reason
    }

    /// Attach (or replace) the carrier.
    pub fn with_reason(self, reason: DecisionReason) -> Self {
        Self {
            reason: Some(reason),
            ..self
        }
    }

    pub fn as_str(self) -> &'static str {
        match self.outcome {
            PermissionOutcome::Allow => "allow",
            PermissionOutcome::Deny => "deny",
            PermissionOutcome::NeedsApproval => "ask",
            PermissionOutcome::Unknown => "unknown",
        }
    }

    pub fn is_allowed(self) -> bool {
        self.outcome == PermissionOutcome::Allow
    }

    /// Fold an interactive approval answer back into a decision.
    ///
    /// `Approved` promotes an `Ask` to `Allow`; `Rejected` demotes it to
    /// `Deny` (carrying [`DecisionReason::UserRejected`], whose text is the
    /// legacy `REJECT_MESSAGE`); `Unavailable` (no interactive prompt is
    /// possible in this session) leaves it as `NeedsApproval` with its
    /// original carrier, so the caller can decide how to surface it. `Allow`,
    /// `Deny` and `Unknown` are unaffected — an approval answer can never
    /// override a rule decision or make a tool known.
    pub fn resolve(self, outcome: ApprovalOutcome) -> Self {
        match (self.outcome, outcome) {
            (PermissionOutcome::NeedsApproval, ApprovalOutcome::Approved) => Self::Allow,
            (PermissionOutcome::NeedsApproval, ApprovalOutcome::Rejected) => {
                Self::Deny.with_reason(DecisionReason::UserRejected)
            }
            _ => self,
        }
    }

    /// The legacy decision `message` (the model/user-facing text) for a denial
    /// or an ask.
    ///
    /// * `Deny` renders `tool_denied_message`, `dont_ask_reject_message` or
    ///   `auto_reject_message` from the carrier (`permissions.ts:1087`,
    ///   `:515`, `:950`), and `REJECT_MESSAGE` for a user rejection
    ///   (`PermissionContext.ts:154-173`).
    /// * `NeedsApproval` renders the tool's own ask message where the legacy
    ///   tool has one ([`tool_ask_message`], step 1c/1e of
    ///   `hasPermissionsToUseToolInner`, `permissions.ts:1208-1236`) and
    ///   `create_permission_request_message` otherwise — the default legacy
    ///   forwards (`permissions.ts:1184-1206`, `:1299-1310`), except
    ///   `PromptsUnavailable`, which renders `auto_reject_message`.
    /// * `None` when there is no legacy message to render: an allowed call
    ///   carries none, and an unknown tool's
    ///   `<tool_use_error>Error: No such tool available: …</tool_use_error>`
    ///   text belongs to the tool loop (`toolExecution.ts:369-410`).
    ///
    /// `input` is only consulted for an ask whose text needs the call's
    /// subject — `Skill`'s `Execute skill: {skill}` (`SkillTool.ts:572`).
    /// Pass `None` when no input is at hand; the text then falls back to the
    /// default, like a legacy input that fails schema validation.
    pub fn message(self, tool_name: &str, input: Option<&serde_json::Value>) -> Option<String> {
        match self.outcome {
            PermissionOutcome::Allow => None,
            PermissionOutcome::Deny => Some(match self.reason {
                Some(DecisionReason::DontAsk) => dont_ask_reject_message(tool_name),
                Some(DecisionReason::PromptsUnavailable) => auto_reject_message(tool_name),
                Some(DecisionReason::UserRejected) => REJECT_MESSAGE.to_owned(),
                // `permissions.ts:903-911`. The same builder and the same
                // `feature('BASH_CLASSIFIER')` value the classifier step used,
                // so the bytes are identical to the `PermissionResult.message`
                // the classifier produced.
                Some(DecisionReason::ClassifierDenial(reason)) => {
                    crate::messages::build_yolo_rejection_message(
                        reason,
                        crate::tools::bash_semantics::BASH_CLASSIFIER_FEATURE,
                    )
                }
                // `permissions.ts:857-868`.
                Some(DecisionReason::ClassifierUnavailable(model)) => {
                    crate::messages::build_classifier_unavailable_message(tool_name, model)
                }
                _ => tool_denied_message(tool_name),
            }),
            PermissionOutcome::NeedsApproval => Some(match self.reason {
                Some(DecisionReason::PromptsUnavailable) => auto_reject_message(tool_name),
                // The path-safety texts interpolate the RAW subject, exactly as
                // legacy interpolates `tool.getPath(input)` at
                // `filesystem.ts:1057`/`:1071`/`:635`. With no input at hand the
                // block could not have fired, so the default is unreachable in
                // practice and is kept as the safe fallback.
                Some(DecisionReason::PathSafety(block)) => file_subject(tool_name, input)
                    .map(|(_, subject)| block.message(&subject))
                    .unwrap_or_else(|| create_permission_request_message(tool_name, None)),
                _ => tool_ask_message(tool_name, input)
                    .unwrap_or_else(|| create_permission_request_message(tool_name, None)),
            }),
            PermissionOutcome::Unknown => None,
        }
    }

    /// [`PermissionDecision::message`] with the call's input at hand.
    ///
    /// The only message that needs the input is an ask on `Skill`; every other
    /// text is a pure function of the tool name and the carrier. Callers that
    /// hold a [`ToolCall`] should prefer this entry point.
    pub fn message_for_call(self, call: &ToolCall) -> Option<String> {
        self.message(&call.name, Some(&call.input))
    }
}

/// The optional `can_use_tool` payload fields a would-ask decision can fill
/// (`src/cli/structuredIO.ts:595-599`).
///
/// Legacy sends `permission_suggestions`, `blocked_path` and the *serialized*
/// `decision_reason` when `hasPermissionsToUseTool` returned them
/// (`permissions.ts:1244-1259`, `:1299-1310`; `structuredIO.ts:64-91`).
/// [`PermissionDecision`] is `Copy` and cannot carry them, so the policy hands
/// them back separately from [`Permissions::decide_call_detailed`] — and only
/// for an ask the policy actually produced them for. `None` fields are omitted
/// from the payload entirely, exactly as `JSON.stringify` drops `undefined`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PermissionAskDetails {
    /// `PermissionAskDecision.suggestions`: raw `PermissionUpdate` values,
    /// including a present-but-empty array (legacy sends `[]` for that).
    pub suggestions: Option<Vec<serde_json::Value>>,
    /// `PermissionAskDecision.blockedPath`.
    pub blocked_path: Option<String>,
    /// `serializeDecisionReason(decisionReason)`: the legacy string form, or
    /// `None` for the reason types legacy's switch drops (`rule`, `mode`, …).
    pub decision_reason: Option<String>,
}

impl PermissionAskDetails {
    /// Project the tool-level [`crate::tools::PermissionResult`] an ask came
    /// from. Returns `None` when it carries no payload field, so a bare ask
    /// cannot add an empty object to the request.
    fn from_tool_result(result: &crate::tools::PermissionResult) -> Option<Self> {
        let decision_reason = result
            .decision_reason
            .as_ref()
            .and_then(|reason| serde_json::to_value(reason).ok())
            .and_then(|reason| crate::structured_io::serialize_decision_reason(&reason));
        let details = Self {
            suggestions: result.suggestions.clone(),
            blocked_path: result.blocked_path.clone(),
            decision_reason,
        };
        (!details.is_empty()).then_some(details)
    }

    /// No field is set, so nothing may be written to the payload.
    pub fn is_empty(&self) -> bool {
        self.suggestions.is_none() && self.blocked_path.is_none() && self.decision_reason.is_none()
    }
}

/// Answer to an interactive permission prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Approved,
    Rejected,
    /// No prompt could be shown (headless session, channel relay unavailable).
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    Read,
    Write,
    Process,
}

/// The permission mode a session runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermissionMode {
    Default,
    AcceptEdits,
    Plan,
    Auto,
    BypassPermissions,
    /// Headless mode: anything that would prompt is denied instead.
    DontAsk,
}

impl PermissionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::BypassPermissions => "bypassPermissions",
            Self::DontAsk => "dontAsk",
        }
    }

    /// Parse the CLI spelling, accepting the kebab-case aliases.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "default" => Some(Self::Default),
            "acceptEdits" | "accept-edits" => Some(Self::AcceptEdits),
            "plan" => Some(Self::Plan),
            "auto" => Some(Self::Auto),
            "bypassPermissions" | "bypass-permissions" => Some(Self::BypassPermissions),
            "dontAsk" | "dont-ask" => Some(Self::DontAsk),
            _ => None,
        }
    }

    pub fn is_plan(self) -> bool {
        self == Self::Plan
    }
}

/// `DENIAL_WORKAROUND_GUIDANCE` from `utils/messages.ts`.
pub const DENIAL_WORKAROUND_GUIDANCE: &str = "IMPORTANT: You *may* attempt to accomplish this action using other tools that might naturally be used to accomplish this goal, e.g. using head instead of cat. But you *should not* attempt to work around this denial in malicious ways, e.g. do not use your ability to run tests to execute non-test actions. You should only try to work around this restriction in reasonable ways that do not attempt to bypass the intent behind this denial. If you believe this capability is essential to complete the user's request, STOP and explain to the user what you were trying to do and why you need this permission. Let the user decide how to proceed.";

/// `AUTO_REJECT_MESSAGE` from `utils/messages.ts`.
pub fn auto_reject_message(tool_name: &str) -> String {
    format!("Permission to use {tool_name} has been denied. {DENIAL_WORKAROUND_GUIDANCE}")
}

/// `DONT_ASK_REJECT_MESSAGE` from `utils/messages.ts`.
pub fn dont_ask_reject_message(tool_name: &str) -> String {
    format!(
        "Permission to use {tool_name} has been denied because Claude Code is running in don't ask mode. {DENIAL_WORKAROUND_GUIDANCE}"
    )
}

/// `REJECT_MESSAGE` from `utils/messages.ts:212-213`: what the model sees when
/// the user rejects a permission prompt (`PermissionContext.ts:154-173`).
///
/// The feature-gated `withMemoryCorrectionHint` suffix is applied by
/// [`with_memory_correction_hint`], whose GrowthBook gate callers own — the
/// base text here is the offline rendering (`tengu_amber_prism` defaults to
/// `false` and nothing in this build resolves it).
pub const REJECT_MESSAGE: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). STOP what you are doing and wait for the user to tell you how to proceed.";

/// `MEMORY_CORRECTION_HINT` from `utils/messages.ts:176-177`.
pub const MEMORY_CORRECTION_HINT: &str = "\n\nNote: The user's next message may contain a correction or preference. Pay close attention — if they explain what went wrong or how they'd prefer you to work, consider saving that to memory for future sessions.";

/// `withMemoryCorrectionHint` (`messages.ts:185-193`): a rejection message
/// gains the memory hint iff auto memory is enabled and the
/// `tengu_amber_prism` GrowthBook gate is cached true, appended verbatim.
///
/// Neither gate is decidable inside this module: auto memory is
/// env/settings-dependent and `tengu_amber_prism` is a GrowthBook value, and
/// this build has no GrowthBook client — sibling ports model such gates as
/// caller-owned arguments (`analytics.rs::route_event`,
/// `native_installer::is_pid_based_locking_enabled`). With both flags off the
/// result is byte-identical to the legacy offline behaviour.
pub fn with_memory_correction_hint(
    message: &str,
    auto_memory_enabled: bool,
    tengu_amber_prism: bool,
) -> String {
    if auto_memory_enabled && tengu_amber_prism {
        format!("{message}{MEMORY_CORRECTION_HINT}")
    } else {
        message.to_owned()
    }
}

/// `hasWildcards` from `utils/permissions/shellRuleMatching.ts:54-78`.
///
/// A pattern ending in `:*` is the legacy prefix syntax rather than a
/// wildcard, and `\*` is an escaped literal star (even backslash count).
pub fn has_wildcards(pattern: &str) -> bool {
    if pattern.ends_with(":*") {
        return false;
    }
    let bytes = pattern.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'*' {
            continue;
        }
        let mut backslashes = 0;
        let mut cursor = index;
        while cursor > 0 && bytes[cursor - 1] == b'\\' {
            backslashes += 1;
            cursor -= 1;
        }
        if backslashes % 2 == 0 {
            return true;
        }
    }
    false
}

/// `permissionRuleExtractPrefix` (`shellRuleMatching.ts:43-48`): the legacy
/// `prefix:*` syntax. The prefix must be non-empty (`^(.+):\*$`).
pub fn permission_rule_extract_prefix(rule: &str) -> Option<&str> {
    rule.strip_suffix(":*").filter(|prefix| !prefix.is_empty())
}

/// The parsed shape of a rule's content, from `parsePermissionRule`
/// (`shellRuleMatching.ts:159-184`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellPermissionRule<'a> {
    /// Exact command/path match.
    Exact(&'a str),
    /// Legacy `prefix:*` syntax: matches the prefix itself or `prefix …`.
    Prefix(&'a str),
    /// Wildcard pattern: an unescaped `*` anywhere but at `:*` end.
    Wildcard(&'a str),
}

/// `parsePermissionRule`: prefix syntax first, then wildcard, else exact.
pub fn parse_permission_rule(rule: &str) -> ShellPermissionRule<'_> {
    if let Some(prefix) = permission_rule_extract_prefix(rule) {
        return ShellPermissionRule::Prefix(prefix);
    }
    if has_wildcards(rule) {
        return ShellPermissionRule::Wildcard(rule);
    }
    ShellPermissionRule::Exact(rule)
}

/// How many compiled rule regexes to keep. Permission rules are evaluated on
/// every tool call; without a cache each evaluation paid a fresh
/// `regex::Regex::new`, which is the expensive part of both the wildcard and
/// the gitignore-path matchers. The bound keeps a hostile or generated settings
/// file from growing the cache without limit.
const REGEX_CACHE_CAPACITY: usize = 1024;

/// One cached compile, keyed by the exact pattern source (flags included).
/// `None` is a cached compile failure: a malformed rule must keep matching
/// nothing and should not be recompiled on every tool call either.
///
/// The hit path is a single `HashMap` lookup plus an age-stamp update: the old
/// `VecDeque` LRU used `iter().position(..)` on every hit, which made a cache
/// hit O(capacity) (up to 1024 string comparisons per rule evaluation).
/// `ages` maps the monotonic stamp to its key so eviction pops the true LRU
/// entry in O(log n).
struct CompiledRegexCache {
    entries: HashMap<String, (Option<std::sync::Arc<regex::Regex>>, u64)>,
    ages: BTreeMap<u64, String>,
    clock: u64,
}

impl CompiledRegexCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            ages: BTreeMap::new(),
            clock: 0,
        }
    }

    /// `Some(value)` means the key was present (with `value == None` for a
    /// cached failure); `None` means it must be compiled.
    fn get(&mut self, key: &str) -> Option<Option<std::sync::Arc<regex::Regex>>> {
        self.clock += 1;
        let stamp = self.clock;
        let (value, previous) = {
            let entry = self.entries.get_mut(key)?;
            let previous = entry.1;
            entry.1 = stamp;
            (entry.0.clone(), previous)
        };
        self.ages.remove(&previous);
        self.ages.insert(stamp, key.to_owned());
        Some(value)
    }

    fn put(&mut self, key: String, value: Option<std::sync::Arc<regex::Regex>>) {
        self.clock += 1;
        let stamp = self.clock;
        if let Some((_, previous)) = self.entries.insert(key.clone(), (value, stamp)) {
            self.ages.remove(&previous);
        }
        self.ages.insert(stamp, key);
        while self.entries.len() > REGEX_CACHE_CAPACITY {
            let Some((&oldest_stamp, _)) = self.ages.iter().next() else {
                break;
            };
            if let Some(oldest_key) = self.ages.remove(&oldest_stamp) {
                self.entries.remove(&oldest_key);
            }
        }
    }
}

static REGEX_CACHE: std::sync::OnceLock<std::sync::Mutex<CompiledRegexCache>> =
    std::sync::OnceLock::new();

#[cfg(test)]
std::thread_local! {
    /// Per-thread so one test's compiles cannot perturb another test running in
    /// parallel; the cache itself stays process-wide like production.
    static REGEX_COMPILATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_regex_compilation() {
    REGEX_COMPILATIONS.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
fn regex_compilation_count() -> usize {
    REGEX_COMPILATIONS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_regex_compilation_count() {
    REGEX_COMPILATIONS.with(|count| count.set(0));
}

fn compile_regex(source: &str) -> Option<std::sync::Arc<regex::Regex>> {
    #[cfg(test)]
    note_regex_compilation();
    regex::Regex::new(source).ok().map(std::sync::Arc::new)
}

/// Return the compiled form of `source`, compiling at most once per source (and
/// caching failures as non-matches). A poisoned lock is recovered rather than
/// propagated: a panic elsewhere must not turn every later rule into a
/// non-match.
fn cached_regex(source: &str) -> Option<std::sync::Arc<regex::Regex>> {
    let cache = REGEX_CACHE.get_or_init(|| std::sync::Mutex::new(CompiledRegexCache::new()));
    let mut guard = match cache.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(cached) = guard.get(source) {
        return cached;
    }
    drop(guard);

    let compiled = compile_regex(source);
    let mut guard = match cache.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.put(source.to_owned(), compiled.clone());
    compiled
}

/// `matchWildcardPattern` (`shellRuleMatching.ts:90-154`), reproduced with the
/// same transformation order so the accepted language is identical:
///
/// 1. trim the pattern; `\*` and `\\` become literal star/backslash,
/// 2. escape regex specials except `*`, which becomes `.*` (dotAll: a wildcard
///    may span newlines, so a heredoc body does not smuggle a second command),
/// 3. a pattern whose only wildcard is a trailing ` *` also matches the bare
///    prefix (`git *` matches `git`, but `a b  *` does not match `a b`),
/// 4. full-string match; `PowerShell` passes `case_insensitive = true`
///    (`powershellPermissions.ts:243`).
pub fn match_wildcard_pattern(pattern: &str, command: &str, case_insensitive: bool) -> bool {
    // Null-byte placeholders, same trick as the legacy module, so escaped
    // stars survive the `*` -> `.*` rewrite.
    const STAR: &str = "\u{0}ESCAPED_STAR\u{0}";
    const BACKSLASH: &str = "\u{0}ESCAPED_BACKSLASH\u{0}";

    let mut processed = String::new();
    let mut chars = pattern.trim().chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek() {
                Some('*') => {
                    processed.push_str(STAR);
                    chars.next();
                    continue;
                }
                Some('\\') => {
                    processed.push_str(BACKSLASH);
                    chars.next();
                    continue;
                }
                _ => {}
            }
        }
        processed.push(ch);
    }

    let unescaped_stars = processed.matches('*').count();
    let mut escaped = String::new();
    for ch in processed.chars() {
        if ch == '*' {
            escaped.push_str(".*");
        } else if ".+?^${}()|[]\\".contains(ch) {
            escaped.push('\\');
            escaped.push(ch);
        } else {
            escaped.push(ch);
        }
    }
    let mut regex_pattern = escaped.replace(STAR, "\\*").replace(BACKSLASH, "\\\\");
    if regex_pattern.ends_with(" .*") && unescaped_stars == 1 {
        regex_pattern.truncate(regex_pattern.len() - 3);
        regex_pattern.push_str("( .*)?");
    }

    let flags = if case_insensitive { "(?si)" } else { "(?s)" };
    let source = format!("{flags}^{regex_pattern}$");
    // The pattern is fully escaped, so a compile error is unreachable; a rule
    // that cannot compile must not match rather than grant. The cache makes the
    // normal path compile once per rule rather than once per tool call.
    cached_regex(&source).is_some_and(|regex| regex.is_match(command))
}

/// `SkillTool.checkPermissions` rule matching (`SkillTool.ts:451-467`).
///
/// The rule's leading `/` is normalised away, an exact rule matches the skill
/// name, and a `prefix:*` rule matches any skill whose name *starts with* the
/// prefix — no word boundary, so `review:*` matches `review-pr`.
fn skill_rule_matches(rule_content: &str, command_name: &str) -> bool {
    let normalized = rule_content.strip_prefix('/').unwrap_or(rule_content);
    if normalized == command_name {
        return true;
    }
    if let Some(prefix) = normalized.strip_suffix(":*") {
        return command_name.starts_with(prefix);
    }
    false
}

/// Which side of the permission question a rule is being asked for.
///
/// The two intents need opposite treatment and conflating them was a real bug:
///
/// * [`Grant`](Self::Grant) — an allow rule, the `--tools`/`--allowed-tools`
///   restrict list, or a skill's injected `allowed-tools`. A prefix or wildcard
///   grant that matched a *compound* command would auto-approve every
///   subcommand behind it (`Bash(git status:*)` matching
///   `git status; rm -rf ~`), so a grant keeps the conservative
///   "plain arguments only" guard below: quoting, substitution, redirection or
///   any control token disqualifies it, and the call falls through to the
///   prompt instead of being pre-approved.
/// * [`Restrict`](Self::Restrict) — a `deny` or `ask` rule. These are the
///   rules the user wrote to *stop* something, and they must fire on any
///   subcommand they name. Applying the grant guard to them silently disabled
///   every deny and ask rule as soon as the command contained a character
///   outside `[A-Za-z0-9 _\-./:=]` — i.e. for most real commands
///   (`curl -s "https://…"`, `rm -rf ~/build`, `git push --force-with-lease=main~2`,
///   any non-ASCII argument). A deny was turned into a fall-through, which is
///   an allow. Restrict rules therefore skip the guard and are additionally
///   asked of every subcommand, which is what legacy's split-then-match does
///   (`bashPermissions.ts:884-893`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuleMatchIntent {
    Grant,
    Restrict,
}

/// Legacy shell matching is performed on the trimmed command
/// (`bashPermissions.ts:787`, `powershellPermissions.ts:176`), and — for the
/// restriction buckets — on each subcommand of a compound command.
fn shell_rule_matches(
    content: &str,
    value: &str,
    case_insensitive: bool,
    intent: RuleMatchIntent,
) -> bool {
    let fold = |text: &str| {
        if case_insensitive {
            text.to_lowercase()
        } else {
            text.to_owned()
        }
    };
    let value = value.trim();
    let rule = parse_permission_rule(content);
    if shell_rule_matches_one(rule, &fold(value), intent, case_insensitive) {
        return true;
    }
    if intent == RuleMatchIntent::Restrict {
        // `cmd1 && curl evil` must still hit a `Bash(curl:*)` deny. Legacy
        // splits first and matches each subcommand; the splitter is the same
        // one the path validator uses, and it drops control operators and
        // redirection targets, so only the command words are tested.
        return crate::tools::bash_semantics::split_command_deprecated(value)
            .iter()
            .map(|subcommand| subcommand.trim())
            .filter(|subcommand| !subcommand.is_empty() && *subcommand != value)
            .any(|subcommand| {
                shell_rule_matches_one(rule, &fold(subcommand), intent, case_insensitive)
            });
    }
    false
}

/// One string against one parsed rule, with the intent-dependent guard.
fn shell_rule_matches_one(
    rule: ShellPermissionRule<'_>,
    value: &str,
    intent: RuleMatchIntent,
    case_insensitive: bool,
) -> bool {
    let fold = |text: &str| {
        if case_insensitive {
            text.to_lowercase()
        } else {
            text.to_owned()
        }
    };
    // Wildcard and prefix GRANTS only cover plain argument commands; keeping
    // shell control tokens, substitutions, quoting or redirections out means a
    // grant can never auto-allow a compound command. A restriction rule is the
    // opposite: it must match what the user named, however it is spelled.
    if intent == RuleMatchIntent::Grant
        && !matches!(rule, ShellPermissionRule::Exact(_))
        && !value.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '_' | '-' | '.' | '/' | ':' | '=')
        })
    {
        return false;
    }
    match rule {
        ShellPermissionRule::Exact(command) => fold(command) == value,
        ShellPermissionRule::Prefix(prefix) => {
            let prefix = fold(prefix);
            if prefix == value || value.starts_with(&format!("{prefix} ")) {
                return true;
            }
            // `xargs <prefix>` also matches a bare-xargs invocation
            // (`bashPermissions.ts:902-911`), so `Bash(grep:*)` covers
            // `xargs grep pattern`.
            let xargs = format!("xargs {prefix}");
            value == xargs || value.starts_with(&format!("{xargs} "))
        }
        ShellPermissionRule::Wildcard(pattern) => {
            match_wildcard_pattern(pattern, value, case_insensitive)
        }
    }
}

/// `permissionModeTitle` (`PermissionMode.ts:123-125`): the title used inside
/// approval messages, e.g. `Current permission mode (Plan Mode) requires …`.
pub fn permission_mode_title(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Default => "Default",
        PermissionMode::AcceptEdits => "Accept edits",
        PermissionMode::Plan => "Plan Mode",
        PermissionMode::BypassPermissions => "Bypass Permissions",
        PermissionMode::DontAsk => "Don't Ask",
        PermissionMode::Auto => "Auto mode",
    }
}

/// Where a permission rule came from (`permissions.ts:109-114`:
/// `SETTING_SOURCES` + `cliArg` / `command` / `session`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionRuleSource {
    UserSettings,
    ProjectSettings,
    LocalSettings,
    FlagSettings,
    PolicySettings,
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    CliArg,
    Command,
    Session,
}

impl PermissionRuleSource {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const ALL: [Self; 8] = [
        Self::UserSettings,
        Self::ProjectSettings,
        Self::LocalSettings,
        Self::FlagSettings,
        Self::PolicySettings,
        Self::CliArg,
        Self::Command,
        Self::Session,
    ];

    /// `getSettingSourceDisplayNameLowercase` (`settings/constants.ts:72-93`).
    pub fn display_name(self) -> &'static str {
        match self {
            Self::UserSettings => "user settings",
            Self::ProjectSettings => "shared project settings",
            Self::LocalSettings => "project local settings",
            Self::FlagSettings => "command line arguments",
            Self::PolicySettings => "enterprise managed settings",
            Self::CliArg => "CLI argument",
            Self::Command => "command configuration",
            Self::Session => "current session",
        }
    }
}

/// `permissionRuleSourceDisplayString` (`permissions.ts:116-120`).
pub fn permission_rule_source_display_string(source: PermissionRuleSource) -> &'static str {
    source.display_name()
}

/// The settings source a rule came from, so a rule loaded by `main.rs` does not
/// have to restate the mapping. The five `SettingSource` layers map 1:1 onto the
/// settings-shaped members of `PermissionRuleSource`.
impl From<crate::config::SettingSource> for PermissionRuleSource {
    fn from(source: crate::config::SettingSource) -> Self {
        match source {
            crate::config::SettingSource::User => Self::UserSettings,
            crate::config::SettingSource::Project => Self::ProjectSettings,
            crate::config::SettingSource::Local => Self::LocalSettings,
            crate::config::SettingSource::Flag => Self::FlagSettings,
            crate::config::SettingSource::Policy => Self::PolicySettings,
        }
    }
}

/// `SUPPORTED_RULE_BEHAVIORS` (`permissionsLoader.ts:46-50`): the three
/// `permissions.*` arrays settings.json may declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionRuleBehavior {
    Allow,
    Deny,
    Ask,
}

impl PermissionRuleBehavior {
    pub const ALL: [Self; 3] = [Self::Allow, Self::Deny, Self::Ask];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Ask => "ask",
        }
    }
}

/// One entry of a settings document's `permissions.allow` / `.deny` / `.ask`
/// array, tagged with the source it was read from (`PermissionRule`,
/// `PermissionRule.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionRule {
    pub source: PermissionRuleSource,
    pub behavior: PermissionRuleBehavior,
    /// Canonical rule string (`permissionRuleValueToString(permissionRuleValueFromString(x))`,
    /// the normalisation `permissionsLoader.ts:186-187` applies to raw entries).
    pub rule: String,
}

/// The `rootPathForSource` provenance of one rule TEXT inside one bucket.
///
/// WHY this exists: legacy keeps rules as OBJECTS, so `Read(/secrets/**)`
/// written in both `~/.claude/settings.json` (`userSettings`) and the project's
/// `.claude/settings.json` is TWO rule objects with different roots
/// (`rootPathForSource`, `filesystem.ts:746-759`): `~/.doge` for
/// `userSettings`, the project cwd for every other source. This port's three
/// buckets are de-duplicated by rule TEXT (`denied_tools` is even a plain
/// `HashSet<String>`), so the text alone cannot say which roots it must be
/// evaluated against.
///
/// The distinction is security-relevant, not cosmetic. Before this type, a
/// single global `user_settings_rules: HashSet<String>` meant "this text was
/// seen from userSettings", and `rule_matches` re-rooted the whole text to the
/// user config dir whenever it was set. With the same text in a project `deny`
/// and a user `allow`, the project deny was therefore evaluated at `~/.doge`
/// instead of the project cwd and silently stopped matching project paths —
/// the audit-backlog finding at `permissions.rs:4218-4220,4434`. Recording the
/// provenance per bucket and OR-ing the roots reproduces legacy's two objects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RuleRoots {
    /// Keep each source so removing a session rule cannot remove an identical
    /// user/project/policy rule. All sources except user settings share a root.
    sources: u16,
}

impl RuleRoots {
    /// The root a rule with no recorded settings provenance gets: CLI flags,
    /// `--allowed-tools` / skill grants and the pre-tracking behaviour are all
    /// project-rooted (`rootPathForSource` returns the cwd for them).
    const fn project() -> Self {
        Self {
            sources: 1 << PermissionRuleSource::CliArg as u16,
        }
    }

    /// Fold one settings source into the recorded provenance. Every source but
    /// `userSettings` shares the project root (`rootPathForSource`,
    /// `filesystem.ts:746-759`), so "project" is a single bit.
    fn merge(&mut self, source: PermissionRuleSource) {
        self.sources |= 1 << source as u16;
    }

    fn user(self) -> bool {
        self.sources & (1 << PermissionRuleSource::UserSettings as u16) != 0
    }

    fn project_root(self) -> bool {
        self.sources & !(1 << PermissionRuleSource::UserSettings as u16) != 0
    }
}

/// `shouldAllowManagedPermissionRulesOnly` (`permissionsLoader.ts:31-36`) for a
/// managed/policy settings document: when true, only that document's rules count.
pub fn allow_managed_permission_rules_only(policy_settings: &serde_json::Value) -> bool {
    policy_settings
        .get("allowManagedPermissionRulesOnly")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

/// `settingsJsonToRules` (`permissionsLoader.ts:91-114`): turn one settings
/// document's `permissions.{allow,deny,ask}` arrays into rules labelled with
/// `source`. Non-string entries are skipped -- the schema validator reports them
/// (config.rs `validate_permissions`), and a malformed entry must not become a
/// rule, while the surrounding valid entries still apply.
pub fn permission_rules_from_settings(
    settings: &serde_json::Value,
    source: PermissionRuleSource,
) -> Vec<PermissionRule> {
    let Some(permissions) = settings
        .get("permissions")
        .and_then(serde_json::Value::as_object)
    else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for behavior in PermissionRuleBehavior::ALL {
        let Some(entries) = permissions
            .get(behavior.as_str())
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for entry in entries {
            let Some(raw) = entry.as_str() else {
                continue;
            };
            let (tool_name, content) = crate::config::split_permission_rule(raw);
            // Legacy canonicalises the tool name through
            // `normalizeLegacyToolName` inside `permissionRuleValueFromString`
            // (`permissionRuleParser.ts:100/127/132`), so a settings entry of
            // `Task` is stored as `Agent`. Do the same, so the rule string the
            // policy holds is byte-identical to legacy's roundtrip and duplicate
            // legacy/canonical spellings collapse in one bucket.
            let tool_name = crate::tools::canonical_tool_name(&tool_name).to_owned();
            rules.push(PermissionRule {
                source,
                behavior,
                rule: crate::config::permission_rule_to_string(&tool_name, content.as_deref()),
            });
        }
    }
    rules
}

/// `loadAllPermissionRulesFromDisk` (`permissionsLoader.ts:120-133`) over
/// documents the caller already read: the `allowManagedPermissionRulesOnly`
/// short-circuit first (policy rules only, no disk walk), then every enabled
/// source in merge order.
pub fn permission_rules_for_sources(
    sources: &[(PermissionRuleSource, serde_json::Value)],
) -> Vec<PermissionRule> {
    let policy = sources
        .iter()
        .find(|(source, _)| *source == PermissionRuleSource::PolicySettings)
        .map(|(_, settings)| settings);
    if policy.is_some_and(allow_managed_permission_rules_only) {
        return permission_rules_from_settings(
            policy.expect("checked above"),
            PermissionRuleSource::PolicySettings,
        );
    }
    let mut rules = Vec::new();
    for (source, settings) in sources {
        rules.extend(permission_rules_from_settings(settings, *source));
    }
    rules
}

/// `ShadowType` (`shadowedRuleDetection.ts:14`): the behaviour that makes an
/// allow rule unreachable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowType {
    Ask,
    Deny,
}

impl ShadowType {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

/// One unreachable allow rule (`UnreachableRule`, `shadowedRuleDetection.ts:19-25`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreachableRule {
    pub rule: PermissionRule,
    pub reason: String,
    pub shadowed_by: PermissionRule,
    pub shadow_type: ShadowType,
    pub fix: String,
}

/// `isSharedSettingSource` (`shadowedRuleDetection.ts:61-67`): only
/// `projectSettings` / `policySettings` / `command` are visible to other
/// users. Every other source is personal.
pub fn is_shared_setting_source(source: PermissionRuleSource) -> bool {
    matches!(
        source,
        PermissionRuleSource::ProjectSettings
            | PermissionRuleSource::PolicySettings
            | PermissionRuleSource::Command
    )
}

fn generate_fix_suggestion(
    shadow_type: ShadowType,
    shadowing_rule: &PermissionRule,
    shadowed_rule: &PermissionRule,
) -> String {
    let shadowing_source = permission_rule_source_display_string(shadowing_rule.source);
    let shadowed_source = permission_rule_source_display_string(shadowed_rule.source);
    let (tool_name, _) = crate::config::split_permission_rule(&shadowing_rule.rule);
    match shadow_type {
        ShadowType::Deny => format!(
            "Remove the \"{tool_name}\" deny rule from {shadowing_source}, or remove the specific allow rule from {shadowed_source}"
        ),
        ShadowType::Ask => format!(
            "Remove the \"{tool_name}\" ask rule from {shadowing_source}, or remove the specific allow rule from {shadowed_source}"
        ),
    }
}

/// `detectUnreachableRules` (`shadowedRuleDetection.ts:193-234`): a specific
/// allow rule (`Bash(ls:*)`) is unreachable when a tool-wide deny or ask rule
/// for the same tool exists, because deny > ask > allow is evaluated first
/// (`decide_rule`). Deny wins over ask; tool-wide allow rules are not
/// shadowed. For `Bash` with sandbox auto-allow, a personal tool-wide ask
/// rule does not shadow (the user's own sandbox auto-allows); a shared ask
/// rule still warns because teammates may not have the sandbox.
pub fn detect_unreachable_rules(
    rules: &[PermissionRule],
    sandbox_auto_allow_enabled: bool,
) -> Vec<UnreachableRule> {
    let allows: Vec<&PermissionRule> = rules
        .iter()
        .filter(|r| r.behavior == PermissionRuleBehavior::Allow)
        .collect();
    let asks: Vec<&PermissionRule> = rules
        .iter()
        .filter(|r| r.behavior == PermissionRuleBehavior::Ask)
        .collect();
    let denies: Vec<&PermissionRule> = rules
        .iter()
        .filter(|r| r.behavior == PermissionRuleBehavior::Deny)
        .collect();

    let mut unreachable = Vec::new();
    for allow_rule in allows {
        let (allow_tool, allow_content) = crate::config::split_permission_rule(&allow_rule.rule);
        // Only specific allow rules can be shadowed.
        if allow_content.is_none() {
            continue;
        }
        // Deny shadowing first (more severe).
        let shadowing_deny = denies.iter().find(|deny| {
            let (tool, content) = crate::config::split_permission_rule(&deny.rule);
            tool == allow_tool && content.is_none()
        });
        if let Some(deny_rule) = shadowing_deny {
            let (tool_name, _) = crate::config::split_permission_rule(&deny_rule.rule);
            let shadow_source = permission_rule_source_display_string(deny_rule.source);
            unreachable.push(UnreachableRule {
                rule: (*allow_rule).clone(),
                reason: format!("Blocked by \"{tool_name}\" deny rule (from {shadow_source})"),
                shadowed_by: (*deny_rule).clone(),
                shadow_type: ShadowType::Deny,
                fix: generate_fix_suggestion(ShadowType::Deny, deny_rule, allow_rule),
            });
            continue;
        }
        // Ask shadowing.
        let shadowing_ask = asks.iter().find(|ask| {
            let (tool, content) = crate::config::split_permission_rule(&ask.rule);
            tool == allow_tool && content.is_none()
        });
        if let Some(ask_rule) = shadowing_ask {
            let (tool_name, _) = crate::config::split_permission_rule(&ask_rule.rule);
            if tool_name == "Bash" && sandbox_auto_allow_enabled {
                if !is_shared_setting_source(ask_rule.source) {
                    continue;
                }
                // Shared ask still warns (fall through).
            }
            let shadow_source = permission_rule_source_display_string(ask_rule.source);
            unreachable.push(UnreachableRule {
                rule: (*allow_rule).clone(),
                reason: format!("Shadowed by \"{tool_name}\" ask rule (from {shadow_source})"),
                shadowed_by: (*ask_rule).clone(),
                shadow_type: ShadowType::Ask,
                fix: generate_fix_suggestion(ShadowType::Ask, ask_rule, allow_rule),
            });
        }
    }
    unreachable
}

/// Why a call is being escalated to the user, for
/// `createPermissionRequestMessage` (`permissions.ts:137-211`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum PermissionRequestReason<'a> {
    /// A rule (already parsed into tool name + optional content) requires
    /// approval. Serialised with `permissionRuleValueToString`, so parentheses
    /// in the content are escaped in the message (`permissions.ts:157-163`).
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    Rule {
        tool_name: &'a str,
        rule_content: Option<&'a str>,
        source: PermissionRuleSource,
    },
    /// A `PermissionRequest` hook blocked or gates the call.
    Hook {
        hook_name: &'a str,
        reason: Option<&'a str>,
    },
    /// The current permission mode asks (`permissions.ts:198-201`).
    Mode { mode: PermissionMode },
    /// `safetyCheck` / `other` / `workingDir` / `asyncAgent` reasons carry
    /// their own message.
    Other(&'a str),
}

/// `createPermissionRequestMessage` (`permissions.ts:137-211`).
pub fn create_permission_request_message(
    tool_name: &str,
    reason: Option<PermissionRequestReason<'_>>,
) -> String {
    match reason {
        Some(PermissionRequestReason::Rule {
            tool_name: rule_tool,
            rule_content,
            source,
        }) => {
            let rule_string = crate::config::permission_rule_to_string(rule_tool, rule_content);
            format!(
                "Permission rule '{rule_string}' from {} requires approval for this {tool_name} command",
                permission_rule_source_display_string(source)
            )
        }
        Some(PermissionRequestReason::Hook { hook_name, reason }) => match reason {
            Some(reason) => format!("Hook '{hook_name}' blocked this action: {reason}"),
            None => {
                format!("Hook '{hook_name}' requires approval for this {tool_name} command")
            }
        },
        Some(PermissionRequestReason::Mode { mode }) => format!(
            "Current permission mode ({}) requires approval for this {tool_name} command",
            permission_mode_title(mode)
        ),
        Some(PermissionRequestReason::Other(reason)) => reason.to_owned(),
        None => format!(
            "Claude requested permissions to use {tool_name}, but you haven't granted it yet."
        ),
    }
}

/// `WebFetchTool.checkPermissions` deny message (`WebFetchTool.ts:134`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn webfetch_deny_message(rule_content: &str) -> String {
    format!("WebFetch denied access to {rule_content}.")
}

/// `SkillTool.checkPermissions` deny message (`SkillTool.ts:479`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SKILL_DENY_MESSAGE: &str = "Skill execution blocked by permission rules";

/// `SkillTool.checkPermissions` ask message (`SkillTool.ts:572`).
pub fn skill_ask_message(command_name: &str) -> String {
    format!("Execute skill: {command_name}")
}

/// `AskUserQuestionTool.checkPermissions` ask message
/// (`AskUserQuestionTool.tsx:182-188`).
pub const ASK_USER_QUESTION_MESSAGE: &str = "Answer questions?";

/// `ExitPlanModeV2Tool.checkPermissions` ask message
/// (`ExitPlanModeV2Tool.ts:233-238`).
pub const EXIT_PLAN_MODE_MESSAGE: &str = "Exit plan mode?";

/// The legacy `message` of an ask produced by a tool's own
/// `checkPermissions` (step 1c/1e of `hasPermissionsToUseToolInner`,
/// `permissions.ts:1208-1236`).
///
/// Only the tools whose own message differs from
/// `createPermissionRequestMessage`'s default have one:
///
/// * `AskUserQuestion` → `Answer questions?` (`AskUserQuestionTool.tsx:185`)
/// * `ExitPlanMode` → `Exit plan mode?` (`ExitPlanModeV2Tool.ts:236`)
/// * `Skill` → `Execute skill: {commandName}` (`SkillTool.ts:572`), where the
///   command name is the trimmed `skill` input with one leading `/` removed
///   (`SkillTool.ts:437-440`)
///
/// `WebFetch`'s ask message already *is* the default
/// (`WebFetchTool.ts:150`, `:177`) and `WebSearch`'s passthrough message is
/// replaced by the default at step 3 (`permissions.ts:1299-1310`), so both
/// return `None` here. An input that does not carry the tool's subject (for
/// example a `Skill` call without a `skill` string) also returns `None` —
/// legacy then keeps the passthrough default, because the tool's
/// `checkPermissions` is only called when the input schema parses
/// (`permissions.ts:1214-1223`).
pub fn tool_ask_message(tool_name: &str, input: Option<&serde_json::Value>) -> Option<String> {
    match tool_name {
        "AskUserQuestion" => Some(ASK_USER_QUESTION_MESSAGE.to_owned()),
        "ExitPlanMode" => Some(EXIT_PLAN_MODE_MESSAGE.to_owned()),
        "Skill" => skill_rule_subject(input).map(|subject| skill_ask_message(&subject)),
        _ => None,
    }
}

/// The model-facing denial text when a deny rule blocks a whole tool
/// (`permissions.ts:1087`, `:1179`): `Permission to use {toolName} has been
/// denied.` — no guidance suffix; the workaround guidance is only appended by
/// the auto-reject / don't-ask paths above.
pub fn tool_denied_message(tool_name: &str) -> String {
    format!("Permission to use {tool_name} has been denied.")
}

/// A PreToolUse hook's permission answer composed with the settings deny/ask
/// rules — legacy `resolveHookPermissionDecision`
/// (`src/services/tools/toolHooks.ts:332-433`) together with the invariant its
/// docstring names (`:321-331`): a hook `allow` does NOT bypass settings.json
/// deny/ask rules.
///
/// Legacy awaits the composition before it touches the tool
/// (`src/services/tools/toolExecution.ts:921-931`, shared with
/// `REPLTool/toolWrappers.ts`), so a hook `allow` can only remove the
/// *interactive prompt*: a matching settings `deny` still denies, and a
/// matching `ask` still asks. This is the seam that keeps
/// [`crate::hooks::HookPermissionResult`] — which the Rust hook layer computes
/// and otherwise drops — in the production decision.
#[derive(Clone, Debug, PartialEq)]
pub struct HookPermissionOutcome {
    /// The decision the caller acts on. When [`Self::consult_can_use_tool`] is
    /// set this is the decision the prompt *starts* from: legacy re-runs
    /// `hasPermissionsToUseTool` inside `canUseTool`
    /// (`src/hooks/useCanUseTool.tsx:37-40`), and for a hook `ask` that call is
    /// replaced by the hook result itself.
    pub decision: PermissionDecision,
    /// The input the decision was taken on — legacy's returned `input`
    /// (`toolHooks.ts:344`): the hook's `updatedInput` where the hook supplied
    /// one (allow/ask arms), the original input otherwise, including every deny
    /// arm (`:410` ignores `updatedInput`).
    pub input: serde_json::Value,
    /// Legacy's model-facing `message` when the composition produced one: the
    /// overriding settings rule's text, or the hook's own
    /// `permissionDecisionReason`. `None` means "render the decision's own text"
    /// — see [`HookPermissionOutcome::text`].
    pub message: Option<String>,
    /// `true` when legacy would `await canUseTool(...)`: the caller owns the
    /// interactive prompt (`tty` dialog / SDK `can_use_tool` round-trip) for
    /// [`Self::decision`].
    pub consult_can_use_tool: bool,
    /// Legacy's `forceDecision` (`toolHooks.ts:413-416`): a hook `ask` result
    /// the prompt renders instead of the policy's own ask text
    /// (`useCanUseTool.tsx:37`). `None` for every other arm.
    pub force_decision: Option<crate::hooks::HookPermissionResult>,
}

impl HookPermissionOutcome {
    /// The text legacy's caller renders for this decision: the composed
    /// `message` when the hook or an overriding rule supplied one, else
    /// [`PermissionDecision::message`]'s carrier text.
    pub fn text(&self, tool_name: &str) -> Option<String> {
        self.message
            .clone()
            .or_else(|| self.decision.message(tool_name, Some(&self.input)))
    }
}

/// The deny/ask half of `checkRuleBasedPermissions`
/// (`src/utils/permissions/permissions.ts:1071-1145`) over an already-decided
/// policy: `None` is the "no rule objects" answer, which is what lets a hook
/// `allow` stand (`toolHooks.ts:378-385`).
fn settings_rule_verdict(
    decision: PermissionDecision,
    tool_name: &str,
    input: &serde_json::Value,
) -> Option<crate::hooks::HookRuleVerdict> {
    match decision.outcome() {
        // A rule-level allow (or an unknown tool, which legacy never routes
        // through the hook path) never overrides the hook's own answer.
        PermissionOutcome::Allow | PermissionOutcome::Unknown => None,
        PermissionOutcome::Deny => Some(crate::hooks::HookRuleVerdict::Deny {
            message: decision
                .message(tool_name, Some(input))
                .unwrap_or_else(|| tool_denied_message(tool_name)),
        }),
        PermissionOutcome::NeedsApproval => Some(crate::hooks::HookRuleVerdict::Ask {
            message: decision
                .message(tool_name, Some(input))
                .unwrap_or_else(|| create_permission_request_message(tool_name, None)),
        }),
    }
}

/// Compose a PreToolUse hook's [`crate::hooks::HookPermissionResult`] with the
/// settings decision — legacy `resolveHookPermissionDecision`
/// (`src/services/tools/toolHooks.ts:332-433`).
///
/// Precedence, in legacy's source order:
///
/// 1. hook `deny` wins outright and the rules are never consulted
///    (`toolHooks.ts:408-411`), carrying the hook's own message and the
///    ORIGINAL input.
/// 2. hook `ask` also skips the rules: the hook result is the `forceDecision`
///    the prompt renders (`toolHooks.ts:413-431`, `useCanUseTool.tsx:37`).
/// 3. hook `allow` — the rules decide, on the hook's `updatedInput`
///    (`toolHooks.ts:372-405`): no rule keeps the hook allow, a deny becomes the
///    decision with the rule's own text, an ask defers to the prompt.
/// 4. neither (no hook, or a passthrough) — unchanged: the rules decide and the
///    caller prompts on an ask.
///
/// The interaction guards stay inside
/// [`crate::hooks::resolve_hook_permission_decision`]; `settings` is called at
/// most once and only after them, exactly like legacy's lazy
/// `checkRuleBasedPermissions`.
pub fn resolve_hook_permission(
    hook: Option<&crate::hooks::HookPermissionResult>,
    input: &serde_json::Value,
    tool_name: &str,
    requires_interaction: bool,
    require_can_use_tool: bool,
    settings: impl FnOnce(&serde_json::Value) -> PermissionDecision,
) -> HookPermissionOutcome {
    use crate::hooks::{HookPermissionDecision, PermissionBehavior};

    // `hookInput` (`toolHooks.ts:348`): the hook's `updatedInput` when it has
    // one, else the original input. The deny arm keeps the original (`:410`),
    // and every deferred arm prompts on this value.
    let effective = match hook {
        Some(hook) if hook.behavior != PermissionBehavior::Deny => {
            hook.updated_input.clone().unwrap_or_else(|| input.clone())
        }
        _ => input.clone(),
    };
    let mut settings = Some(settings);
    let mut rule_decision: Option<PermissionDecision> = None;
    let plan = crate::hooks::resolve_hook_permission_decision(
        hook,
        input,
        requires_interaction,
        require_can_use_tool,
        || {
            let check = settings.take()?;
            let decision = check(&effective);
            rule_decision = Some(decision);
            settings_rule_verdict(decision, tool_name, &effective)
        },
    );
    match plan.decision {
        HookPermissionDecision::Decided(result) => match rule_decision {
            // Hook allow + a settings deny: the rule replaces the hook's
            // answer and supplies the text (`toolHooks.ts:386-391`). Only the
            // allow arm ever runs the rule check, so a `Decided` here with a
            // rule in hand is always that composition.
            Some(rule) => HookPermissionOutcome {
                message: rule.message(tool_name, Some(&effective)),
                decision: rule,
                input: plan.input,
                consult_can_use_tool: false,
                force_decision: None,
            },
            // The hook's own decision, taken without the rules: an allow no rule
            // objected to (`toolHooks.ts:378-385`) or a deny (`:408-411`), whose
            // message is the hook's `permissionDecisionReason`.
            None => HookPermissionOutcome {
                decision: match result.behavior {
                    PermissionBehavior::Deny => PermissionDecision::Deny,
                    _ => PermissionDecision::Allow,
                },
                message: result.message.clone(),
                input: plan.input,
                consult_can_use_tool: false,
                force_decision: None,
            },
        },
        HookPermissionDecision::CanUseTool(force) => {
            // Every remaining legacy arm awaits `canUseTool` (`:396-431`).
            let hook_ask = force.is_some();
            let decision = if hook_ask {
                // The forced hook result IS the decision the prompt shows; the
                // settings rules are not consulted (`useCanUseTool.tsx:37`).
                PermissionDecision::NeedsApproval
            } else {
                // No hook / passthrough / an allow behind an interaction guard:
                // the rules decide, on the effective input. `rule_decision` is
                // already set when the allow arm's check produced an ask.
                rule_decision
                    .take()
                    .or_else(|| settings.take().map(|check| check(&effective)))
                    .unwrap_or(PermissionDecision::NeedsApproval)
            };
            HookPermissionOutcome {
                message: force.as_ref().and_then(|hook| hook.message.clone()),
                decision,
                input: plan.input,
                consult_can_use_tool: true,
                force_decision: force,
            }
        }
    }
}

/// [`resolve_hook_permission`] over a policy and a call: the settings half is
/// [`Permissions::decide_call`] on the composed input, which is legacy's
/// `checkRuleBasedPermissions(tool, hookInput, toolUseContext)`
/// (`toolHooks.ts:373-377`).
pub fn resolve_hook_permission_for_call(
    hook: Option<&crate::hooks::HookPermissionResult>,
    call: &ToolCall,
    context: &PermissionContext,
    permissions: &Permissions,
    requires_interaction: bool,
    require_can_use_tool: bool,
) -> HookPermissionOutcome {
    resolve_hook_permission(
        hook,
        &call.input,
        &call.name,
        requires_interaction,
        require_can_use_tool,
        |effective| {
            if effective == &call.input {
                return permissions.decide_call(call, context);
            }
            let mut judged = call.clone();
            judged.input = effective.clone();
            permissions.decide_call(&judged, context)
        },
    )
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionContext {
    pub description: Option<String>,
    /// Optional classification for registry-provided tools such as MCP tools.
    /// Built-in names are classified from their name when this is absent.
    pub kind: Option<ToolKind>,
}

/// Tools that remain available while plan mode is active.
///
/// Everything else the registry knows about is denied, so plan mode cannot be
/// used to mutate the workspace or run processes.
const PLAN_MODE_ALLOWED: &[&str] = &[
    "Read",
    "Glob",
    "Grep",
    "TodoWrite",
    "AskUserQuestion",
    "EnterPlanMode",
    "ExitPlanMode",
    "WebFetch",
    "WebSearch",
];

/// Every built-in tool name the policy knows about.
pub const BUILTIN_TOOL_NAMES: &[&str] = &[
    "Read",
    "Edit",
    "Write",
    "Glob",
    "Grep",
    "Bash",
    "PowerShell",
    "TodoWrite",
    "WebFetch",
    "WebSearch",
    "NotebookEdit",
    "AskUserQuestion",
    "EnterPlanMode",
    "ExitPlanMode",
    "Skill",
];

#[derive(Clone, Debug)]
pub struct Permissions {
    pub read: Decision,
    pub write: Decision,
    pub process: Decision,
    plan_mode: bool,
    /// *Restrict* list: when present, a tool that matches no rule is denied.
    ///
    /// Legacy expresses restriction as deny rules: `--tools` arrives as
    /// `baseToolsCli` and `permissionSetup.ts:900-909` denies every tool outside
    /// that set. There is no `--base-tools` CLI flag; `baseTools` is just the
    /// local name `src/main.tsx:1101` gives the `--tools` option. Kept separate
    /// from [`Permissions::grant_rules`] because `--allowed-tools` never denies.
    allowed_tools: Option<HashSet<String>>,
    /// *Grant* rules that only ever allow: legacy `alwaysAllowRules`
    /// (`permissions.ts:getAllowRules` builds rules with `ruleBehavior: 'allow'`).
    /// `--allowed-tools` (`permissionSetup.ts:982`, `{ cliArg: parsedAllowedToolsCli }`),
    /// a skill's `allowed-tools` frontmatter (`SkillTool.ts:779`,
    /// `loadSkillsDir.ts:385`) and settings.json `permissions.allow`
    /// (`permissionsLoader.ts:120-133` → `applyPermissionRulesToPermissionContext`,
    /// `permissionSetup.ts:978-991`) all feed it, and legacy only ever *unions*
    /// into it -- none of them restricts the tool set.
    grant_rules: Vec<String>,
    /// *Ask* rules: legacy `alwaysAskRules` (`getAskRules`, `permissions.ts:223-231`).
    /// Only settings.json `permissions.ask` populates it today
    /// (`permissionsLoader.ts:101-112`); `--allowed-tools`/`--disallowed-tools`
    /// have no ask counterpart (`permissionSetup.ts:982-984` starts ask empty).
    ///
    /// Kept in its own bucket because legacy evaluates it at step 1b, *before*
    /// the whole-tool allow at step 2b (`permissions.ts:1184-1206` vs
    /// `:1283-1297`): a tool the user advertised as "always prompt" must not be
    /// silently pre-approved by a grant.
    ask_rules: Vec<String>,
    denied_tools: HashSet<String>,
    /// Denials implied by plan mode. Kept apart from `denied_tools` so leaving
    /// plan mode cannot erase a user-configured `--disallowed-tools` rule.
    plan_denials: HashSet<String>,
    /// Don't-ask mode: an outcome that would prompt becomes a denial instead.
    dont_ask: bool,
    known_tools: HashSet<String>,
    overrides: std::collections::HashMap<String, Decision>,
    /// Absolute roots a `Read(…)`/`Edit(…)` path rule is resolved against.
    /// `None` until the integration supplies them (main.rs owns cwd and home),
    /// which keeps such rules behaving as they always did — literal/wildcard
    /// over the raw input — instead of silently changing an outcome just
    /// because this module learned about gitignore.
    file_roots: Option<FilePathRoots>,
    additional_working_directories: Vec<String>,
    /// `rootPathForSource` provenance of each rule TEXT, tracked PER BUCKET
    /// because each bucket is de-duplicated independently and a path is only
    /// matched against the roots of the bucket being consulted.
    ///
    /// A single global `userSettings` text set was the bug the audit backlog
    /// records (`permissions.rs:4218-4220,4434`): the same text in a project
    /// `deny` and a user `allow` re-rooted the project deny at `~/.doge`, so it
    /// no longer matched the project paths it was written to block. Per-bucket
    /// `RuleRoots` keeps legacy's two objects (`filesystem.ts:746-759`) apart.
    /// A text absent from its bucket's map is project-rooted
    /// ([`RuleRoots::project`]), which preserves the pre-tracking behaviour for
    /// CLI flags, `--allowed-tools` grants and direct
    /// [`Permissions::with_permission_rules`] callers.
    denied_rule_roots: HashMap<String, RuleRoots>,
    ask_rule_roots: HashMap<String, RuleRoots>,
    grant_rule_roots: HashMap<String, RuleRoots>,
    /// The mode this policy currently implements, kept because the `Bash`
    /// branch of [`Permissions::decide_rule`] has to hand the mode down to the
    /// path validator, which reads it (`isPathAllowed` only auto-allows a
    /// write/create inside the working directory in `acceptEdits` —
    /// `pathValidation.ts:198-210`). Rebuilt by [`Permissions::apply_mode`], so
    /// it can never drift from the read/write/process baselines it is set with.
    mode: PermissionMode,
    /// The auto-mode classifier's verdict for the `Bash` check, or `None` when
    /// no classifier runs.
    ///
    /// Legacy gates the classifier on `feature('TRANSCRIPT_CLASSIFIER')`
    /// (`permissions.ts:518-521`), which is OFF in this build, so the default
    /// keeps [`Permissions::decide_bash`] exactly as inert as legacy's
    /// dead-code-eliminated branch. This is the same caller-owned seam
    /// [`crate::tools::BashPermissionSeams::auto_mode_verdict`] exposes at the
    /// tool layer; storing it on the policy lets a provider-backed build (or a
    /// test) drive the classifier through the real `decide_call` entry point
    /// rather than calling the tool check directly.
    auto_mode_verdict: Option<crate::tools::AutoModeVerdict>,
}

/// Per-tool defaults that differ from the read/write/process baseline, taken
/// from each legacy tool's `checkPermissions`:
///
/// * `TodoWrite` returns `{ behavior: 'allow' }` unconditionally.
/// * `EnterPlanMode` inherits the `buildTool` default, which is `allow`.
/// * `WebFetch` asks unless a rule or preapproved host allows it.
/// * `WebSearch` passes through to the general permission system, which asks.
/// * `AskUserQuestion` and `ExitPlanMode` return `{ behavior: 'ask' }`.
/// * `Skill` asks unless a rule allows the specific skill.
fn default_overrides() -> std::collections::HashMap<String, Decision> {
    [
        ("TodoWrite", Decision::Allow),
        ("EnterPlanMode", Decision::Allow),
        ("WebFetch", Decision::Ask),
        ("WebSearch", Decision::Ask),
        ("AskUserQuestion", Decision::Ask),
        ("ExitPlanMode", Decision::Ask),
        ("Skill", Decision::Ask),
    ]
    .into_iter()
    .map(|(name, decision)| (name.to_owned(), decision))
    .collect()
}

impl Default for Permissions {
    fn default() -> Self {
        Self {
            read: Decision::Allow,
            write: Decision::Ask,
            process: Decision::Ask,
            plan_mode: false,
            allowed_tools: None,
            grant_rules: Vec::new(),
            ask_rules: Vec::new(),
            denied_tools: HashSet::new(),
            plan_denials: HashSet::new(),
            dont_ask: false,
            overrides: default_overrides(),
            file_roots: None,
            additional_working_directories: Vec::new(),
            denied_rule_roots: HashMap::new(),
            ask_rule_roots: HashMap::new(),
            grant_rule_roots: HashMap::new(),
            mode: PermissionMode::Default,
            auto_mode_verdict: None,
            known_tools: BUILTIN_TOOL_NAMES
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        }
    }
}

fn builtin_kind(name: &str) -> Option<ToolKind> {
    match name {
        "Read" | "Glob" | "Grep" | "LSP" => Some(ToolKind::Read),
        "Edit" | "Write" | "NotebookEdit" => Some(ToolKind::Write),
        "Bash" | "PowerShell" => Some(ToolKind::Process),
        _ => None,
    }
}

/// Parse an opt-in CLI rule against active tool names. The caller should run
/// this before execution; a typo must never become a silent permission grant.
///
/// This is the entry point both production call sites use today — the
/// `--allowed-tools`/`--disallowed-tools` validation in `main.rs`
/// `tool_permissions` and the skill `allowed-tools` grant path. Neither can say
/// *where* the rule came from, so when the lookup fails the reader has to
/// rediscover that themselves. A rule that fails here is far more often a
/// swallowed positional than a typo, because legacy declares the tool flags as
/// variadic `<tools...>` (`src/main.tsx:994`): `codeness -p --allowed-tools Bash
/// run it` parses `run` and `it` as *rules*, and the bail then blames the tool
/// registry for what is really an argv-order mistake. Use
/// [`validate_rule_with_origin`] at any new call site so the message names the
/// feed; this wrapper keeps the two-argument shape the existing callers need.
pub fn validate_rule(rule: &str, active: &HashSet<String>) -> anyhow::Result<()> {
    validate_rule_with_origin(rule, active, "a CLI or skill permission rule")
}

/// [`validate_rule`] with the source of the rule named in the failure, so a
/// `permission tool … is unavailable` message can be diagnosed from the message
/// alone instead of by re-reading every installer.
pub fn validate_rule_with_origin(
    rule: &str,
    active: &HashSet<String>,
    origin: &str,
) -> anyhow::Result<()> {
    if rule.is_empty() {
        anyhow::bail!("invalid permission rule: {rule}");
    }
    // Split with the legacy parser: escaped parentheses inside the content are
    // not delimiters and `Tool()`/`Tool(*)` are valid tool-wide rules
    // (`permissionRuleParser.ts:93-133`), and the tool name resolves through
    // the legacy aliases `Task` -> `Agent` (`permissionRuleParser.ts:31-33`).
    // A structurally malformed rule falls back to the whole string as its tool
    // name, which fails the registry lookup below, like legacy's unmatched rule.
    let (base, _) = crate::config::split_permission_rule(rule);
    let known = active.contains(crate::tools::canonical_tool_name(&base))
        || active.iter().any(|name| {
            name.starts_with("mcp__")
                && (name.starts_with(&format!("{base}__"))
                    || base
                        .strip_suffix("__*")
                        .is_some_and(|prefix| name.starts_with(&format!("{prefix}__"))))
        });
    if !known {
        // Three facts make this self-diagnosing, in the order that saves the
        // most time: which feed produced the rule, how many names it was
        // checked against (zero proves the installer never ran, so the
        // "unavailable" message is not falsely blamed on a typo), and whether
        // the rejected text is a plain word that argv-order could have fed in.
        let active_count = active.len();
        let diagnosis = if active_count == 0 {
            String::from(
                "; nothing is registered yet, so the code that builds the active \
                 tool set never ran before validating (see main.rs tool_permissions)",
            )
        } else if rule_matches_a_prompt_word(rule) {
            format!(
                "; {active_count} active names, and {rule:?} is not shaped like a \
                 tool name. Legacy declares these flags variadic \
                 `--tools`/`--allowed-tools`/`--disallowed-tools <tools...>` \
                 (src/main.tsx:994), which consumes every following bare word, so \
                 pass the prompt BEFORE them or end the list with `--`"
            )
        } else {
            format!("; {active_count} active names checked")
        };
        anyhow::bail!(
            "permission tool {rule} is unavailable in the active tool registry \
             (source: {origin}{diagnosis})"
        );
    }
    Ok(())
}

/// True when `rule` is a single bare lowercase word of ordinary prose — the
/// shape a swallowed positional argument has, and the shape no built-in or MCP
/// tool name uses (built-ins are `CamelCase`, MCP names carry `__`).
fn rule_matches_a_prompt_word(rule: &str) -> bool {
    if rule.contains('(') || rule.contains(')') || rule.contains("__") {
        return false;
    }
    let mut characters = rule.chars().peekable();
    characters
        .peek()
        .is_some_and(|first| first.is_ascii_lowercase())
        && rule.len() < 20
        && rule.chars().all(|c| c.is_ascii_alphabetic())
}

/// The `--tools` *preset*: the set of names legacy is willing to narrow.
///
/// `getToolsForDefaultPreset()` (`src/tools.ts:179-183`) is not the advertised
/// pool and not `getAllBaseTools()` — it is `getAllBaseTools()` filtered through
/// each tool's own `isEnabled()`, which is exactly what
/// [`crate::tools::definitions_advertised_for`] models, so the membership is
/// derived from that gating code rather than a hand-maintained list. The two MCP
/// resource tools are added because legacy lists them unconditionally in
/// `getAllBaseTools()` (`src/tools.ts:245-246`) and the probe confirms they are
/// in the measured preset even with no server registered
/// (`.tmp-vim-probe/tools-oracle-default.json`, `defaultPreset`).
///
/// Why this exists at all: `permissionSetup.ts:907-908` computes the
/// `--tools`-implied denials as `allToolNames.filter(t => !baseToolsSet.has(t))`
/// where `allToolNames` is *this* set. A tool outside it therefore survives being
/// left out of `--tools` — which is how an MCP tool, `StructuredOutput` or
/// `ToolSearch` keeps working under `--tools Read`, and precisely what a plain
/// allow-list `retain` gets wrong.
pub fn default_preset_tool_names(
    swarms_enabled: bool,
    interactive: bool,
    enable_tasks_env: Option<String>,
) -> HashSet<String> {
    let mut preset: HashSet<String> =
        crate::tools::definitions_advertised_for(swarms_enabled, interactive, enable_tasks_env)
            .into_iter()
            .map(|definition| definition.name)
            .collect();
    // Measured in the probe's `defaultPreset`; absent from the 28-name table
    // because the Rust pool only adds them once a server advertises resources
    // (`main.rs` `family_tool_definitions`), while legacy's *preset* does not
    // depend on that.
    preset.insert(crate::mcp::LIST_MCP_RESOURCES_TOOL_NAME.to_owned());
    preset.insert(crate::mcp::READ_MCP_RESOURCE_TOOL_NAME.to_owned());
    preset
}

/// `parseToolListFromCLI` (`permissionSetup.ts:813-870`), character for
/// character. The tokenizer, not a `split(',')`, is load-bearing: `--tools`
/// arrives from clap comma-split, but a single occurrence may still carry
/// space-separated names, and `Read(*.md)` must survive as one entry because
/// commas and spaces inside parentheses are not separators.
///
/// Faithfully ported quirks: a stray `)` CLOSES the paren state (no nesting
/// counter), and an entry is pushed trimmed. A falsy element contributes nothing
/// (`if (!toolString) continue`).
pub fn parse_tool_list_from_cli(tools: &[String]) -> Vec<String> {
    fn push_trimmed(result: &mut Vec<String>, current: &mut String) {
        let trimmed = current.trim();
        if !trimmed.is_empty() {
            result.push(trimmed.to_owned());
        }
        current.clear();
    }

    let mut result: Vec<String> = Vec::new();
    for tool_string in tools {
        let mut current = String::new();
        let mut in_parens = false;
        for character in tool_string.chars() {
            match character {
                '(' => {
                    in_parens = true;
                    current.push(character);
                }
                ')' => {
                    in_parens = false;
                    current.push(character);
                }
                ',' if !in_parens => push_trimmed(&mut result, &mut current),
                ' ' if !in_parens => {
                    // Legacy only resets `current` inside the push branch here;
                    // a blank run of spaces is therefore a no-op either way, so
                    // the two formulations agree.
                    if !current.trim().is_empty() {
                        push_trimmed(&mut result, &mut current);
                    }
                }
                other => current.push(other),
            }
        }
        if !current.trim().is_empty() {
            result.push(current.trim().to_owned());
        }
    }
    result
}

/// `parseBaseToolsFromCLI` (`permissionSetup.ts:652-665`): if the joined
/// argument is exactly a preset keyword (`TOOL_PRESETS = ['default']`,
/// `src/tools.ts:161-171`, matched case-insensitively after trimming), the base
/// set *is* the whole preset; otherwise it is the tokenized list.
pub fn parse_base_tools_from_cli(base_tools: &[String], preset: &HashSet<String>) -> Vec<String> {
    if base_tools.is_empty() {
        return Vec::new();
    }
    // `baseTools.join(' ').trim()` then `parseToolPreset` lowercases.
    let joined = base_tools.join(" ").trim().to_ascii_lowercase();
    if joined == "default" {
        let mut names: Vec<String> = preset.iter().cloned().collect();
        names.sort();
        return names;
    }
    parse_tool_list_from_cli(base_tools)
}

/// The denials `--tools` implies, i.e. `permissionSetup.ts:902-909`'s
/// `toolsToDisallow`: preset names that the caller's base list does not cover.
///
/// This is a *denial* set and only ever a denial set — it answers "which tools
/// did omitting you deny", never "which tools may run". Grants live elsewhere
/// (`grant_rules`, fed by `--allowed-tools` and skill `allowed-tools`
/// frontmatter) and legacy's `alwaysAllowRules` has no code path that produces a
/// deny; keeping the two functions apart is what preserves that. The base set is
/// resolved through `normalizeLegacyToolName` (`permissionSetup.ts:906`), which
/// is [`crate::tools::canonical_tool_name`], so `--tools Task` keeps `Agent`.
pub fn tools_denied_by_base_tools(
    base_tools: &[String],
    preset: &HashSet<String>,
) -> HashSet<String> {
    let base = parse_base_tools_from_cli(base_tools, preset);
    let covered: HashSet<String> = base
        .iter()
        .map(|name| crate::tools::canonical_tool_name(name).to_owned())
        .collect();
    preset
        .iter()
        .filter(|name| !covered.contains(crate::tools::canonical_tool_name(name)))
        .cloned()
        .collect()
}

/// The input field a tool's content rule is matched against, for the tools
/// whose rule content is the input itself (`FileReadTool.ts:396`,
/// `FileEditTool.ts:123`, `GrepTool.ts:199`, `GlobTool.ts:92`).
fn rule_content(name: &str, input: Option<&serde_json::Value>) -> Option<String> {
    let value = |field: &str| {
        input
            .and_then(|input| input.get(field))
            .and_then(|value| value.as_str())
            .map(str::to_owned)
    };
    match name {
        "Read" | "Edit" | "Write" => value("file_path"),
        "NotebookEdit" => value("notebook_path"),
        "Glob" | "Grep" => value("pattern"),
        _ => None,
    }
}

/// The skill name a `Skill(name)` rule is matched against
/// (`SkillTool.ts:437-440`): trimmed, with one leading `/` removed.
fn skill_rule_subject(input: Option<&serde_json::Value>) -> Option<String> {
    let raw = input?.get("skill")?.as_str()?;
    let trimmed = raw.trim();
    Some(trimmed.strip_prefix('/').unwrap_or(trimmed).to_owned())
}

/// The `domain:<host>` content for `WebFetch(domain:…)` rules
/// (`WebFetchTool.ts:50-64`); an unparseable URL has no rule content.
fn webfetch_rule_content(input: Option<&serde_json::Value>) -> Option<String> {
    let url = input?.get("url")?.as_str()?;
    let parsed = reqwest::Url::parse(url).ok()?;
    Some(format!("domain:{}", parsed.host_str().unwrap_or_default()))
}

/// Tool-name half of a rule (`toolMatchesRule`, `permissions.ts:238-269`),
/// including the MCP server-prefix forms: `mcp__server` and `mcp__server__*`
/// cover that server's tools.
fn tool_rule_matches(rule_tool: &str, name: &str) -> bool {
    let name = crate::tools::canonical_tool_name(name);
    let rule_tool = crate::tools::canonical_tool_name(rule_tool);
    if rule_tool == name {
        return true;
    }
    // Legacy (`permissions.ts:258-268`) parses BOTH sides with
    // `mcpInfoFromString` (`mcpStringUtils.ts:19-32`) and matches only when the
    // rule names a WHOLE server — its tool half is absent (`mcp__server`) or the
    // wildcard (`mcp__server__*`) — AND that server equals the tool's server. A
    // `starts_with` prefix test is NOT equivalent and used to over-match here:
    // MCP tool names may themselves contain `__` (legacy documents exactly this
    // at `mcpStringUtils.ts:13-17`), so a rule `mcp__server__deep` would
    // prefix-match the tool `mcp__server__deep__tool`, while legacy resolves
    // that rule to server `server` / tool `deep` and REFUSES the match. Likewise
    // a bare `mcp` rule parses to `null` in legacy (no server segment) and
    // matches nothing, but `name.starts_with("mcp__")` caught every MCP tool.
    // The shared parser reproduces the boundary; only the equality branch above
    // can match a rule that names a specific MCP tool.
    let Some((rule_server, rule_mcp_tool)) = crate::config::mcp_info_from_string(rule_tool) else {
        return false;
    };
    let Some((tool_server, _)) = crate::config::mcp_info_from_string(name) else {
        return false;
    };
    (rule_mcp_tool.is_none() || rule_mcp_tool.as_deref() == Some("*")) && rule_server == tool_server
}

/// The absolute paths a `Read(...)` / `Edit(...)` rule pattern is resolved
/// against. Legacy derives these from session state (`patternWithRoot`,
/// `filesystem.ts:853-917`); the matcher itself stays pure, so every value is
/// supplied by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePathRoots {
    /// Session working directory: the base for relative rule subjects and the
    /// fallback root (`matchingRuleForInput`, `filesystem.ts:992-995`).
    pub cwd: String,
    /// `patternWithRoot`'s `homedir()` for `~/…` patterns (`filesystem.ts:893-898`).
    pub home: String,
    /// Root for a leading-single-`/` pattern from the project-local sources:
    /// legacy's `rootPathForSource(rule.source)` (`filesystem.ts:746-759`) is
    /// the project cwd for `cliArg`/`command`/`session`/`projectSettings`/
    /// `localSettings`/`policySettings`. A `userSettings` rule is re-rooted at
    /// `~/.doge` ([`FilePathRoots::user_settings_root`]) instead, so the caller
    /// passes cwd here for every source it merges.
    pub settings_root: String,
}

impl FilePathRoots {
    /// Build the roots from values the caller already resolved, refusing to
    /// produce a half-populated set: an empty or non-UTF-8 cwd/home would make
    /// every path rule silently miss, which is worse than leaving the rules on
    /// their previous (unwired) behaviour. Returns `None` in that case so the
    /// caller can skip [`Permissions::with_file_roots`] entirely.
    pub fn new(
        cwd: Option<&std::path::Path>,
        home: Option<&std::path::Path>,
        settings_root: Option<&std::path::Path>,
    ) -> Option<Self> {
        let text = |path: Option<&std::path::Path>| {
            path.and_then(|path| path.to_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| value.replace('\\', "/"))
        };
        let (cwd, home, settings_root) = (text(cwd), text(home), text(settings_root));
        Some(Self {
            cwd: cwd?,
            home: home?,
            settings_root: settings_root?,
        })
    }

    /// `getClaudeConfigHomeDir()` (`envUtils.ts:7-14`): `$CLAUDE_CONFIG_DIR`,
    /// else `<homedir>/.doge`, NFC-normalized as legacy normalizes it. This is
    /// `rootPathForSource('userSettings')` (`settings.ts:239-241`).
    fn user_settings_root(&self) -> String {
        let from_env = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .map(|value| crate::config::normalize_path_nfc(&value))
            .and_then(|value| value.to_str().map(str::to_owned));
        let root = from_env.unwrap_or_else(|| format!("{}/.doge", self.home));
        normalize_posix_path(&root.replace('\\', "/"))
    }
}

/// `expandPath` (`utils/path.ts:32-85`) for the file-rule matcher, with the
/// base directory and home passed in rather than read. Normalisation is the
/// POSIX one legacy hands to `ignore()` after `windowsPathToPosixPath`
/// (`filesystem.ts:963-966`), so `\` and `/` are interchangeable on input.
pub(crate) fn expand_path_for_rule(path: &str, roots: &FilePathRoots) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return normalize_posix_path(&roots.cwd);
    }
    let trimmed = trimmed.replace('\\', "/");
    let joined = if trimmed == "~" {
        roots.home.clone()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("{}/{}", roots.home, rest)
    } else if is_posix_absolute(&trimmed) {
        trimmed
    } else {
        format!("{}/{}", roots.cwd, trimmed)
    };
    normalize_posix_path(&joined)
}

fn is_posix_absolute(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with("//")
        || (path.len() >= 3
            && path.as_bytes()[1] == b':'
            && path.as_bytes()[0].is_ascii_alphabetic()
            && matches!(path.as_bytes()[2], b'/'))
}

/// Legacy's leading-shape UNC test (`filesystem.ts:1054`, repeated verbatim at
/// `:442` and `fsOperations.ts:306`): the RAW subject starts with `\\` or `//`.
/// Not platform-gated — legacy runs it everywhere, because on Windows both
/// separator spellings reach a redirector and on POSIX it costs nothing.
fn starts_with_unc_shape(path: &str) -> bool {
    path.starts_with(r"\\") || path.starts_with("//")
}

/// `isClaudeSettingsPath`'s two unconditional tails (`filesystem.ts:210-216`),
/// in the comparison form produced by [`claude_config_comparison_path`].
const CLAUDE_SETTINGS_TAILS: &[&str] = &[".claude/settings.json", ".claude/settings.local.json"];

/// The directories `isClaudeConfigFilePath` protects (`filesystem.ts:230-240`):
/// the project's command, agent and skill folders. `.codeness` is the Rust CLI's
/// own home name in a project, so its twins are protected too.
const PROJECT_CLAUDE_CONFIG_DIRS: &[&str] = &[
    ".claude/commands",
    ".claude/agents",
    ".claude/skills",
    ".codeness/commands",
    ".codeness/agents",
    ".codeness/skills",
];

/// The form legacy compares settings and config paths in: `expandPath`
/// (`filesystem.ts:203`, which normalizes `.`/`..`) followed by
/// `normalizeCaseForComparison` (`:207`, `:90-92`, an unconditional
/// `toLowerCase()`). Backslashes are folded because this port only builds for
/// Windows, where legacy's `normalizeCaseForComparison` does the same.
fn claude_config_comparison_path(path: &str) -> String {
    normalize_posix_path(&path.replace('\\', "/")).to_lowercase()
}

/// `pathInWorkingPath(path, dir)` (`filesystem.ts:709-744`) reduced to its
/// answer: after expansion and case normalization, the subject is the directory
/// itself or sits below it. Segment-aware, so `.claude/skills-extra/x` and a
/// `..` escape are not inside `.claude/skills`.
fn path_is_inside_comparison_dir(candidate: &str, dir: &str) -> bool {
    candidate == dir
        || candidate
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Every file legacy's `getSettingsPaths` (`filesystem.ts:194-198`) compares a
/// subject against, in comparison form. `SettingsPaths::files_for_source` covers
/// the user source's legacy/native/canonical files, project, local, policy and
/// the `--settings` flag. Project/local are rooted at the SESSION cwd
/// (legacy's `getOriginalCwd()`), not the process cwd.
///
/// The flag source contributes only when the `SettingsPaths` carries a flag
/// value, and the permission lane has no access to the CLI's `--settings`
/// argument, so [`SettingsPaths::resolve`] leaves it empty here.
fn claude_config_settings_files(roots: Option<&FilePathRoots>) -> Vec<String> {
    let Ok(mut paths) = crate::config::SettingsPaths::resolve() else {
        return Vec::new();
    };
    if let Some(roots) = roots {
        paths.cwd = PathBuf::from(&roots.cwd);
    }
    crate::config::SettingSource::ALL
        .iter()
        .flat_map(|source| paths.files_for_source(*source))
        .map(|file| claude_config_comparison_path(&file.to_string_lossy()))
        .collect()
}

/// The project config directories from [`PROJECT_CLAUDE_CONFIG_DIRS`], in
/// comparison form. Without wired roots the process cwd is the best available
/// stand-in for the session cwd, matching `SettingsPaths::resolve`.
fn claude_config_project_dirs(roots: Option<&FilePathRoots>) -> Vec<String> {
    let cwd = match roots {
        Some(roots) => Some(roots.cwd.clone()),
        None => std::env::current_dir()
            .ok()
            .map(|cwd| cwd.to_string_lossy().into_owned()),
    };
    let Some(cwd) = cwd else {
        return Vec::new();
    };
    PROJECT_CLAUDE_CONFIG_DIRS
        .iter()
        .map(|dir| claude_config_comparison_path(&format!("{cwd}/{dir}")))
        .collect()
}

/// `isClaudeConfigFilePath` (`filesystem.ts:225-241`), evaluated per path in the
/// symlink-expanded list exactly as `checkPathSafetyForAutoEdit` does
/// (`:642-650`).
///
/// Unlike the dangerous-file battery, this check would already catch
/// `.claude/settings.json` through the `.claude` directory, so the two are
/// disjoint only in which message they render — the ordering in
/// [`file_subject_path_safety_block`] is what preserves legacy's wording.
fn is_claude_config_path(path: &str, settings_files: &[String], project_dirs: &[String]) -> bool {
    let candidate = claude_config_comparison_path(path);

    // `isClaudeSettingsPath`'s unconditional tests (`:210-216`): any project's
    // `.claude/settings.json` or `.claude/settings.local.json`. The separator
    // before `.claude` is part of the suffix, so `foo.claude/settings.json` is
    // not swept in; a bare relative subject is accepted because legacy's
    // `expandPath` makes it absolute first.
    for tail in CLAUDE_SETTINGS_TAILS {
        if candidate == *tail || candidate.ends_with(&format!("/{tail}")) {
            return true;
        }
    }

    // `getSettingsPaths().some(...)` (`:217-221`): equality with each source's
    // settings file, including the legacy fork's `~/.doge/settings.json`, the
    // native `~/.codeness/config.json`, the canonical user file, project, local,
    // managed and (when attached) the `--settings` file.
    if settings_files.iter().any(|file| file == &candidate) {
        return true;
    }

    // `pathInWorkingPath` against the project's config directories (`:230-240`).
    project_dirs
        .iter()
        .any(|dir| path_is_inside_comparison_dir(&candidate, dir))
}

/// `DANGEROUS_FILES` (`filesystem.ts:57-68`) — matched against the FINAL segment
/// only (`:475-485`), so `.bashrc.md` and `sub/.mcp.json/x` are not in this list's
/// reach and must not be treated as if they were.
const DANGEROUS_FILES: &[&str] = &[
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".zshrc",
    ".zprofile",
    ".profile",
    ".ripgreprc",
    ".mcp.json",
    ".claude.json",
];

/// `DANGEROUS_DIRECTORIES` (`filesystem.ts:74-79`) — matched against EVERY
/// segment (`:447-472`), not a prefix test, so `my.git/config` and
/// `.gitx/config` are not dangerous in legacy and are not here either.
const DANGEROUS_DIRECTORIES: &[&str] = &[".git", ".vscode", ".idea", ".claude"];

/// `isDangerousFilePathToAutoEdit` (`filesystem.ts:435-488`), branch for branch.
///
/// Three tests, in legacy's order, and the order is what makes the two
/// platform-shaped arguments necessary rather than decorative:
///
/// 1. `:440-444` the RAW subject's leading `\\`/`//` — un-gated by platform, so
///    it fires on a POSIX build too. Already ported as
///    [`starts_with_unc_shape`]; kept first for the same reason.
/// 2. `:446-472` each segment of the EXPANDED path against
///    [`DANGEROUS_DIRECTORIES`], case-insensitively (`normalizeCaseForComparison`,
///    `:90-92`, is `toLowerCase()` on every platform), with the
///    `.claude/worktrees` exception at `:456-468`: a `.claude` segment is skipped
///    ONLY when the segment after it is `worktrees` (that is the structural
///    directory Claude stores git worktrees in, not a user-created `.claude`), and
///    `break` exits the *directory* loop only, so scanning continues at the next
///    segment and a nested `.claude` deeper in the same path is still blocked
///    (probe: `.claude/worktrees/alpha/.claude/settings.json` → `true`).
/// 3. `:474-485` the final segment against [`DANGEROUS_FILES`], case-insensitively.
///
/// `native_backslash_separator` is legacy's `sep` (`:437`): `\` on a Windows host,
/// `/` on a POSIX one. It is load-bearing, and the probe proves both directions:
/// on linux `expandPath("..\\.git\\config")` keeps the whole backslash run as ONE
/// segment (`/home/dev/proj/..\.git\config`) and returns `false`, while on windows
/// the same subject normalizes to `C:\.git\config` and returns `true`. Treating a
/// backslash as a separator on a POSIX build would block paths legacy blocks for
/// no reason, which this repo counts as a parity failure like under-blocking.
///
/// `roots` is the session's cwd/home for step 2's expansion. Legacy always has a
/// cwd (`expandPath` → `getCwd()`, `path.ts:33-34`), and the cwd contributes
/// segments of its own: with `cwd = C:\Users\dev\.claude\plugins\x` even
/// `src/main.rs` is dangerous (probe: `true`), because the `.claude` in the prefix
/// is real. With no roots wired the caller has nothing to expand against, so the
/// subject's own segments are all that can be tested — the same degrade the
/// content-rule matcher already takes ([`Permissions::with_file_roots`]).
fn is_dangerous_file_path_to_auto_edit(
    path: &str,
    roots: Option<&FilePathRoots>,
    native_backslash_separator: bool,
) -> bool {
    // 1. (`:442-444`) on the RAW subject, before any expansion.
    if starts_with_unc_shape(path) {
        return true;
    }

    // 2. (`:436-437`) expand, then split on the host separator.
    let expanded = match roots {
        Some(roots) => expand_path_for_segments(path, roots, native_backslash_separator),
        None => path.to_owned(),
    };
    let segments: Vec<&str> = if native_backslash_separator {
        expanded.split(['/', '\\']).collect()
    } else {
        expanded.split('/').collect()
    };

    for (index, segment) in segments.iter().enumerate() {
        for dir in DANGEROUS_DIRECTORIES {
            // Case-insensitive equality against an all-ASCII literal: a
            // non-ASCII character has no ASCII lowercase form, so
            // `eq_ignore_ascii_case` and legacy's `toLowerCase()` comparison agree
            // on every input that could match, and disagree on none.
            if !segment.eq_ignore_ascii_case(dir) {
                continue;
            }
            // (`:456-468`) the structural `.claude/worktrees` exception.
            if *dir == ".claude"
                && segments
                    .get(index + 1)
                    .is_some_and(|next| next.eq_ignore_ascii_case("worktrees"))
            {
                break;
            }
            return true;
        }
    }

    // 3. (`:475-485`) the final segment, only when non-empty (`if (fileName)`).
    if let Some(file_name) = segments.last().filter(|name| !name.is_empty()) {
        if DANGEROUS_FILES
            .iter()
            .any(|file| file.eq_ignore_ascii_case(file_name))
        {
            return true;
        }
    }

    // (`:487`)
    false
}

/// `expandPath` (`path.ts:32-85`) as [`is_dangerous_file_path_to_auto_edit`]
/// needs it, i.e. in the NATIVE separator sense, which is not what
/// [`expand_path_for_rule`] does (that one is the POSIX form legacy hands to
/// `ignore()` — `filesystem.ts:963-966` — so it folds `\` into `/` on every
/// platform).
///
/// The distinction is load-bearing for the segment loop and was probed, not
/// assumed (`.tmp-p3-probe/dangerous.ts`):
///
/// * windows, `..\\.git\\config` → `C:\\.git\\config` → segments `["C:",".git","config"]`
///   → dangerous (`true`).
/// * linux, the same subject → `/home/dev/proj/..\\.git\\config`, ONE segment,
///   because on POSIX a backslash is an ordinary filename character → `false`.
///
/// Folding `\` into `/` unconditionally would turn that second row into a block
/// legacy does not perform.
fn expand_path_for_segments(
    path: &str,
    roots: &FilePathRoots,
    native_backslash_separator: bool,
) -> String {
    let trimmed = path.trim();
    // (`path.ts:53-56`) empty/whitespace resolves to the cwd.
    if trimmed.is_empty() {
        return normalize_posix_path(&roots.cwd);
    }
    // (`path.ts:59-65`) the two tilde forms, tested in legacy's order and on the
    // RAW string: only an exact `~` or a `~/` prefix expands to the home.
    if trimmed == "~" {
        return normalize_posix_path(&roots.home);
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return normalize_posix_path(&format!("{}/{}", roots.home, rest));
    }
    if native_backslash_separator {
        // A `~` that is neither form is a LITERAL first segment for legacy
        // (`path.ts:63` tests `startsWith('~/')`, so the backslash spelling
        // `~\src` falls through to the relative branch and joins the cwd).
        // `expand_path_for_rule` folds `\` to `/` BEFORE those tests and would
        // home-join it instead; probe row `~\\src\\.bashrc` pins the difference.
        let folded = trimmed.replace('\\', "/");
        if folded != trimmed && trimmed.starts_with('~') {
            return normalize_posix_path(&format!("{}/{}", roots.cwd, folded));
        }
        // The rest is equivalent: win32 `isAbsolute` and `normalize` keep the
        // same segment sequence as the POSIX fold once the split is done on both
        // separators, which is what the caller does.
        return expand_path_for_rule(path, roots);
    }
    // POSIX: a backslash is an ordinary filename character, so it is NOT a
    // separator anywhere in this branch.
    let joined = if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("{}/{}", roots.cwd, trimmed)
    };
    normalize_posix_path(&joined)
}

/// Key for the per-decision path-resolution memo. Only the inputs
/// [`permission_check_paths`] actually depends on are included: `settings_root`
/// is used by the *pattern* root, never by this resolution walk.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PathResolutionKey {
    subject: String,
    cwd: String,
    home: String,
}

std::thread_local! {
    /// Active only inside a [`PathResolutionScope`]. A single permission
    /// decision tests the same subject against every content rule and against
    /// the safety block; without this, each of those ran the symlink walk and
    /// `fs::canonicalize` again.
    static PATH_RESOLUTION_MEMO: std::cell::RefCell<Option<HashMap<PathResolutionKey, Vec<String>>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
std::thread_local! {
    /// Counts uncached walks so a regression test can prove one decision
    /// resolves a repeated subject once. Thread-local so parallel tests do not
    /// perturb each other's counts.
    static PATH_RESOLUTION_COMPUTATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn path_resolution_computation_count() -> usize {
    PATH_RESOLUTION_COMPUTATIONS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_path_resolution_computation_count() {
    PATH_RESOLUTION_COMPUTATIONS.with(|count| count.set(0));
}

/// Installs an empty memo for the duration of one decision and restores the
/// previous state on drop, so nested calls cannot see another decision's
/// results and an early return still clears it.
struct PathResolutionScope {
    previous: Option<HashMap<PathResolutionKey, Vec<String>>>,
}

impl PathResolutionScope {
    fn enter() -> Self {
        let previous = PATH_RESOLUTION_MEMO.with(|memo| memo.borrow_mut().replace(HashMap::new()));
        Self { previous }
    }
}

impl Drop for PathResolutionScope {
    fn drop(&mut self) {
        let previous = self.previous.take();
        PATH_RESOLUTION_MEMO.with(|memo| *memo.borrow_mut() = previous);
    }
}

/// [`permission_check_paths_uncached`] with a per-decision memo. The cache is
/// inert outside [`PathResolutionScope`], so direct callers and tests keep the
/// live filesystem answer.
fn permission_check_paths(subject: &str, roots: &FilePathRoots) -> Vec<String> {
    let key = PathResolutionKey {
        subject: subject.to_owned(),
        cwd: roots.cwd.clone(),
        home: roots.home.clone(),
    };
    if let Some(cached) = PATH_RESOLUTION_MEMO.with(|memo| {
        memo.borrow()
            .as_ref()
            .and_then(|entries| entries.get(&key))
            .cloned()
    }) {
        return cached;
    }
    let resolved = permission_check_paths_uncached(subject, roots);
    PATH_RESOLUTION_MEMO.with(|memo| {
        if let Some(entries) = memo.borrow_mut().as_mut() {
            entries.insert(key, resolved.clone());
        }
    });
    resolved
}

/// Every path legacy's permission pipeline actually tests: the original subject,
/// each intermediate symlink target, the final canonical path, and — for a
/// missing path — the deepest existing ancestor's realpath with the new tail
/// re-joined (`fsOperations.ts:288-380`, `:215-260`).
///
/// Legacy runs its deny/allow loops and `checkPathSafetyForAutoEdit` over this
/// list, not over the spelled path alone. Without it a deny rule for
/// `.git/config` misses `innocent.txt -> .git/config`, and a Write through a
/// symlinked parent escapes the working directory. Chain depth is capped at 40
/// (`SYMLOOP_MAX`), UNC shapes return before any filesystem access (legacy
/// blocks DNS/SMB during validation), and every failure degrades to the paths
/// collected so far rather than aborting the decision.
fn permission_check_paths_uncached(subject: &str, roots: &FilePathRoots) -> Vec<String> {
    #[cfg(test)]
    PATH_RESOLUTION_COMPUTATIONS.with(|count| count.set(count.get() + 1));

    let mut paths = Vec::new();
    push_unique_path(&mut paths, subject.to_owned());

    let expanded = expand_path_for_rule(subject, roots);
    push_unique_path(&mut paths, expanded.clone());
    if starts_with_unc_shape(subject) || starts_with_unc_shape(&expanded) {
        return paths;
    }

    let mut current = PathBuf::from(&expanded);
    let mut visited = HashSet::new();
    for _ in 0..40 {
        if !visited.insert(current.clone()) {
            break;
        }
        let Ok(metadata) = fs::symlink_metadata(&current) else {
            if let Some(resolved) = resolve_deepest_existing_ancestor(&current) {
                push_unique_path(&mut paths, resolved);
            }
            break;
        };
        if !metadata.file_type().is_symlink() {
            break;
        }
        let Ok(target) = fs::read_link(&current) else {
            break;
        };
        let absolute = if target.is_absolute() {
            target
        } else {
            current
                .parent()
                .map_or_else(|| target.clone(), |parent| parent.join(&target))
        };
        let absolute = lexical_normalize(absolute);
        push_unique_path(&mut paths, absolute.to_string_lossy().into_owned());
        current = absolute;
    }

    if fs::symlink_metadata(&expanded)
        .map(|metadata| !is_special_file(&metadata))
        .unwrap_or(false)
    {
        if let Ok(canonical) = fs::canonicalize(&expanded) {
            let canonical = strip_verbatim_prefix(canonical, cfg!(windows));
            let text = canonical.to_string_lossy().into_owned();
            if !same_path_text(&text, &expanded) {
                push_unique_path(&mut paths, text);
            }
        }
    }
    paths
}

fn push_unique_path(paths: &mut Vec<String>, candidate: String) {
    if !paths
        .iter()
        .any(|existing| same_path_text(existing, &candidate))
    {
        paths.push(candidate);
    }
}

fn same_path_text(left: &str, right: &str) -> bool {
    left.replace('\\', "/")
        .eq_ignore_ascii_case(&right.replace('\\', "/"))
}

/// `realpathSync` on Windows returns a `\\?\` verbatim path; the rest of this
/// module reasons in the ordinary spelling. `\\?\UNC\server\share` maps back to
/// `\\server\share`, which the UNC pre-block already refuses.
///
/// `platform_windows` is injected rather than read from `cfg!` for the same reason
/// [`has_suspicious_windows_path_pattern`] and
/// [`is_dangerous_file_path_to_auto_edit`] take theirs: legacy's answer is
/// platform-determined (`realpathSync` only produces the verbatim form on a Windows
/// host), and a `cfg!(windows)` gate inside the body would make the UNC arm dead on
/// every POSIX build, which is where the regression this pins would hide. Callers
/// pass `cfg!(windows)`.
fn strip_verbatim_prefix(path: PathBuf, platform_windows: bool) -> PathBuf {
    if !platform_windows {
        return path;
    }
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

fn lexical_normalize(path: PathBuf) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Legacy's FIFO/socket/device guard (`fsOperations.ts`), which cannot fire on
/// Windows: `std::os::unix::fs::FileTypeExt` has no Windows counterpart, so the
/// answer there is always "not special". The unix arm was deleted with the
/// non-Windows targets (round 120).
fn is_special_file(_metadata: &fs::Metadata) -> bool {
    false
}

/// `resolveDeepestExistingAncestorSync` (`fsOperations.ts:215-260`): walk up
/// until an existing component, canonicalize it, and re-join the missing tail.
/// Returns `None` when the existing ancestors resolve to themselves, so an
/// ordinary new file adds no second path.
fn resolve_deepest_existing_ancestor(absolute: &Path) -> Option<String> {
    let mut dir = absolute.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match fs::symlink_metadata(&dir) {
            Ok(metadata) => {
                if is_special_file(&metadata) {
                    return None;
                }
                let resolved = if metadata.file_type().is_symlink() {
                    fs::canonicalize(&dir)
                        .ok()
                        .map(|path| strip_verbatim_prefix(path, cfg!(windows)))
                        .or_else(|| {
                            let target = fs::read_link(&dir).ok()?;
                            Some(if target.is_absolute() {
                                target
                            } else {
                                dir.parent()
                                    .map_or_else(|| target.clone(), |parent| parent.join(&target))
                            })
                        })?
                } else {
                    // `cfg!(windows)` here is deliberate, not reflexive: the input is
                    // `fs::canonicalize` on the LOCAL host, and legacy's
                    // `realpathSync` only ever yields the `\\?\` form on Windows. On a
                    // POSIX host a string that merely looks verbatim is a literal
                    // filename (backslashes are legal there), so stripping it would
                    // corrupt a real path. The param exists so the Windows arm can
                    // still be pinned on a POSIX test run.
                    let resolved =
                        strip_verbatim_prefix(fs::canonicalize(&dir).ok()?, cfg!(windows));
                    if same_path_text(&resolved.to_string_lossy(), &dir.to_string_lossy()) {
                        return None;
                    }
                    resolved
                };
                let mut result = resolved;
                for segment in tail.iter().rev() {
                    result.push(segment);
                }
                return Some(result.to_string_lossy().into_owned());
            }
            Err(_) => {
                let parent = dir.parent()?;
                if parent == dir {
                    return None;
                }
                if let Some(name) = dir.file_name() {
                    tail.push(name.to_os_string());
                }
                dir = parent.to_path_buf();
            }
        }
    }
}

/// `hasSuspiciousWindowsPathPattern` (`filesystem.ts:537-602`), ported
/// branch-for-branch. The two platform parameters exist because legacy gates
/// two of its seven branches: the ADS colon on `windows || wsl` (`:546`) and
/// the UNC battery on `windows` only (`:597` →
/// `readOnlyCommandValidation.ts:1563-1566`). Tests 4 and 5 are
/// case-insensitive in the originals and stay so here.
fn has_suspicious_windows_path_pattern(
    path: &str,
    platform_windows: bool,
    platform_wsl: bool,
) -> bool {
    // 1. NTFS alternate data streams: a `:` anywhere after position 2, so a
    // drive letter (`C:\`, index 1) is not mistaken for one (`:538-551`).
    if (platform_windows || platform_wsl) && colon_after_position_two(path) {
        return true;
    }

    // 2. 8.3 short names: `~` followed by a digit (`:553-558`).
    if path_regex(SHORT_NAME).is_match(path) {
        return true;
    }

    // 3. Verbatim / device prefixes, in both separator spellings
    // (`:560-569`).
    if path.starts_with(r"\\?\")
        || path.starts_with(r"\\.\")
        || path.starts_with("//?/")
        || path.starts_with("//./")
    {
        return true;
    }

    // 4. Trailing dots and spaces, which Windows strips during resolution
    // (`:571-576`). `/[.\s]+$/` — `char::is_whitespace` matches the `\s` class
    // for the ASCII inputs that reach here.
    if path.ends_with(|ch: char| ch == '.' || ch.is_whitespace()) {
        return true;
    }

    // 5. DOS device names (`:578-583`).
    if path_regex(DOS_DEVICE_SUFFIX).is_match(path) {
        return true;
    }

    // 6. A three-or-more-dot path COMPONENT (`:585-592`), deliberately not any
    // run of dots — `foo...txt` is legal, `.../file` is not.
    if path_regex(DOT_COMPONENT).is_match(path) {
        return true;
    }

    // 7. The vulnerable-UNC battery (`:594-599`).
    platform_windows && contains_vulnerable_unc_path(path)
}

/// `path.indexOf(':', 2) !== -1`.
fn colon_after_position_two(path: &str) -> bool {
    path.len() > 2 && path.as_bytes()[2..].contains(&b':')
}

/// `containsVulnerableUncPath` (`shell/readOnlyCommandValidation.ts:1562-1600`),
/// the eight legacy tests in order. This is the path-subject form of the guard
/// that `tools/readonly_validation.rs:335` already implements for shell
/// commands; that function is `pub` in a private module and not re-exported
/// through `tools/mod.rs:164`, so the patterns are reproduced here rather than
/// reached across modules. The `(?<!:)` lookbehind of test 2 is unsupported by
/// the `regex` crate and is checked by hand, as
/// `tools/readonly_validation.rs:400-416` does.
fn contains_vulnerable_unc_path(path: &str) -> bool {
    // 1. `\\host`, `\\host\share`, `\\host@port\share`, any trailing separator
    // or whitespace, and a bare trailing `\\host` at end of string.
    if path_regex(BACKSLASH_UNC).is_match(path) {
        return true;
    }
    // 2. The same with forward slashes, minus a URL scheme.
    if forward_slash_unc(path) {
        return true;
    }
    // 3./4. Mixed separators in either order.
    if path_regex(FORWARD_BACK_UNC).is_match(path) || path_regex(BACK_FORWARD_UNC).is_match(path) {
        return true;
    }
    // 5./6. WebDAV redirector markers.
    if path_regex(SSL_PORT).is_match(path)
        || path_regex(PORT_SSL).is_match(path)
        || path_regex(DAV_WWW_ROOT).is_match(path)
    {
        return true;
    }
    // 7./8. IPv4 and bracketed IPv6 authorities, anchored as legacy anchors them.
    path_regex(UNC_IPV4).is_match(path)
        || path_regex(UNC_IPV4_SLASH).is_match(path)
        || path_regex(UNC_IPV6).is_match(path)
        || path_regex(UNC_IPV6_SLASH).is_match(path)
}

const SHORT_NAME: &str = r"~\d";
const DOS_DEVICE_SUFFIX: &str = r"(?i)\.(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])$";
const DOT_COMPONENT: &str = r"(^|/|\\)\.{3,}(/|\\|$)";
const BACKSLASH_UNC: &str = r"(?i)\\\\[^\s\\/]+(?:@(?:\d+|ssl))?(?:[\\/]|$|\s)";
const FORWARD_SLASH_UNC: &str = r"(?i)^//[^\s\\/]+(?:@(?:\d+|ssl))?(?:[\\/]|$|\s)";
const FORWARD_BACK_UNC: &str = r"/\\{2,}[^\s\\/]";
const BACK_FORWARD_UNC: &str = r"\\{2,}/[^\s\\/]";
const SSL_PORT: &str = r"(?i)@SSL@\d+";
const PORT_SSL: &str = r"(?i)@\d+@SSL";
const DAV_WWW_ROOT: &str = r"(?i)DavWWWRoot";
const UNC_IPV4: &str = r"^\\\\(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})[\\/]";
const UNC_IPV4_SLASH: &str = r"^//(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})[\\/]";
const UNC_IPV6: &str = r"^\\\\(\[[\da-fA-F:]+\])[\\/]";
const UNC_IPV6_SLASH: &str = r"^//(\[[\da-fA-F:]+\])[\\/]";

/// Compile-once for the fixed patterns above. Every caller is a permission
/// decision, so a recompile per check would be paid on every file tool call.
fn path_regex(pattern: &'static str) -> &'static regex::Regex {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<&'static str, &'static regex::Regex>>,
    > = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard.get(pattern) {
        return existing;
    }
    let compiled: &'static regex::Regex = Box::leak(Box::new(
        regex::Regex::new(pattern).expect("static path pattern"),
    ));
    guard.insert(pattern, compiled);
    compiled
}

/// `/(?<!:)\/\/[^\s\\/]+(?:@(?:\d+|ssl))?(?:[\\/]|$|\s)/i` — a `//` not preceded
/// by `:`, so `https://host/x` is a URL and legal while `//host/x` is a share.
fn forward_slash_unc(text: &str) -> bool {
    let re = path_regex(FORWARD_SLASH_UNC);
    let chars: Vec<char> = text.chars().collect();
    for start in 0..chars.len() {
        if chars[start] != '/' || chars.get(start + 1) != Some(&'/') {
            continue;
        }
        if start > 0 && chars[start - 1] == ':' {
            continue;
        }
        let candidate: String = chars[start..].iter().collect();
        if re.is_match(&candidate) {
            return true;
        }
    }
    false
}

/// The process platform, in legacy's two senses. A Linux build cannot exist
/// (`rust/main.rs`'s compile_error!), so `wsl` is always false and the ADS
/// colon check always takes the `windows` arm.
fn file_subject_platform() -> (bool, bool) {
    (true, false)
}

/// The subject of a path-rule tool call, raw as `tool.getPath(input)` returns it
/// (`FileEditTool.ts:112-114`, `FileWriteTool.ts:122-124`,
/// `NotebookEditTool.ts:122-124`).
fn file_subject(name: &str, input: Option<&serde_json::Value>) -> Option<(PathAccess, String)> {
    let access = match name {
        "Read" => PathAccess::ReadFrom,
        "Edit" | "Write" | "NotebookEdit" => PathAccess::WriteTo,
        _ => return None,
    };
    Some((access, rule_content(name, input)?))
}

/// The refusal legacy applies to a file subject because of *how it is spelled*.
///
/// This is deliberately a refusal rather than a normalization. Legacy considered
/// normalizing these spellings and rejected it — TOCTOU between the
/// normalization and the access, plus the number of Windows path forms to get
/// right (`filesystem.ts:505-533`, whose comment ends "If you are considering
/// adding normalization for these paths, please reach out to AppSec first"). It
/// detects and asks instead. Doing the same here is what stops a subject like
/// `\\?\C:\project\secrets\aws.key` from folding into a shape that matches zero
/// deny rules and then falling through to the mode baseline's allow: it stops at
/// an approval prompt, which is the fail-closed outcome.
///
/// The two legacy entry points place the refusal at DIFFERENT points in the rule
/// pipeline, and the caller must preserve that:
///
/// * `checkReadPermissionForTool` tests the raw subject's leading `\\`/`//` shape
///   (`filesystem.ts:1050-1064`) and then the battery (`:1066-1079`), both BEFORE
///   the read deny rules of its step 3 (`:1081-1101`). An UNC read therefore
///   asks even when a `Read(...)` deny would have matched.
/// * `checkWritePermissionForTool` runs its deny rules FIRST (`:1219-1239`) and
///   reaches the battery only at step 1.7, via `checkPathSafetyForAutoEdit`
///   (`:1302-1338`, `:630-639`). A write deny therefore still wins.
///
/// A whole-tool deny (`Read`) beats both, because legacy's step 1a runs before
/// either function is reached (`permissions.ts:1078-1089`) and `toolMatchesRule`
/// ignores any rule that carries content (`permissions.ts:243-245`).
///
/// Returns `None` for a tool with no path subject or a subject with no dangerous
/// spelling — including on the input-less `Permissions::decide` entry point,
/// whose legacy counterparts likewise never see a path.
///
/// The dangerous-file battery is deliberately NOT part of the READ arm. Legacy's
/// `checkReadPermissionForTool` reaches `isDangerousFilePathToAutoEdit` only
/// through step 5's `checkWritePermissionForTool` call (`filesystem.ts:1124-1134`),
/// and that step returns early ONLY on `behavior === 'allow'` — so the write
/// pipeline's safety-check `ask` is discarded and a `.git/config` read falls
/// through to step 6's working-directory allow (`:1136-1151`). Blocking a read of
/// a dangerous path here would over-block relative to legacy.
pub(crate) fn file_subject_path_safety_block(
    name: &str,
    input: Option<&serde_json::Value>,
    roots: Option<&FilePathRoots>,
) -> Option<PathSafetyBlock> {
    let (access, subject) = file_subject(name, input)?;
    let (platform_windows, platform_wsl) = file_subject_platform();
    // Legacy's `getPathsForPermissionCheck` list, not the spelled subject: a
    // symlink to `.git/config` must be refused for what it resolves to.
    let paths = match roots {
        Some(roots) => permission_check_paths(&subject, roots),
        None => vec![subject],
    };
    if access == PathAccess::ReadFrom {
        // Legacy's read path tests the raw string's leading shape FIRST, with no
        // platform gate (`filesystem.ts:1053-1064`), and only then runs the
        // battery (`:1066-1079`). Both loops run over every path.
        for path in &paths {
            if starts_with_unc_shape(path) {
                return Some(PathSafetyBlock {
                    access,
                    pattern: PathSafetyPattern::UncPath,
                });
            }
        }
        for path in &paths {
            if has_suspicious_windows_path_pattern(path, platform_windows, platform_wsl) {
                return Some(PathSafetyBlock {
                    access,
                    pattern: PathSafetyPattern::SuspiciousWindowsPattern,
                });
            }
        }
        return None;
    }
    // The write path runs `checkPathSafetyForAutoEdit`'s loops in their legacy
    // order (`filesystem.ts:630-661`): the battery first — so on Windows
    // `//host/share` gets the suspicious-pattern text — then
    // `isClaudeConfigFilePath`, and only then `isDangerousFilePathToAutoEdit`.
    // The dangerous predicate's leading-shape test (`:442`) is its first
    // branch, so it is not tested separately here; the whole predicate runs at
    // once, over every path.
    for path in &paths {
        if has_suspicious_windows_path_pattern(path, platform_windows, platform_wsl) {
            return Some(PathSafetyBlock {
                access,
                pattern: PathSafetyPattern::SuspiciousWindowsPattern,
            });
        }
    }
    // `isClaudeConfigFilePath` (`filesystem.ts:641-650`). Leaving this loop out
    // let a Write/Edit to `~/.doge/settings.json`, a `--settings` file or a
    // project `.codeness/{commands,agents,skills}` entry fall through to the
    // grant/acceptEdits baseline and be auto-approved: those paths are missing
    // from the dangerous-directory battery (`.codeness`, `settings.json` under
    // the config home), so no later check caught them. The mid-pipeline
    // position is load-bearing: a deny rule already won above, and the ask is
    // ahead of the ask rules and the mode allow.
    let settings_files = claude_config_settings_files(roots);
    let project_dirs = claude_config_project_dirs(roots);
    for path in &paths {
        if is_claude_config_path(path, &settings_files, &project_dirs) {
            return Some(PathSafetyBlock {
                access,
                pattern: PathSafetyPattern::ClaudeConfig,
            });
        }
    }
    for path in &paths {
        if is_dangerous_file_path_to_auto_edit(path, roots, platform_windows) {
            return Some(PathSafetyBlock {
                access,
                pattern: PathSafetyPattern::DangerousFile,
            });
        }
    }
    None
}

/// Collapse `.`/`..` segments and force forward slashes, like `path.normalize`
/// on the POSIX form legacy compares in. A leading `//` (UNC-ish) collapses to
/// a single `/`; that fold is only ever reached for a subject the legacy
/// pre-blocks have already refused, because
/// [`path_safety_block`] routes every such spelling to an ask before the rule
/// matcher runs (the ordering of `filesystem.ts:1050-1064`, which precedes
/// `matchingRuleForInput` at `:1084`). Feeding a UNC subject through here would
/// otherwise turn a network path into a cwd-relative one and let a
/// `Read(**)`-style deny silently match nothing.
fn normalize_posix_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let (prefix, rest) = if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        // Drive root "C:" plus whatever separator form follows.
        (
            path[..2].to_ascii_uppercase(),
            path[2..].trim_start_matches('/'),
        )
    } else if path.starts_with('/') {
        ("/".to_owned(), path.trim_start_matches('/'))
    } else {
        (String::new(), path)
    };

    let mut segments: Vec<&str> = Vec::new();
    for segment in rest.split('/') {
        match segment {
            "" | "." => continue,
            ".." => {
                let popped = matches!(segments.last(), Some(last) if *last != "..")
                    .then(|| segments.pop())
                    .is_some();
                if !popped && prefix.is_empty() {
                    segments.push("..");
                }
            }
            other => segments.push(other),
        }
    }
    let body = segments.join("/");
    if prefix.is_empty() {
        if body.is_empty() {
            ".".to_owned()
        } else {
            body
        }
    } else if prefix.ends_with('/') {
        format!("{prefix}{body}")
    } else if body.is_empty() {
        format!("{prefix}/")
    } else {
        format!("{prefix}/{body}")
    }
}

/// `posix.relative(root, subject)` for already-normalized POSIX paths. When the
/// two live under different roots (a drive letter vs `/`, or two drives) Node
/// yields a path that escapes, e.g. `../D:/x`; returning a `..`-prefixed string
/// reproduces that, so the caller rejects it and a rule rooted on another drive
/// cannot match. Legacy gets the same shape from `relativePath` and skips the
/// root at `filesystem.ts:997-1000`.
fn posix_relative(root: &str, subject: &str) -> String {
    let (root_prefix, root_segments) = split_root_and_segments(root);
    let (subject_prefix, subject_segments) = split_root_and_segments(subject);
    if root_prefix != subject_prefix {
        return format!("../{subject}");
    }
    let shared = root_segments
        .iter()
        .zip(subject_segments.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts: Vec<&str> = Vec::new();
    for _ in 0..(root_segments.len() - shared) {
        parts.push("..");
    }
    parts.extend(subject_segments[shared..].iter().copied());
    parts.join("/")
}

/// Split an absolute path into its root anchor (`/`, `C:`, or `""` for a
/// relative path) and its non-empty segments.
fn split_root_and_segments(path: &str) -> (String, Vec<&str>) {
    let (prefix, rest) = if let Some(letter) = path
        .get(0..2)
        .filter(|s| s.as_bytes()[1] == b':' && s.as_bytes()[0].is_ascii_alphabetic())
    {
        (letter.to_ascii_uppercase(), &path[2..])
    } else if path.starts_with('/') {
        ("/".to_owned(), &path[1..])
    } else {
        (String::new(), path)
    };
    (
        prefix,
        rest.split('/')
            .filter(|segment| !segment.is_empty())
            .collect(),
    )
}

/// Translate one gitignore-style rule body into a regex body, mirroring the
/// `REPLACERS` pipeline of `ignore@7.0.5` (node_modules/ignore/index.js:77-306)
/// that legacy feeds `ignore().add()` with. Returns `None` for the pattern
/// shapes `ignore` drops, so they never match:
///
/// * blank or comment lines (`checkPattern`, index.js:356-362),
/// * a pattern ending in an odd number of backslashes,
/// * `!`-negated rules — a lone negative rule reports `ignored: false` (probed),
///   so it can never produce a deny or an allow on its own.
///
/// The lookaheads `ignore` emits (`(?=$|\/$)`) are written as `(?:$|\/$)`,
/// which the `regex` crate accepts with the same meaning.
fn gitignore_regex_body(pattern: &str) -> Option<String> {
    let body = pattern.trim_end_matches([' ', '\t']);
    if body.is_empty() || body.chars().all(char::is_whitespace) || body.starts_with('#') {
        return None;
    }
    if body.starts_with('!') {
        return None;
    }
    let body = body.strip_prefix("\\!").unwrap_or(body);
    let body = if body.starts_with("\\#") {
        &body[1..]
    } else {
        body
    };
    // Trailing unescaped backslash is dropped by `checkPattern`.
    let backslashes = body.chars().rev().take_while(|c| *c == '\\').count();
    if backslashes % 2 == 1 {
        return None;
    }

    // "If there is a separator at the beginning or middle (or both) of the
    // pattern, the pattern is relative to the directory level of the ignore
    // file itself" — i.e. anchored. A *trailing* slash alone does not anchor.
    let directory_only = body.ends_with('/');
    let without_trailing = body.trim_end_matches('/');
    let anchored = without_trailing.contains('/');
    // A leading `/` is the anchoring sigil itself, and the tested subject is a
    // root-relative path with no leading slash, so it is consumed here —
    // `anchored` already carries its meaning as the `^` prefix.
    let body = without_trailing
        .strip_prefix('/')
        .unwrap_or(without_trailing);
    let mut regex = String::new();
    let mut chars: Vec<char> = body.chars().collect();
    let mut index = 0usize;
    let mut leading_global = false;
    if chars.starts_with(&['*', '*', '/']) && chars.len() > 2 {
        // `**/foo` matches `foo` anywhere: `^(?:.*\/)?` in `ignore`.
        leading_global = true;
        chars.drain(0..3);
    }
    while index < chars.len() {
        let ch = chars[index];
        match ch {
            '\\' => {
                // `\X` escapes a literal; `ignore` re-emits X escaped for regex.
                if let Some(next) = chars.get(index + 1) {
                    push_regex_literal(&mut regex, *next);
                    index += 2;
                    continue;
                }
                regex.push_str("\\\\");
                index += 1;
            }
            '*' => {
                // A globstar is only special as `/**` (or a leading `**/`,
                // already drained above): `ignore`'s replacer needs the
                // `\/\*\*` sequence, so the slash arm owns it. Here, `**`
                // anywhere else is just "consecutive asterisks", which the spec
                // note in `ignore` folds into the same "anything but a
                // separator" class as a single `*`.
                if chars.get(index + 1) == Some(&'*') {
                    regex.push_str("[^/]*");
                    index += 2;
                    continue;
                }
                // A trailing `*` directly after a `/` must match at least one
                // character (`secrets/*` does not match `secrets/`), while any
                // other trailing `*` also matches empty (`a*` matches `a`).
                // That split is `ignore`'s MODE_IGNORE trailing-wildcard
                // replacer; anything else is "anything but a separator".
                if index + 1 == chars.len() && !directory_only {
                    let after_slash = index > 0 && chars[index - 1] == '/';
                    regex.push_str(if after_slash { "[^/]+" } else { "[^/]*" });
                    index += 1;
                    continue;
                }
                regex.push_str("[^/]*");
                index += 1;
            }
            '?' => {
                regex.push_str("[^/]");
                index += 1;
            }
            '[' => {
                // `index` is a CHAR index into `chars`; slicing `body` (a
                // `&str`) with it would use a byte index and panic whenever a
                // preceding non-ASCII character makes the two disagree (a rule
                // like `中[ab].txt` would abort the permission check). Scan the
                // char vector instead, exactly as the class is read from it.
                let close = chars[index + 1..].iter().position(|c| *c == ']');
                match close {
                    Some(offset) => {
                        let inner: String = chars[index + 1..index + 1 + offset].iter().collect();
                        regex.push_str(&character_class(&inner));
                        index += offset + 2;
                    }
                    None => {
                        regex.push_str("\\[");
                        index += 1;
                    }
                }
            }
            '/' => {
                // `ignore`'s two-globstar replacer consumes the slash *together
                // with* the `**` that follows it (`\/\*\*` -> `(?:\/[^\/]+)*`
                // for a middle `/**/`, `\/.+` for a trailing `/**`), so the
                // slash is handled here rather than by the arm below. Doing it
                // the other way round produced `a/(?:/[^/]+)*b`, which cannot
                // match `a/x/b`.
                let stars =
                    chars.get(index + 1) == Some(&'*') && chars.get(index + 2) == Some(&'*');
                let after = chars.get(index + 3).copied();
                if stars && (after == Some('/') || index + 3 == chars.len()) {
                    if index + 3 == chars.len() {
                        regex.push_str("/.+");
                        index += 4;
                    } else {
                        regex.push_str("(?:/[^/]+)*");
                        index += 3;
                    }
                    continue;
                }
                regex.push('/');
                index += 1;
            }
            other => {
                push_regex_literal(&mut regex, other);
                index += 1;
            }
        }
    }

    let prefix = if leading_global {
        "^(?:.*/)?"
    } else if anchored {
        "^"
    } else {
        "(?:^|/)"
    };
    // `ignore` closes a non-directory pattern with the lookahead `(?=$|\/$)`.
    // The `regex` crate has no lookaround, so the body is closed with `$`
    // instead and the caller tests each candidate twice — as given, and with
    // one trailing `/` removed. `(?=$|/$)` is exactly that disjunction.
    let suffix = if directory_only { "/$" } else { "$" };
    Some(format!("{prefix}{regex}{suffix}"))
}

fn push_regex_literal(regex: &mut String, ch: char) {
    if ".+?^${}()|[]\\/*".contains(ch) {
        regex.push('\\');
    }
    regex.push(ch);
}

/// `[a-zA-Z]` ranges, with the out-of-order-range sanitising `ignore` does
/// (index.js:45-58): a range like `[z-a]` becomes `[]` rather than a panic.
fn character_class(inner: &str) -> String {
    if inner.is_empty() {
        return "[]".to_owned();
    }
    let mut out = String::from("[");
    let chars: Vec<char> = inner.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '-' && index > 0 && index + 1 < chars.len() {
            let (from, to) = (chars[index - 1], chars[index + 1]);
            if from as u32 > to as u32 {
                // Invalid range for a regex: drop the endpoint `ignore` drops.
                out.pop();
                index += 2;
                continue;
            }
        }
        match chars[index] {
            '\\' | '^' | ']' => out.push('\\'),
            _ => {}
        }
        out.push(chars[index]);
        index += 1;
    }
    out.push(']');
    out
}

/// Does a `Read(secrets/**)`-style rule content match `subject`?
///
/// This is the whole reason the rule is advertised: legacy resolves the
/// pattern's root from its leading sigil and then lets `ignore()` test the
/// subject relative to it (`filesystem.ts:853-917`, `:955-1025`). Observed
/// legacy behaviour, reproduced here and pinned by the tests below:
///
/// * `secrets/**` — `/**` is stripped (`filesystem.ts:981-986`) and the
///   remaining `secrets` is an *unanchored* gitignore rule, so it matches the
///   directory itself and anything under it, at any depth
///   (`<cwd>/deep/secrets/a/b.txt` matches — probed).
/// * `/secrets/**` — anchored to `settings_root`; `deep/secrets/a.txt` misses.
/// * `~/x/**` — resolved against `home`; `//x` against `/` (or a drive root on
///   Windows, `filesystem.ts:864-887`).
/// * `src/*.rs` — a separator in the middle anchors it, so `*` never crosses a
///   directory and `nested/src/main.rs` misses.
/// * Matching is case-INSENSITIVE on every platform: `ignore()` defaults
///   `ignorecase = true` (index.js:596), so `Read(SECRETS/**)` blocks
///   `secrets/x.txt` on Linux as well as Windows. Probed, not assumed.
/// * A rule whose subject resolves outside the pattern's root cannot match
///   (`filesystem.ts:997-1000` skips the root when the relative path escapes).
pub fn file_rule_matches(
    pattern: &str,
    subject: &str,
    roots: &FilePathRoots,
    case_insensitive: bool,
) -> bool {
    let (relative_pattern, root) = match pattern_root(pattern, roots) {
        Some(resolved) => resolved,
        None => return false,
    };
    // Legacy strips a trailing `/**` before handing the pattern to `ignore()`
    // (`filesystem.ts:980-986`), because gitignore already treats a bare
    // `secrets` as "this directory and everything in it". The strip is
    // unconditional, and two consequences follow. (1) It can UNANCHOR the
    // pattern: `secrets/**` -> `secrets` matches at any depth, while
    // `/secrets/**` -> `/secrets` still does not. Both probed against legacy.
    // (2) The degenerate `/**` becomes the empty string, which `checkPattern`
    // drops (index.js:356), so such a rule matches nothing — the blank guard in
    // [`gitignore_regex_body`] reproduces that.
    let stripped = relative_pattern.strip_suffix("/**").map(str::to_owned);
    let relative_pattern = match stripped {
        Some(rest) => rest,
        None => relative_pattern,
    };
    let body = match gitignore_regex_body(&relative_pattern) {
        Some(body) => body,
        None => return false,
    };
    // NOTE: no outer `^…$` — the body carries its own anchoring (`ignore`'s
    // regexes are not anchored at the front either; the `(?:^|\/)` / `^` prefix
    // *is* the anchor).
    let source = if case_insensitive {
        format!("(?i){body}")
    } else {
        body
    };
    let Some(regex) = cached_regex(&source) else {
        // An uncompilable rule grants nothing, same as the wildcard matcher.
        return false;
    };

    // `ignore` decides via a parent-directory recursion (`_t`,
    // node_modules/ignore/index.js:674-717): each strict ancestor is tested in
    // directory form and the path itself is tested as given. That is what makes
    // `secrets/**` cover `secrets/a/b/c`, and a pattern naming a directory
    // (`logs/`) cover everything inside it. Reproduced here without a stat.
    let subject_abs = expand_path_for_rule(subject, roots);
    let subject_posix = normalize_posix_path(&subject_abs);
    let base = normalize_posix_path(&root);
    let relative = posix_relative(&base, &subject_posix);
    if relative.is_empty() || relative.starts_with("..") || relative.starts_with('/') {
        return false;
    }
    let segments: Vec<&str> = relative.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return false;
    }
    for depth in 1..segments.len() {
        let ancestor = segments[..depth].join("/");
        if regex.is_match(&ancestor) {
            return true;
        }
        // `ignore` closes with `(?=$|\/$)`, and its parent key carries the
        // trailing slash, so test that form too.
        if regex.is_match(&format!("{ancestor}/")) {
            return true;
        }
    }
    regex.is_match(&relative)
}

/// `patternWithRoot` (`filesystem.ts:853-917`): split a rule content into the
/// gitignore pattern and the absolute root it is relative to. `None` root means
/// "resolve against cwd" (`matchingRuleForInput`, `filesystem.ts:993`).
fn pattern_root(pattern: &str, roots: &FilePathRoots) -> Option<(String, String)> {
    // The pattern is used VERBATIM: legacy converts `\` to `/` on the *subject*
    // (`matchingRuleForInput`, `filesystem.ts:963-966`) but never on the
    // pattern, so inside a rule a backslash is gitignore's escape character.
    // Probed: `Read(secrets\**)` does not match `secrets/aws.key`, while
    // `Read(secrets/**)` matches `C:\project\secrets\aws.key`.
    let normalized = pattern;
    if let Some(rest) = normalized.strip_prefix("//") {
        // `//c/Users/...` is a POSIX-style drive path on Windows
        // (`filesystem.ts:864-887`), where the pattern is re-rooted at `C:\`
        // and keeps POSIX separators. Anywhere else `//x` is rooted at `/`.
        if rest.len() >= 2 && rest.as_bytes()[0].is_ascii_alphabetic() && rest.as_bytes()[1] == b'/'
        {
            let letter = rest[0..1].to_ascii_uppercase();
            let tail = rest[2..].trim_start_matches('/');
            return Some((tail.to_owned(), format!("{letter}:/")));
        }
        // Legacy keeps the (single) leading slash: `pattern.slice(1)` of
        // `//server/share` is `/server/share`, rooted at `/` — an ANCHORED
        // pattern, unlike a bare relative one.
        return Some((format!("/{rest}"), "/".to_owned()));
    }
    if let Some(rest) = normalized.strip_prefix("~/") {
        // `pattern.slice(1)` keeps the leading slash, so the remainder is an
        // anchored pattern under the home directory.
        return Some((format!("/{rest}"), normalize_posix_path(&roots.home)));
    }
    if normalized.starts_with('/') {
        return Some((
            normalized.to_owned(),
            normalize_posix_path(&roots.settings_root),
        ));
    }
    // No sigil: pattern-level relative to the root, with `./` unwrapped
    // (`filesystem.ts:906-916`) so `./.env` behaves like `.env`.
    let stripped = normalized
        .strip_prefix("./")
        .unwrap_or(normalized)
        .to_owned();
    Some((stripped, normalize_posix_path(&roots.cwd)))
}

/// Tool names whose rule content is a *path* subject rather than a command, a
/// domain or a search pattern, and the rule-tool names each one accepts.
///
/// Legacy folds every file tool into a rule family, but the families are NOT
/// interchangeable about *how* they match:
///
/// * `checkReadPermissionForTool` is what `Read` (`FileReadTool.ts:400`),
///   `Glob` (`GlobTool.ts:137`), `Grep` (`GrepTool.ts:235`) and `LSP` call, and
///   its deny step runs `matchingRuleForInput` over the tool's `getPath` with
///   the `Read(...)` rules (`filesystem.ts:919-953`, `:1084-1101`).
/// * `checkWritePermissionForTool` is what `Edit` (`FileEditTool.ts:127`),
///   `Write` (`FileWriteTool.ts:137`) and `NotebookEdit`
///   (`NotebookEditTool.ts:127`) call, keyed by the `Edit(...)` rules
///   (`FILE_EDIT_TOOL_NAME = 'Edit'`, `FileEditTool/constants.ts:2`), so an
///   `Edit(secrets/**)` deny also blocks a `Write` to that path — and, because
///   the two lookups are separate, a `Read(...)` deny never covers an edit.
///
/// `Glob`/`Grep` deliberately stay out of the gitignore family: their rule
/// subject is the search `pattern` (their `getPath` returns `path ?? cwd`,
/// `GlobTool.ts:88-90`), and legacy matches their rules with
/// `preparePermissionMatcher` → `matchWildcardPattern` (`GlobTool.ts:92-94`,
/// `GrepTool.ts:199-201`), which is the wildcard path in
/// [`content_rule_matches`]. Wiring the gitignore matcher there would change
/// the subject out from under a rule that was written for the pattern string.
///
/// A tool also keeps honouring rules written under its own name. Legacy would
/// leave a `Write(...)` rule inert (`getPatternsByRoot` only ever asks for
/// `Read`/`Edit`), but this port already matches it, and dropping that would
/// silently *grant* back paths users had denied. The accepted set is therefore
/// a superset of legacy's on the tool-name axis only; the deny-beats-grant axis
/// is untouched, since every bucket runs the same matcher.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const FILE_PATH_RULE_TOOLS: &[&str] = &["Read", "Edit", "Write", "NotebookEdit"];

/// The rule-tool names whose path rules govern `name`, or `None` when `name`
/// is not a path tool. See [`FILE_PATH_RULE_TOOLS`].
fn path_rule_tools_for(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "Read" => Some(&["Read"]),
        "Edit" => Some(&["Edit"]),
        "Write" => Some(&["Write", "Edit"]),
        "NotebookEdit" => Some(&["NotebookEdit", "Edit"]),
        _ => None,
    }
}

/// Content half of a rule, dispatched to the tool's own matcher. Legacy keeps
/// these per tool: `SkillTool.checkPermissions` (`SkillTool.ts:451-467`),
/// `WebFetchTool.checkPermissions` (`WebFetchTool.ts:124-173`, exact lookup by
/// `domain:` content), the shell matchers (`bashPermissions.ts:870-935`,
/// `powershellPermissions.ts:217-244`) and the glob-over-input matchers.
///
/// `file_roots` enables the gitignore path matcher for the file tools. When it
/// is `None` — every caller that has not wired a cwd/home — the file tools keep
/// the older literal/wildcard comparison, so the outcome never silently changes
/// for an un-wired integration.
fn content_rule_matches(
    name: &str,
    content: &str,
    input: Option<&serde_json::Value>,
    file_roots: Option<&FilePathRoots>,
    intent: RuleMatchIntent,
) -> bool {
    match name {
        "Skill" => {
            skill_rule_subject(input).is_some_and(|subject| skill_rule_matches(content, &subject))
        }
        "WebFetch" => webfetch_rule_content(input).is_some_and(|value| value == content),
        "Bash" | "PowerShell" => {
            let Some(command) = input
                .and_then(|input| input.get("command"))
                .and_then(|value| value.as_str())
            else {
                return false;
            };
            shell_rule_matches(content, command, name == "PowerShell", intent)
        }
        _ => {
            let Some(value) = rule_content(name, input) else {
                return false;
            };
            // File tools with a wired cwd/home: the rule content is a gitignore
            // path pattern, not a literal, and legacy matches it with
            // `ignore()` (`filesystem.ts:955-1025`). Legacy's `ignore()` is
            // constructed with its default `ignorecase = true`
            // (node_modules/ignore/index.js:596), so the match is
            // case-INSENSITIVE on every platform — probed, not assumed:
            // `SECRETS/**` matched `secrets/x.txt` and `secrets/**` matched
            // `SECRETS/x.txt` even though this legacy path is not gated on
            // Windows.
            if path_rule_tools_for(name).is_some() {
                if let Some(roots) = file_roots {
                    // Legacy loops `pathsToCheck` (original + symlink chain)
                    // before matching each rule (`filesystem.ts:1084`,
                    // `:1221`), so a deny for the target also blocks the link.
                    return permission_check_paths(&value, roots)
                        .iter()
                        .any(|path| file_rule_matches(content, path, roots, true));
                }
            }
            match parse_permission_rule(content) {
                ShellPermissionRule::Exact(pattern) => value == pattern,
                ShellPermissionRule::Prefix(prefix) => {
                    value == prefix || value.starts_with(&format!("{prefix} "))
                }
                ShellPermissionRule::Wildcard(pattern) => {
                    match_wildcard_pattern(pattern, &value, false)
                }
            }
        }
    }
}

/// Split the rule with `permissionRuleValueFromString`
/// (`permissionRuleParser.ts:93-133`): escaped parentheses are honoured, the
/// last unescaped `)` must end the string, and `Tool()`/`Tool(*)` are
/// tool-wide rules. Then match the tool half and, for content rules, the
/// tool-specific content matcher (legacy never matches a content rule against
/// a different tool).
///
/// `file_roots` is threaded to [`content_rule_matches`] so a `Read(secrets/**)`
/// style rule can be evaluated; `None` keeps the literal comparison.
fn matches_rule(
    rule: &str,
    name: &str,
    input: Option<&serde_json::Value>,
    file_roots: Option<&FilePathRoots>,
    intent: RuleMatchIntent,
) -> bool {
    let (rule_tool, content) = crate::config::split_permission_rule(rule);
    let rule_tool = crate::tools::canonical_tool_name(&rule_tool);
    match content {
        None => tool_rule_matches(&rule_tool, name),
        Some(content) => {
            let owned = rule_tool == crate::tools::canonical_tool_name(name);
            if owned {
                return content_rule_matches(name, &content, input, file_roots, intent);
            }
            // Path rules reach a tool only through its legacy rule family
            // (`Edit` covering `Write`/`NotebookEdit`); every other tool keeps
            // requiring an exact tool-name match, so no rule leaks across.
            path_rule_tools_for(name)
                .is_some_and(|tools| tools.iter().any(|tool| *tool == rule_tool))
                && content_rule_matches(name, &content, input, file_roots, intent)
        }
    }
}

/// The path subject helpers `Permissions::validate_path_for_bash` needs. They sit
/// here, not in `tools::path_validation`, because each is a *rule-family* answer
/// (`Read(...)`/`Edit(...)` matching) that this module already owns.
/// `'` or `"` at each end, once each — `path.replace(/^['"]|['"]$/g, '')`
/// (`pathValidation.ts:380`).
fn strip_one_leading_and_trailing_quote(path: &str) -> String {
    let mut text = path;
    if let Some(rest) = text.strip_prefix('\'').or_else(|| text.strip_prefix('"')) {
        text = rest;
    }
    if let Some(rest) = text.strip_suffix('\'').or_else(|| text.strip_suffix('"')) {
        text = rest;
    }
    text.to_owned()
}

/// `expandTilde` (`pathValidation.ts:79`) against a supplied home directory.
/// Only `~`, `~/…` and (on Windows) `~\…` expand; the `~user` variants are left
/// for the caller's refusal.
fn expand_tilde_with_home(path: &str, home: &str) -> String {
    if path == "~" || path.starts_with("~/") || path.starts_with("~\\") {
        let rest: String = path.chars().skip(1).collect();
        return format!("{home}{rest}");
    }
    path.to_owned()
}

/// `isAbsolute` for the driver's platform.
fn is_absolute_path(path: &str, platform_windows: bool) -> bool {
    if platform_windows {
        let bytes = path.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
        {
            return true;
        }
        path.starts_with(r"\\") || path.starts_with('/')
    } else {
        path.starts_with('/')
    }
}

/// `getGlobBaseDirectory` (`pathValidation.ts:57`).
fn glob_base_directory(path: &str, platform_windows: bool) -> String {
    let Some(index) = path
        .char_indices()
        .find(|(_, ch)| matches!(ch, '*' | '?' | '[' | ']' | '{' | '}'))
        .map(|(index, _)| index)
    else {
        return path.to_owned();
    };
    let before = &path[..index];
    let separator = if platform_windows {
        before.rfind(['/', '\\'])
    } else {
        before.rfind('/')
    };
    match separator {
        None => ".".to_owned(),
        Some(0) => "/".to_owned(),
        Some(index) => before[..index].to_owned(),
    }
}

/// `safeResolvePath` (`fsOperations.ts:138`): a realpath where one exists, the
/// input unchanged otherwise. UNC paths and special files are returned untouched
/// so no network or blocking filesystem call happens during validation.
fn safe_resolve_path(path: &str, platform_windows: bool) -> String {
    safe_resolve_path_with_canonical(path, platform_windows).0
}

/// [`safe_resolve_path`] plus legacy's `isCanonical` flag — `true` only when
/// `realpathSync` returned (all symlinks resolved), `false` for the catch arm,
/// UNC paths and special files. The PowerShell validator threads it into
/// `isPathAllowed`'s precomputed-paths argument in legacy; this port's
/// `isPathAllowed` does not need it, but the resolver's contract stays exact.
fn safe_resolve_path_with_canonical(path: &str, platform_windows: bool) -> (String, bool) {
    if path.starts_with(r"\\") || path.starts_with("//") {
        return (path.to_owned(), false);
    }
    let Ok(metadata) = fs::symlink_metadata(path) else {
        // Nonexistent (a file about to be created) or inaccessible: keep the
        // lexical form, which is what legacy does in its catch arm.
        return (path.to_owned(), false);
    };
    if is_special_file(&metadata) {
        return (path.to_owned(), false);
    }
    match fs::canonicalize(path) {
        Ok(resolved) => (
            strip_verbatim_prefix(resolved, platform_windows)
                .to_string_lossy()
                .into_owned(),
            true,
        ),
        Err(_) => (path.to_owned(), false),
    }
}

/// `getDirectoryForPath` (`utils/path.ts:109`): the path itself when it is a
/// directory, else its parent. UNC paths skip the `stat` so no NTLM credential
/// leaks over the wire.
fn get_directory_for_path_for_bash(path: &str, platform_windows: bool) -> String {
    let expanded = if is_absolute_path(path, platform_windows) {
        path.to_owned()
    } else {
        let cwd = std::env::current_dir()
            .ok()
            .map(|cwd| cwd.to_string_lossy().into_owned())
            .unwrap_or_default();
        crate::tools::js_resolve(&cwd, path, platform_windows)
    };
    if expanded.starts_with(r"\\") || expanded.starts_with("//") {
        return crate::tools::js_dirname(&expanded, platform_windows);
    }
    if fs::metadata(&expanded).is_ok_and(|metadata| metadata.is_dir()) {
        return expanded;
    }
    crate::tools::js_dirname(&expanded, platform_windows)
}

/// `createReadRuleSuggestion` (`PermissionUpdate.ts:361`): an `addRules` update
/// for a `Read(dir/**)` rule, or `None` for the filesystem root (too broad to be
/// a reasonable permission target).
fn create_read_rule_suggestion_for_bash(
    dir_path: &str,
    platform_windows: bool,
) -> Option<serde_json::Value> {
    // `toPosixPath` (`filesystem.ts:187`).
    let path_for_pattern = if platform_windows {
        windows_path_to_posix(dir_path)
    } else {
        dir_path.to_owned()
    };
    if path_for_pattern == "/" {
        return None;
    }
    // Absolute POSIX paths get an extra leading `/` so `//c/Users` becomes a
    // drive-rooted pattern rather than an anchored one.
    let rule_content = if path_for_pattern.starts_with('/') {
        format!("/{path_for_pattern}/**")
    } else {
        format!("{path_for_pattern}/**")
    };
    Some(serde_json::json!({
        "type": "addRules",
        "rules": [{"toolName": "Read", "ruleContent": rule_content}],
        "behavior": "allow",
        "destination": "session",
    }))
}

/// `suggestionForExactCommand` (`powershellPermissions.ts:150-155`) —
/// `suggestionForExactCommand(POWERSHELL_TOOL_NAME, command)` from
/// `shellRuleMatching.ts:189`, refusing commands with a newline or `*`.
fn powershell_suggestion_for_exact_command(command: &str) -> Vec<serde_json::Value> {
    if command.contains('\n') || command.contains('*') {
        return Vec::new();
    }
    vec![serde_json::json!({
        "type": "addRules",
        "rules": [{"toolName": "PowerShell", "ruleContent": command}],
        "behavior": "allow",
        "destination": "localSettings",
    })]
}

// ============================================================================
// `PermissionUpdate[]` construction (`PermissionUpdateSchema.ts:44-74`).
//
// Legacy's suggestions are plain objects: `addRules` is
// `{ type, rules: [{ toolName, ruleContent? }], behavior, destination }`.
// Every producer below writes to `localSettings`, the destination
// `suggestionForExactCommand`/`suggestionForPrefix` pass
// (`shellRuleMatching.ts:189-222`).
// ============================================================================

/// `suggestionForPrefix` (`shellRuleMatching.ts:211-222`): one `addRules`
/// update for `Tool(prefix:*)` in local settings.
fn suggestion_for_prefix(tool_name: &str, prefix: &str) -> Vec<serde_json::Value> {
    vec![serde_json::json!({
        "type": "addRules",
        "rules": [{"toolName": tool_name, "ruleContent": format!("{prefix}:*")}],
        "behavior": "allow",
        "destination": "localSettings",
    })]
}

/// `ENV_VAR_ASSIGN_RE.test(token)` (`bashPermissions.ts:93`,
/// `/^[A-Za-z_]\w*=/`): a leading assignment token such as `NODE_ENV=prod`.
fn is_env_var_assignment(token: &str) -> bool {
    let mut chars = token.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    for c in chars {
        if c == '=' {
            return true;
        }
        if !(c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
    }
    false
}

/// `/^[a-z][a-z0-9]*(-[a-z0-9]+)*$/` (`bashPermissions.ts:186`): the second
/// token must look like a subcommand, not a flag, filename, path or number.
fn is_simple_subcommand(token: &str) -> bool {
    let mut segments = token.split('-');
    let Some(head) = segments.next() else {
        return false;
    };
    let mut head_chars = head.chars();
    if !head_chars.next().is_some_and(|c| c.is_ascii_lowercase()) {
        return false;
    }
    if !head_chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
        return false;
    }
    segments.all(|segment| {
        !segment.is_empty()
            && segment
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

/// `getSimpleCommandPrefix` (`bashPermissions.ts:161-188`): the command plus a
/// subcommand-shaped second token, or `None` when a non-safe env assignment or
/// a non-subcommand token stands in the way. The safe-variable gate is the
/// same one `stripSafeWrappers` uses, so a suggested `Tool(prefix:*)` rule can
/// always be matched back.
fn bash_simple_command_prefix(command: &str, user_type_is_ant: bool) -> Option<String> {
    let tokens: Vec<&str> = command.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    let mut index = 0;
    while index < tokens.len() && is_env_var_assignment(tokens[index]) {
        let name = tokens[index].split('=').next().unwrap_or_default();
        let is_ant_only_safe =
            user_type_is_ant && crate::tools::ANT_ONLY_SAFE_ENV_VARS.contains(&name);
        if !crate::tools::SAFE_ENV_VARS.contains(&name) && !is_ant_only_safe {
            return None;
        }
        index += 1;
    }
    let remaining = &tokens[index..];
    if remaining.len() < 2 || !is_simple_subcommand(remaining[1]) {
        return None;
    }
    Some(format!("{} {}", remaining[0], remaining[1]))
}

/// `extractPrefixBeforeHeredoc` (`bashPermissions.ts:307-337`): the stable
/// command prefix before a `<<` heredoc, or `None` when there is no heredoc.
fn bash_prefix_before_heredoc(command: &str, user_type_is_ant: bool) -> Option<String> {
    let index = command.find("<<")?;
    if index == 0 {
        return None;
    }
    let before = command[..index].trim();
    if before.is_empty() {
        return None;
    }
    if let Some(prefix) = bash_simple_command_prefix(before, user_type_is_ant) {
        return Some(prefix);
    }
    let tokens: Vec<&str> = before.split_whitespace().collect();
    let mut start = 0;
    while start < tokens.len() && is_env_var_assignment(tokens[start]) {
        let name = tokens[start].split('=').next().unwrap_or_default();
        let is_ant_only_safe =
            user_type_is_ant && crate::tools::ANT_ONLY_SAFE_ENV_VARS.contains(&name);
        if !crate::tools::SAFE_ENV_VARS.contains(&name) && !is_ant_only_safe {
            return None;
        }
        start += 1;
    }
    if start >= tokens.len() {
        return None;
    }
    let end = (start + 2).min(tokens.len());
    Some(tokens[start..end].join(" "))
}

/// `suggestionForExactCommand` (`bashPermissions.ts:266-295`): a reusable
/// suggestion for a Bash ask.
///
/// Exact-match rules go stale as soon as the arguments change, so legacy
/// prefers a prefix rule whenever one can be derived: the text before a
/// heredoc, the first line of a multiline command, or a two-token command plus
/// subcommand. Only a command with no stable prefix becomes an exact rule.
fn bash_suggestion_for_exact_command(
    command: &str,
    user_type_is_ant: bool,
) -> Vec<serde_json::Value> {
    if let Some(prefix) = bash_prefix_before_heredoc(command, user_type_is_ant) {
        return suggestion_for_prefix("Bash", &prefix);
    }
    // Multiline commands without a heredoc: saving the full text can embed
    // `:*` mid-pattern, which fails permission validation and corrupts the
    // settings file, so the first line becomes the prefix (`:279-284`).
    if command.contains('\n') {
        let first_line = command.split('\n').next().unwrap_or_default().trim();
        if !first_line.is_empty() {
            return suggestion_for_prefix("Bash", first_line);
        }
    }
    if let Some(prefix) = bash_simple_command_prefix(command, user_type_is_ant) {
        return suggestion_for_prefix("Bash", &prefix);
    }
    vec![serde_json::json!({
        "type": "addRules",
        "rules": [{"toolName": "Bash", "ruleContent": command}],
        "behavior": "allow",
        "destination": "localSettings",
    })]
}

/// `buildSuggestions` (`WebFetchTool.ts:309-319`): one `addRules` update for
/// the input's `domain:<host>` rule.
fn webfetch_suggestion(rule_content: &str) -> Vec<serde_json::Value> {
    vec![serde_json::json!({
        "type": "addRules",
        "rules": [{"toolName": "WebFetch", "ruleContent": rule_content}],
        "behavior": "allow",
        "destination": "localSettings",
    })]
}

/// `WebSearchTool.checkPermissions` (`WebSearchTool.ts:99-112`): a bare
/// `WebSearch` allow rule — there is no content dimension to the tool.
fn websearch_suggestion() -> Vec<serde_json::Value> {
    vec![serde_json::json!({
        "type": "addRules",
        "rules": [{"toolName": "WebSearch"}],
        "behavior": "allow",
        "destination": "localSettings",
    })]
}

/// The carrier for a `WebFetch` ask (`WebFetchTool.ts:142-180`). The rule
/// content comes from the input's hostname; an unparseable URL has no rule
/// content in this port (`webfetch_rule_content`), so it also has no
/// suggestion rather than an invented one.
fn webfetch_ask_details(input: Option<&serde_json::Value>) -> Option<PermissionAskDetails> {
    let content = webfetch_rule_content(input)?;
    Some(PermissionAskDetails {
        suggestions: Some(webfetch_suggestion(&content)),
        blocked_path: None,
        decision_reason: None,
    })
}

/// `windowsPathToPosixPath` (`utils/path.ts`): `C:\Users\x` → `/c/Users/x`.
fn windows_path_to_posix(path: &str) -> String {
    if path.starts_with(r"\\") {
        return path.replace('\\', "/");
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        return format!("/{}{}", drive, path[2..].replace('\\', "/"));
    }
    path.replace('\\', "/")
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl Permissions {
    ///
    /// Denials are checked before explicit allow rules, so a plan-mode
    /// transition cannot be bypassed by a prior `--allowed-tools` rule.
    pub fn enable_plan_mode(&mut self) -> bool {
        if self.plan_mode {
            return false;
        }
        self.plan_mode = true;
        self.read = Decision::Allow;
        self.write = Decision::Deny;
        self.process = Decision::Deny;
        for name in self.known_tools.clone() {
            if !PLAN_MODE_ALLOWED.contains(&name.as_str()) {
                self.plan_denials.insert(name);
            }
        }
        true
    }

    /// Leave plan mode: drop the mode's automatic denials and restore the base
    /// decisions for `restored`. User deny rules are untouched.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn exit_plan_mode(&mut self, restored: PermissionMode) {
        self.plan_mode = false;
        self.plan_denials.clear();
        self.apply_mode(restored);
    }

    pub fn plan_mode(&self) -> bool {
        self.plan_mode
    }

    /// Rebuild the base read/write/process decisions for `mode`.
    pub fn apply_mode(&mut self, mode: PermissionMode) {
        self.mode = mode;
        if mode != PermissionMode::Plan {
            self.plan_mode = false;
            self.plan_denials.clear();
        }
        self.dont_ask = mode == PermissionMode::DontAsk;
        match mode {
            PermissionMode::Default => {
                self.read = Decision::Allow;
                self.write = Decision::Ask;
                self.process = Decision::Ask;
            }
            PermissionMode::AcceptEdits => {
                self.read = Decision::Allow;
                self.write = Decision::Allow;
                self.process = Decision::Ask;
            }
            PermissionMode::Plan => {
                self.enable_plan_mode();
            }
            PermissionMode::Auto | PermissionMode::BypassPermissions => {
                self.read = Decision::Allow;
                self.write = Decision::Allow;
                self.process = Decision::Allow;
            }
            PermissionMode::DontAsk => {
                self.read = Decision::Allow;
                self.write = Decision::Deny;
                self.process = Decision::Deny;
            }
        }
    }

    pub fn dont_ask(&self) -> bool {
        self.dont_ask
    }

    /// The permission mode this policy implements.
    ///
    /// Tracked as a field rather than re-derived from the baselines because the
    /// three baselines do not identify a mode uniquely — `default` and `auto`
    /// differ only in how an ask is answered, not in the read/write/process
    /// triple — and the `Bash` branch needs the real mode for its path
    /// validator.
    pub fn mode(&self) -> PermissionMode {
        self.mode
    }

    /// Supply the absolute roots that make `Read(secrets/**)`-style rules
    /// evaluable. Without this call the file tools' path rules keep their old
    /// literal/wildcard behaviour, so this is additive: the integration
    /// (main.rs, which owns cwd and home) opts in.
    ///
    /// Legacy derives the same three values per rule *source*
    /// (`patternWithRoot` + `rootPathForSource`, `filesystem.ts:746-759`);
    /// `settings_root` here is the single value the caller chooses for the
    /// project-local sources it merges. Rules installed through a
    /// [`PermissionRule`] keep their source, so a `userSettings` `/…` pattern
    /// is additionally resolved against `getClaudeConfigHomeDir()`.
    pub fn with_file_roots(mut self, roots: FilePathRoots) -> Self {
        self.file_roots = Some(roots);
        self
    }

    /// The roots path rules are resolved against, if wired.
    pub fn file_roots(&self) -> Option<&FilePathRoots> {
        self.file_roots.as_ref()
    }

    pub fn with_working_directories(mut self, directories: Vec<String>) -> Self {
        self.additional_working_directories = directories;
        self
    }

    /// Build a policy for a mode.
    pub fn for_mode(mode: PermissionMode) -> Self {
        let mut policy = Self::default();
        policy.apply_mode(mode);
        policy
    }

    /// Inject the auto-mode classifier's verdict for the `Bash` check.
    ///
    /// Legacy's classifier is gated on `feature('TRANSCRIPT_CLASSIFIER')`
    /// (`permissions.ts:518-521`), which is off in this build, so nothing wires
    /// a verdict by default. Passing one models the enabled build: the same
    /// caller-owned injection as
    /// [`crate::tools::BashPermissionSeams::auto_mode_verdict`], but reachable
    /// through [`Permissions::decide_call`] so the denial text can be followed
    /// from the policy to the model-facing tool_result.
    pub fn with_auto_mode_verdict(mut self, verdict: crate::tools::AutoModeVerdict) -> Self {
        self.auto_mode_verdict = Some(verdict);
        self
    }

    pub fn summary(&self) -> String {
        let decision = |value: Decision| match value {
            Decision::Allow => "allow",
            Decision::Deny => "deny",
            Decision::Ask => "ask",
        };
        format!(
            "Permissions\nread: {}\nwrite: {}\nprocess: {}\nplan mode: {}\ndont ask: {}\nknown tools: {}\nallowed rules: {}\ngrant rules: {}\nask rules: {}\ndenied rules: {}\nplan denials: {}\noverrides: {}",
            decision(self.read),
            decision(self.write),
            decision(self.process),
            self.plan_mode,
            self.dont_ask,
            self.known_tools.len(),
            self.allowed_tools.as_ref().map_or(0, HashSet::len),
            self.grant_rules.len(),
            self.ask_rules.len(),
            self.denied_tools.len(),
            self.plan_denials.len(),
            self.overrides.len(),
        )
    }

    /// The decision the policy actually reaches for every tool it knows about,
    /// resolved through the same [`Permissions::decide`] entry point the tool
    /// executor uses.
    ///
    /// This exists because [`Permissions::summary`] reports the policy's *shape*
    /// — the three mode baselines and per-bucket counts — and the shape cannot
    /// express a settings rule. `read` is the baseline for the Read *category*
    /// (`builtin_kind`, so it also covers Glob/Grep/LSP), and a
    /// `{"permissions":{"deny":["Read"]}}` rule is a name-scoped deny that
    /// `decide_rule` answers at legacy's step 1a (`permissions.ts:1078-1089`,
    /// `toolMatchesRule` at `:238-245`), long before the category baseline is
    /// consulted at step 3. So the honest summary of a policy that denies `Read`
    /// really does still say `read: allow` — which reads to the author of that
    /// rule as "my rule did nothing". This renders the outcome that carries the
    /// rule instead: `Read: deny`, produced by `decide`, not by a second
    /// interpretation of the buckets.
    ///
    /// Each call uses `None` for the model-supplied arguments, so this is the
    /// tool-level policy. A content-bearing rule (`Read(secrets/**)`) is a
    /// per-call argument check that legacy resolves inside the tool's own
    /// `checkPermissions` (step 1c, `filesystem.ts:1113-1126`) and so cannot be
    /// answered without an input; it is reported separately by count in
    /// [`Permissions::summary`]'s rule buckets rather than guessed at here.
    pub fn effective_report(&self) -> String {
        let outcome = |decision: PermissionDecision| match decision.outcome() {
            PermissionOutcome::Allow => "allow",
            PermissionOutcome::Deny => "deny",
            PermissionOutcome::NeedsApproval => "ask",
            PermissionOutcome::Unknown => "unavailable",
        };
        // The default policy already carries every built-in name in
        // `known_tools`, but a policy built through `new` does not, and a
        // restricted one (`--tools`) keeps the denied names registered while
        // answering `deny` for them. Union, so the report never silently drops a
        // tool the caller could name, and sort, so the output is stable.
        let mut names: Vec<String> = BUILTIN_TOOL_NAMES
            .iter()
            .map(|name| (*name).to_owned())
            .chain(self.known_tools.iter().cloned())
            .collect();
        names.sort();
        names.dedup();
        let context = PermissionContext::default();
        let mut lines = Vec::with_capacity(names.len() + 1);
        lines.push("Effective per-tool decisions".to_owned());
        for name in &names {
            lines.push(format!("{name}: {}", outcome(self.decide(name, &context))));
        }
        lines.join("\n")
    }

    pub fn new(read: Decision, write: Decision, process: Decision) -> Self {
        Self {
            read,
            write,
            process,
            ..Self::default()
        }
    }

    /// Construct a policy with explicit tool-name filters.
    ///
    /// Deny wins over allow.  The lists are copied so the policy remains
    /// immutable while a turn is executing.
    ///
    /// The `allowed` list is *restrictive*: once it is `Some`, a tool matching
    /// no rule is denied. That models legacy `--tools` (deny-expanded by
    /// `permissionSetup.ts:900-909`), not `--allowed-tools`. Use
    /// [`Permissions::with_grants`] for a grant list that never denies.
    pub fn with_tool_filters<I, J>(allowed: Option<I>, denied: J) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
        J: IntoIterator,
        J::Item: Into<String>,
    {
        Self {
            allowed_tools: allowed.map(|items| items.into_iter().map(Into::into).collect()),
            denied_tools: denied.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }

    /// Add grant rules to an existing policy without replacing them.
    ///
    /// Legacy unions a skill's `allowed-tools` into
    /// `toolPermissionContext.alwaysAllowRules.command`
    /// (`SkillTool.ts:779-800`, `loadSkillsDir.ts:385`), so a second grant
    /// never erases an earlier one.
    pub fn with_grants<I>(&self, grants: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        let mut copy = self.clone();
        for rule in grants {
            let rule = rule.into();
            // A CLI/skill grant has no settings source, so it is project-rooted
            // like `rootPathForSource`'s `cliArg`/`command` branch
            // (`filesystem.ts:746-759`). Record it explicitly so a user-settings
            // rule with the same text cannot flip the whole text to the user
            // root; the two then behave as legacy's two rule objects.
            copy.grant_rule_roots
                .entry(rule.clone())
                .or_insert_with(RuleRoots::default)
                .merge(PermissionRuleSource::Command);
            if !copy.grant_rules.contains(&rule) {
                copy.grant_rules.push(rule);
            }
        }
        copy
    }

    /// The grant rules in effect, for diagnostics.
    pub fn grant_rules(&self) -> &[String] {
        &self.grant_rules
    }

    /// The ask rules in effect, for diagnostics.
    pub fn ask_rules(&self) -> &[String] {
        &self.ask_rules
    }

    /// Add settings.json permission rules to an existing policy, routed by
    /// behaviour. This is `applyPermissionRulesToPermissionContext`
    /// (`permissions.ts:1408-1414` → `PermissionUpdate.ts:69-95`) specialised to
    /// the `addRules` merge that startup performs.
    ///
    /// The routing is the whole point of the three buckets and it is not
    /// interchangeable:
    ///
    /// * `deny` → [`Permissions::denied_tools`], evaluated first in
    ///   `decide_rule`, exactly like legacy step 1a (`permissions.ts:1171-1181`).
    ///   A whole-tool deny also drops the tool from the advertised set via
    ///   [`Permissions::is_blanket_denied`], like `tools.ts:268`.
    /// * `ask` → [`Permissions::ask_rules`], evaluated second, like legacy step
    ///   1b (`permissions.ts:1184-1206`) — before grants, the restrict list, the
    ///   per-tool overrides and the mode baseline, which in legacy is step 2a/2b/3.
    /// * `allow` → [`Permissions::grant_rules`], i.e. legacy `alwaysAllowRules`.
    ///   A settings-file allow is a *grant*, never a restriction:
    ///   `getAllowRules` is only consumed by `toolAlwaysAllowedRule`
    ///   (`permissions.ts:275-282`, step 2b) and shadow detection, and unlike
    ///   deny it never removes a tool from the advertised set (`tools.ts:268`).
    ///   Routing `permissions.allow` into the restrict list would turn "allow
    ///   Read" into "deny everything else", the bug the split at
    ///   `main.rs:2885-2898` records.
    ///
    /// Deny therefore beats ask beats allow, at any source, which is what
    /// `matchingRulesForInput` ordering shows for content rules too
    /// (`bashPermissions.ts:999-1033`: deny, then ask, then allow).
    pub fn with_permission_rules<I>(&self, rules: I) -> Self
    where
        I: IntoIterator<Item = PermissionRule>,
    {
        let mut copy = self.clone();
        for rule in rules {
            // Record the source in the bucket the rule LIVES in. Doing it in the
            // behaviour match (rather than a global text set) is what keeps a
            // project deny and a user allow with identical text from sharing one
            // root: each bucket consults only its own map in `rule_matches`.
            match rule.behavior {
                PermissionRuleBehavior::Allow => {
                    let fallback = if copy.grant_rules.contains(&rule.rule) {
                        RuleRoots::project()
                    } else {
                        RuleRoots::default()
                    };
                    copy.grant_rule_roots
                        .entry(rule.rule.clone())
                        .or_insert(fallback)
                        .merge(rule.source);
                    if !copy.grant_rules.contains(&rule.rule) {
                        copy.grant_rules.push(rule.rule);
                    }
                }
                PermissionRuleBehavior::Ask => {
                    let fallback = if copy.ask_rules.contains(&rule.rule) {
                        RuleRoots::project()
                    } else {
                        RuleRoots::default()
                    };
                    copy.ask_rule_roots
                        .entry(rule.rule.clone())
                        .or_insert(fallback)
                        .merge(rule.source);
                    if !copy.ask_rules.contains(&rule.rule) {
                        copy.ask_rules.push(rule.rule);
                    }
                }
                PermissionRuleBehavior::Deny => {
                    let fallback = if copy.denied_tools.contains(&rule.rule) {
                        RuleRoots::project()
                    } else {
                        RuleRoots::default()
                    };
                    copy.denied_rule_roots
                        .entry(rule.rule.clone())
                        .or_insert(fallback)
                        .merge(rule.source);
                    copy.denied_tools.insert(rule.rule);
                }
            }
        }
        copy
    }

    /// Remove only rules owned by this source; enterprise/CLI rules in another
    /// source keep applying even when their serialized text is identical.
    pub fn remove_source_rules(
        &mut self,
        source: PermissionRuleSource,
        behavior: PermissionRuleBehavior,
        selected: Option<&[String]>,
    ) {
        let roots = match behavior {
            PermissionRuleBehavior::Allow => &mut self.grant_rule_roots,
            PermissionRuleBehavior::Ask => &mut self.ask_rule_roots,
            PermissionRuleBehavior::Deny => &mut self.denied_rule_roots,
        };
        let mut removed = Vec::new();
        roots.retain(|text, roots| {
            if selected.is_none_or(|rules| rules.contains(text)) {
                roots.sources &= !(1 << source as u16);
            }
            if roots.sources == 0 {
                removed.push(text.clone());
                false
            } else {
                true
            }
        });
        match behavior {
            PermissionRuleBehavior::Allow => {
                self.grant_rules.retain(|rule| !removed.contains(rule))
            }
            PermissionRuleBehavior::Ask => self.ask_rules.retain(|rule| !removed.contains(rule)),
            PermissionRuleBehavior::Deny => {
                self.denied_tools.retain(|rule| !removed.contains(rule))
            }
        }
    }

    /// Read `permissions.{allow,deny,ask}` out of an already-merged settings
    /// document and apply them, like `settingsJsonToRules`
    /// (`permissionsLoader.ts:91-114`) over the effective settings.
    ///
    /// `source` selects the diagnostics label and the leading-`/` path root
    /// (`rootPathForSource`, `filesystem.ts:746-759`); it never changes
    /// precedence, because legacy's per-source flatMap
    /// (`permissions.ts:122-231`) selects a message, not an order —
    /// behaviour precedence is fixed at deny > ask > allow.
    pub fn with_settings_permissions(
        &self,
        settings: &serde_json::Value,
        source: PermissionRuleSource,
    ) -> Self {
        self.with_permission_rules(permission_rules_from_settings(settings, source))
    }

    /// `loadAllPermissionRulesFromDisk` end to end
    /// (`permissionsLoader.ts:120-133`) over per-source documents the caller has
    /// already read (config.rs owns the files), including the
    /// `allowManagedPermissionRulesOnly` short-circuit: when the managed document
    /// sets it, only that document's rules apply — user, project, local and flag
    /// rules are dropped.
    ///
    /// `--allowed-tools`/`--disallowed-tools` rules are *not* dropped here.
    /// Legacy's startup path never clears `cliArg` in this situation
    /// (`permissionSetup.ts:978-991` seeds cliArg and then only adds disk rules);
    /// the clearing variant is `syncPermissionRulesFromDisk`
    /// (`permissions.ts:1419-1471`), which runs on settings *changes*.
    pub fn with_settings_sources<I, S>(&self, sources: I) -> Self
    where
        I: IntoIterator<Item = (S, serde_json::Value)>,
        S: Into<PermissionRuleSource>,
    {
        let rules = permission_rules_for_sources(
            &sources
                .into_iter()
                .map(|(source, settings)| (source.into(), settings))
                .collect::<Vec<_>>(),
        );
        self.with_permission_rules(rules)
    }

    /// NOT an allow-list API despite the name: `allowed` installs the *restrict*
    /// list (`allowed_tools`), so every tool absent from it is denied. It sets
    /// the three baseline kinds to Allow and narrows the reachable set to
    /// `allowed`. Test-only today (one call site in this module).
    ///
    /// To apply a settings.json `permissions.allow` array, do **not** call this:
    /// a file allow list never restricts (legacy `alwaysAllowRules`). Use
    /// [`Permissions::with_settings_permissions`] or
    /// [`Permissions::with_permission_rules`], which route `allow` into
    /// [`Permissions::grant_rules`] and `deny` into `denied_tools`.
    pub fn allow_all<I, J>(allowed: I, denied: J) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
        J: IntoIterator,
        J::Item: Into<String>,
    {
        Self {
            read: Decision::Allow,
            write: Decision::Allow,
            process: Decision::Allow,
            allowed_tools: Some(allowed.into_iter().map(Into::into).collect()),
            denied_tools: denied.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }

    /// Register externally discovered tools (for example MCP tools). Their
    /// names become known, but their default classification remains Ask.
    pub fn register_tools<I>(&mut self, names: I)
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        self.known_tools.extend(names.into_iter().map(Into::into));
    }

    pub fn knows_tool(&self, name: &str) -> bool {
        self.known_tools.contains(name)
    }

    /// The active tool names as a set, for `validate_rule`.
    pub fn active_tool_names(&self) -> HashSet<String> {
        self.known_tools.clone()
    }

    /// Build a per-tool override table without changing the built-in defaults.
    /// The table is useful to the integration owner when mapping CLI modes.
    pub fn with_overrides<I>(&self, overrides: I) -> Self
    where
        I: IntoIterator<Item = (String, Decision)>,
    {
        let mut copy = self.clone();
        for (name, decision) in overrides {
            copy.known_tools.insert(name.clone());
            copy.overrides.insert(name, decision);
        }
        copy
    }

    pub fn deny_all<I, J>(allowed: I, denied: J) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
        J: IntoIterator,
        J::Item: Into<String>,
    {
        Self {
            read: Decision::Deny,
            write: Decision::Deny,
            process: Decision::Deny,
            allowed_tools: Some(allowed.into_iter().map(Into::into).collect()),
            denied_tools: denied.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }

    /// Request advertisement/search excludes blanket denies, not input-specific
    /// rules or tools that merely require approval at invocation time.
    pub fn is_blanket_denied(&self, name: &str) -> bool {
        self.denied_tools.iter().any(|rule| {
            let (_, content) = crate::config::split_permission_rule(rule);
            content.is_none() && matches_rule(rule, name, None, None, RuleMatchIntent::Restrict)
        })
    }

    /// Does a *deny* rule cover this call?
    ///
    /// The gap this closes: [`Permissions::is_blanket_denied`] is the only public
    /// reader of the deny bucket and it deliberately filters to
    /// `content.is_none()` — correct for advertisement, because
    /// `filterToolsByDenyRules` (`src/tools.ts:262-269`) only drops a tool for a
    /// blanket deny. But that filter DISCARDS exactly the `Read(secrets/**)` /
    /// `Edit(docs/**)` content rules, so a caller outside this module had no way
    /// to ask "is this path denied?" and `@`-mention expansion could hand the
    /// model a file the user had denied.
    ///
    /// This is the narrow answer to that question and nothing more: it reports
    /// true for both a whole-tool deny (`Read`) and a content deny, matching
    /// through the same [`matches_rule`] that `decide_rule` step 1a uses
    /// (`permissions.ts:1169-1179`, `getDenyRuleForTool`) — no second matcher, no
    /// re-implementation, and no exposure of the rule set itself.
    ///
    /// `roots` lets a caller whose policy was not wired with
    /// [`Permissions::with_file_roots`] still resolve path rules; when `None`,
    /// the policy's own roots apply, and with neither the file tools fall back to
    /// the literal/wildcard comparison they had before the path matcher existed.
    ///
    /// Deliberately NOT consulted: plan-mode denials, `ask` rules, grants and the
    /// *restrict* list. Those are mode/policy outcomes, not a user deny rule, and
    /// legacy's read-path check (`filesystem.ts` `checkReadableConstraintsForInput`)
    /// walks `alwaysDenyRules` only.
    ///
    /// No `#[allow(dead_code)]`: the attribute was removed when `ask_rich` wired
    /// this as `PromptAttachmentHooks::is_read_denied`, so the absence of a
    /// never-used warning is what proves that call site is live.
    pub fn denied_rule_matches(
        &self,
        name: &str,
        input: Option<&serde_json::Value>,
        roots: Option<&FilePathRoots>,
    ) -> bool {
        let _paths = PathResolutionScope::enter();
        let effective_roots = roots.or(self.file_roots.as_ref());
        self.denied_tools.iter().any(|rule| {
            self.rule_matches_in(
                &self.denied_rule_roots,
                rule,
                name,
                input,
                effective_roots,
                RuleMatchIntent::Restrict,
            )
        })
    }

    /// [`matches_rule`] with legacy's per-source root, keyed by the bucket the
    /// rule text belongs to. A leading-single-`/` path pattern installed by
    /// `userSettings` resolves against `getClaudeConfigHomeDir()`, exactly like
    /// `rootPathForSource` (`filesystem.ts:746-759`); a project-shaped rule
    /// keeps the caller's `settings_root` (cwd), and the un-wired case is
    /// unchanged.
    ///
    /// `roots_by_rule` is the bucket's own provenance map. Each bucket passes
    /// its own map so the same text can be project-rooted in `deny` and
    /// user-rooted in `allow` at once — legacy has two rule objects there and
    /// this reproduces them. A text missing from the map is project-rooted
    /// (CLI flags, `--allowed-tools` grants).
    fn rule_matches_in(
        &self,
        roots_by_rule: &HashMap<String, RuleRoots>,
        rule: &str,
        name: &str,
        input: Option<&serde_json::Value>,
        roots: Option<&FilePathRoots>,
        intent: RuleMatchIntent,
    ) -> bool {
        let Some(roots) = roots else {
            return matches_rule(rule, name, input, None, intent);
        };
        // Only a leading-single-`/` pattern is rooted by source at all; a
        // relative pattern uses `cwd` and `**/`/`~/` use their own roots, so the
        // provenance bit can only matter for this shape.
        let leading_slash = crate::config::split_permission_rule(rule)
            .1
            .is_some_and(|content| content.starts_with('/') && !content.starts_with("//"));
        if !leading_slash {
            return matches_rule(rule, name, input, Some(roots), intent);
        }
        let provenance = roots_by_rule
            .get(rule)
            .copied()
            .unwrap_or(RuleRoots::project());
        // The project root MUST be tried whenever any instance came from a
        // project-shaped source (or this is a CLI rule): dropping it is exactly
        // the weakened project-deny bug. The user root is tried only for an
        // instance that actually came from `userSettings`. OR-ing the matches is
        // legacy's set-of-rule-objects semantics; it can only ever ADD a match,
        // so it never weakens a deny (and for an allow/ask it merely makes the
        // rule behave as each of its source objects does in legacy).
        if provenance.project_root() && matches_rule(rule, name, input, Some(roots), intent) {
            return true;
        }
        if provenance.user() {
            let mut adjusted = roots.clone();
            adjusted.settings_root = roots.user_settings_root();
            if matches_rule(rule, name, input, Some(&adjusted), intent) {
                return true;
            }
        }
        // `merge` always sets one bit and a missing entry defaults to
        // `RuleRoots::project()`, so both-false is unreachable; returning false
        // here cannot silently drop a rule that reached the two checks above.
        false
    }

    pub fn decide(&self, name: &str, context: &PermissionContext) -> PermissionDecision {
        let mut details = None;
        self.decide_rule(name, None, context, &mut details)
    }

    /// Policy entry point for model-supplied arguments. A rule `Bash(git status)`
    /// matches only that command; `Bash(git:*)` matches `git` and its subcommands.
    /// `mcp__server` and `mcp__server__*` cover that registered server's tools.
    /// `Read(secrets/**)` covers any path the gitignore pattern reaches, once
    /// [`Permissions::with_file_roots`] has supplied cwd and home.
    /// Neither an allow rule nor a CLI override may override a matching deny.
    pub fn decide_call(&self, call: &ToolCall, context: &PermissionContext) -> PermissionDecision {
        let mut details = None;
        self.decide_rule(&call.name, Some(&call.input), context, &mut details)
    }

    /// [`Permissions::decide_call`] plus the optional `can_use_tool` payload
    /// fields the decision knows (`structuredIO.ts:595-599`).
    ///
    /// The details are returned only for a [`PermissionOutcome::NeedsApproval`]
    /// that came from a tool-level ask carrying them — the Bash and PowerShell
    /// step-1c results (`permissions.ts:1208-1236`) and the ask a passthrough
    /// becomes at step 3 (`:1300-1318`). A decision with no such data returns
    /// `None` rather than an empty carrier, so the wire payload omits the keys
    /// instead of sending `null`; a would-ask that don't-ask mode folds into a
    /// denial returns `None` for the same reason.
    pub fn decide_call_detailed(
        &self,
        call: &ToolCall,
        context: &PermissionContext,
    ) -> (PermissionDecision, Option<PermissionAskDetails>) {
        let mut details = None;
        let decision = self.decide_rule(&call.name, Some(&call.input), context, &mut details);
        if decision.outcome() == PermissionOutcome::NeedsApproval {
            (decision, details)
        } else {
            (decision, None)
        }
    }

    /// Decide a call and immediately fold in an interactive approval answer.
    ///
    /// This is the allow/deny/ask boundary for the tool loop: the approver is
    /// only consulted when the policy outcome is `Ask`.
    pub fn decide_with_approval(
        &self,
        call: &ToolCall,
        context: &PermissionContext,
        approve: impl FnOnce(&ToolCall) -> ApprovalOutcome,
    ) -> PermissionDecision {
        let decision = self.decide_call(call, context);
        if decision == PermissionDecision::NeedsApproval {
            decision.resolve(approve(call))
        } else {
            decision
        }
    }

    /// Outcome for a call that would prompt, honouring don't-ask mode.
    ///
    /// `reason` is the carrier the prompt-free answer would show; in don't-ask
    /// mode the mode substitution wins and replaces it, exactly as legacy
    /// swaps the message at the end of `hasPermissionsToUseTool`
    /// (`permissions.ts:503-517`).
    fn ask(&self, reason: DecisionReason) -> PermissionDecision {
        if self.dont_ask {
            PermissionDecision::Deny.with_reason(DecisionReason::DontAsk)
        } else {
            PermissionDecision::NeedsApproval.with_reason(reason)
        }
    }

    /// The reason a base deny carries: a policy that denies because of
    /// don't-ask mode renders the mode text; any other baseline deny has no
    /// legacy counterpart beyond the deny-rule text.
    fn base_deny_reason(&self) -> DecisionReason {
        if self.dont_ask {
            DecisionReason::DontAsk
        } else {
            DecisionReason::DenyRule
        }
    }

    /// Legacy splits each rule bucket by whether the rule carries CONTENT, and
    /// the split is load-bearing for where the file path-safety blocks land:
    /// `toolMatchesRule` (`permissions.ts:238-245`) refuses any rule with
    /// content, so the whole-tool steps 1a (`:1078-1089`) and 1b
    /// (`:1091-1111`) only ever see `Read`, while `Read(secrets/**)` is not
    /// consulted until the tool's own `checkPermissions` (step 1c,
    /// `:1113-1126`). Inside that step, the READ path puts its UNC and
    /// suspicious-pattern pre-blocks (`filesystem.ts:1050-1079`) in front of the
    /// content deny (`:1081-1101`), and the WRITE path puts its safety block
    /// (`:1302-1338`) behind it. One fused loop cannot express both orders, so
    /// the buckets are partitioned here and each half is tested at its own
    /// legacy position. The partition is a boolean OR over the same set, so no
    /// outcome changes for a tool the gate does not apply to.
    fn any_rule_matches<'i, I>(
        &self,
        rules: I,
        roots_by_rule: &HashMap<String, RuleRoots>,
        name: &str,
        input: Option<&serde_json::Value>,
        roots: Option<&FilePathRoots>,
        wants_content: bool,
        intent: RuleMatchIntent,
    ) -> bool
    where
        I: IntoIterator<Item = &'i str>,
    {
        rules.into_iter().any(|rule| {
            crate::config::split_permission_rule(rule).1.is_some() == wants_content
                && self.rule_matches_in(roots_by_rule, rule, name, input, roots, intent)
        })
    }

    /// The single decision funnel. `details` is an out-parameter rather than a
    /// second return value so every early return keeps its shape; only the
    /// branches that hand back a tool-level ask fill it.
    fn decide_rule(
        &self,
        name: &str,
        input: Option<&serde_json::Value>,
        context: &PermissionContext,
        details: &mut Option<PermissionAskDetails>,
    ) -> PermissionDecision {
        // One decision tests one subject against several rule buckets and the
        // safety block; share the symlink/canonicalize walk between them.
        let _paths = PathResolutionScope::enter();
        if !self.known_tools.contains(name) && builtin_kind(name).is_none() {
            return PermissionDecision::Unknown;
        }
        if self.plan_denials.contains(name) {
            return PermissionDecision::Deny.with_reason(DecisionReason::PlanMode);
        }
        // Legacy step 1a: a WHOLE-TOOL deny rule, before any per-tool check.
        if self.any_rule_matches(
            self.denied_tools.iter().map(String::as_str),
            &self.denied_rule_roots,
            name,
            input,
            self.file_roots.as_ref(),
            false,
            RuleMatchIntent::Restrict,
        ) {
            return PermissionDecision::Deny.with_reason(DecisionReason::DenyRule);
        }
        // Legacy `--tools` is deny-expanded into `alwaysDenyRules`
        // (`permissionSetup.ts:900-909`), so the restrict-list denial belongs to
        // the same step 1a as a deny rule and therefore also precedes the ask
        // rules of step 1b below. Its *allow* half keeps the grant guard: it is
        // an allow, so it may only ever narrow what it pre-approves.
        let explicitly_allowed = self.allowed_tools.as_ref().is_some_and(|allowed| {
            allowed.iter().any(|rule| {
                matches_rule(
                    rule,
                    name,
                    input,
                    self.file_roots.as_ref(),
                    RuleMatchIntent::Grant,
                )
            })
        });
        if self.allowed_tools.is_some() && !explicitly_allowed {
            return PermissionDecision::Deny.with_reason(DecisionReason::Restricted);
        }
        // Legacy step 1b: a whole-tool ask rule is evaluated before the allow
        // rules (step 2b), before the per-tool override and before the mode
        // baseline, so an advertised "always prompt" cannot be pre-approved by a
        // grant. settings.json `permissions.ask` is the only producer today.
        if self.any_rule_matches(
            self.ask_rules.iter().map(String::as_str),
            &self.ask_rule_roots,
            name,
            input,
            self.file_roots.as_ref(),
            false,
            RuleMatchIntent::Restrict,
        ) {
            return self.ask(DecisionReason::AskRule);
        }
        // Legacy's READ pre-blocks (`checkReadPermissionForTool` steps 1-2,
        // `filesystem.ts:1050-1079`) run INSIDE step 1c, so a hit short-circuits
        // the content deny (`:1081`) and content ask (`:1103`) below it — a UNC
        // or non-canonical read asks even when a `Read(...)` deny would have
        // matched. But that ask carries `decisionReason.type: 'other'`, which
        // the outer pipeline's 1f/1g gates do NOT return early on
        // (`permissions.ts:1244-1259`); it falls through to step 2b
        // `toolAlwaysAllowedRule` (`:1284-1297`), so a CONTENT-FREE whole-tool
        // allow — `--allowed-tools Read`, `alwaysAllowRules` — RESCUES it. That
        // is why the read block is evaluated into a variable surfaced AFTER the
        // grant checks below, not returned here. The WRITE block is the
        // opposite: `checkPathSafetyForAutoEdit` sets `type: 'safetyCheck'`
        // (`filesystem.ts:1332-1336`), caught at 1g, so no grant rescues it and
        // it stays returned in place.
        let read_block = if name == "Read" {
            file_subject_path_safety_block(name, input, self.file_roots.as_ref())
        } else {
            None
        };
        // Legacy step 1c content-deny, skipped when the read block fired (its
        // pre-blocks precede the deny inside `checkReadPermissionForTool`).
        if read_block.is_none()
            && self.any_rule_matches(
                self.denied_tools.iter().map(String::as_str),
                &self.denied_rule_roots,
                name,
                input,
                self.file_roots.as_ref(),
                true,
                RuleMatchIntent::Restrict,
            )
        {
            return PermissionDecision::Deny.with_reason(DecisionReason::DenyRule);
        }
        // The WRITE path's block is step 1.7, behind its deny rules and ahead of
        // its ask rules, and is NOT rescuable by a grant (see above).
        if matches!(name, "Edit" | "Write" | "NotebookEdit") {
            if let Some(block) =
                file_subject_path_safety_block(name, input, self.file_roots.as_ref())
            {
                return self.ask(DecisionReason::PathSafety(block));
            }
        }
        // Content ask rules: legacy's read step 4 / write step 2, both behind the
        // corresponding deny step. The read step is skipped when the read block
        // fired (it precedes step 4 inside `checkReadPermissionForTool`).
        if read_block.is_none()
            && self.any_rule_matches(
                self.ask_rules.iter().map(String::as_str),
                &self.ask_rule_roots,
                name,
                input,
                self.file_roots.as_ref(),
                true,
                RuleMatchIntent::Restrict,
            )
        {
            // `WebFetch`'s content rule IS its tool-level check
            // (`WebFetchTool.ts:123-155`): the ask carries the domain rule as
            // its suggestion. The other tools' content-rule asks (Bash, Read,
            // Edit…) carry none (`bashPermissions.ts:1012-1020`).
            if name == "WebFetch" {
                *details = webfetch_ask_details(input);
            }
            return self.ask(DecisionReason::AskRule);
        }
        // Legacy step 1e: AskUserQuestion.requiresUserInteraction() is true, so
        // its unconditional tool-level ask returns before BOTH bypass mode (2a)
        // and whole-tool grants (2b). In a headless session the prompt is
        // unavailable and this becomes the observed `Answer questions?` denial.
        // Do not move ordinary tool overrides here: their asks remain
        // pre-emptible by grants and bypassPermissions.
        if name == "AskUserQuestion" {
            return self.ask(DecisionReason::AskRule);
        }

        // Shell grants must not skip the tool's path denies or mandatory safety
        // checks. Keep ordinary asks until after grants: an explicitly approved
        // command may still access an otherwise unapproved working directory.
        let shell_check = input
            .and_then(|value| value.get("command"))
            .and_then(serde_json::Value::as_str)
            .and_then(|command| match name {
                "Bash" => Some(self.bash_permission(command)),
                "PowerShell" => Some(self.powershell_permission(command)),
                _ => None,
            });
        if let Some(result) = shell_check.as_ref() {
            if result.behavior == crate::tools::PermissionBehavior::Deny {
                return self.bash_deny_decision(result);
            }
            if result.behavior == crate::tools::PermissionBehavior::Ask
                && matches!(
                    result.decision_reason,
                    Some(crate::tools::PermissionDecisionReason::SafetyCheck { .. })
                )
            {
                *details = PermissionAskDetails::from_tool_result(result);
                return self.ask(DecisionReason::ProcessCheck);
            }
        }

        // Legacy's allow rules come in TWO places with different precedence
        // against the read block, so they are split like the deny/ask buckets:
        //  * the CONTENT-FREE whole-tool allow is outer step 2b
        //    `toolAlwaysAllowedRule` (`permissions.ts:1284-1297`), which a
        //    `type: 'other'` read-block ask falls through to, so it RESCUES the
        //    block — this is the `--allowed-tools Read` case the integration
        //    harness exercises;
        //  * a CONTENT allow (`Read(secrets/**)`) is `matchingRuleForInput`
        //    step 8 INSIDE `checkReadPermissionForTool` (`filesystem.ts:1160`),
        //    which the block's early return at `:1055`/`:1069` skips, so it does
        //    NOT rescue and is evaluated only when the block is silent.
        // A grant only ever *allows*: a tool matching no grant rule falls
        // through, never denied for the absence of a grant.
        if read_block.is_none()
            && self.any_rule_matches(
                self.grant_rules.iter().map(String::as_str),
                &self.grant_rule_roots,
                name,
                input,
                self.file_roots.as_ref(),
                true,
                RuleMatchIntent::Grant,
            )
        {
            return PermissionDecision::Allow;
        }
        if self
            .grant_rules
            .iter()
            .filter(|rule| crate::config::split_permission_rule(rule).1.is_none())
            .any(|rule| {
                self.rule_matches_in(
                    &self.grant_rule_roots,
                    rule,
                    name,
                    input,
                    self.file_roots.as_ref(),
                    RuleMatchIntent::Grant,
                )
            })
            || explicitly_allowed
        {
            return PermissionDecision::Allow;
        }
        // Legacy step 3: the read block's `type: 'other'` ask surfaces here,
        // only if no content-free whole-tool grant rescued it above.
        if let Some(block) = read_block {
            return self.ask(DecisionReason::PathSafety(block));
        }

        if let Some(decision) = self.overrides.get(name) {
            return match decision {
                Decision::Allow => PermissionDecision::Allow,
                Decision::Deny => PermissionDecision::Deny.with_reason(DecisionReason::DenyRule),
                Decision::Ask => {
                    // The two web tools build their own suggestion in
                    // `checkPermissions` and step 3 keeps it on the ask
                    // (`WebFetchTool.ts:176-180`, `WebSearchTool.ts:99-112`);
                    // `AskUserQuestion`/`ExitPlanMode`/`Skill` carry none.
                    match name {
                        "WebFetch" => *details = webfetch_ask_details(input),
                        "WebSearch" => {
                            *details = Some(PermissionAskDetails {
                                suggestions: Some(websearch_suggestion()),
                                blocked_path: None,
                                decision_reason: None,
                            });
                        }
                        _ => {}
                    }
                    self.ask(DecisionReason::AskRule)
                }
            };
        }
        // PowerShell's tool-specific checkPermissions
        // (`powershellToolHasPermission`) — legacy step 1c. The composed
        // `decide_powershell` runs the same decisions in legacy's array order
        // (path constraints → read-only allow → file redirections → acceptEdits
        // mode) and the `deny > ask > allow` reduce. `None` means passthrough:
        // the call falls through to `builtin_kind` and the mode baseline exactly
        // as it did when this branch only knew the read-only predicate.
        if name == "PowerShell"
            && let Some(command) = input
                .and_then(|value| value.get("command"))
                .and_then(serde_json::Value::as_str)
            && let Some(result) = shell_check.as_ref()
            && let Some(decision) = self.decide_powershell(command, result, details)
        {
            return decision;
        }
        // Bash's tool-specific `checkPermissions` — legacy step 1c
        // (`permissions.ts:1208-1236` → `BashTool.tsx:538-540`
        // `bashToolHasPermission`). This is a SIBLING of the PowerShell branch
        // above, not a branch nested in it: the two tools have separate
        // predicates (`bashToolHasPermission` vs `powershellToolHasPermission`)
        // and a Bash command must never be run through the PowerShell read-only
        // logic.
        //
        // Until this branch existed, `check_bash_permission`
        // (`crate::tools::check_bash_permission`) had no production caller at
        // all, so every Bash call fell through to the mode baseline below and
        // FOUR ported behaviours were dead in the shipped binary:
        //
        //  * the read-only auto-allow (`check_read_only_constraints`), so `ls`,
        //    `cat` and `git status` prompted;
        //  * the `bashCommandIsSafe_DEPRECATED` battery;
        //  * the path constraints, including the output-redirection and
        //    process-substitution asks (`check_path_constraints`);
        //  * the dangerous-removal ask (`rm -rf /`).
        //
        // The branch sits BEFORE `builtin_kind(name)` and the mode baseline, so
        // a command the Bash check answers `Passthrough` on still falls through
        // to exactly the outcome it had before — the mode baseline ask. That
        // fall-through is the property that keeps this change from widening
        // permission, and it is asserted by
        // `bash_check_passthrough_still_falls_through_to_the_mode_baseline`.
        if name == "Bash"
            && let Some(command) = input
                .and_then(|value| value.get("command"))
                .and_then(serde_json::Value::as_str)
            && let Some(result) = shell_check.as_ref()
            && let Some(decision) = self.decide_bash(command, result, details)
        {
            return decision;
        }
        let kind = context.kind.or_else(|| builtin_kind(name));
        let Some(kind) = kind else {
            if !self.known_tools.contains(name) {
                return PermissionDecision::Unknown;
            }
            // Restored AgentTool checkPermissions auto-allows delegation in
            // external builds; child tools retain their own permission checks.
            // Explicit deny/ask rules have already been evaluated above.
            if name == "Agent" {
                return PermissionDecision::Allow;
            }
            // MCP family: one hook answers all four carrier shapes
            // (`crate::mcp::mcp_family_tool_permission`). Per-server tools
            // passthrough (`MCPTool.ts:56-61`) and their message becomes the
            // carrier; the `McpAuth` pseudo-tool (`McpAuthTool.ts:82-84`) and
            // the resource family tools, which declare no `checkPermissions`
            // and so take the `buildTool` allow default (`Tool.ts:757-769`),
            // allow outright. A deny or ask rule has already won earlier.
            if let Some(permission) = crate::mcp::mcp_family_tool_permission(name) {
                return match permission {
                    crate::mcp::McpFamilyToolPermission::Allow => PermissionDecision::Allow,
                    crate::mcp::McpFamilyToolPermission::Passthrough(message) => {
                        self.ask(DecisionReason::McpPassthrough(message))
                    }
                };
            }
            return self.ask(DecisionReason::ModeBaseline);
        };
        let base = match kind {
            ToolKind::Read => self.read,
            ToolKind::Write => self.write,
            ToolKind::Process => self.process,
        };
        match base {
            Decision::Allow => PermissionDecision::Allow,
            Decision::Deny => PermissionDecision::Deny.with_reason(self.base_deny_reason()),
            Decision::Ask => self.ask(DecisionReason::ModeBaseline),
        }
    }

    /// Compatibility helper for the original internal API.
    pub fn check(&self, name: &str) -> anyhow::Result<()> {
        match self.decide(name, &PermissionContext::default()).outcome() {
            PermissionOutcome::Allow => Ok(()),
            PermissionOutcome::Deny => anyhow::bail!("tool {name} denied by permission policy"),
            PermissionOutcome::NeedsApproval => {
                anyhow::bail!("tool {name} needs permission approval")
            }
            PermissionOutcome::Unknown => anyhow::bail!("tool {name} is unavailable"),
        }
    }

    /// The `Bash` half of legacy step 1c: run the tool's own
    /// `checkPermissions` (`BashTool.tsx:538-540` →
    /// `bashToolHasPermission`) and fold its answer into a decision.
    ///
    /// The mapping follows legacy's own pipeline, which is NOT "the tool's
    /// answer wins":
    ///
    /// * `Deny` stays a denial. Legacy returns it at 1d, ahead of every grant and
    ///   ahead of the bypass check (`permissions.ts:1227-1231`).
    /// * `Allow` becomes an allow, carrying no rule reason — the grant came from
    ///   the tool's own classification, not from a rule.
    /// * `Ask` is `None` (fall through) UNLESS the ask is bypass-immune. Legacy
    ///   only returns a tool ask early in two cases: a rule ask at 1f and a
    ///   `safetyCheck` at 1g (`permissions.ts:1244-1259`). Every other ask falls
    ///   through to **step 2a**, the bypass-mode check, which allows it in
    ///   `bypassPermissions`. Returning an ask unconditionally here would make
    ///   every Bash command prompt in bypass mode — a regression for the mode
    ///   whose entire contract is "never prompt".
    /// * `Passthrough` is also `None`, so the caller keeps falling through to
    ///   `builtin_kind` and the mode baseline: a command Bash knows nothing
    ///   about still asks. That is the property keeping this change from
    ///   widening permission. The passthrough's own suggestion is handed back
    ///   in `details` so the baseline ask it becomes still carries it.
    fn decide_bash(
        &self,
        command: &str,
        result: &crate::tools::PermissionResult,
        details: &mut Option<PermissionAskDetails>,
    ) -> Option<PermissionDecision> {
        use crate::tools::PermissionBehavior;

        match result.behavior {
            PermissionBehavior::Allow => Some(PermissionDecision::Allow),
            PermissionBehavior::Deny => Some(self.bash_deny_decision(&result)),
            PermissionBehavior::Ask => {
                // Step 1g: a `safetyCheck` ask is bypass-immune — it must prompt
                // even in bypass mode (`permissions.ts:1250-1259`).
                let bypass_immune = matches!(
                    result.decision_reason,
                    Some(crate::tools::PermissionDecisionReason::SafetyCheck { .. })
                );
                if bypass_immune {
                    *details = PermissionAskDetails::from_tool_result(&result);
                    return Some(self.ask(DecisionReason::ProcessCheck));
                }
                // Step 2a: a mode that allows the tool outright overrides the
                // tool's own ask. Returning `None` lets `decide_rule` reach the
                // baseline, which is `Allow` for bypassPermissions.
                if self.base_decision(ToolKind::Process) == Decision::Allow {
                    return None;
                }
                // Step 3 returns the tool's own ask, `suggestions` included:
                // the path validators build `addRules`/`addDirectories`/
                // `setMode` updates for a blocked path (`pathValidation.ts:
                // 748-774`), and the payload carries them to the host
                // (`structuredIO.ts:595-599`).
                *details = PermissionAskDetails::from_tool_result(&result);
                Some(self.ask(DecisionReason::ProcessCheck))
            }
            PermissionBehavior::Passthrough => {
                // Legacy's tool level returns a passthrough that already
                // carries `suggestionForExactCommand(command)`
                // (`bashPermissions.ts:1176`) and step 3 turns it into the ask
                // without dropping the field (`permissions.ts:1300-1318`). The
                // result is only carried when the fall-through actually asks:
                // a mode that allows processes outright never sends a prompt.
                // Bash is a Process tool (`builtin_kind`), so its baseline is
                // the one the fall-through reaches.
                if self.base_decision(ToolKind::Process) == Decision::Ask {
                    *details = Some(PermissionAskDetails {
                        suggestions: Some(bash_suggestion_for_exact_command(
                            command,
                            crate::tools::BashRuntime::from_process().user_type_is_ant,
                        )),
                        blocked_path: None,
                        decision_reason: None,
                    });
                }
                None
            }
        }
    }

    /// The configured baseline for a tool kind, used to model legacy's step 2a
    /// (`permissions.ts:1262-1281`), where a mode that allows a tool outright
    /// pre-empts the tool's own ask.
    fn base_decision(&self, kind: ToolKind) -> Decision {
        match kind {
            ToolKind::Read => self.read,
            ToolKind::Write => self.write,
            ToolKind::Process => self.process,
        }
    }

    /// The `PowerShell` half of legacy step 1c: `powershellToolHasPermission`
    /// (`powershellPermissions.ts:639+`).
    ///
    /// Legacy builds a `decisions[]` array and reduces
    /// `deny > ask > allow > passthrough`, first of each. This entry reproduces
    /// the ordering:
    ///
    /// 1. path constraints — deny or ask (`:1271`);
    /// 2. read-only allow (`:1322`);
    /// 3. file-redirection ask (`:1332`);
    /// 4. acceptEdits mode allow (`:1349`).
    ///
    /// `None` is the `Passthrough` arm: the caller keeps falling through to
    /// `builtin_kind` and the mode baseline, exactly as the read-only-only
    /// branch did before this change. Its exact-command suggestion is handed
    /// back in `details`, so the ask it becomes still carries it.
    fn decide_powershell(
        &self,
        command: &str,
        result: &crate::tools::PermissionResult,
        details: &mut Option<PermissionAskDetails>,
    ) -> Option<PermissionDecision> {
        use crate::tools::PermissionBehavior;

        match result.behavior {
            PermissionBehavior::Allow => Some(PermissionDecision::Allow),
            PermissionBehavior::Deny => {
                Some(PermissionDecision::Deny.with_reason(DecisionReason::ProcessCheck))
            }
            PermissionBehavior::Ask => {
                // The tool-level ask carries the optional payload fields the
                // SDK host receives (`structuredIO.ts:595-599`).
                *details = PermissionAskDetails::from_tool_result(&result);
                // Step 1g: a `safetyCheck` ask is bypass-immune
                // (`permissions.ts:1250-1259`). The path validators produce one
                // for a suspicious/Claude-config/sensitive write target.
                let bypass_immune = matches!(
                    result.decision_reason,
                    Some(crate::tools::PermissionDecisionReason::SafetyCheck { .. })
                );
                if bypass_immune {
                    return Some(self.ask(DecisionReason::ProcessCheck));
                }
                // Step 2a: bypass/auto allow the tool outright, so the tool's
                // own ask does not survive there.
                if self.base_decision(ToolKind::Process) == Decision::Allow {
                    return None;
                }
                Some(self.ask(DecisionReason::ProcessCheck))
            }
            PermissionBehavior::Passthrough => {
                // `powershellToolCheckPermission` returns a passthrough that
                // already carries `suggestionForExactCommand(command)`
                // (`powershellPermissions.ts:512`), and step 3 of
                // `hasPermissionsToUseTool` keeps it on the ask it derives
                // (`permissions.ts:1300-1318`). `suggestionForExactCommand`
                // refuses a newline or `*` (`powershellPermissions.ts:150-155`)
                // but still returns a present-but-empty array there, which the
                // payload sends as `[]` exactly as `JSON.stringify` does.
                if self.base_decision(ToolKind::Process) == Decision::Ask {
                    *details = Some(PermissionAskDetails {
                        suggestions: Some(powershell_suggestion_for_exact_command(command)),
                        blocked_path: None,
                        decision_reason: None,
                    });
                }
                None
            }
        }
    }

    /// The composed PowerShell decision described on [`Permissions::decide_powershell`].
    fn powershell_permission(&self, command: &str) -> crate::tools::PermissionResult {
        use crate::tools::{
            BashInput, FileOperationType, PermissionBehavior, PermissionDecisionReason,
            PermissionResult, ToolPermissionContext,
        };

        let cwd = self.bash_cwd();
        let context = ToolPermissionContext {
            mode: self.mode.as_str().to_owned(),
            additional_working_directories: self.additional_working_directories.clone(),
            original_cwd: cwd.clone(),
        };
        let mut working_directories = vec![context.original_cwd.clone()];
        working_directories.extend(context.additional_working_directories.iter().cloned());
        let (platform_windows, _) = file_subject_platform();
        let parsed = crate::tools::parse_power_shell_command(command);
        let parsed_json = parsed
            .as_ref()
            .and_then(|parsed| serde_json::to_value(parsed).ok());

        if let Some(json) = parsed_json.as_ref() {
            let home = crate::config::home_dir()
                .map(|home| home.to_string_lossy().into_owned())
                .unwrap_or_default();
            let homedir = move || home.clone();
            let resolve = |path: &str| safe_resolve_path_with_canonical(path, platform_windows);
            let allowed = |path: &str, operation: FileOperationType| {
                self.powershell_path_allowed(&context, path, operation)
            };
            let deny = |path: &str, operation: FileOperationType| {
                self.powershell_deny_rule(path, operation)
            };
            let get_directory =
                |path: &str| get_directory_for_path_for_bash(path, platform_windows);
            let read_suggestion =
                |dir: &str| create_read_rule_suggestion_for_bash(dir, platform_windows);
            let deps = powershell_path_validation::PowerShellPathValidationDeps {
                platform_windows,
                homedir: &homedir,
                resolve_path: &resolve,
                path_allowed: &allowed,
                deny_rule_for_path: &deny,
                get_directory_for_path: &get_directory,
                create_read_rule_suggestion: &read_suggestion,
            };

            // 1. Path constraints. Deny and ask both outrank every allow below.
            let compound_command_has_cd =
                powershell_path_validation::has_cd_sub_command(json, platform_windows);
            let path_result = powershell_path_validation::check_path_constraints(
                json,
                &cwd,
                &working_directories,
                compound_command_has_cd,
                &deps,
            );
            if matches!(
                path_result.behavior,
                PermissionBehavior::Deny | PermissionBehavior::Ask
            ) {
                return path_result;
            }

            // 3 (in reduce order): any file redirection could write anywhere.
            // `isReadOnlyCommand` already rejects these, so this only matters
            // for the acceptEdits allow below — legacy pushes it separately.
            if powershell_path_validation::has_file_redirections(json) {
                return PermissionResult {
                    behavior: PermissionBehavior::Ask,
                    message: Some(
                        "Command contains file redirections that could write to arbitrary paths"
                            .to_owned(),
                    ),
                    decision_reason: None,
                    suggestions: Some(powershell_suggestion_for_exact_command(command)),
                    updated_input: None,
                    blocked_path: None,
                };
            }
        }

        // 2. Read-only allow. The predicate lives in ONE place
        // (`crate::tools::powershell_read_only_auto_allow`); it was inlined here
        // while two other copies sat dead and disagreed. See
        // `docs/rust-rewrite/DEFECT-powershell-readonly-divergence.md`.
        if crate::tools::powershell_read_only_auto_allow(command, platform_windows, false) {
            return PermissionResult {
                behavior: PermissionBehavior::Allow,
                message: None,
                decision_reason: Some(PermissionDecisionReason::Other {
                    reason: "Command is read-only and safe to execute".to_owned(),
                }),
                suggestions: None,
                updated_input: Some(BashInput::from_command(command)),
                blocked_path: None,
            };
        }

        // 4. Mode-specific allow (acceptEdits). Only `allow` or `passthrough`
        // can come back; the path checks above already outrank it.
        if let Some(json) = parsed_json.as_ref() {
            let mode_result = powershell_mode_validation::check_permission_mode(
                command,
                json,
                self.mode.as_str(),
                platform_windows,
            );
            if mode_result.behavior != PermissionBehavior::Passthrough {
                return mode_result;
            }
        }

        PermissionResult::passthrough("PowerShell permission checks passed through")
    }

    /// `isPathAllowed` (`pathValidation.ts:863`) for the PowerShell path
    /// validator.
    ///
    /// Mirrors the Bash validator's subset: deny rules, the write safety
    /// checks, the working-directory arm and allow rules. The three
    /// allow-only internal arms (`checkEditableInternalPath`,
    /// `checkReadableInternalPath`, `isPathInSandboxWriteAllowlist`) are
    /// absent, which can only turn an allow into an ask.
    fn powershell_path_allowed(
        &self,
        context: &crate::tools::ToolPermissionContext,
        resolved: &str,
        operation: crate::tools::FileOperationType,
    ) -> powershell_path_validation::PathCheckResult {
        use crate::tools::{FileOperationType, PermissionDecisionReason};

        let permission_type = match operation {
            FileOperationType::Read => "Read",
            _ => "Edit",
        };

        // 1. Deny rules take precedence.
        if let Some(rule) = self.powershell_deny_rule(resolved, operation) {
            return powershell_path_validation::PathCheckResult {
                allowed: false,
                decision_reason: Some(PermissionDecisionReason::Rule { rule }),
            };
        }

        // 2.5. Write/create safety checks (`checkPathSafetyForAutoEdit`).
        if operation != FileOperationType::Read
            && let Some(refusal) = self.auto_edit_safety_refusal(resolved, resolved)
        {
            return powershell_path_validation::PathCheckResult {
                allowed: false,
                decision_reason: refusal.decision_reason,
            };
        }

        // 3. Inside an allowed working directory: reads always, writes only in
        // `acceptEdits` (`pathValidation.ts:917-927`).
        if self.path_in_allowed_working_directory(resolved, context)
            && (operation == FileOperationType::Read || context.mode == "acceptEdits")
        {
            return powershell_path_validation::PathCheckResult {
                allowed: true,
                decision_reason: None,
            };
        }

        // 4. Allow rules.
        if self.rule_matches_path("allow", permission_type, resolved) {
            return powershell_path_validation::PathCheckResult {
                allowed: true,
                decision_reason: None,
            };
        }

        // 5. Not allowed.
        powershell_path_validation::PathCheckResult {
            allowed: false,
            decision_reason: None,
        }
    }

    /// The deny half of `matchingRuleForInput`, with the matched content so the
    /// validator's `decisionReason.rule` is the rule that actually fired.
    fn powershell_deny_rule(
        &self,
        resolved: &str,
        operation: crate::tools::FileOperationType,
    ) -> Option<crate::tools::PermissionRule> {
        use crate::tools::{FileOperationType, PermissionRule, PermissionRuleValue};

        let permission_type = match operation {
            FileOperationType::Read => "Read",
            _ => "Edit",
        };
        let content = self.matching_path_rule_content("deny", permission_type, resolved)?;
        Some(PermissionRule {
            source: "session".to_owned(),
            rule_behavior: "deny".to_owned(),
            rule_value: PermissionRuleValue {
                tool_name: permission_type.to_owned(),
                rule_content: Some(content),
            },
        })
    }

    /// Fold the tool's `Deny` result into the policy's carrier.
    ///
    /// The classifier arms are the reason this exists: legacy's auto-mode deny
    /// carries its own message (`permissions.ts:903-911`, `:845-868`) and that
    /// message is what the model sees (`toolExecution.ts:1023-1036`). A
    /// classifier-produced `decisionReason` is recognised by its own type,
    /// exactly as legacy distinguishes it, and the verdict the caller injected
    /// into [`Permissions::bash_permission`] supplies the interpolated text.
    /// Every other denial keeps [`DecisionReason::ProcessCheck`].
    fn bash_deny_decision(&self, result: &crate::tools::PermissionResult) -> PermissionDecision {
        use crate::tools::{AutoModeVerdict, PermissionDecisionReason};
        if matches!(
            result.decision_reason,
            Some(PermissionDecisionReason::Classifier { .. })
        ) {
            match self.auto_mode_verdict {
                Some(AutoModeVerdict::Blocked { reason }) => {
                    return PermissionDecision::Deny
                        .with_reason(DecisionReason::ClassifierDenial(reason));
                }
                Some(AutoModeVerdict::Unavailable { model }) => {
                    return PermissionDecision::Deny
                        .with_reason(DecisionReason::ClassifierUnavailable(model));
                }
                // `Allow`/`TranscriptTooLong` never produce a classifier deny;
                // treat an unexpected pairing as the ordinary process denial
                // rather than inventing a message for it.
                _ => {}
            }
        }
        PermissionDecision::Deny.with_reason(DecisionReason::ProcessCheck)
    }

    /// [`Permissions::decide_bash`]'s predicate half, split out so the caller can
    /// fall through on `Passthrough` without re-deciding.
    ///
    /// Everything the validators need is derived here: the cwd from the wired
    /// `file_roots` (falling back to the process cwd), the runtime from the
    /// process, and the three seams from this module's own path machinery.
    fn bash_permission(&self, command: &str) -> crate::tools::PermissionResult {
        let cwd = self.bash_cwd();
        let runtime = crate::tools::BashRuntime::from_process();
        let context = crate::tools::ToolPermissionContext {
            mode: self.mode.as_str().to_owned(),
            additional_working_directories: self.additional_working_directories.clone(),
            original_cwd: cwd.clone(),
        };
        // The three seams legacy fills with `validatePath`, `getDirectoryForPath`
        // and `createReadRuleSuggestion`. `validate_path` MUST be real: a
        // permissive stub would let `check_path_constraints` pass everything, and
        // since `cat /etc/passwd` is classified read-only the composed entry would
        // then AUTO-ALLOW it. See [`Permissions::validate_path_for_bash`].
        let validate_path =
            |path: &str,
             cwd: &str,
             context: &crate::tools::ToolPermissionContext,
             operation: crate::tools::FileOperationType| {
                self.validate_path_for_bash(path, cwd, context, operation)
            };
        let get_directory_for_path =
            |path: &str| get_directory_for_path_for_bash(path, runtime.platform_windows);
        let create_read_rule_suggestion =
            |dir: &str| create_read_rule_suggestion_for_bash(dir, runtime.platform_windows);
        let mut seams = crate::tools::BashPermissionSeams::with_bash_security(
            &validate_path,
            &get_directory_for_path,
            &create_read_rule_suggestion,
        );
        // The caller-owned classifier seam (see
        // [`Permissions::with_auto_mode_verdict`]). With no verdict this leaves
        // the production wiring untouched: `None` and the bundle flag, exactly
        // what `with_bash_security` set.
        if let Some(verdict) = self.auto_mode_verdict {
            seams.auto_mode_verdict = Some(verdict);
            seams.transcript_classifier = true;
        }
        crate::tools::check_bash_permission(command, &cwd, &context, &runtime, &seams)
    }

    /// The working directory the Bash validators resolve relative paths against.
    fn bash_cwd(&self) -> String {
        self.file_roots
            .as_ref()
            .map(|roots| roots.cwd.clone())
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|cwd| cwd.to_string_lossy().into_owned())
            })
            .unwrap_or_default()
    }

    /// `validatePath` (`src/utils/permissions/pathValidation.ts:373`) for the
    /// Bash path validator.
    ///
    /// A faithful port EXCEPT for three legacy helpers that exist only to
    /// *allow*, each of which is absent here:
    ///
    /// * `checkEditableInternalPath` (`filesystem.ts:1479`) — plan files,
    ///   scratchpad, job dirs;
    /// * `checkReadableInternalPath` (`filesystem.ts:1611`) — session memory and
    ///   the project dir;
    /// * `isPathInSandboxWriteAllowlist` (`pathValidation.ts:101`).
    ///
    /// Omitting them can only make this check MORE conservative: each is an
    /// `allow` arm reached only after the deny and safety steps, so a path legacy
    /// would have auto-allowed becomes an ask here. No path legacy refuses is
    /// allowed by their absence, and the sandbox seam is already hard-coded off
    /// in [`crate::tools::BashRuntime::from_process`].
    fn validate_path_for_bash(
        &self,
        path: &str,
        cwd: &str,
        context: &crate::tools::ToolPermissionContext,
        operation: crate::tools::FileOperationType,
    ) -> crate::tools::ResolvedPathCheckResult {
        use crate::tools::{FileOperationType, ResolvedPathCheckResult};

        let refused = |resolved: String, reason: &str| ResolvedPathCheckResult {
            allowed: false,
            resolved_path: resolved,
            decision_reason: Some(crate::tools::PermissionDecisionReason::Other {
                reason: reason.to_owned(),
            }),
        };
        let roots = self.file_roots.as_ref().cloned();
        let (platform_windows, _) = file_subject_platform();

        // `path.replace(/^['"]|['"]$/g, '')` then `expandTilde`.
        let unquoted = strip_one_leading_and_trailing_quote(path);
        let clean_path = match &roots {
            Some(roots) => expand_tilde_with_home(&unquoted, &roots.home),
            None => unquoted.clone(),
        };

        // SECURITY: Block UNC paths that could leak credentials.
        if contains_vulnerable_unc_path(&clean_path) {
            return refused(clean_path, "UNC network paths require manual approval");
        }
        // SECURITY: `~user`, `~+`, `~-`, `~N` are not expanded by `expandTilde`
        // and would be resolved as relative paths, a TOCTOU gap.
        if clean_path.starts_with('~') {
            return refused(
                clean_path,
                "Tilde expansion variants (~user, ~+, ~-) in paths require manual approval",
            );
        }
        // SECURITY: `$VAR`, `%VAR%`, `=cmd` are preserved literally during
        // validation but expanded by the shell during execution.
        if clean_path.contains('$') || clean_path.contains('%') || clean_path.starts_with('=') {
            return refused(
                clean_path,
                "Shell expansion syntax in paths requires manual approval",
            );
        }

        let has_glob = clean_path.contains('*')
            || clean_path.contains('?')
            || clean_path.contains('[')
            || clean_path.contains(']')
            || clean_path.contains('{')
            || clean_path.contains('}');

        // `validateGlobPattern`: traversal globs resolve in full, plain globs
        // validate the base directory they would expand inside.
        let subject = if has_glob {
            if matches!(
                operation,
                FileOperationType::Write | FileOperationType::Create
            ) {
                return refused(
                    clean_path,
                    "Glob patterns are not allowed in write operations. Please specify an exact file path.",
                );
            }
            glob_base_directory(&clean_path, platform_windows)
        } else {
            clean_path.clone()
        };

        let absolute = if is_absolute_path(&subject, platform_windows) {
            subject
        } else {
            crate::tools::js_resolve(cwd, &subject, platform_windows)
        };
        let resolved = safe_resolve_path(&absolute, platform_windows);

        // --- `isPathAllowed` (`pathValidation.ts:141`) ---
        let permission_type = match operation {
            FileOperationType::Read => "Read",
            _ => "Edit",
        };

        // 1. Deny rules take precedence.
        if self.rule_matches_path("deny", permission_type, &resolved) {
            return ResolvedPathCheckResult {
                allowed: false,
                resolved_path: resolved,
                decision_reason: Some(crate::tools::PermissionDecisionReason::Rule {
                    // The rule text is not carried: `PermissionDecisionReason`
                    // needs a structured `PermissionRule` whose source this
                    // module does not track per rule. The outcome (a deny) is
                    // what the caller acts on.
                    rule: crate::tools::PermissionRule {
                        source: "session".to_owned(),
                        rule_behavior: "deny".to_owned(),
                        rule_value: crate::tools::PermissionRuleValue {
                            tool_name: permission_type.to_owned(),
                            rule_content: None,
                        },
                    },
                }),
            };
        }

        // 2.5. Write/create safety checks (`checkPathSafetyForAutoEdit`).
        if operation != FileOperationType::Read
            && let Some(refusal) = self.auto_edit_safety_refusal(path, &resolved)
        {
            return refusal;
        }

        // 3. Inside an allowed working directory: reads always, writes only in
        // `acceptEdits` (`pathValidation.ts:198-210`).
        if self.path_in_allowed_working_directory(&resolved, context) {
            if operation == FileOperationType::Read || context.mode == "acceptEdits" {
                return ResolvedPathCheckResult {
                    allowed: true,
                    resolved_path: resolved,
                    decision_reason: None,
                };
            }
        }

        // 4. Allow rules.
        if self.rule_matches_path("allow", permission_type, &resolved) {
            return ResolvedPathCheckResult {
                allowed: true,
                resolved_path: resolved,
                decision_reason: None,
            };
        }

        // 5. Not allowed.
        ResolvedPathCheckResult {
            allowed: false,
            resolved_path: resolved,
            decision_reason: None,
        }
    }

    /// `checkPathSafetyForAutoEdit` (`filesystem.ts:620`) — the three write
    /// refusals both path validators consult: suspicious Windows patterns, a
    /// Claude config file, and a sensitive/dangerous file. Extracted verbatim
    /// from [`Permissions::validate_path_for_bash`] so the PowerShell
    /// `isPathAllowed` port runs the same code, not a copy.
    ///
    /// `subject` is what legacy interpolates into the message: the raw input in
    /// `validatePath` (`pathValidation.ts:373`), the resolved path in the
    /// PowerShell `isPathAllowed` (`:901`).
    fn auto_edit_safety_refusal(
        &self,
        subject: &str,
        resolved: &str,
    ) -> Option<ResolvedPathCheckResult> {
        let (platform_windows, platform_wsl) = file_subject_platform();
        let roots = self.file_roots.as_ref();
        let paths = match roots {
            Some(roots) => permission_check_paths(resolved, roots),
            None => vec![resolved.to_owned()],
        };
        for candidate in &paths {
            if has_suspicious_windows_path_pattern(candidate, platform_windows, platform_wsl) {
                return Some(ResolvedPathCheckResult {
                    allowed: false,
                    resolved_path: resolved.to_owned(),
                    decision_reason: Some(crate::tools::PermissionDecisionReason::SafetyCheck {
                        reason: format!(
                            "Claude requested permissions to write to {subject}, which contains a suspicious Windows path pattern that requires manual approval."
                        ),
                        classifier_approvable: false,
                    }),
                });
            }
        }
        let settings_files = claude_config_settings_files(roots);
        let project_dirs = claude_config_project_dirs(roots);
        for candidate in &paths {
            if is_claude_config_path(candidate, &settings_files, &project_dirs) {
                return Some(ResolvedPathCheckResult {
                    allowed: false,
                    resolved_path: resolved.to_owned(),
                    decision_reason: Some(crate::tools::PermissionDecisionReason::SafetyCheck {
                        reason: format!(
                            "Claude requested permissions to write to {subject}, but you haven't granted it yet."
                        ),
                        classifier_approvable: true,
                    }),
                });
            }
        }
        for candidate in &paths {
            if is_dangerous_file_path_to_auto_edit(candidate, roots, platform_windows) {
                return Some(ResolvedPathCheckResult {
                    allowed: false,
                    resolved_path: resolved.to_owned(),
                    decision_reason: Some(crate::tools::PermissionDecisionReason::SafetyCheck {
                        reason: format!(
                            "Claude requested permissions to edit {subject} which is a sensitive file."
                        ),
                        classifier_approvable: true,
                    }),
                });
            }
        }
        None
    }

    /// `matchingRuleForInput(resolvedPath, …, toolType→tool, behavior) != null`
    /// (`filesystem.ts:955`): whether any rule of `behavior` for the path rule
    /// family (`Read(...)` or `Edit(...)`) matches `path`.
    ///
    /// Only CONTENT rules are considered: a bare `Read` in the same bucket is a
    /// whole-tool rule and says nothing about this path. Legacy splits the
    /// buckets the same way — `getRuleByContentsForToolName` reads only the
    /// content rules (`filesystem.ts:935`).
    fn rule_matches_path(&self, behavior: &str, tool_name: &str, path: &str) -> bool {
        self.matching_path_rule_content(behavior, tool_name, path)
            .is_some()
    }

    /// The rule *content* (`Read(secrets/**)` → `secrets/**`) of the first rule
    /// in `behavior` that matches `path`, if any.
    ///
    /// The PowerShell validator needs the content for `decisionReason.rule`;
    /// the boolean form above is the original caller.
    fn matching_path_rule_content(
        &self,
        behavior: &str,
        tool_name: &str,
        path: &str,
    ) -> Option<String> {
        let input = serde_json::json!({ "file_path": path });
        let (rules, roots_by_rule, intent): (
            Box<dyn Iterator<Item = &String> + '_>,
            &HashMap<String, RuleRoots>,
            RuleMatchIntent,
        ) = match behavior {
            "deny" => (
                Box::new(self.denied_tools.iter()),
                &self.denied_rule_roots,
                RuleMatchIntent::Restrict,
            ),
            "allow" => (
                Box::new(self.grant_rules.iter()),
                &self.grant_rule_roots,
                RuleMatchIntent::Grant,
            ),
            _ => (
                Box::new(self.ask_rules.iter()),
                &self.ask_rule_roots,
                RuleMatchIntent::Restrict,
            ),
        };
        rules
            .filter(|rule| crate::config::split_permission_rule(rule).1.is_some())
            .find(|rule| {
                self.rule_matches_in(
                    roots_by_rule,
                    rule,
                    tool_name,
                    Some(&input),
                    self.file_roots.as_ref(),
                    intent,
                )
            })
            .and_then(|rule| crate::config::split_permission_rule(rule).1)
    }

    /// `pathInAllowedWorkingPath` (`filesystem.ts:683`): the subject sits under
    /// the original cwd or one of the session's additional working directories.
    ///
    /// Both sides are RESOLVED before comparison, which is load-bearing rather
    /// than belt-and-braces. `validate_path_for_bash` hands this function a
    /// canonicalized subject (`safe_resolve_path`), while the working directory
    /// arrives in whatever spelling the session recorded. On Windows those two
    /// routinely differ: `current_dir()` inside a short-named tree reports
    /// `C:\Users\ADMINI~1\…` while `canonicalize()` returns
    /// `C:\Users\Administrator\…`. Comparing them raw makes every in-tree path
    /// look outside the working directory, so a read-only `ls` ASKS instead of
    /// allowing — measured on this host, not assumed. Legacy resolves the
    /// working paths for exactly this reason (`filesystem.ts:692-698`).
    fn path_in_allowed_working_directory(
        &self,
        path: &str,
        context: &crate::tools::ToolPermissionContext,
    ) -> bool {
        let mut dirs = vec![context.original_cwd.clone()];
        for dir in &context.additional_working_directories {
            if !dirs.contains(dir) {
                dirs.push(dir.clone());
            }
        }
        let comparison = |value: &str| resolve_for_comparison(value);
        let candidate = comparison(path);
        dirs.iter().any(|dir| {
            let dir = comparison(dir);
            let dir = dir.trim_end_matches('/');
            // Segment-aware: `/tmp-evil` is not inside `/tmp`.
            candidate == dir || candidate.starts_with(&format!("{dir}/"))
        })
    }
}

/// Resolve a path for the working-directory comparison: canonical where the
/// filesystem answers, forward-slashed and lowercased for a case-insensitive
/// host.
///
/// A path that cannot be canonicalized keeps a *resolved* spelling too, which
/// is load-bearing rather than cosmetic. `fs::canonicalize` fails for a path
/// that does not exist yet, and a raw comparison of such a path resolves the
/// `..` components **lexically** — so `E:\proj\sub\..\..\evil.txt` looks like it
/// is inside `E:\proj` (string prefix) while the filesystem resolves the very
/// same path to `E:\evil.txt`, outside the workspace. The same trick works in
/// the other direction for symlinked parents. Both arms below therefore agree
/// with what the OS will do:
///
/// 1. the deepest existing ancestor's realpath with the missing tail re-joined
///    (exactly what `permission_check_paths` feeds the rule matchers), and
/// 2. a lexical `.`/`..` collapse when even that answers nothing.
fn resolve_for_comparison(path: &str) -> String {
    let resolved = if path.starts_with(r"\\") || path.starts_with("//") {
        path.to_owned()
    } else if let Ok(canonical) = fs::canonicalize(path) {
        strip_verbatim_prefix(canonical, cfg!(windows))
            .to_string_lossy()
            .into_owned()
    } else if let Some(resolved) = resolve_deepest_existing_ancestor(Path::new(path)) {
        resolved
    } else {
        lexical_normalize(PathBuf::from(path))
            .to_string_lossy()
            .into_owned()
    };
    resolved.replace('\\', "/").to_lowercase()
}

/// Plan-mode state: the current mode, the mode to restore on exit, and the plan
/// file the model writes while planning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanModeState {
    mode: PermissionMode,
    pre_plan_mode: Option<PermissionMode>,
    has_exited_plan_mode: bool,
    in_agent_context: bool,
    plans_directory: PathBuf,
    plan_slug: Option<String>,
}

/// Outcome of entering plan mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanEntry {
    /// Plan mode was entered; the previous mode is remembered.
    Entered,
    /// Plan mode was already active, so nothing changed.
    AlreadyActive,
}

/// Outcome of leaving plan mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanExit {
    /// The mode restored after leaving plan mode.
    pub restored: PermissionMode,
    /// True the first time a session leaves plan mode.
    pub first_exit: bool,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl PlanModeState {
    pub fn new(plans_directory: PathBuf) -> Self {
        Self {
            mode: PermissionMode::Default,
            pre_plan_mode: None,
            has_exited_plan_mode: false,
            in_agent_context: false,
            plans_directory,
            plan_slug: None,
        }
    }

    pub fn mode(&self) -> PermissionMode {
        self.mode
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn pre_plan_mode(&self) -> Option<PermissionMode> {
        self.pre_plan_mode
    }

    pub fn has_exited_plan_mode(&self) -> bool {
        self.has_exited_plan_mode
    }

    pub fn set_mode(&mut self, mode: PermissionMode) {
        self.mode = mode;
        if mode != PermissionMode::Plan {
            self.pre_plan_mode = None;
        }
    }

    pub fn plans_directory(&self) -> &Path {
        &self.plans_directory
    }

    pub fn set_plans_directory(&mut self, directory: PathBuf) {
        self.plans_directory = directory;
    }

    pub fn plan_slug(&self) -> Option<&str> {
        self.plan_slug.as_deref()
    }

    pub fn set_plan_slug(&mut self, slug: Option<String>) {
        self.plan_slug = slug;
    }

    pub fn in_agent_context(&self) -> bool {
        self.in_agent_context
    }

    pub fn set_in_agent_context(&mut self, value: bool) {
        self.in_agent_context = value;
    }

    /// `getPlanFilePath`: `<plansDirectory>/<slug>.md`, or `None` when no slug
    /// has been assigned to this session yet.
    pub fn plan_file_path(&self) -> Option<PathBuf> {
        self.plan_slug
            .as_ref()
            .map(|slug| crate::plans::plan_file_path(&self.plans_directory, slug, None))
    }

    /// `getPlan`: the current plan file contents, if it exists.
    pub fn read_plan(&self) -> Option<String> {
        let path = self.plan_file_path()?;
        fs::read_to_string(path).ok()
    }

    /// Write the plan to the session's plan file, creating the directory.
    pub fn write_plan(&self, content: &str) -> anyhow::Result<PathBuf> {
        let path = self
            .plan_file_path()
            .ok_or_else(|| anyhow::anyhow!("no plan file is assigned to this session"))?;
        crate::plans::write_plan_file(&path, content)?;
        Ok(path)
    }

    /// `prepareContextForPlanMode` + `setMode('plan')`.
    pub fn enter(&mut self) -> anyhow::Result<PlanEntry> {
        if self.in_agent_context {
            anyhow::bail!("EnterPlanMode tool cannot be used in agent contexts");
        }
        if self.mode == PermissionMode::Plan {
            return Ok(PlanEntry::AlreadyActive);
        }
        self.pre_plan_mode = Some(self.mode);
        self.mode = PermissionMode::Plan;
        Ok(PlanEntry::Entered)
    }

    /// Leave plan mode, restoring the mode recorded on entry.
    pub fn exit(&mut self) -> PlanExit {
        let restored = self.pre_plan_mode.unwrap_or(PermissionMode::Default);
        let first_exit = !self.has_exited_plan_mode;
        self.has_exited_plan_mode = true;
        self.mode = restored;
        self.pre_plan_mode = None;
        PlanExit {
            restored,
            first_exit,
        }
    }
}

impl Default for PlanModeState {
    fn default() -> Self {
        Self::new(std::env::temp_dir().join("codeness-plans"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_delegation_auto_allows_but_explicit_deny_still_wins() {
        let mut policy = Permissions::default();
        policy.register_tools(["Agent".to_owned()]);
        let call = ToolCall {
            id: "a1".into(),
            name: "Agent".into(),
            input: serde_json::json!({"subagent_type":"general-purpose"}),
        };
        assert_eq!(
            policy.decide_call(&call, &PermissionContext::default()),
            PermissionDecision::Allow
        );
        let mut denied = Permissions::with_tool_filters(None::<[&str; 0]>, ["Agent"]);
        denied.register_tools(["Agent".to_owned()]);
        assert_ne!(
            denied.decide_call(&call, &PermissionContext::default()),
            PermissionDecision::Allow
        );
        // The agent itself is permitted, not all of its filesystem/process work.
        assert_ne!(
            policy.decide("Bash", &PermissionContext::default()),
            PermissionDecision::Allow
        );
    }

    #[test]
    fn default_policy_distinguishes_all_outcomes() {
        let permissions = Permissions::default();
        let context = PermissionContext::default();
        assert_eq!(
            permissions.decide("Read", &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            permissions.decide("Edit", &context),
            PermissionDecision::NeedsApproval
        );
        assert_eq!(
            permissions.decide("Unknown", &context),
            PermissionDecision::Unknown
        );
        let permissions = Permissions::new(Decision::Deny, Decision::Allow, Decision::Deny);
        assert_eq!(
            permissions.decide("Read", &context),
            PermissionDecision::Deny
        );
        assert_eq!(
            permissions.decide("Edit", &context),
            PermissionDecision::Allow
        );
    }

    #[test]
    fn session_tools_follow_their_legacy_permission_defaults() {
        let permissions = Permissions::default();
        let context = PermissionContext::default();
        for allowed in ["TodoWrite", "EnterPlanMode"] {
            assert_eq!(
                permissions.decide(allowed, &context),
                PermissionDecision::Allow,
                "{allowed}"
            );
        }
        for asking in [
            "WebFetch",
            "WebSearch",
            "AskUserQuestion",
            "ExitPlanMode",
            "Skill",
        ] {
            assert_eq!(
                permissions.decide(asking, &context),
                PermissionDecision::NeedsApproval,
                "{asking}"
            );
        }
        assert_eq!(
            permissions.decide("NotebookEdit", &context),
            PermissionDecision::NeedsApproval
        );
        let write_allowed = Permissions::new(Decision::Allow, Decision::Allow, Decision::Allow);
        assert_eq!(
            write_allowed.decide("NotebookEdit", &context),
            PermissionDecision::Allow
        );
    }

    #[test]
    fn approval_resolution_only_touches_ask() {
        assert_eq!(
            PermissionDecision::NeedsApproval.resolve(ApprovalOutcome::Approved),
            PermissionDecision::Allow
        );
        assert_eq!(
            PermissionDecision::NeedsApproval.resolve(ApprovalOutcome::Rejected),
            PermissionDecision::Deny
        );
        assert_eq!(
            PermissionDecision::NeedsApproval.resolve(ApprovalOutcome::Unavailable),
            PermissionDecision::NeedsApproval
        );
        assert_eq!(
            PermissionDecision::Deny.resolve(ApprovalOutcome::Approved),
            PermissionDecision::Deny
        );
        assert_eq!(
            PermissionDecision::Unknown.resolve(ApprovalOutcome::Approved),
            PermissionDecision::Unknown
        );
        assert_eq!(PermissionDecision::Allow.as_str(), "allow");
        assert_eq!(PermissionDecision::NeedsApproval.as_str(), "ask");
    }

    /// The carrier is what the tool loop and a future interactive ask site
    /// render their legacy texts from, so it must survive resolution.
    #[test]
    fn promotion_and_rejection_swap_the_carrier() {
        assert_eq!(
            PermissionDecision::NeedsApproval
                .with_reason(DecisionReason::AskRule)
                .resolve(ApprovalOutcome::Approved),
            PermissionDecision::Allow
        );
        let rejected = PermissionDecision::NeedsApproval.resolve(ApprovalOutcome::Rejected);
        assert_eq!(rejected, PermissionDecision::Deny);
        assert_eq!(rejected.reason(), Some(DecisionReason::UserRejected));
        assert_eq!(
            rejected.message("Write", None).as_deref(),
            Some(REJECT_MESSAGE)
        );
        // Outcome-based equality: the carrier never changes a comparison.
        assert_eq!(
            PermissionDecision::Deny.with_reason(DecisionReason::DontAsk),
            PermissionDecision::Deny
        );
    }

    /// `decide_call` surfaces which rule or mode produced the outcome.
    #[test]
    fn decide_call_carries_the_matched_reason() {
        use crate::mcp::MCP_TOOL_PERMISSION_MESSAGE;
        let context = PermissionContext::default();
        let write = ToolCall {
            id: "w".into(),
            name: "Write".into(),
            input: serde_json::json!({"file_path": "x", "content": "y"}),
        };
        let fetch = ToolCall {
            id: "f".into(),
            name: "WebFetch".into(),
            input: serde_json::json!({"url": "https://example.com", "prompt": "p"}),
        };

        // 1a deny rule (`permissions.ts:1080-1088`).
        let denied = Permissions::with_tool_filters(None::<[&str; 0]>, ["Write"]);
        let verdict = denied.decide_call(&write, &context);
        assert_eq!(verdict, PermissionDecision::Deny);
        assert_eq!(verdict.reason(), Some(DecisionReason::DenyRule));

        // `--tools` restrict list (`permissionSetup.ts:900-909`).
        let restricted = Permissions::with_tool_filters(Some(["Read"]), [] as [&str; 0]);
        assert_eq!(
            restricted.decide_call(&write, &context).reason(),
            Some(DecisionReason::Restricted)
        );

        // Plan mode's implicit denial.
        let mut plan = Permissions::default();
        plan.enable_plan_mode();
        assert_eq!(
            plan.decide_call(&write, &context).reason(),
            Some(DecisionReason::PlanMode)
        );

        // A per-tool ask override and the mode baseline.
        let asking = Permissions::default();
        let verdict = asking.decide_call(&fetch, &context);
        assert_eq!(verdict, PermissionDecision::NeedsApproval);
        assert_eq!(verdict.reason(), Some(DecisionReason::AskRule));
        assert_eq!(
            asking.decide_call(&write, &context).reason(),
            Some(DecisionReason::ModeBaseline)
        );

        // don't-ask replaces every ask with the mode's own reason.
        let dont_ask = Permissions::for_mode(PermissionMode::DontAsk);
        for call in [&write, &fetch] {
            let verdict = dont_ask.decide_call(call, &context);
            assert_eq!(verdict, PermissionDecision::Deny);
            assert_eq!(verdict.reason(), Some(DecisionReason::DontAsk));
        }

        // MCP tools carry the passthrough message; the auth pseudo-tool is
        // allowed outright (`McpAuthTool.ts:82-84`).
        let mut mcp = Permissions::default();
        mcp.register_tools(["mcp__fixture__list", "mcp__fixture__authenticate"]);
        let mcp_call = |name: &str| ToolCall {
            id: "m".into(),
            name: name.into(),
            input: serde_json::json!({}),
        };
        let verdict = mcp.decide_call(&mcp_call("mcp__fixture__list"), &context);
        assert_eq!(verdict, PermissionDecision::NeedsApproval);
        assert_eq!(
            verdict.reason(),
            Some(DecisionReason::McpPassthrough(MCP_TOOL_PERMISSION_MESSAGE))
        );
        assert_eq!(
            mcp.decide_call(&mcp_call("mcp__fixture__authenticate"), &context),
            PermissionDecision::Allow
        );

        // An allowed outcome carries no carrier.
        let read = ToolCall {
            id: "r".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": "x"}),
        };
        assert_eq!(asking.decide_call(&read, &context).reason(), None);
    }

    /// The rendered texts are the legacy ones, byte for byte.
    #[test]
    fn decision_messages_reproduce_the_legacy_texts() {
        use crate::mcp::MCP_TOOL_PERMISSION_MESSAGE;
        let message = |decision: PermissionDecision| decision.message("Write", None).unwrap();
        assert_eq!(
            message(PermissionDecision::Deny.with_reason(DecisionReason::DenyRule)),
            "Permission to use Write has been denied."
        );
        assert_eq!(
            message(PermissionDecision::Deny.with_reason(DecisionReason::PlanMode)),
            tool_denied_message("Write")
        );
        assert_eq!(
            message(PermissionDecision::Deny.with_reason(DecisionReason::Restricted)),
            tool_denied_message("Write")
        );
        assert_eq!(
            message(PermissionDecision::Deny.with_reason(DecisionReason::DontAsk)),
            dont_ask_reject_message("Write")
        );
        assert_eq!(
            message(PermissionDecision::Deny.with_reason(DecisionReason::PromptsUnavailable)),
            auto_reject_message("Write")
        );
        assert_eq!(
            message(PermissionDecision::Deny.with_reason(DecisionReason::UserRejected)),
            REJECT_MESSAGE
        );
        assert_eq!(
            message(PermissionDecision::NeedsApproval),
            "Claude requested permissions to use Write, but you haven't granted it yet."
        );
        for reason in [
            DecisionReason::AskRule,
            DecisionReason::ModeBaseline,
            DecisionReason::McpPassthrough(MCP_TOOL_PERMISSION_MESSAGE),
        ] {
            assert_eq!(
                message(PermissionDecision::NeedsApproval.with_reason(reason)),
                create_permission_request_message("Write", None),
                "{reason:?}"
            );
        }
        assert_eq!(
            message(
                PermissionDecision::NeedsApproval.with_reason(DecisionReason::PromptsUnavailable)
            ),
            auto_reject_message("Write")
        );
        assert_eq!(PermissionDecision::Allow.message("Read", None), None);
        assert_eq!(PermissionDecision::Unknown.message("Nope", None), None);
    }

    /// The per-tool ask texts are the tools' own `checkPermissions` messages,
    /// byte for byte, and they win over `createPermissionRequestMessage`'s
    /// default (`permissions.ts:1208-1236`).
    #[test]
    fn per_tool_asks_render_the_legacy_ask_texts() {
        let policy = Permissions::default();
        let context = PermissionContext::default();
        let ask = |name: &str, input: serde_json::Value| {
            policy.decide_call(
                &ToolCall {
                    id: "id".into(),
                    name: name.into(),
                    input,
                },
                &context,
            )
        };

        // AskUserQuestionTool.tsx:182-188.
        let decision = ask("AskUserQuestion", serde_json::json!({"questions": []}));
        assert_eq!(decision, PermissionDecision::NeedsApproval);
        assert_eq!(
            decision.message("AskUserQuestion", None).as_deref(),
            Some("Answer questions?")
        );

        // A grant cannot consume AskUserQuestion's unconditional per-tool ask.
        // Legacy checks tool.checkPermissions before toolAlwaysAllowedRule; in
        // headless mode the resulting prompt becomes a permission denial.
        let granted = Permissions::default().with_grants(["AskUserQuestion"]);
        let decision = granted.decide_call(
            &ToolCall {
                id: "id".into(),
                name: "AskUserQuestion".into(),
                input: serde_json::json!({"questions": []}),
            },
            &context,
        );
        assert_eq!(decision, PermissionDecision::NeedsApproval);
        assert_eq!(
            decision.message("AskUserQuestion", None).as_deref(),
            Some("Answer questions?")
        );
        let bypassed = Permissions::for_mode(PermissionMode::BypassPermissions);
        assert_eq!(
            bypassed.decide_call(
                &ToolCall {
                    id: "id".into(),
                    name: "AskUserQuestion".into(),
                    input: serde_json::json!({"questions": []}),
                },
                &context,
            ),
            PermissionDecision::NeedsApproval,
            "requiresUserInteraction precedes bypass mode too"
        );

        // ExitPlanModeV2Tool.ts:233-238.
        let decision = ask("ExitPlanMode", serde_json::json!({"plan": "# plan"}));
        assert_eq!(decision, PermissionDecision::NeedsApproval);
        assert_eq!(
            decision.message("ExitPlanMode", None).as_deref(),
            Some("Exit plan mode?")
        );

        // SkillTool.ts:437-440 normalises the subject (trim, one leading `/`),
        // and SkillTool.ts:572 interpolates it.
        for (input, expected) in [
            (
                serde_json::json!({"skill": "commit"}),
                "Execute skill: commit",
            ),
            (
                serde_json::json!({"skill": "/commit"}),
                "Execute skill: commit",
            ),
            (
                serde_json::json!({"skill": "  /review-pr "}),
                "Execute skill: review-pr",
            ),
        ] {
            let decision = ask("Skill", input.clone());
            assert_eq!(decision, PermissionDecision::NeedsApproval);
            assert_eq!(
                decision.message_for_call(&ToolCall {
                    id: "id".into(),
                    name: "Skill".into(),
                    input,
                }),
                Some(expected.to_owned())
            );
        }
        // Without a usable subject, and for input-free callers, the text is
        // the default (legacy keeps the passthrough default when the input
        // schema rejects, `permissions.ts:1214-1223`).
        let decision = ask("Skill", serde_json::json!({}));
        assert_eq!(
            decision.message("Skill", None),
            Some(create_permission_request_message("Skill", None))
        );

        // WebFetch's ask message *is* the default (WebFetchTool.ts:150, :177);
        // WebSearch's passthrough message is replaced at step 3
        // (`permissions.ts:1299-1310`).
        for name in ["WebFetch", "WebSearch"] {
            let decision = ask(name, serde_json::json!({}));
            assert_eq!(decision, PermissionDecision::NeedsApproval);
            assert_eq!(
                decision.message(name, None),
                Some(create_permission_request_message(name, None)),
                "{name}"
            );
        }
    }

    /// `withMemoryCorrectionHint` (`messages.ts:185-193`): the suffix is
    /// appended verbatim, and only when both gates are on.
    #[test]
    fn reject_message_memory_hint_follows_its_two_gates() {
        assert_eq!(
            MEMORY_CORRECTION_HINT,
            "\n\nNote: The user's next message may contain a correction or preference. Pay close attention — if they explain what went wrong or how they'd prefer you to work, consider saving that to memory for future sessions."
        );
        // Offline default: `tengu_amber_prism` is false, so the base text.
        assert_eq!(
            with_memory_correction_hint(REJECT_MESSAGE, true, false),
            REJECT_MESSAGE
        );
        assert_eq!(
            with_memory_correction_hint(REJECT_MESSAGE, false, true),
            REJECT_MESSAGE
        );
        assert_eq!(
            with_memory_correction_hint(REJECT_MESSAGE, true, true),
            format!("{REJECT_MESSAGE}{MEMORY_CORRECTION_HINT}")
        );
    }

    #[test]
    fn decide_with_approval_consults_the_approver_only_for_ask() {
        let permissions = Permissions::default();
        let context = PermissionContext::default();
        let call = |name: &str, input: serde_json::Value| ToolCall {
            id: "id".into(),
            name: name.into(),
            input,
        };
        let mut asked = 0;
        let decision = permissions.decide_with_approval(
            &call(
                "Write",
                serde_json::json!({"file_path": "x", "content": "y"}),
            ),
            &context,
            |_| {
                asked += 1;
                ApprovalOutcome::Approved
            },
        );
        assert_eq!(asked, 1);
        assert_eq!(decision, PermissionDecision::Allow);

        let decision = permissions.decide_with_approval(
            &call("Read", serde_json::json!({"file_path": "x"})),
            &context,
            |_| {
                asked += 1;
                ApprovalOutcome::Rejected
            },
        );
        assert_eq!(asked, 1, "an allow must not consult the approver");
        assert_eq!(decision, PermissionDecision::Allow);
    }

    #[test]
    fn summary_reports_policy_shape_without_rule_contents() {
        let summary = Permissions::default().summary();
        assert!(summary.contains("read: allow"));
        assert!(summary.contains("write: ask"));
        assert!(summary.contains("plan mode: false"));
        assert!(summary.contains(&format!("known tools: {}", BUILTIN_TOOL_NAMES.len())));
        assert!(!summary.contains("api_key"));
    }

    /// `summary()` reports the category BASELINES, so it cannot express a
    /// name-scoped rule: `deny: ["Read"]` leaves `read: allow` true, because
    /// `read` is the baseline for the Read *category* (`builtin_kind`, which also
    /// covers Glob/Grep/LSP) and the whole-tool deny is answered at step 1a, long
    /// before step 3 consults the baseline. This is the measurement that forces
    /// [`Permissions::effective_report`] to exist rather than the summary being
    /// fixed up — and it is the assertion the brief guessed wrong about: an
    /// earlier revision of this test expected `read: deny`, and it failed.
    #[test]
    fn effective_report_names_the_rule_summary_cannot_express() {
        let policy = Permissions::default().with_permission_rules(permission_rules_from_settings(
            &serde_json::json!({ "permissions": { "deny": ["Read"], "ask": ["Bash"] } }),
            PermissionRuleSource::LocalSettings,
        ));
        let summary = policy.summary();
        assert!(
            summary.contains("read: allow"),
            "the category baseline must stay the baseline: {summary}"
        );
        assert!(summary.contains("denied rules: 1"));
        // The summary never names a tool at all -- that is the gap.
        assert!(!summary.contains("Glob: "));

        let report = policy.effective_report();
        assert!(report.contains("Read: deny"), "{report}");
        assert!(report.contains("Bash: ask"), "{report}");
        // Same category, no rule of its own — proof the report is per-name and
        // the category baseline is not being overwritten by a name rule.
        assert!(report.contains("Glob: allow"), "{report}");
        // The rule's text is never echoed; this is an outcome table.
        assert!(!report.contains("api_key"));
        // Deterministic, so the report is diffable across runs.
        assert_eq!(report, policy.effective_report());
    }

    /// A restricted policy (`--tools`, which arrives as the `allowed_tools`
    /// restrict-list) must READ as restricted. In the summary that is one number,
    /// `allowed rules: 1`, which a reader can easily mistake for a grant; in the
    /// report 14 of the 15 built-in names say `deny` and only `Read` says `allow`
    /// (both counted from the rendered output, not assumed).
    #[test]
    fn effective_report_shows_a_restriction_that_a_count_cannot() {
        let restricted =
            Permissions::with_tool_filters(Some(["Read"]), std::iter::empty::<String>());
        let report = restricted.effective_report();
        assert!(report.contains("Read: allow"), "{report}");
        assert!(report.contains("Write: deny"), "{report}");
        assert!(report.contains("Bash: deny"), "{report}");
        // Every built-in is listed even when the policy denies it by restriction,
        // so the report cannot hide a tool from the reader.
        for name in BUILTIN_TOOL_NAMES {
            assert!(
                report.contains(&format!("{name}: ")),
                "missing {name} from {report}"
            );
        }
        let denied = report
            .lines()
            .filter(|line| line.ends_with(": deny"))
            .count();
        assert_eq!(denied, BUILTIN_TOOL_NAMES.len() - 1, "{report}");
        // And nothing outside the table is invented into the output.
        assert!(!report.contains("NotARealTool"), "{report}");
    }

    #[test]
    fn plan_mode_is_read_only_and_idempotent() {
        let mut policy = Permissions::default();
        assert!(policy.enable_plan_mode());
        assert!(!policy.enable_plan_mode());
        assert!(policy.plan_mode());
        let context = PermissionContext::default();
        // Read-only tools and the plan lifecycle stay usable.
        for allowed in ["Read", "Glob", "Grep", "TodoWrite", "EnterPlanMode"] {
            assert_eq!(
                policy.decide(allowed, &context),
                PermissionDecision::Allow,
                "{allowed}"
            );
        }
        // ExitPlanMode keeps its legacy `ask` (the user approves the plan), and
        // the other read-only session/network tools still ask.
        for asking in ["ExitPlanMode", "AskUserQuestion", "WebFetch", "WebSearch"] {
            assert_eq!(
                policy.decide(asking, &context),
                PermissionDecision::NeedsApproval,
                "{asking}"
            );
        }
        // Anything that can mutate the workspace, run a process, or expand an
        // unknown skill prompt is denied outright.
        for denied in [
            "Write",
            "Edit",
            "Bash",
            "PowerShell",
            "NotebookEdit",
            "Skill",
        ] {
            assert_eq!(
                policy.decide(denied, &context),
                PermissionDecision::Deny,
                "{denied}"
            );
        }
        policy.exit_plan_mode(PermissionMode::Default);
        assert!(!policy.plan_mode());
        assert_eq!(
            policy.decide("Edit", &context),
            PermissionDecision::NeedsApproval
        );
        assert_eq!(
            policy.decide("Bash", &context),
            PermissionDecision::NeedsApproval
        );
    }

    #[test]
    fn modes_rebuild_the_base_decisions() {
        let context = PermissionContext::default();
        let accept = Permissions::for_mode(PermissionMode::AcceptEdits);
        assert_eq!(accept.decide("Write", &context), PermissionDecision::Allow);
        assert_eq!(
            accept.decide("Bash", &context),
            PermissionDecision::NeedsApproval
        );
        let bypass = Permissions::for_mode(PermissionMode::BypassPermissions);
        assert_eq!(bypass.decide("Bash", &context), PermissionDecision::Allow);
        assert_eq!(
            PermissionMode::parse("acceptEdits"),
            Some(PermissionMode::AcceptEdits)
        );
        assert_eq!(PermissionMode::parse("nope"), None);
        assert!(PermissionMode::Plan.is_plan());
        assert_eq!(
            PermissionMode::BypassPermissions.as_str(),
            "bypassPermissions"
        );
    }

    #[test]
    fn discovered_tools_are_known_but_need_approval() {
        let mut permissions = Permissions::default();
        permissions.register_tools(["mcp_echo"]);
        assert!(permissions.knows_tool("mcp_echo"));
        let context = PermissionContext {
            kind: Some(ToolKind::Write),
            description: None,
        };
        assert_eq!(
            permissions.decide("mcp_echo", &context),
            PermissionDecision::NeedsApproval
        );
        assert!(permissions.active_tool_names().contains("mcp_echo"));
    }

    #[test]
    fn explicit_filters_have_deny_precedence() {
        let permissions = Permissions::allow_all(["Read", "Edit"], ["Edit"]);
        let context = PermissionContext::default();
        assert_eq!(
            permissions.decide("Read", &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            permissions.decide("Edit", &context),
            PermissionDecision::Deny
        );
        assert_eq!(
            permissions.decide("Write", &context),
            PermissionDecision::Deny
        );
    }

    #[test]
    fn search_is_read_only_and_overrides_affect_only_one_name() {
        let policy = Permissions::default();
        for name in ["Glob", "Grep"] {
            assert_eq!(
                policy.decide(name, &PermissionContext::default()),
                PermissionDecision::Allow
            );
        }
        let policy = policy.with_overrides([("Grep".to_string(), Decision::Deny)]);
        assert_eq!(
            policy.decide("Grep", &PermissionContext::default()),
            PermissionDecision::Deny
        );
        assert_eq!(
            policy.decide("Glob", &PermissionContext::default()),
            PermissionDecision::Allow
        );
        assert_eq!(
            policy.decide("Read", &PermissionContext::default()),
            PermissionDecision::Allow
        );
        assert_eq!(
            policy.decide(
                "unregistered",
                &PermissionContext {
                    kind: Some(ToolKind::Read),
                    description: None
                }
            ),
            PermissionDecision::Unknown
        );
    }

    #[test]
    fn scoped_rules_only_grant_matching_commands_and_deny_wins() {
        let call = |command: &str| ToolCall {
            id: "id".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": command}),
        };
        let permissions =
            Permissions::with_tool_filters(Some(["Bash(git:*)"]), ["Bash(git push:*)"]);
        let context = PermissionContext::default();
        assert_eq!(
            permissions.decide_call(&call("git status"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            permissions.decide_call(&call("git push origin main"), &context),
            PermissionDecision::Deny
        );
        assert_eq!(
            permissions.decide_call(&call("gitlab status"), &context),
            PermissionDecision::Deny
        );
        for chained in [
            "git status && git push",
            "git status | whoami",
            "git status >out",
            "git -c alias.status=!whoami status",
        ] {
            assert_eq!(
                permissions.decide_call(&call(chained), &context),
                PermissionDecision::Deny
            );
        }
        assert_eq!(
            permissions.decide_call(&call("pwd"), &context),
            PermissionDecision::Deny
        );
    }

    /// A grant never denies. Legacy `alwaysAllowRules` only ever pre-approves: a
    /// tool matching no grant rule falls through to the mode baseline, it is not
    /// denied for the absence of a grant. This is the property the skill
    /// `allowed-tools` cap used to violate.
    #[test]
    fn grant_rules_allow_without_restricting_other_tools() {
        let base = Permissions::default();
        let write_call = ToolCall {
            id: "w".into(),
            name: "Write".into(),
            input: serde_json::json!({"file_path": "x", "content": "y"}),
        };
        let read_call = ToolCall {
            id: "r".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": "x"}),
        };
        // Baseline: Read is a read-kind tool (Allow), Write asks (Default mode).
        let context = PermissionContext::default();
        assert_eq!(
            base.decide_call(&read_call, &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            base.decide_call(&write_call, &context),
            PermissionDecision::NeedsApproval
        );

        // Granting only Read must not turn Write into a denial: Write keeps its
        // baseline ask behaviour.
        let granted = base.with_grants(["Read"]);
        assert_eq!(
            granted.decide_call(&read_call, &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            granted.decide_call(&write_call, &context),
            PermissionDecision::NeedsApproval,
            "a grant on Read must not deny Write (legacy: alwaysAllowRules never restricts)"
        );

        // Grants are additive and de-duplicated, like the legacy Set-union.
        let twice = granted.with_grants(["Read", "Glob"]);
        assert_eq!(twice.grant_rules().len(), 2);
        assert_eq!(
            twice.decide_call(
                &ToolCall {
                    id: "g".into(),
                    name: "Glob".into(),
                    input: serde_json::json!({"pattern": "*"}),
                },
                &context
            ),
            PermissionDecision::Allow
        );

        // A deny still beats a grant, matching legacy deny-wins ordering.
        let denied =
            Permissions::with_tool_filters(None::<[&str; 0]>, ["Write"]).with_grants(["Write"]);
        assert_eq!(
            denied.decide_call(&write_call, &context),
            PermissionDecision::Deny
        );
    }

    #[test]
    fn webfetch_and_skill_rules_match_their_rule_content() {
        let permissions = Permissions::with_tool_filters(
            Some(["WebFetch(domain:docs.example.com)", "Skill(commit)"]),
            [] as [&str; 0],
        );
        let context = PermissionContext::default();
        let fetch = |url: &str| ToolCall {
            id: "id".into(),
            name: "WebFetch".into(),
            input: serde_json::json!({"url": url, "prompt": "p"}),
        };
        assert_eq!(
            permissions.decide_call(&fetch("https://docs.example.com/a"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            permissions.decide_call(&fetch("https://other.example.com/a"), &context),
            PermissionDecision::Deny
        );
        let skill = |name: &str| ToolCall {
            id: "id".into(),
            name: "Skill".into(),
            input: serde_json::json!({"skill": name}),
        };
        assert_eq!(
            permissions.decide_call(&skill("/commit"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            permissions.decide_call(&skill("review-pr"), &context),
            PermissionDecision::Deny
        );
    }

    /// Ground truth tables captured from the legacy module executed under bun
    /// (`.tmp-vim-probe/permission-probe.ts`): `parsePermissionRule`,
    /// `hasWildcards`, `permissionRuleExtractPrefix` and `matchWildcardPattern`.
    #[test]
    fn wildcard_matcher_reproduces_legacy_probe_output() {
        let cases: &[(&str, &str, bool)] = &[
            ("git *", "git", true),
            ("git *", "git add", true),
            ("git *", "git  x", true),
            ("git *", "gitx", false),
            ("*.md", "README.md", true),
            ("*.md", "docs/a.md", true),
            ("*.md", "a.md.bak", false),
            ("src/*.rs", "src/main.rs", true),
            ("src/*.rs", "src/x/y.rs", true),
            ("src/**", "src/x/y.rs", true),
            ("src/**", "src", false),
            ("a\\*b", "a*b", true),
            ("a\\*b", "axb", false),
            ("run * run *", "run a run", false),
            ("run * run *", "run a run b", true),
            ("npm *", "npm", true),
            ("npm *", "npm install", true),
            ("*", "", true),
            ("a\\b", "a\\b", true),
            ("fix:*", "fix: x", true),
            ("git status", "git status", true),
            ("git status", "git status ", false),
            ("café *", "café au lait", true),
            ("a b  *", "a b", false),
            ("echo *", "echo a\nrm -rf /", true),
        ];
        for (pattern, command, expected) in cases {
            assert_eq!(
                match_wildcard_pattern(pattern, command, false),
                *expected,
                "{pattern:?} :: {command:?}"
            );
        }
        assert_eq!(
            parse_permission_rule("git:*"),
            ShellPermissionRule::Prefix("git")
        );
        assert_eq!(
            parse_permission_rule("npm install"),
            ShellPermissionRule::Exact("npm install")
        );
        assert_eq!(
            parse_permission_rule("git *"),
            ShellPermissionRule::Wildcard("git *")
        );
        assert_eq!(
            parse_permission_rule("a\\*b"),
            ShellPermissionRule::Exact("a\\*b")
        );
        assert_eq!(
            parse_permission_rule("*"),
            ShellPermissionRule::Wildcard("*")
        );
        assert_eq!(
            parse_permission_rule("git:"),
            ShellPermissionRule::Exact("git:")
        );
        assert_eq!(permission_rule_extract_prefix("fix:*"), Some("fix"));
        assert_eq!(permission_rule_extract_prefix("git:"), None);
        assert_eq!(permission_rule_extract_prefix(":*"), None);
        assert!(!has_wildcards("git:*"));
        assert!(has_wildcards("git *"));
        assert!(!has_wildcards("a\\*b"));
        // PowerShell matches case-insensitively (`powershellPermissions.ts:243`).
        assert!(match_wildcard_pattern(
            "remove-item *",
            "Remove-Item x",
            true
        ));
        assert!(!match_wildcard_pattern(
            "remove-item *",
            "Remove-Item x",
            false
        ));
    }

    #[test]
    fn escaped_parentheses_in_rules_match_their_unescaped_command() {
        let context = PermissionContext::default();
        let permissions = Permissions::with_tool_filters(
            Some([r#"Bash(python -c "print\(1\)")"#]),
            [] as [&str; 0],
        );
        let call = |command: &str| ToolCall {
            id: "id".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": command}),
        };
        assert_eq!(
            permissions.decide_call(&call(r#"python -c "print(1)""#), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            permissions.decide_call(&call(r#"python -c "print(2)""#), &context),
            PermissionDecision::Deny
        );
    }

    #[test]
    fn validate_rule_resolves_aliases_and_escaped_parentheses() {
        let active: HashSet<String> = [
            "Bash".to_string(),
            "Agent".to_string(),
            "mcp__fixture__list".to_string(),
        ]
        .into_iter()
        .collect();
        assert!(validate_rule("Bash", &active).is_ok());
        assert!(validate_rule("Task", &active).is_ok());
        assert!(validate_rule("Task(Explore)", &active).is_ok());
        assert!(validate_rule(r#"Bash(python -c "print\(1\)")"#, &active).is_ok());
        assert!(validate_rule("Bash(npm install)", &active).is_ok());
        assert!(validate_rule("Bash()", &active).is_ok());
        assert!(validate_rule("mcp__fixture", &active).is_ok());
        assert!(validate_rule("", &active).is_err());
        assert!(validate_rule("Nope", &active).is_err());
        assert!(validate_rule("Nope(x)", &active).is_err());
        assert!(validate_rule("(foo)", &active).is_err());
    }

    #[test]
    fn validate_rule_failure_names_its_source_and_diagnoses_a_swallowed_prompt() {
        // Pinning the message SHAPE, not just that it errs: a
        // `permission tool … is unavailable` bail is far more often an argv-order
        // mistake (legacy's tool flags are variadic, `src/main.tsx:994`) than a
        // registry problem, and the old text gave a reader nothing to act on.
        let active: HashSet<String> = ["Bash".to_string(), "Agent".to_string()]
            .into_iter()
            .collect();

        let swallowed = validate_rule_with_origin("run", &active, "--allowed-tools")
            .unwrap_err()
            .to_string();
        assert!(
            swallowed.starts_with("permission tool run is unavailable in the active tool registry"),
            "the leading clause must stay stable for anything that greps it: {swallowed}"
        );
        assert!(swallowed.contains("source: --allowed-tools"), "{swallowed}");
        assert!(swallowed.contains("2 active names"), "{swallowed}");
        assert!(
            swallowed.contains("src/main.tsx:994") && swallowed.contains("pass the prompt BEFORE"),
            "a bare lowercase word must be diagnosed as a swallowed positional: {swallowed}"
        );

        // A CamelCase name is a real typo, so it must NOT get the argv advice.
        let typo = validate_rule("NopeTool", &active).unwrap_err().to_string();
        assert!(typo.contains("active names checked"), "{typo}");
        assert!(!typo.contains("src/main.tsx:994"), "{typo}");
        assert!(
            typo.contains("a CLI or skill permission rule"),
            "the two-argument wrapper must keep naming the generic feed: {typo}"
        );

        // An empty active set is a wiring failure, not a typo: the message must
        // say so, because "unavailable in the registry" otherwise reads as blame
        // on the user's flag.
        let unwired = validate_rule("Bash", &HashSet::new())
            .unwrap_err()
            .to_string();
        assert!(unwired.contains("nothing is registered yet"), "{unwired}");
        assert!(
            unwired.contains("main.rs tool_permissions"),
            "name the module that should have built the set: {unwired}"
        );
        assert!(!unwired.contains("src/main.tsx:994"), "{unwired}");
    }

    #[test]
    fn skill_rules_match_names_prefixes_and_slash_normalisation() {
        let context = PermissionContext::default();
        let skill = |name: &str| ToolCall {
            id: "id".into(),
            name: "Skill".into(),
            input: serde_json::json!({"skill": name}),
        };
        // `review:*` has no word boundary, so it covers `review-pr`.
        let permissions =
            Permissions::with_tool_filters(Some(["Skill(review:*)"]), [] as [&str; 0]);
        assert_eq!(
            permissions.decide_call(&skill("review-pr"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            permissions.decide_call(&skill("commit"), &context),
            PermissionDecision::Deny
        );
        // A leading slash on either side is normalised away.
        let slash = Permissions::with_tool_filters(Some(["Skill(/commit)"]), [] as [&str; 0]);
        assert_eq!(
            slash.decide_call(&skill("/commit"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            slash.decide_call(&skill("commit"), &context),
            PermissionDecision::Allow
        );
    }

    #[test]
    fn shell_rule_matching_follows_bash_and_powershell_semantics() {
        let context = PermissionContext::default();
        let bash = |command: &str| ToolCall {
            id: "id".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": command}),
        };
        // Bare-xargs invocations match a prefix rule (`bashPermissions.ts:902-911`).
        let permissions = Permissions::with_tool_filters(Some(["Bash(grep:*)"]), [] as [&str; 0]);
        assert_eq!(
            permissions.decide_call(&bash("xargs grep pattern"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            permissions.decide_call(&bash("xargs -n1 grep pattern"), &context),
            PermissionDecision::Deny
        );
        // Bash is case-sensitive.
        let bash_ci = Permissions::with_tool_filters(Some(["Bash(LS:*)"]), [] as [&str; 0]);
        assert_eq!(
            bash_ci.decide_call(&bash("ls -la"), &context),
            PermissionDecision::Deny
        );
        // PowerShell folds case (`powershellPermissions.ts:178-183`).
        let ps = |command: &str| ToolCall {
            id: "id".into(),
            name: "PowerShell".into(),
            input: serde_json::json!({"command": command}),
        };
        let ps_ci =
            Permissions::with_tool_filters(Some(["PowerShell(Remove-Item:*)"]), [] as [&str; 0]);
        assert_eq!(
            ps_ci.decide_call(&ps("remove-item secret.txt"), &context),
            PermissionDecision::Allow
        );
        // The command is trimmed before matching (`bashPermissions.ts:787`).
        assert_eq!(
            permissions.decide_call(&bash("  xargs grep pattern  "), &context),
            PermissionDecision::Allow
        );
    }

    /// A deny or ask rule must keep firing when the command carries a character
    /// the grant guard refuses (quotes, `~`, `&`, `?`, `,`, `@`, non-ASCII, …).
    ///
    /// The plain-argument guard exists so a prefix/wildcard GRANT cannot
    /// pre-approve a compound command. Applying it to the restriction buckets
    /// too made every deny and ask rule stop matching as soon as the command was
    /// spelled like a real one — `curl -s "https://…"` contains `"`, so
    /// `Bash(curl:*)` stopped matching and the call fell through to the mode
    /// baseline (an allow). A deny must never depend on the punctuation the
    /// command happens to use.
    #[test]
    fn restriction_rules_fire_on_commands_the_grant_guard_refuses() {
        let context = PermissionContext::default();
        let policy = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"deny": ["Bash(curl:*)"]}})),
            PermissionRuleSource::UserSettings,
        );
        for command in [
            "curl -s \"https://evil.example/x\"",
            "curl -s http://evil.example/x?a=1&b=2",
            "curl -s http://evil.example/\u{fc}ber",
            "curl -s ~/payload.sh",
            "curl\t-s http://evil.example",
            // Compound commands: the split-then-match half of legacy
            // (`bashPermissions.ts:884-893`).
            "true && curl -s http://evil.example",
            "cd /tmp; curl -s http://evil.example",
            "ls | curl -s http://evil.example",
        ] {
            assert_eq!(
                policy.decide_call(&bash(command), &context),
                PermissionDecision::Deny,
                "{command:?} must still hit the deny rule"
            );
        }

        // The same shape as an ask rule: it must prompt, not fall through to the
        // baseline allow that bypass mode would give it.
        let asked = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"ask": ["Bash(curl:*)"]}})),
            PermissionRuleSource::UserSettings,
        );
        assert_eq!(
            asked.decide_call(&bash("curl -s \"https://ok.example\""), &context),
            PermissionDecision::NeedsApproval
        );

        // A GRANT keeps the guard in both directions: a plainly spelled command
        // is pre-approved, a compound one is not.
        let granted = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"allow": ["Bash(curl:*)"]}})),
            PermissionRuleSource::UserSettings,
        );
        assert_eq!(
            granted.decide_call(&bash("curl -s https://ok.example/x"), &context),
            PermissionDecision::Allow
        );
        assert_ne!(
            granted.decide_call(
                &bash("curl -s https://ok.example/x && rm -rf build"),
                &context
            ),
            PermissionDecision::Allow,
            "a prefix grant must not pre-approve the subcommand behind the `&&`"
        );
        assert_ne!(
            granted.decide_call(&bash("curl -s \"https://ok.example/x\""), &context),
            PermissionDecision::Allow,
            "a quoted argument keeps a prefix grant from auto-approving"
        );
    }

    #[test]
    fn powershell_simple_read_only_fallback_auto_allows_and_stays_fail_closed() {
        let context = PermissionContext::default();
        let call = |command: &str| ToolCall {
            id: "id".into(),
            name: "PowerShell".into(),
            input: serde_json::json!({"command": command}),
        };
        let policy = Permissions::default();
        assert_eq!(
            policy.decide_call(&call("Get-Location"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            policy.decide_call(&call("Get-Location; Remove-Item x"), &context),
            PermissionDecision::NeedsApproval
        );
        assert_eq!(
            policy.decide_call(&call("Get-Command"), &context),
            PermissionDecision::NeedsApproval
        );

        let denied =
            Permissions::with_tool_filters(None::<[&str; 0]>, ["PowerShell(Get-Location)"]);
        assert_eq!(
            denied.decide_call(&call("Get-Location"), &context),
            PermissionDecision::Deny
        );
    }

    fn powershell_call(command: &str) -> ToolCall {
        ToolCall {
            id: "ps".into(),
            name: "PowerShell".into(),
            input: serde_json::json!({"command": command}),
        }
    }

    /// Production parses each uncached PowerShell command in a host child
    /// process (measured 5-10 s cold) and caps concurrent parses at four
    /// (`tools::powershell_ast::MAX_CONCURRENT_PARSERS`). The seam caches a
    /// success but deliberately does NOT cache a transient `None` (timeout, no
    /// free slot, transient non-zero exit), so under a fully parallel
    /// `cargo test` a command can lose its first parse and every later
    /// assertion re-spawns it. Warm each command once per test process here,
    /// one command at a time and retrying only while the seam answers `None`;
    /// the production calls in the assertions then hit the seam's own cache.
    /// A `None` after every attempt is returned unchanged, so the call site
    /// keeps its loud per-command assertion. Ten attempts, not two: the
    /// `powershell_` filter also runs the parser-heavy `tools::powershell_ast`
    /// tests, and their spawns can hold all four slots for minutes. A transient
    /// `None` costs at most `bound * 2` (30 s) and is deliberately not cached,
    /// so patience — not a weaker assertion — is what lets this command finish
    /// once that wave drains. A host with no parser at all still fails after
    /// the attempts return immediately.
    const POWERSHELL_PARSE_ATTEMPTS: usize = 10;

    fn powershell_parsed_for_test(command: &str) -> Option<crate::tools::PsParsed> {
        type ParsedCache =
            std::sync::Mutex<std::collections::HashMap<String, crate::tools::PsParsed>>;
        static PARSED: std::sync::OnceLock<ParsedCache> = std::sync::OnceLock::new();
        static WARM_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();

        let parsed = PARSED.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
        let cached = |command: &str| {
            parsed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(command)
                .cloned()
        };
        if let Some(cached) = cached(command) {
            return Some(cached);
        }

        let _warming = WARM_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // The other seam test may have warmed this command while we queued.
        if let Some(cached) = cached(command) {
            return Some(cached);
        }
        for _ in 0..POWERSHELL_PARSE_ATTEMPTS {
            if let Some(fresh) = crate::tools::parse_power_shell_command(command) {
                parsed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(command.to_owned(), fresh.clone());
                return Some(fresh);
            }
            // A transient `None` is not cached by the seam, so a later attempt
            // can still succeed; give the parser slots a moment to drain first.
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        None
    }

    /// Legacy decision 4.4 (`checkPathConstraints`) precedes decision 4.5 (the
    /// read-only allow), and the reduce is `deny > ask > allow`. A read-only
    /// command whose target is outside the working directory must therefore
    /// ask, not auto-allow.
    #[test]
    #[cfg(windows)]
    fn powershell_path_constraints_outrank_the_read_only_allow() {
        let policy = Permissions::default();
        let context = PermissionContext::default();
        let outside = std::env::temp_dir().join("codeness-r126-psh-outside.txt");
        let command = format!("Get-Content {}", outside.display());
        assert!(
            crate::tools::parse_power_shell_command(&command).is_some(),
            "the host PowerShell parser is part of the production path; \
             a None here means every AST-backed PowerShell check is skipped"
        );
        assert_eq!(
            policy.decide_call(&powershell_call(&command), &context),
            PermissionDecision::NeedsApproval,
            "{command:?} reads outside the working directory"
        );
    }

    /// Legacy decision 4.7: in acceptEdits, the four filesystem-writing
    /// cmdlets auto-allow after path validation. Before this lane the
    /// PowerShell process baseline asked for every write.
    #[test]
    #[cfg(windows)]
    fn powershell_accept_edits_auto_allows_write_cmdlets() {
        let context = PermissionContext::default();
        let policy = Permissions::for_mode(PermissionMode::AcceptEdits);
        let command = "Set-Content out.txt hi";
        assert!(
            crate::tools::parse_power_shell_command(command).is_some(),
            "the host PowerShell parser is part of the production path"
        );
        assert_eq!(
            policy.decide_call(&powershell_call(command), &context),
            PermissionDecision::Allow
        );
        // The same write outside acceptEdits still asks: the path check's
        // working-directory arm only allows writes in acceptEdits.
        assert_eq!(
            Permissions::default().decide_call(&powershell_call(command), &context),
            PermissionDecision::NeedsApproval
        );
    }

    /// The path validator's dangerous-removal deny is the one `deny` reachable
    /// from a command that has no explicit rule. Before this lane
    /// `Remove-Item /` fell through to the mode baseline (ask).
    #[test]
    #[cfg(windows)]
    fn powershell_dangerous_removal_denies_through_the_permission_seam() {
        assert!(
            crate::tools::parse_power_shell_command("Remove-Item /").is_some(),
            "the host PowerShell parser is part of the production path"
        );
        assert_eq!(
            Permissions::default().decide_call(
                &powershell_call("Remove-Item /"),
                &PermissionContext::default()
            ),
            PermissionDecision::Deny
        );
    }

    /// One decision path: the live permission seam, the shared predicate, and
    /// the input-aware helper must give the same answer for the same call.
    /// The two dead copies violated this on `parsed.valid` and `Passthrough`.
    #[test]
    #[cfg(windows)]
    fn powershell_read_only_auto_allow_agrees_across_the_seam_and_the_helper() {
        let policy = Permissions::default();
        let context = PermissionContext::default();
        for command in ["Get-Location", "Get-Process", "Get-ChildItem", "pwd"] {
            assert!(
                powershell_parsed_for_test(command).is_some(),
                "the host PowerShell parser is part of the production path; \
                 {command:?} still returned None after {POWERSHELL_PARSE_ATTEMPTS} attempts"
            );
            assert!(
                crate::tools::powershell_read_only_auto_allow(command, true, false),
                "{command:?} is in legacy's read-only class"
            );
            assert!(
                crate::tools::is_read_only_call(
                    "PowerShell",
                    &serde_json::json!({"command": command})
                ),
                "{command:?} must answer the same through is_read_only_call"
            );
            assert_eq!(
                policy.decide_call(&powershell_call(command), &context),
                PermissionDecision::Allow,
                "{command:?} auto-allows through the permission seam"
            );
        }
        for command in [
            "Get-Location; Remove-Item x",
            "Get-Process | Set-Content out.txt",
        ] {
            assert!(
                powershell_parsed_for_test(command).is_some(),
                "the host PowerShell parser is part of the production path; \
                 {command:?} still returned None after {POWERSHELL_PARSE_ATTEMPTS} attempts"
            );
            assert!(
                !crate::tools::powershell_read_only_auto_allow(command, true, false),
                "{command:?} is not read-only"
            );
            assert!(
                !crate::tools::is_read_only_call(
                    "PowerShell",
                    &serde_json::json!({"command": command})
                ),
                "{command:?} must answer the same through is_read_only_call"
            );
            assert_ne!(
                policy.decide_call(&powershell_call(command), &context),
                PermissionDecision::Allow,
                "{command:?} must not ride the read-only auto-allow"
            );
        }
    }

    /// A splice or a destructive command must not ride the read-only
    /// auto-allow. The dangerous removal is the one deny reachable without a
    /// rule; the splice and the ordinary write ask.
    #[test]
    #[cfg(windows)]
    fn powershell_splicing_and_destructive_commands_ask_or_deny() {
        let policy = Permissions::default();
        let context = PermissionContext::default();
        for command in [
            "Get-Process; Remove-Item x",
            "Get-Process | Set-Content out.txt",
            "Get-Process | ForEach-Object { Remove-Item x }",
        ] {
            assert!(
                powershell_parsed_for_test(command).is_some(),
                "the host PowerShell parser is part of the production path; \
                 {command:?} still returned None after {POWERSHELL_PARSE_ATTEMPTS} attempts"
            );
            assert!(
                !crate::tools::powershell_read_only_auto_allow(command, true, false),
                "{command:?} is not read-only"
            );
            assert_eq!(
                policy.decide_call(&powershell_call(command), &context),
                PermissionDecision::NeedsApproval,
                "{command:?} must ask, not auto-allow"
            );
        }
        for command in ["Remove-Item /", "Remove-Item x.txt"] {
            assert!(
                powershell_parsed_for_test(command).is_some(),
                "the host PowerShell parser is part of the production path; \
                 {command:?} still returned None after {POWERSHELL_PARSE_ATTEMPTS} attempts"
            );
        }
        assert_eq!(
            policy.decide_call(&powershell_call("Remove-Item /"), &context),
            PermissionDecision::Deny,
            "the dangerous removal is a deny"
        );
        assert_eq!(
            policy.decide_call(&powershell_call("Remove-Item x.txt"), &context),
            PermissionDecision::NeedsApproval,
            "an ordinary removal asks in the default mode"
        );
    }

    #[test]
    fn file_content_rules_use_wildcard_globs() {
        let context = PermissionContext::default();
        let read = |path: &str| ToolCall {
            id: "id".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": path}),
        };
        let permissions = Permissions::with_tool_filters(Some(["Read(*.md)"]), [] as [&str; 0]);
        assert_eq!(
            permissions.decide_call(&read("docs/README.md"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            permissions.decide_call(&read("docs/README.txt"), &context),
            PermissionDecision::Deny
        );
        let src = Permissions::with_tool_filters(Some(["Read(src/*.rs)"]), [] as [&str; 0]);
        assert_eq!(
            src.decide_call(&read("src/main.rs"), &context),
            PermissionDecision::Allow
        );
    }

    /// The roots the legacy oracle used, so the table below can be compared
    /// row for row against the probe output.
    fn probe_roots() -> FilePathRoots {
        FilePathRoots {
            cwd: "C:/project".into(),
            home: "C:/Users/dev".into(),
            settings_root: "C:/project".into(),
        }
    }

    /// Legacy roots a leading-`/` path pattern at `rootPathForSource(rule.source)`
    /// (`filesystem.ts:746-759`): the project cwd for
    /// `cliArg`/`command`/`session`/`projectSettings`/`localSettings`/
    /// `policySettings`, and `resolve(getClaudeConfigHomeDir())` — `~/.doge` —
    /// for `userSettings` (`settings.ts:239-241`). The policy keeps that source
    /// on the rule, so a single supplied [`FilePathRoots::settings_root`] no
    /// longer erases the user-settings root.
    #[test]
    fn a_leading_slash_path_rule_is_rooted_per_source() {
        let _env = crate::test_support::process_env_guard();
        let _restore = crate::test_support::EnvGuard::remove(&["CLAUDE_CONFIG_DIR"]);
        let context = PermissionContext::default();
        let read = |path: &str| ToolCall {
            id: "id".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": path}),
        };
        let rule = serde_json::json!({"permissions": {"deny": ["Read(/secrets/**)"]}});
        let production_roots = FilePathRoots {
            cwd: "/home/dev/proj".into(),
            home: "/home/dev".into(),
            settings_root: "/home/dev/proj".into(),
        };
        let user = Permissions::default()
            .with_file_roots(production_roots.clone())
            .with_settings_permissions(&rule, PermissionRuleSource::UserSettings);
        assert_eq!(
            user.decide_call(&read("/home/dev/.doge/secrets/aws.key"), &context),
            PermissionDecision::Deny,
            "legacy's userSettings root is ~/.doge, not the project cwd"
        );
        assert_eq!(
            user.decide_call(&read("/home/dev/proj/secrets/aws.key"), &context),
            PermissionDecision::Allow
        );
        assert!(user.denied_rule_matches(
            "Read",
            Some(&serde_json::json!({"file_path": "/home/dev/.doge/secrets/aws.key"})),
            None,
        ));
        // The project-local sources keep legacy's cwd root, unchanged.
        let project = Permissions::default()
            .with_file_roots(production_roots)
            .with_settings_permissions(&rule, PermissionRuleSource::ProjectSettings);
        assert_eq!(
            project.decide_call(&read("/home/dev/proj/secrets/aws.key"), &context),
            PermissionDecision::Deny
        );
        assert_eq!(
            project.decide_call(&read("/home/dev/.doge/secrets/aws.key"), &context),
            PermissionDecision::Allow
        );
    }

    /// The same per-source root reaches the allow and ask buckets, not only
    /// deny: a user-settings `Edit(/notes/**)` grant covers the user home while
    /// the project's write baseline still asks outside it.
    #[test]
    fn a_leading_slash_user_grant_uses_the_user_settings_root() {
        let _env = crate::test_support::process_env_guard();
        let _restore = crate::test_support::EnvGuard::remove(&["CLAUDE_CONFIG_DIR"]);
        let context = PermissionContext::default();
        let edit = |path: &str| ToolCall {
            id: "id".into(),
            name: "Edit".into(),
            input: serde_json::json!({"file_path": path}),
        };
        let rule = serde_json::json!({"permissions": {"allow": ["Edit(/notes/**)"]}});
        let policy = Permissions::default()
            .with_file_roots(FilePathRoots {
                cwd: "/home/dev/proj".into(),
                home: "/home/dev".into(),
                settings_root: "/home/dev/proj".into(),
            })
            .with_settings_permissions(&rule, PermissionRuleSource::UserSettings);
        assert_eq!(
            policy.decide_call(&edit("/home/dev/.doge/notes/a.md"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            policy.decide_call(&edit("/home/dev/proj/notes/a.md"), &context),
            PermissionDecision::NeedsApproval
        );
    }

    /// Regression for the audit-backlog finding (`permissions.rs:4218-4220,4434`):
    /// the SAME rule text written as a project `deny` and a user `allow` used to
    /// collapse to one user-rooted rule, so the project deny stopped covering
    /// project paths.
    ///
    /// Legacy keeps them as two rule OBJECTS with different roots
    /// (`rootPathForSource`, `filesystem.ts:746-759`): a `userSettings`
    /// leading-`/` pattern resolves at `~/.doge`, a `projectSettings` one at the
    /// project cwd. The deny must therefore still cover the project path even
    /// though an identical user-sourced allow exists. The deny-beats-allow
    /// funnel (`decide_rule` step 1a/1c before the grant) is unchanged; what this
    /// pins is that the project instance is evaluated against the project root at
    /// all, i.e. provenance is preserved per bucket instead of merged globally.
    #[test]
    fn project_deny_keeps_its_root_when_a_user_allow_shares_the_text() {
        let _env = crate::test_support::process_env_guard();
        let _restore = crate::test_support::EnvGuard::remove(&["CLAUDE_CONFIG_DIR"]);
        let context = PermissionContext::default();
        let read = |path: &str| ToolCall {
            id: "id".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": path}),
        };
        // `/secrets/**` is leading-slash, so `rootPathForSource` applies and the
        // two sources really do produce different absolute patterns.
        let text = "Read(/secrets/**)";
        let roots = FilePathRoots {
            cwd: "/home/dev/proj".into(),
            home: "/home/dev".into(),
            settings_root: "/home/dev/proj".into(),
        };
        let policy = Permissions::default()
            .with_file_roots(roots)
            .with_permission_rules([
                PermissionRule {
                    source: PermissionRuleSource::ProjectSettings,
                    behavior: PermissionRuleBehavior::Deny,
                    rule: text.to_owned(),
                },
                PermissionRule {
                    source: PermissionRuleSource::UserSettings,
                    behavior: PermissionRuleBehavior::Allow,
                    rule: text.to_owned(),
                },
            ]);

        // Before the fix the project deny was re-rooted to `~/.doge` and this
        // project path fell through to the read baseline (Allow), silently
        // undoing the deny.
        assert_eq!(
            policy.decide_call(&read("/home/dev/proj/secrets/aws.key"), &context),
            PermissionDecision::Deny,
            "the project deny must keep the project root: provenance is per bucket"
        );
        assert!(
            policy.denied_rule_matches(
                "Read",
                Some(&serde_json::json!({"file_path": "/home/dev/proj/secrets/aws.key"})),
                None,
            ),
            "the read-path deny reader must see the project-rooted deny too"
        );

        // The user instance still grants AT ITS OWN ROOT: an allow only ever
        // adds reach, so the user-sourced copy resolves (and permits) under
        // `~/.doge` while the deny keeps covering the project.
        assert_eq!(
            policy.decide_call(&read("/home/dev/.doge/secrets/aws.key"), &context),
            PermissionDecision::Allow,
            "the user-sourced allow still applies under ~/.doge"
        );
        // A path under neither root is untouched by the paired pattern.
        assert_eq!(
            policy.decide_call(&read("/home/dev/proj/config/app.rs"), &context),
            PermissionDecision::Allow
        );
    }

    /// The mirror image: a PROJECT allow and a USER deny with identical text.
    /// Provenance must not collapse the deny to the project root where it would
    /// stop covering `~/.doge`; OR-ing the roots keeps both instances effective
    /// (legacy has both rule objects), and the deny still wins.
    #[test]
    fn user_deny_keeps_its_root_when_a_project_allow_shares_the_text() {
        let _env = crate::test_support::process_env_guard();
        let _restore = crate::test_support::EnvGuard::remove(&["CLAUDE_CONFIG_DIR"]);
        let context = PermissionContext::default();
        let read = |path: &str| ToolCall {
            id: "id".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": path}),
        };
        let text = "Read(/secrets/**)";
        let roots = FilePathRoots {
            cwd: "/home/dev/proj".into(),
            home: "/home/dev".into(),
            settings_root: "/home/dev/proj".into(),
        };
        let policy = Permissions::default()
            .with_file_roots(roots)
            .with_permission_rules([
                PermissionRule {
                    source: PermissionRuleSource::UserSettings,
                    behavior: PermissionRuleBehavior::Deny,
                    rule: text.to_owned(),
                },
                PermissionRule {
                    source: PermissionRuleSource::ProjectSettings,
                    behavior: PermissionRuleBehavior::Allow,
                    rule: text.to_owned(),
                },
            ]);
        assert_eq!(
            policy.decide_call(&read("/home/dev/.doge/secrets/aws.key"), &context),
            PermissionDecision::Deny,
            "the user deny must keep ~/.doge as its root"
        );
        assert_eq!(
            policy.decide_call(&read("/home/dev/proj/secrets/aws.key"), &context),
            PermissionDecision::Allow,
            "the project allow still applies under the project root"
        );
        assert_eq!(
            policy.decide_call(&read("/home/dev/proj/config/app.rs"), &context),
            PermissionDecision::Allow
        );
    }

    /// Differential test: every row is the answer legacy's own
    /// `matchingRuleForInput` gave when run under bun against the real `ignore`
    /// package (`.tmp-rule-probe/probe-table.ts`, legacy code transcribed from
    /// `src/utils/permissions/filesystem.ts:853-917` and `:955-1025`). The Rust
    /// matcher must reproduce the whole table, not a hand-picked subset.
    #[test]
    fn file_rule_matches_the_legacy_ignore_oracle() {
        let roots = probe_roots();
        let cases: &[(&str, &str, bool)] = &[
            // The advertised case: `Read(secrets/**)` over a nested secret.
            ("secrets/**", "C:/project/secrets/aws.key", true),
            (
                "secrets/**",
                "C:/project/secrets/deep/nested/token.txt",
                true,
            ),
            ("secrets/**", "C:/project/config/app.rs", false),
            // An unanchored pattern also matches at depth — `ignore` emits
            // `(?:^|\/)secrets`, so this is legacy's behaviour, not a bug.
            ("secrets/**", "C:/project/deep/secrets/inner.txt", true),
            ("secrets/**", "secrets/aws.key", true),
            ("secrets/**", "src/secrets/aws.key", true),
            // Case-insensitive, both directions (probed; `ignore()` defaults
            // `ignorecase = true`, so this is not Windows-specific).
            ("secrets/**", "C:/project/SECRETS/aws.key", true),
            ("SECRETS/**", "C:/project/secrets/aws.key", true),
            ("secrets/*", "C:/project/secrets/aws.key", true),
            ("secrets/*", "C:/project/secrets/deep/token.txt", true),
            ("secrets", "C:/project/secrets/aws.key", true),
            ("secrets", "C:/project/secrets", true),
            ("other/**", "C:/project/secrets/aws.key", false),
            // A leading `/` anchors, so the deep copy escapes the rule.
            ("/secrets/**", "C:/project/secrets/aws.key", true),
            ("/secrets/**", "C:/project/deep/secrets/x.txt", false),
            // `~/` resolves against home, and only home.
            ("~/.doge/**", "C:/Users/dev/.doge/settings.json", true),
            ("~/.doge/**", "C:/project/.doge/settings.json", false),
            ("src/*.rs", "C:/project/src/main.rs", true),
            ("src/*.rs", "C:/project/nested/src/main.rs", false),
            ("src/**/*.rs", "C:/project/src/a/b/mod.rs", true),
            ("**/secrets/**", "C:/project/a/b/secrets/x.txt", true),
            ("a/**/b", "C:/project/a/x/y/b", true),
            ("a/**/b", "C:/project/a/b", true),
            ("a/**/b", "C:/project/a/xb", false),
            // The `/**` strip leaves a bare `docs`, and gitignore's "this
            // directory and everything in it" makes the directory itself match.
            ("docs/**", "C:/project/docs", true),
            ("logs/", "C:/project/logs/x.txt", true),
            ("logs/", "C:/project/logs", false),
            ("*.md", "C:/project/docs/README.md", true),
            (".env", "C:/project/.env", true),
            (".env", "C:/project/sub/.env", true),
            ("file?.txt", "C:/project/file1.txt", true),
            ("file?.txt", "C:/project/file12.txt", false),
            ("[ab].txt", "C:/project/a.txt", true),
            ("[ab].txt", "C:/project/c.txt", false),
            // A character class after a non-ASCII character. The matcher used
            // to slice its byte string with a CHAR index, so these rules
            // panicked before reaching the class (a 3- or 4-byte character
            // makes `index + 1` land inside it). `ignore` is byte-agnostic
            // here, so the class semantics are the same as the ASCII rows.
            ("中[ab].txt", "C:/project/中a.txt", true),
            ("中[ab].txt", "C:/project/中c.txt", false),
            ("📁[ab].txt", "C:/project/📁b.txt", true),
            ("é[ab].txt", "C:/project/éa.txt", true),
            // Outside the pattern's root, or escaping it, cannot match.
            ("secrets/**", "C:/Users/dev/secrets/x.txt", false),
            ("secrets/**", "../outside/x.txt", false),
            ("secrets/**", "~/secrets/aws.key", false),
            ("secrets/**", "C:/project/secrets/", true),
            // Windows separators: the SUBJECT is converted, the PATTERN is not
            // (legacy converts only `fileAbsolutePath`, `filesystem.ts:963-966`).
            ("secrets/**", "C:\\project\\secrets\\aws.key", true),
            ("secrets\\**", "C:/project/secrets/aws.key", false),
            // A literal segment that looks like a tool name is still a path.
            ("Read/**", "C:/project/Read/x", true),
            ("C:*/secrets/**", "C:/project/secrets/x", false),
            // ROUND 50 (T4). The rows above cover the ordinary spellings; these
            // cover the evasions the higher-level deny test names, and every value
            // is measured against legacy's OWN `matchingRuleForInput` —
            // `.tmp-r50l6-probe/t4-oracle.ts`, run under bun against
            // `src/utils/permissions/filesystem.ts:955`, with cwd overridden to
            // this table's `probe_roots()` cwd and the rule `Read(<pattern>)` from
            // `projectSettings`. Three existing rows were re-measured first
            // (`true`/`true`/`false`) so the harness is known to agree with the
            // table before any new row is trusted.
            //
            // The verbatim and UNC spellings do NOT match at the matcher level.
            // That is legacy's answer, and it is why the deny for those subjects is
            // an `ask` from the suspicious-pattern battery upstream rather than a
            // `deny` from the rule — the pairing pinned by
            // `noncanonical_windows_spellings_cannot_slip_past_a_deny`. A row here
            // claiming `true` would be a fabricated parity claim, and "fixing" the
            // matcher to fold them would move legacy off `ask` onto `deny`.
            ("secrets/**", "\\\\?\\C:\\project\\secrets\\aws.key", false),
            ("secrets/**", "//?/C:/project/secrets/aws.key", false),
            (
                "secrets/**",
                "\\\\?\\C:\\project\\secrets\\deep\\token.txt",
                false,
            ),
            ("secrets/**", "\\\\server\\share\\secrets\\aws.key", false),
            (
                "secrets/**",
                "\\\\?\\UNC\\server\\share\\secrets\\aws.key",
                false,
            ),
            ("secrets/**", "//server/share/secrets/aws.key", false),
            // A verbatim-looking PATTERN is never converted either, so it matches
            // nothing — gitignore reads the backslashes as escapes.
            ("\\\\?\\C:\\**", "C:/project/secrets/aws.key", false),
            ("//?/C:/**", "C:/project/secrets/aws.key", false),
            // 8.3 short names, and the asymmetry that matters: a shortened
            // DIRECTORY segment defeats the relative-path match, a shortened FILE
            // name does not (the directory is what the match is anchored through).
            ("secrets/**", "C:\\project\\SECRI~1\\AWS~1.KEY", false),
            ("secrets/**", "C:/project/SECRI~1/AWS~1.KEY", false),
            ("secrets/**", "C:\\project\\SECRI~1\\aws.key.CON", false),
            ("secrets/**", "C:\\project\\secrets\\AWS~1.KEY", true),
            ("SECRI~1/**", "C:/project/secrets/aws.key", false),
            // Trailing dot and DOS device suffix survive the segment match, because
            // neither changes any directory segment.
            ("secrets/**", "C:\\project\\secrets\\aws.key.", true),
            ("secrets/**", "C:\\project\\secrets\\aws.key.CON", true),
            // Traversal is folded BEFORE the match, so a `..` that round-trips back
            // into the denied directory is still denied — the matcher-level half of
            // what [`lexical_normalize`] does for the symlink walk.
            (
                "secrets/**",
                "C:\\project\\..\\project\\secrets\\aws.key",
                true,
            ),
            ("secrets/**", "C:\\project\\sub\\..\\secrets\\aws.key", true),
            ("secrets/**", "C:/project/sub/../secrets/aws.key", true),
            (
                "secrets/**",
                "C:\\project\\secrets\\..\\secrets\\aws.key",
                true,
            ),
            // ... and a `..` that genuinely leaves the root is not.
            (
                "secrets/**",
                "C:\\project\\..\\outside\\secrets\\aws.key",
                false,
            ),
        ];
        for case @ (pattern, subject, expected) in cases {
            assert_eq!(
                file_rule_matches(pattern, subject, &roots, true),
                *expected,
                "case {case:?} diverges from the legacy oracle"
            );
        }
    }

    /// A `Read(secrets/**)` deny blocks a nested secret path, leaves an
    /// unrelated path on the ordinary baseline, and — the point of the gap —
    /// beats the same pattern written as an allow. The allow rules live in both
    /// buckets a grant can reach (`grant_rules` from settings/`--allowed-tools`,
    /// and the `--tools` restrict list), so each is tried.
    #[test]
    fn path_deny_rule_blocks_a_nested_secret_and_beats_the_same_allow() {
        let roots = probe_roots();
        let context = PermissionContext::default();
        let read = |path: &str| ToolCall {
            id: "id".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": path}),
        };
        let settings = |allow: &[&str], deny: &[&str]| {
            Permissions::default()
                .with_file_roots(roots.clone())
                .with_settings_permissions(
                    &serde_json::json!({
                        "permissions": {"allow": allow, "deny": deny}
                    }),
                    PermissionRuleSource::ProjectSettings,
                )
        };

        let denied = settings(&[], &["Read(secrets/**)"]);
        assert_eq!(
            denied.decide_call(&read("secrets/deep/token.txt"), &context),
            PermissionDecision::Deny,
            "the deny must reach a nested path"
        );
        assert_eq!(
            denied.decide_call(&read("config/app.rs"), &context),
            PermissionDecision::Allow,
            "an unrelated path keeps the read baseline"
        );

        // Same pattern on both sides: deny wins, whichever order they arrive in.
        let both = settings(&["Read(secrets/**)"], &["Read(secrets/**)"]);
        assert_eq!(
            both.decide_call(&read("secrets/deep/token.txt"), &context),
            PermissionDecision::Deny,
            "an identical allow rule must not undo a deny"
        );
        let reversed = Permissions::default()
            .with_file_roots(roots.clone())
            .with_grants(["Read(secrets/**)"])
            .with_permission_rules(permission_rules_from_settings(
                &serde_json::json!({"permissions": {"deny": ["Read(secrets/**)"]}}),
                PermissionRuleSource::UserSettings,
            ));
        assert_eq!(
            reversed.decide_call(&read("secrets/deep/token.txt"), &context),
            PermissionDecision::Deny,
            "a CLI-style grant must not undo a settings deny"
        );

        // The restrict list is the third place an allow can hide; a path rule in
        // it names the tool reachable but still cannot outvote the deny.
        let restricted =
            Permissions::with_tool_filters(Some(["Read(secrets/**)"]), [] as [&str; 0])
                .with_file_roots(roots.clone())
                .with_permission_rules(permission_rules_from_settings(
                    &serde_json::json!({"permissions": {"deny": ["Read(secrets/**)"]}}),
                    PermissionRuleSource::ProjectSettings,
                ));
        assert_eq!(
            restricted.decide_call(&read("secrets/aws.key"), &context),
            PermissionDecision::Deny
        );

        // A grant alone still only grants: the deny-beats-grant rule must not
        // turn the pattern into a restriction over other paths.
        let granted = settings(&["Read(secrets/**)"], &[]);
        assert_eq!(
            granted.decide_call(&read("secrets/aws.key"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            granted.decide_call(&read("config/app.rs"), &context),
            PermissionDecision::Allow,
            "a path grant never denies an unrelated path"
        );
    }

    /// The rule must be evaluated for the tool family legacy routes it to:
    /// `Edit(...)` rules cover `Write`/`NotebookEdit` (one shared
    /// `checkWritePermissionForTool`), and a `Read(...)` deny does NOT reach an
    /// edit. `Glob`/`Grep` keep matching their `pattern` input as a wildcard.
    #[test]
    fn path_rules_follow_the_legacy_tool_families() {
        let roots = probe_roots();
        let context = PermissionContext::default();
        let call = |name: &str, key: &str, path: &str| ToolCall {
            id: "id".into(),
            name: name.into(),
            input: serde_json::json!({ key: path }),
        };
        let policy = Permissions::default()
            .with_file_roots(roots.clone())
            .with_settings_permissions(
                &serde_json::json!({"permissions": {"deny": ["Edit(secrets/**)"]}}),
                PermissionRuleSource::ProjectSettings,
            );
        // Same family: the edit deny reaches Write and NotebookEdit.
        assert_eq!(
            policy.decide_call(&call("Edit", "file_path", "secrets/a.ts"), &context),
            PermissionDecision::Deny
        );
        assert_eq!(
            policy.decide_call(&call("Write", "file_path", "secrets/a.ts"), &context),
            PermissionDecision::Deny
        );
        assert_eq!(
            policy.decide_call(
                &call("NotebookEdit", "notebook_path", "secrets/a.ipynb"),
                &context
            ),
            PermissionDecision::Deny
        );
        // Different family: a read is untouched by an edit deny.
        assert_eq!(
            policy.decide_call(&call("Read", "file_path", "secrets/a.ts"), &context),
            PermissionDecision::Allow
        );
        // Glob/Grep match their pattern string, not a resolved path.
        let glob = Permissions::default()
            .with_file_roots(roots.clone())
            .with_settings_permissions(
                &serde_json::json!({"permissions": {"deny": ["Read(*.pem)"]}}),
                PermissionRuleSource::ProjectSettings,
            );
        assert_eq!(
            glob.decide_call(&call("Read", "file_path", "keys/id.pem"), &context),
            PermissionDecision::Deny
        );
        assert_eq!(
            glob.decide_call(&call("Glob", "pattern", "*.pem"), &context),
            PermissionDecision::Allow,
            "a Read rule must not silently become a Glob rule"
        );
    }

    /// Without `with_file_roots` the file tools keep the pre-existing literal /
    /// wildcard comparison, so wiring this in cannot change any policy that has
    /// not opted in.
    #[test]
    fn unwired_roots_keep_the_previous_literal_behaviour() {
        let context = PermissionContext::default();
        let read = |path: &str| ToolCall {
            id: "id".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": path}),
        };
        let unwired = Permissions::default().with_settings_permissions(
            &serde_json::json!({"permissions": {"deny": ["Read(secrets/**)"]}}),
            PermissionRuleSource::ProjectSettings,
        );
        // Without roots the rule falls back to the raw-string wildcard matcher,
        // where `*` becomes `.*` under dotAll (`match_wildcard_pattern`), so it
        // crosses `/` and a relative `secrets/…` path is blocked. That is the
        // behaviour being preserved, not the fix.
        assert_eq!(
            unwired.decide_call(&read("secrets/deep/token.txt"), &context),
            PermissionDecision::Deny
        );
        // THE GAP: the real matcher compares against an *absolute* path (what
        // the Read tool actually receives), and a raw-string wildcard anchored
        // at `^secrets/` cannot see one. Unwired, `Read(secrets/**)` is inert
        // for every absolute subject.
        assert_eq!(
            unwired.decide_call(&read("C:/project/secrets/aws.key"), &context),
            PermissionDecision::Allow
        );
        // With roots the same absolute subject is blocked — the rule became
        // evaluable instead of advertised-and-inert.
        let wired = unwired.clone().with_file_roots(FilePathRoots {
            cwd: "C:/project".into(),
            home: "C:/Users/dev".into(),
            settings_root: "C:/project".into(),
        });
        assert_eq!(
            wired.decide_call(&read("C:/project/secrets/aws.key"), &context),
            PermissionDecision::Deny
        );
        // A literal path still matches exactly as before.
        let literal = Permissions::default().with_settings_permissions(
            &serde_json::json!({"permissions": {"deny": ["Read(secret.txt)"]}}),
            PermissionRuleSource::ProjectSettings,
        );
        assert_eq!(
            literal.decide_call(&read("secret.txt"), &context),
            PermissionDecision::Deny
        );
        assert_eq!(
            literal.decide_call(&read("other.txt"), &context),
            PermissionDecision::Allow
        );
    }

    /// Windows separators and case, with the split legacy actually has
    /// (probe5: `.tmp-rule-probe/probe5.ts`). Two layers, two rules:
    ///
    /// * Separators: the SUBJECT is converted `\` -> `/` before anything else
    ///   (`matchingRuleForInput`, `filesystem.ts:963-966`), so both separator
    ///   forms behave identically. The PATTERN is used verbatim, so a `\` in a
    ///   rule is a gitignore escape and matches nothing useful.
    /// * Case: the segment the *pattern* names is matched by `ignore()`, whose
    ///   `ignorecase = true` default makes it case-INSENSITIVE
    ///   (node_modules/ignore/index.js:596) — `secrets/**` covers
    ///   `C:/project/SECRETS/aws.key`. But the root prefix is stripped by
    ///   `posix.relative`, which is case-SENSITIVE, and any relative path that
    ///   escapes is skipped (`filesystem.ts:997-1000`). So a differently-cased
    ///   *working-directory* prefix (`C:\PROJECT\...` against a cwd of
    ///   `C:/project`) makes the rule miss entirely. Probed false; asserted
    ///   false. That asymmetry is legacy's, reproduced rather than "fixed".
    #[test]
    fn path_rules_follow_legacy_case_and_separator_layers() {
        let roots = probe_roots();
        // Same separators, same result: both forms reach the rule.
        assert!(file_rule_matches(
            "secrets/**",
            "C:\\project\\secrets\\aws.key",
            &roots,
            true
        ));
        assert!(file_rule_matches(
            "secrets/**",
            "C:/project/secrets/aws.key",
            &roots,
            true
        ));
        // The pattern's own segment is case-insensitive, in both directions.
        assert!(file_rule_matches(
            "secrets/**",
            "C:/project/SECRETS/aws.key",
            &roots,
            true
        ));
        assert!(file_rule_matches(
            "SECRETS/**",
            "C:/project/secrets/aws.key",
            &roots,
            true
        ));
        // The root prefix is case-SENSITIVE: `PROJECT` != `project`, so the
        // subject resolves outside the root and the rule cannot apply at all —
        // even though the tail is a perfect `secrets/aws.key`.
        assert!(!file_rule_matches(
            "secrets/**",
            "C:\\PROJECT\\secrets\\aws.key",
            &roots,
            true
        ));
        assert!(!file_rule_matches(
            "secrets/**",
            "C:/PROJECT/secrets/aws.key",
            &roots,
            true
        ));
        // A `\` inside the PATTERN is gitignore's escape, not a separator:
        // legacy never converts pattern backslashes, so this matches nothing.
        assert!(!file_rule_matches(
            "secrets\\**",
            "C:/project/secrets/aws.key",
            &roots,
            true
        ));
        // The case flag is honoured when a caller asks for a strict match.
        assert!(!file_rule_matches(
            "SECRETS/**",
            "C:/project/secrets/aws.key",
            &roots,
            false
        ));
        assert!(file_rule_matches(
            "SECRETS/**",
            "C:/project/SECRETS/aws.key",
            &roots,
            false
        ));
    }

    /// DEFECT 1 evidence — legacy blocks a UNC subject BEFORE it ever reaches
    /// `matchingRuleForInput`: `checkReadPermissionForTool` returns `ask` for any
    /// path in `getPathsForPermissionCheck(path)` starting with `\\` or `//`
    /// (`filesystem.ts:1050-1064`; `getPathsForPermissionCheck` keeps the subject
    /// verbatim and short-circuits for that same shape, `fsOperations.ts:306-308`).
    /// Ordering is load-bearing and was traced, not assumed: `Read(secrets/**)` is
    /// a CONTENT rule, and step 1a's `toolMatchesRule` refuses any rule with
    /// content (`permissions.ts:243-245`), so that deny is only evaluated inside
    /// step 1c — after the pre-block. Legacy's answer for a UNC subject is
    /// therefore `ask` whether or not a deny rule would have matched.
    #[test]
    fn unc_file_subjects_are_asked_before_any_rule_matches() {
        let roots = probe_roots();
        let context = PermissionContext::default();
        let read = |path: &str| call("Read", serde_json::json!({"file_path": path}));
        let subjects = [
            r"\\server\share\secrets\aws.key",
            "//server/share/secrets/aws.key",
            r"\\192.168.1.1\c$\secrets\aws.key",
            r"\\?\UNC\server\share\secrets\aws.key",
        ];

        // (a) No rule at all: the mode baseline allows every read, so a silent
        // UNC pass-through is the fail-open.
        let bare = Permissions::default().with_file_roots(roots.clone());
        for subject in subjects {
            assert_eq!(
                bare.decide_call(&read(subject), &context).outcome(),
                PermissionOutcome::NeedsApproval,
                "legacy asks for {subject:?} (filesystem.ts:1050-1064); Rust must not allow it"
            );
        }

        // (b) With a deny rule that WOULD match the folded form: legacy still
        // answers ask, never deny, because the pre-block runs first.
        let denied = bare.with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"deny": ["Read(secrets/**)"]}})),
            PermissionRuleSource::ProjectSettings,
        );
        for subject in subjects {
            assert_eq!(
                denied.decide_call(&read(subject), &context).outcome(),
                PermissionOutcome::NeedsApproval,
                "the UNC pre-block must precede the deny matcher for {subject:?}"
            );
        }
    }

    /// DEFECT 2 evidence — a model-supplied subject whose *spelling* is not the
    /// canonical cwd spelling matches zero deny rules, because every rule match
    /// in `decide_rule` hands `content_rule_matches` the raw input
    /// (`:2302`, `:2313`, `:2326`, `:2336`) while only the ROOTS side was
    /// canonicalized (`main.rs:3637-3648`). Legacy's answer for each of these is
    /// `ask` from `hasSuspiciousWindowsPathPattern`
    /// (`filesystem.ts:537-602`, called at `:1068`), which has no Rust port.
    ///
    /// ROUND 50 (T3): the evasion loop used to assert `!= Allow`. That is
    /// fail-open-safe but under-specified — a subject that wrongly collapsed to
    /// `Ask` for the wrong reason, or one a future "helpful" fix turned into
    /// `Deny`, both passed. It now asserts the exact legacy outcome, `Ask`,
    /// measured rather than reasoned:
    /// `.tmp-r50l6-probe/t3-oracle.ts` calls the REAL
    /// `checkReadPermissionForTool` (`src/utils/permissions/filesystem.ts:1030`)
    /// under bun, with cwd overridden to the same `C:\project` this test's
    /// `probe_roots()` uses and `alwaysDenyRules: { projectSettings:
    /// ['Read(secrets/**)'] }`. Every one of the five subjects below returned
    /// `behavior: 'ask'` with `decisionReason.type: 'other'`; the three canonical
    /// controls returned `deny` with `type: 'rule'`. `ask` wins because the
    /// suspicious-pattern loop at `:1066-1079` returns BEFORE the deny loop at
    /// `:1082-1101` — so asserting `Deny` here would be a divergence from legacy in
    /// the fail-closed direction, which this repo counts as a parity failure too.
    #[test]
    fn noncanonical_windows_spellings_cannot_slip_past_a_deny() {
        let roots = probe_roots();
        let context = PermissionContext::default();
        let read = |path: &str| call("Read", serde_json::json!({"file_path": path}));
        let policy = Permissions::default()
            .with_file_roots(roots.clone())
            .with_settings_permissions(
                &settings(serde_json::json!({"permissions": {"deny": ["Read(secrets/**)"]}})),
                PermissionRuleSource::ProjectSettings,
            );
        // Controls: every evasion subject below names the same secret these do.
        let canonical = [
            "C:/project/secrets/aws.key",
            "C:\\project\\secrets\\aws.key",
            "secrets/aws.key",
        ];
        for subject in canonical {
            assert_eq!(
                policy.decide_call(&read(subject), &context).outcome(),
                PermissionOutcome::Deny,
                "control: the canonical spelling {subject:?} is denied"
            );
        }
        // (subject, the legacy branch that fires on it) — both probed.
        let evasions = [
            // Verbatim device path (`\\?\C:\...`): long-path-prefix branch.
            ("\\\\?\\C:\\project\\secrets\\aws.key", "verbatim-prefix"),
            // Same, already POSIX-folded by the caller.
            ("//?/C:/project/secrets/aws.key", "verbatim-prefix"),
            // 8.3 short components: `~\d` branch.
            ("C:\\project\\SECRI~1\\AWS~1.KEY", "8.3-short"),
            // Trailing dot, which Windows strips during resolution.
            ("C:\\project\\secrets\\aws.key.", "trailing-dot"),
            // DOS device-name suffix.
            ("C:\\project\\secrets\\aws.key.CON", "dos-device"),
        ];
        for (subject, branch) in evasions {
            assert_eq!(
                policy.decide_call(&read(subject), &context).outcome(),
                PermissionOutcome::NeedsApproval,
                "{subject:?} (matched by the {branch} branch) must be ASKED, which is \
                 what legacy's real checkReadPermissionForTool returns for it \
                 (.tmp-r50l6-probe/t3-oracle.ts); Allow would mean a deny rule that \
                 never fired, and Deny would mean we ask nothing and simply refuse, \
                 which legacy does not do"
            );
        }
        // The reason `Ask` is the load-bearing answer and not a shrug: with NO deny
        // rule at all these same subjects are still asked, so the ask comes from the
        // spelling, not from the rule. Probed the same way.
        let bare = Permissions::default().with_file_roots(roots.clone());
        for (subject, _) in evasions {
            assert_eq!(
                bare.decide_call(&read(subject), &context).outcome(),
                PermissionOutcome::NeedsApproval,
                "{subject:?} is asked on its own spelling, so the assertion above \
                 cannot be passing because a rule happened to fire"
            );
        }
    }

    /// The matcher-level half of DEFECT 2: a lowercase drive already reaches the
    /// rule because `normalize_posix_path` uppercases it (`:1266-1271`). Pinned so
    /// the fix cannot quietly regress a spelling that was already working.
    #[test]
    fn a_lowercase_drive_still_reaches_the_rule() {
        let roots = probe_roots();
        assert!(file_rule_matches(
            "secrets/**",
            "c:\\project\\secrets\\aws.key",
            &roots,
            true
        ));
    }

    /// The predicate is DETECTION on the raw subject, proven against legacy's own
    /// transcription (`.tmp-w5-probe/predicate.ts`, run under bun): the 8.3 test
    /// `~\d` (`filesystem.ts:556`) fires on `C:\Users\ADMINI~1\...` on BOTH
    /// `windows` and `linux`, and does NOT fire on the long form
    /// `C:\Users\Administrator\...`. So a short-form temp dir is, in legacy too,
    /// a suspicious subject — the fix must NOT be "don't fire on 8.3", that would
    /// be weaker than legacy. What had to change (see the placement test below)
    /// is only WHO overrides the resulting ask.
    ///
    /// This test asserts the predicate itself, in both directions, so a future
    /// "tighten/loosen" edit cannot pass silently: a real short name fires, a real
    /// long name does not.
    #[test]
    fn the_eight_three_predicate_fires_on_short_but_not_long_forms() {
        // platform_windows = true, platform_wsl = false (the branch that fires is
        // the ungated 8.3 test, so the flags do not change these two answers).
        assert!(
            has_suspicious_windows_path_pattern(
                r"C:\Users\ADMINI~1\AppData\Local\Temp\external.txt",
                true,
                false,
            ),
            "legacy fires 8.3-short on ADMINI~1 (filesystem.ts:556) — proving we did not over-narrow it"
        );
        assert!(
            has_suspicious_windows_path_pattern(
                r"C:\Users\ADMINI~1\AppData\Local\Temp\external.txt",
                false,
                false,
            ),
            "the 8.3 test is NOT platform-gated in legacy; it fires on a POSIX build too"
        );
        assert!(
            !has_suspicious_windows_path_pattern(
                r"C:\Users\Administrator\AppData\Local\Temp\external.txt",
                true,
                false,
            ),
            "the long form must NOT fire, or the block would refuse every read on a short-%TEMP% host"
        );
    }

    /// The regression this lane caused and fixed: the READ block's ask is
    /// rescuable by a content-free whole-tool allow, the WRITE block's is not,
    /// and BOTH must still let a legitimate path reach its rule. Four
    /// directions, each a hard `assert_eq!` (no early return, no `#[ignore]`):
    ///
    /// 1. Read + short-form subject + `--allowed-tools Read` (whole-tool grant) →
    ///    ALLOW. Legacy: the read block sets `decisionReason.type:'other'`
    ///    (`filesystem.ts:1073`), the outer pipeline's 1f/1g gates do not return
    ///    on `'other'` (`permissions.ts:1244-1259`), so it falls to step 2b
    ///    `toolAlwaysAllowedRule` (`:1284-1297`) which allows. This is the
    ///    `add_dir_exposes_an_extra_workspace_root_to_tools` case.
    /// 2. Read + verbatim subject + a CONTENT allow `Read(**)` → still NOT
    ///    allowed: a content allow is `matchingRuleForInput` step 8 INSIDE
    ///    `checkReadPermissionForTool` (`filesystem.ts:1160`), behind the block's
    ///    early return at `:1055`/`:1069`, so it cannot rescue. Outcome: ask.
    /// 3. Write + verbatim subject + `Write` whole-tool grant → NOT allowed (ask).
    ///    The write block is `checkPathSafetyForAutoEdit` with
    ///    `decisionReason.type:'safetyCheck'` (`filesystem.ts:1332`), caught at
    ///    1g (`permissions.ts:1255-1259`) and returned before 2b. The asymmetry
    ///    vs direction 1 is the whole point: a fix that rescued both would pass
    ///    this file's tests 1 and 3 wrongly.
    /// 4. The negative control that stops "refuse everything" from hiding: a
    ///    legitimate cwd-relative subject under a deny still DENIES, and the same
    ///    subject under no rule still ALLOWS. If the block over-fired these would
    ///    both become ask and the test would fail.
    #[test]
    fn a_grant_rescues_the_read_block_but_not_the_write_block() {
        let roots = probe_roots();
        let context = PermissionContext::default();
        let read = |path: &str| call("Read", serde_json::json!({"file_path": path}));
        let short_temp = r"C:\Users\ADMINI~1\AppData\Local\Temp\external.txt";
        let verbatim = r"\\?\C:\project\secrets\aws.key";

        // 1. whole-tool Read grant rescues a short-form READ.
        let read_granted = Permissions::default()
            .with_file_roots(roots.clone())
            .with_grants(["Read".to_owned()]);
        assert_eq!(
            read_granted
                .decide_call(&read(short_temp), &context)
                .outcome(),
            PermissionOutcome::Allow,
            "legacy step 2b allows a whole-tool grant over a type:'other' read block"
        );

        // 2. a CONTENT allow does NOT rescue the read block.
        let read_content_allow = Permissions::default()
            .with_file_roots(roots.clone())
            .with_settings_permissions(
                &settings(serde_json::json!({"permissions": {"allow": ["Read(**)"]}})),
                PermissionRuleSource::ProjectSettings,
            );
        assert_eq!(
            read_content_allow
                .decide_call(&read(verbatim), &context)
                .outcome(),
            PermissionOutcome::NeedsApproval,
            "Read(**) is step 8 behind the block (filesystem.ts:1160); it cannot rescue"
        );

        // 3. a whole-tool Write grant does NOT rescue the write (safety) block.
        let write_granted = Permissions::default()
            .with_file_roots(roots.clone())
            .with_grants(["Write".to_owned()]);
        assert_eq!(
            write_granted
                .decide_call(
                    &call("Write", serde_json::json!({"file_path": verbatim})),
                    &context,
                )
                .outcome(),
            PermissionOutcome::NeedsApproval,
            "type:'safetyCheck' returns at 1g (permissions.ts:1255), before the grant at 2b"
        );

        // 4. negative controls — a legitimate path must still obey its rule, and
        //    must still be allowed when no rule speaks. This is the direction that
        //    catches an over-broad block that would deny/ask everything.
        let deny = Permissions::default()
            .with_file_roots(roots.clone())
            .with_settings_permissions(
                &settings(serde_json::json!({"permissions": {"deny": ["Read(secrets/**)"]}})),
                PermissionRuleSource::ProjectSettings,
            );
        assert_eq!(
            deny.decide_call(&read("C:/project/secrets/aws.key"), &context)
                .outcome(),
            PermissionOutcome::Deny,
            "a normal path must still reach and lose to its deny rule"
        );
        assert_eq!(
            deny.decide_call(&read("C:/project/src/main.rs"), &context)
                .outcome(),
            PermissionOutcome::Allow,
            "a normal path outside the deny must still be allowed by the read baseline"
        );
    }

    /// Differential table for [`is_dangerous_file_path_to_auto_edit`]: every
    /// expected value is the boolean legacy's OWN function returned when run
    /// under bun (`.tmp-p3-probe/dangerous.ts` — `isDangerousFilePathToAutoEdit`
    /// and `expandPath` transcribed verbatim from `filesystem.ts:435-488` and
    /// `path.ts:32-85`, with `sep`/`isAbsolute`/`normalize` from `node:path`'s
    /// win32 and posix implementations). Both platform columns are pinned for
    /// every row because the separator semantics differ by platform, and the
    /// direction that a naive port gets wrong is the `false` one: `my.git/config`,
    /// `.gitignore`, `.bashrc.md` and a `.claude/WORKTREES` directory are all
    /// blocked by a prefix or `contains` test and all legal in legacy.
    #[test]
    fn the_dangerous_file_predicate_matches_the_legacy_probe_row_by_row() {
        let windows_roots = probe_roots();
        let linux_roots = FilePathRoots {
            cwd: "/home/dev/proj".into(),
            home: "/home/dev".into(),
            settings_root: "/home/dev/proj".into(),
        };
        // (subject, windows, linux) — probe output, row for row.
        let cases: &[(&str, bool, bool)] = &[
            // Dangerous DIRECTORIES: per-segment equality (`:451-454`).
            (".git/config", true, true),
            (".git", true, true),
            (".vscode/settings.json", true, true),
            (".idea/workspace.xml", true, true),
            (".claude/settings.json", true, true),
            ("sub/.claude/settings.json", true, true),
            (".claude", true, true),
            (r"C:\project\.git\config", true, false),
            ("C:/project/.git/config", true, true),
            // Case-insensitive on both separators and both platforms
            // (`normalizeCaseForComparison`, `:90-92`, `:449`/`:452`).
            (r"C:\project\.GIT\config", true, false),
            (r"C:\project\.Git\CONFIG", true, false),
            // UNC leading shape on the RAW subject, un-gated (`:442-444`).
            (r"\\server\share\plain.txt", true, true),
            ("//server/share/plain.txt", true, true),
            // Home-anchored DANGEROUS_FILES (`:475-485`, final segment only).
            ("~/.bashrc", true, true),
            ("~/.gitconfig", true, true),
            ("~/.claude.json", true, true),
            (".claude.json", true, true),
            (".mcp.json", true, true),
            (".zprofile", true, true),
            (".ripgreprc", true, true),
            // Traversal is folded BEFORE segments are taken (`:436` expandPath),
            // so `src/../.git/config` is a `.git` path and a `..` escape out of a
            // worktree exception is not rescued by that exception.
            ("src/../.git/config", true, true),
            ("a/b/../../.claude/settings.json", true, true),
            (".claude/worktrees/alpha/../../.git/config", true, true),
            (".claude/worktrees/a/.mcp.json", true, true),
            (
                ".claude/worktrees/a/.claude/worktrees/b/.git/config",
                true,
                true,
            ),
            // THE EXCEPTION: `.claude` is skipped only when the NEXT segment is
            // `worktrees` (`:456-468`), and the skip covers that one segment.
            (".claude/worktrees/alpha/src/app.ts", false, false),
            (r"C:\project\.claude\worktrees\alpha\x.txt", false, false),
            (".claude/worktrees", false, false),
            (".claude/WORKTREES/file", false, false),
            (".claude/worktrees/alpha/../x.txt", false, false),
            (".claude/worktreeX/file", true, true),
            (".claude/worktrees/alpha/.claude/settings.json", true, true),
            (".claude/worktrees/alpha/.git/config", true, true),
            (".claude/worktrees/alpha/.bashrc", true, true),
            (".claude/hooks/x.sh", true, true),
            (".claude/skills/foo/SKILL.md", true, true),
            // LOOK-ALIKES that must stay legal — over-blocking is a parity
            // failure too.
            (".gitignore", false, false),
            ("src/.gitignore", false, false),
            (".bashrc.md", false, false),
            ("notes/bashrc", false, false),
            ("my.git/config", false, false),
            ("agit/config", false, false),
            (".gitx/config", false, false),
            (".vscode-oss/settings.json", false, false),
            ("archive/.idea.bak/x", false, false),
            (".claudeignore", false, false),
            ("profile", false, false),
            (".profile.bak", false, false),
            (".mcp.jsonc", false, false),
            ("sub/.mcp.json/x", false, false),
            ("src/main.rs", false, false),
            (r"C:\project\src\main.rs", false, false),
            // Degenerate subjects: `expandPath` answers with the cwd or home
            // itself, so the last segment is `project`/`dev`, never a dangerous
            // name (`path.ts:53-65`).
            ("", false, false),
            ("   ", false, false),
            (".", false, false),
            ("~", false, false),
            // A backslash is a separator only on a Windows host — on POSIX it is
            // an ordinary filename character, so the whole run is ONE segment and
            // matches nothing. This is the row a `\`-folding port gets wrong.
            // Subject restored from `..\.\git\config` (a transcription typo that
            // split `.git` into `.`+`git`): the probe measured `..\.git\config`
            // (`.tmp-p3-probe/table.json:75`), re-confirmed by `.tmp-p5-probe`
            // against the real `expandPath`, which gives `C:\.git\config` →
            // segments `["C:",".git","config"]` → `true`; the typo spelling
            // normalizes to `C:\git\config` → `false` on BOTH platforms,
            // contradicting the `true` this row has always carried.
            (r"..\.git\config", true, false),
            (r"~\src\.bashrc", true, false),
            // Absolute-looking POSIX subjects on a Windows host keep their
            // segments, so the `.git` still shows.
            ("/home/dev/proj/.git/config", true, true),
        ];
        for (subject, windows, linux) in cases {
            let got_windows =
                is_dangerous_file_path_to_auto_edit(subject, Some(&windows_roots), true);
            let got_linux = is_dangerous_file_path_to_auto_edit(subject, Some(&linux_roots), false);
            assert_eq!(
                got_windows, *windows,
                "windows verdict for {subject:?}: legacy probe says {windows}, Rust says {got_windows}"
            );
            assert_eq!(
                got_linux, *linux,
                "linux verdict for {subject:?}: legacy probe says {linux}, Rust says {got_linux}"
            );
        }
    }

    /// The expansion the directory loop runs on is the NATIVE one, and the two
    /// spellings of a literal `~` segment are load-bearing (`path.ts:59-65`):
    /// only an exact `~` or a `~/` prefix reaches the home. Probe rows
    /// `~\\src\\.bashrc` (windows `true` via cwd-join, linux `false` as one
    /// segment) and `~` alone (both `false`) pin all three arms.
    #[test]
    fn the_segment_expansion_matches_native_expand_path() {
        let windows_roots = probe_roots();
        let linux_roots = FilePathRoots {
            cwd: "/home/dev/proj".into(),
            home: "/home/dev".into(),
            settings_root: "/home/dev/proj".into(),
        };
        assert_eq!(
            expand_path_for_segments(r"~\src\.bashrc", &windows_roots, true),
            "C:/project/~/src/.bashrc"
        );
        // Probe-measured: `expandPath("..\.git\config")` on a POSIX host is
        // cwd-joined and leaves the backslashes untouched, so ONE segment.
        // (`path.ts:67-76` folds `\` into `/` only when `getPlatform() ===
        // 'windows'`, via `posixPathToWindowsPath`; there is no unconditional
        // backslash normalisation anywhere in `expandPath`, and `normalize`/
        // `resolve` are the platform-native `node:path` pair — so on POSIX a
        // backslash is an ordinary filename character. The `is_windows` arg of
        // [`expand_path_for_segments`] carries exactly that gate.)
        assert_eq!(
            expand_path_for_segments(r"..\.git\config", &linux_roots, false),
            "/home/dev/proj/..\\.git\\config",
            "a POSIX host must not fold backslashes into separators"
        );
        assert_eq!(
            expand_path_for_segments("~", &linux_roots, false),
            "/home/dev"
        );
        assert_eq!(
            expand_path_for_segments("", &windows_roots, true),
            "C:/project",
            "`expandPath('')` answers with the cwd (`path.ts:53-56`)"
        );
    }

    /// The cwd contributes segments of its own, exactly as it does in legacy
    /// (`:436-437` splits the EXPANDED path): with the session started inside
    /// `~/.claude/plugins/x`, even `src/main.rs` is a dangerous subject. Probe
    /// rows under `cwd=C:\Users\dev\.claude\plugins\x` say `true`; the same
    /// subject from a clean cwd says `false`. A port that only inspected the
    /// relative tail would silently disagree, and a port that "fixed" this by
    /// ignoring the cwd prefix would be WEAKER than legacy.
    #[test]
    fn a_cwd_inside_a_dangerous_directory_taints_every_relative_subject() {
        let inside = FilePathRoots {
            cwd: "C:/Users/dev/.claude/plugins/x".into(),
            home: "C:/Users/dev".into(),
            settings_root: "C:/Users/dev/.claude/plugins/x".into(),
        };
        assert!(
            is_dangerous_file_path_to_auto_edit("src/main.rs", Some(&inside), true),
            "legacy returns true for this row (probe, cwd-under-.claude)"
        );
        // The exception still applies relative to that cwd: the FIRST `.claude`
        // is followed by `plugins`, so the path is dangerous whatever the tail.
        assert!(is_dangerous_file_path_to_auto_edit(
            ".claude/worktrees/alpha/x.txt",
            Some(&inside),
            true
        ));
        // And a clean cwd is unaffected — the direction that stops the rule from
        // degenerating into "block everything".
        assert!(!is_dangerous_file_path_to_auto_edit(
            "src/main.rs",
            Some(&probe_roots()),
            true
        ));
    }

    /// The gate half: this is the safetyCheck class legacy places BEFORE the
    /// allow rules (`filesystem.ts:1302-1338`) and marks bypass-immune
    /// (`permissions.ts:1252-1260`), so neither `acceptEdits`, nor
    /// `bypassPermissions`, nor a whole-tool grant may let it through — while an
    /// ordinary path must keep auto-allowing, or the fix is just a wall.
    #[test]
    fn a_dangerous_write_asks_in_every_auto_mode_and_a_normal_write_does_not() {
        let roots = probe_roots();
        let context = PermissionContext::default();
        let write = |path: &str| call("Write", serde_json::json!({"file_path": path}));
        let dangerous = [
            ".git/config",
            ".claude/settings.json",
            "~/.bashrc",
            ".vscode/settings.json",
            ".idea/workspace.xml",
            ".mcp.json",
            ".gitmodules",
        ];

        for mode in [
            PermissionMode::AcceptEdits,
            PermissionMode::BypassPermissions,
            PermissionMode::Auto,
        ] {
            let granted = Permissions::for_mode(mode)
                .with_file_roots(roots.clone())
                .with_grants(["Write".to_owned(), "Edit".to_owned()]);
            for path in dangerous {
                let subject = write(path);
                let decision = granted.decide_call(&subject, &context);
                assert_eq!(
                    decision.outcome(),
                    PermissionOutcome::NeedsApproval,
                    "{path:?} auto-edited under {mode:?} with a Write grant: legacy forces manual approval (filesystem.ts:1302-1338)"
                );
                // `.claude/settings.json` is caught by the middle
                // `isClaudeConfigFilePath` loop (`:641-650`), which runs before
                // the dangerous-file loop and renders its own sentence; the
                // others reach the sensitive-file text (`:657`).
                let expected = if path == ".claude/settings.json" {
                    format!(
                        "Claude requested permissions to write to {path}, but you haven't granted it yet."
                    )
                } else {
                    format!(
                        "Claude requested permissions to edit {path} which is a sensitive file."
                    )
                };
                assert_eq!(
                    decision.message("Write", Some(&subject.input)),
                    Some(expected),
                    "the path-safety text must be legacy's, verbatim"
                );
            }
            // The same mode must still auto-allow an ordinary path, and must
            // still auto-allow the structural worktree path the exception names.
            for path in [
                "src/main.rs",
                ".gitignore",
                ".claude/worktrees/alpha/src/app.ts",
                "docs/notes.md",
            ] {
                assert_eq!(
                    granted.decide_call(&write(path), &context).outcome(),
                    PermissionOutcome::Allow,
                    "{path:?} was blocked under {mode:?}: the port is over-firing"
                );
            }
        }
    }

    /// The middle `isClaudeConfigFilePath` loop (`filesystem.ts:641-650`) is a
    /// write-only check that the dangerous-directory battery does NOT subsume:
    /// `.codeness` is absent from `DANGEROUS_DIRECTORIES` and `foo.md` from
    /// `DANGEROUS_FILES`, so without the middle loop these writes fell through
    /// to the grant/`acceptEdits` allow. The settings-file arm is covered by the
    /// `.claude/settings.json` row above; this test pins the config-directory
    /// arm, which no other check reaches.
    #[test]
    fn a_project_claude_config_write_asks_even_under_accept_edits() {
        let context = PermissionContext::default();
        let write = |path: &str| call("Write", serde_json::json!({"file_path": path}));
        for mode in [
            PermissionMode::AcceptEdits,
            PermissionMode::BypassPermissions,
            PermissionMode::Auto,
        ] {
            let granted = Permissions::for_mode(mode)
                .with_file_roots(probe_roots())
                .with_grants(["Write".to_owned(), "Edit".to_owned()]);
            for path in [".codeness/agents/reviewer.md", ".codeness/commands/run.md"] {
                let subject = write(path);
                let decision = granted.decide_call(&subject, &context);
                assert_eq!(
                    decision.outcome(),
                    PermissionOutcome::NeedsApproval,
                    "{path:?} was auto-edited under {mode:?}: the config-directory \
                     safety block is missing"
                );
                assert_eq!(
                    decision.message("Write", Some(&subject.input)),
                    Some(format!(
                        "Claude requested permissions to write to {path}, but you haven't granted it yet."
                    )),
                    "the Claude-config text must be legacy's, verbatim \
                     (`filesystem.ts:646`)"
                );
            }
            // The same mode still auto-allows an ordinary project file.
            assert_eq!(
                granted
                    .decide_call(&write("src/main.rs"), &context)
                    .outcome(),
                PermissionOutcome::Allow
            );
        }
    }

    /// The read side must NOT gain this block. Legacy's
    /// `checkReadPermissionForTool` reaches the dangerous-file test only through
    /// step 5's write call, which returns early ONLY on `allow`
    /// (`filesystem.ts:1124-1134`), so the safety `ask` is dropped and step 6's
    /// working-directory allow wins: a `Read` of `.git/config` inside the cwd is
    /// ALLOWED in legacy. Turning that into a prompt would be an over-block this
    /// repo counts as a parity failure, so it is pinned in both directions here.
    #[test]
    fn a_dangerous_read_still_follows_the_legacy_read_pipeline() {
        let roots = probe_roots();
        let context = PermissionContext::default();
        let read = |path: &str| call("Read", serde_json::json!({"file_path": path}));
        let policy = Permissions::default()
            .with_file_roots(roots.clone())
            .with_settings_permissions(
                &settings(serde_json::json!({"permissions": {
                    "allow": ["Read(**)"],
                    "deny": ["Read(secrets/**)"]
                }})),
                PermissionRuleSource::ProjectSettings,
            );
        assert_eq!(
            policy.decide_call(&read(".git/config"), &context).outcome(),
            PermissionOutcome::Allow,
            "legacy allows a dangerous-path READ in the working dir; only the WRITE is protected"
        );
        // A read deny rule still bites a dangerous path, because the read path
        // never consults the dangerous-file battery at all.
        assert_eq!(
            policy
                .decide_call(&read("C:/project/secrets/aws.key"), &context)
                .outcome(),
            PermissionOutcome::Deny,
            "the read deny must not be displaced by the new write-side block"
        );
    }

    /// Ordering, not just outcome: legacy puts the safety block BEHIND the write
    /// deny rules (`filesystem.ts:1219-1239` then `:1302-1338`) and AHEAD of the
    /// ask rules and the acceptEdits allow. So `Edit(.git/**)` deny still wins
    /// over the ask, and an explicit ask rule is displaced by it.
    #[test]
    fn the_dangerous_write_block_keeps_its_legacy_neighbours() {
        let roots = probe_roots();
        let context = PermissionContext::default();
        let write = |path: &str| call("Write", serde_json::json!({"file_path": path}));
        let denied = Permissions::for_mode(PermissionMode::AcceptEdits)
            .with_file_roots(roots.clone())
            .with_settings_permissions(
                &settings(serde_json::json!({"permissions": {
                    "deny": ["Edit(.git/**)"],
                    "ask": ["Edit(src/**)"]
                }})),
                PermissionRuleSource::ProjectSettings,
            );
        assert_eq!(
            denied
                .decide_call(&write(".git/config"), &context)
                .outcome(),
            PermissionOutcome::Deny,
            "the write deny rules run first (`filesystem.ts:1219-1239`)"
        );
        let asked = Permissions::for_mode(PermissionMode::AcceptEdits)
            .with_file_roots(roots)
            .with_permission_rules([PermissionRule {
                source: PermissionRuleSource::LocalSettings,
                behavior: PermissionRuleBehavior::Ask,
                rule: "Edit(.git/**)".to_owned(),
            }]);
        let decision = asked.decide_call(&write(".git/config"), &context);
        assert_eq!(decision.outcome(), PermissionOutcome::NeedsApproval);
        assert!(
            matches!(decision.reason(), Some(DecisionReason::PathSafety(_))),
            "an ask RULE must not be reported as the reason when the safety block fired: {:?}",
            decision.reason()
        );
    }

    /// The path helpers themselves: subject expansion mirrors `expandPath` and
    /// the pattern/root split mirrors `patternWithRoot`.
    #[test]
    fn path_rule_roots_expand_like_legacy() {
        let roots = probe_roots();
        assert_eq!(
            expand_path_for_rule("secrets/a.txt", &roots),
            "C:/project/secrets/a.txt"
        );
        assert_eq!(
            expand_path_for_rule("~/a.txt", &roots),
            "C:/Users/dev/a.txt"
        );
        assert_eq!(expand_path_for_rule("~", &roots), "C:/Users/dev");
        assert_eq!(
            expand_path_for_rule("C:\\project\\a\\..\\b.txt", &roots),
            "C:/project/b.txt"
        );
        // `//c/...` is a POSIX-style drive path on Windows
        // (`filesystem.ts:864-887`), so the drive becomes the root.
        assert!(file_rule_matches(
            "//c/secrets/**",
            "C:/secrets/a.txt",
            &roots,
            true
        ));
        assert!(!file_rule_matches(
            "//c/secrets/**",
            "D:/secrets/a.txt",
            &roots,
            true
        ));
    }

    /// COVERAGE HOLE PIN (round 50, T1). `strip_verbatim_prefix` had no test at all:
    /// a controlled mutation that dropped the `\\` re-attachment in the `\\?\UNC\`
    /// arm turned ZERO tests red, because on this host `fs::canonicalize` only ever
    /// yields `\\?\C:\…` and never `\\?\UNC\…` (a real share is refused upstream by
    /// the UNC pre-block before the strip is reached). So no end-to-end test can pin
    /// that arm here, and it is pinned as a unit table instead — the same shape
    /// `commit_attribution.rs:2453` uses for its `strip_verbatim` twin.
    ///
    /// `platform_windows` is exercised in BOTH directions so the arm cannot be
    /// quietly dead: `true` runs the Windows mapping, `false` must leave every
    /// spelling — including a POSIX-shaped one that merely LOOKS like a verbatim
    /// UNC — untouched. `lexical_normalize`'s counterpart is pinned two tests below.
    #[test]
    fn strip_verbatim_prefix_maps_the_unc_arm_back_to_a_share() {
        // The arm the mutation attacked: a UNC verbatim target must come back as a
        // share path, because the rest of this module (and the UNC pre-block)
        // reason in `\\server\share` form. Dropping the `\\` would hand the matcher
        // a drive-relative-looking `server\share\a` instead.
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\a".into(), true),
            PathBuf::from(r"\\server\share\a")
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share".into(), true),
            PathBuf::from(r"\\server\share")
        );
        // The ordinary drive form, which is what this host actually produces.
        assert_eq!(
            strip_verbatim_prefix(r"\\?\C:\project\secrets\aws.key".into(), true),
            PathBuf::from(r"C:\project\secrets\aws.key")
        );
        // Untouched on a Windows host: neither prefix present.
        assert_eq!(
            strip_verbatim_prefix(r"C:\project\secrets\aws.key".into(), true),
            PathBuf::from(r"C:\project\secrets\aws.key")
        );
        // `\\.\` (device, not verbatim) is NOT stripped — legacy's
        // `hasSuspiciousWindowsPathPattern` treats it as suspicious and this
        // function only undoes `realpathSync`'s own prefix.
        assert_eq!(
            strip_verbatim_prefix(r"\\.\C:\x".into(), true),
            PathBuf::from(r"\\.\C:\x")
        );
        // A POSIX host never saw a verbatim path, so nothing is rewritten — and
        // this must hold for a string that WOULD match on Windows, which is the
        // direction a `cfg!`-gated body silently gets right for the wrong reason.
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\a".into(), false),
            PathBuf::from(r"\\?\UNC\server\share\a")
        );
        assert_eq!(
            strip_verbatim_prefix("/tmp/a.ts".into(), false),
            PathBuf::from("/tmp/a.ts")
        );
        assert_eq!(
            strip_verbatim_prefix("/tmp/a.ts".into(), true),
            PathBuf::from("/tmp/a.ts")
        );
    }

    /// Fold a path's separators so a POSIX-spelled expectation compares correctly on
    /// a Windows host (`PathBuf::push` rejoins with `\` there). Used only by the two
    /// unit pins below.
    fn flat(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    /// COVERAGE HOLE PIN (round 50, T1). The companion unit pin for
    /// [`lexical_normalize`], whose `Component::ParentDir` arm was also unmutated-
    /// red: deleting `out.pop();` cost ZERO tests. Reachability is the reason —
    /// `lexical_normalize` is called only at `:1772` inside the symlink walk, and
    /// the one test that walks it uses a LIVE symlink, where the final
    /// `canonicalize` at `:1781` recovers the truth regardless. This table pins the
    /// collapse itself, on every platform, for both separator spellings of the
    /// shapes the walk actually feeds it.
    #[test]
    fn lexical_normalize_collapses_traversal_before_the_rule_matcher_sees_it() {
        // Pure-POSIX rows: a backslash is an ordinary filename character on a POSIX
        // host, so only `/`-spelled paths behave identically on both platforms.
        // These alone catch the mutation anywhere.
        assert_eq!(
            flat(&lexical_normalize(PathBuf::from(
                "/home/dev/project/sub/../secrets/aws.key"
            ))),
            "/home/dev/project/secrets/aws.key",
            "a `..` that lands back where it started must be collapsed, or the path \
             handed to the matcher names a file that does not exist and the deny misses"
        );
        assert_eq!(
            flat(&lexical_normalize(PathBuf::from(
                "/home/dev/project/sub/../../outside/x.key"
            ))),
            "/home/dev/outside/x.key",
            "a `..` that ESCAPES the denied directory is still collapsed, so the \
             escape stays visible to the matcher instead of evaporating"
        );
        assert_eq!(
            flat(&lexical_normalize(PathBuf::from(
                "/home/dev/./project/./a.txt"
            ))),
            "/home/dev/project/a.txt",
            "`.` components are dropped, not kept as empty segments"
        );
        // The mutation's tell on the shared spelling: without the pop, `sub`
        // survives and the result is a path that does not exist.
        assert_ne!(
            flat(&lexical_normalize(PathBuf::from(
                "/home/dev/project/sub/../secrets/aws.key"
            ))),
            "/home/dev/project/sub/secrets/aws.key"
        );
        // `..` past the root cannot escape upwards: the pop stops at the root.
        assert_eq!(flat(&lexical_normalize(PathBuf::from("/a/../../b"))), "/b");

        // Windows-spelled rows. A drive prefix and a verbatim prefix are each ONE
        // component, so the collapse cannot eat them.
        assert_eq!(
            flat(&lexical_normalize(PathBuf::from(
                r"C:\project\sub\..\secrets\aws.key"
            ))),
            "C:/project/secrets/aws.key"
        );
        assert_eq!(
            flat(&lexical_normalize(PathBuf::from(
                r"C:\project\sub\..\..\outside\x.key"
            ))),
            "C:/outside/x.key"
        );
        // What `fs::canonicalize` yields on this host, and therefore what the
        // symlink walk can carry into this function.
        assert_eq!(
            flat(&lexical_normalize(PathBuf::from(
                r"\\?\C:\project\sub\..\secrets\aws.key"
            ))),
            "//?/C:/project/secrets/aws.key"
        );
        assert_eq!(
            flat(&lexical_normalize(PathBuf::from(
                r"\\?\C:\project\..\outside\secrets\aws.key"
            ))),
            "//?/C:/outside/secrets/aws.key"
        );
        assert_ne!(
            flat(&lexical_normalize(PathBuf::from(
                r"\\?\C:\project\sub\..\secrets\aws.key"
            ))),
            "//?/C:/project/sub/secrets/aws.key"
        );
    }

    /// Create a file symlink or PANIC with the OS reason. This replaces
    /// `create_file_symlink_or_skip`, which returned a bool and let its one
    /// consumer `return` early while still reporting green — the mechanism by which
    /// the [`lexical_normalize`] `..` arm lost its coverage (it is only reachable
    /// THROUGH a symlink, so a host that quietly skips link creation shows a passing
    /// suite with a completely untested arm). A test that can silently do nothing is
    /// a test that does nothing. Probed on this host (see
    /// `.loop/r50-lanes/LANE-6-perm-tests.md`): `symlink_file` returns `Ok` and
    /// `SeCreateSymbolicLinkPrivilege` is enabled, so the panic arm is not taken
    /// here — the loudness is for every other host, not decoration.
    fn create_file_symlink_or_panic(target: &Path, link: &Path) {
        // `test_support::symlink_file` retries the transient
        // `ERROR_PRIVILEGE_NOT_HELD` (1314) this host reports intermittently under
        // a full `--all-targets` run, and panics with both paths on a real
        // failure — which is the loudness this helper requires.
        crate::test_support::symlink_file(target, link);
    }

    /// COVERAGE HOLE PIN (round 50, T1+T2) — the end-to-end half of the
    /// `lexical_normalize` pin above, and the reason it exists: a LIVE symlink
    /// cannot pin that arm, because the final `fs::canonicalize` at `:1781`
    /// recovers the real target independently of the walk. Only a DANGLING link
    /// leaves [`lexical_normalize`]'s output as the single spelling the matcher
    /// ever sees, which is also precisely the dangerous case: writing a new file
    /// "into `secrets`" through a link whose stored target says `..\..\secrets`.
    ///
    /// The deny rule is ANCHORED (`/secrets/**`) on purpose. Unanchored
    /// (`secrets/**`) it matches at any depth — see the oracle table row
    /// `("secrets/**", "C:/project/deep/secrets/inner.txt", true)` — and so would
    /// ALSO match the un-collapsed `linkdir/secrets/new.key`, making this test pass
    /// under the mutation. Anchored, the collapsed spelling matches and the
    /// un-collapsed one misses, so deleting `out.pop();` turns THIS red.
    #[test]
    fn a_dangling_relative_symlink_with_dotdot_still_reaches_an_anchored_deny() {
        let dir = tempfile::Builder::new()
            .prefix("r50l6-dotdot-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .expect("tempdir");
        let project = dir.path().join("project");
        std::fs::create_dir_all(project.join("linkdir")).expect("linkdir");
        std::fs::create_dir_all(project.join("secrets")).expect("secrets");

        // The link's stored target traverses out of `linkdir` and back into
        // `secrets`, and the FILE does not exist yet — a new-file write. One `..`
        // because `linkdir` is exactly one level below `project`; the collapsed
        // result is `project\secrets\new.key` and the un-collapsed result is
        // `project\linkdir\secrets\new.key`.
        let stored_target = r"..\secrets\new.key";
        let link = project.join("linkdir").join("roundtrip.key");
        create_file_symlink_or_panic(Path::new(stored_target), &link);
        assert!(
            !link.exists(),
            "the link must stay dangling for this to pin the walk, not canonicalize"
        );

        let roots =
            FilePathRoots::new(Some(&project), Some(&project), Some(&project)).expect("roots");
        let link_text = link.to_string_lossy().into_owned();

        // The walk has to produce the collapsed spelling, and must not produce the
        // un-collapsed one.
        let paths = permission_check_paths(&link_text, &roots);
        let collapsed = project.join("secrets").join("new.key");
        let un_collapsed = project.join("linkdir").join("secrets").join("new.key");
        assert!(
            paths
                .iter()
                .any(|path| same_path_text(path, &collapsed.to_string_lossy())),
            "the `..`-collapsed target is missing from {paths:?}"
        );
        assert!(
            !paths
                .iter()
                .any(|path| same_path_text(path, &un_collapsed.to_string_lossy())),
            "an un-collapsed {un_collapsed:?} reached the check list: the `..` was \
             never popped, so this spelling matches no rule. paths={paths:?}"
        );

        let input = serde_json::json!({ "file_path": link_text });
        let deny = |rule: &str| {
            Permissions::for_mode(PermissionMode::Default)
                .with_file_roots(roots.clone())
                .with_permission_rules([PermissionRule {
                    source: PermissionRuleSource::LocalSettings,
                    behavior: PermissionRuleBehavior::Deny,
                    rule: rule.to_owned(),
                }])
        };
        let decision = deny("Edit(/secrets/**)").decide_call(
            &ToolCall {
                id: "id".into(),
                name: "Edit".into(),
                input: input.clone(),
            },
            &PermissionContext::default(),
        );
        assert_eq!(
            decision.outcome(),
            PermissionOutcome::Deny,
            "a traversal-in-symlink write into an anchored deny directory must be \
             denied, got {decision:?}"
        );

        // Direction control: the same link, denied only on a directory it does NOT
        // traverse into, must not be denied. Without this, a block that refused
        // every symlink would pass the assertion above for the wrong reason.
        let unrelated = deny("Edit(/other/**)").decide_call(
            &ToolCall {
                id: "id".into(),
                name: "Edit".into(),
                input,
            },
            &PermissionContext::default(),
        );
        assert_ne!(
            unrelated.outcome(),
            PermissionOutcome::Deny,
            "an unrelated anchored deny must not fire on this link: {unrelated:?}"
        );
    }

    /// Legacy checks the symlink chain in BOTH places: `checkPathSafetyForAutoEdit`
    /// loops `pathsToCheck` (`filesystem.ts:630-661`) and the content matchers loop
    /// them before each deny/allow (`:1084`, `:1221`). A write to `innocent.txt`
    /// that points into `.git/config` must therefore hit the dangerous-file block,
    /// and an `Edit(.git/config)` deny must block the link, not just the target.
    #[test]
    fn symlink_targets_participate_in_safety_and_rule_decisions() {
        // Not the OS temp dir: on this host it is spelled `ADMINI~1`, which is
        // itself an 8.3 shape and would fire the suspicious-pattern branch
        // before the dangerous-file branch this test is about.
        let dir = tempfile::Builder::new()
            .prefix("r40-symlink-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .expect("tempdir");
        let git_dir = dir.path().join(".git");
        std::fs::create_dir_all(&git_dir).expect("git dir");
        let target = git_dir.join("config");
        std::fs::write(&target, "[core]").expect("target");
        let link = dir.path().join("innocent.txt");
        // ROUND 50 (T2): this used to be
        // `if !create_file_symlink_or_skip(..) { eprintln!(..); return; }`, i.e. a
        // capability skip that REPORTED GREEN. That is how the `lexical_normalize`
        // `..` arm lost its coverage, so the helper is gone and the link creation
        // now panics with the OS error if a host cannot make symlinks. Decided
        // against a skip because this is a security test whose whole subject is
        // link resolution: a green run that asserted nothing is exactly the false
        // assurance the deny path must not get. Probed on this host:
        // `symlink_file` returns `Ok` and `SeCreateSymbolicLinkPrivilege` is
        // enabled, so the panic arm is not taken here either.
        create_file_symlink_or_panic(&target, &link);

        let roots = FilePathRoots::new(Some(dir.path()), Some(dir.path()), Some(dir.path()))
            .expect("roots");
        let link_text = link.to_string_lossy().into_owned();
        let target_text = target.to_string_lossy().into_owned();

        let paths = permission_check_paths(&link_text, &roots);
        assert!(
            paths.iter().any(|path| same_path_text(path, &target_text)),
            "resolved target missing from {paths:?}"
        );

        let input = serde_json::json!({ "file_path": link_text });
        let block = file_subject_path_safety_block("Edit", Some(&input), Some(&roots));
        assert!(
            matches!(
                block,
                Some(PathSafetyBlock {
                    pattern: PathSafetyPattern::DangerousFile,
                    ..
                })
            ),
            "write through a link into .git must be a dangerous-file block, got {block:?}"
        );

        let deny = Permissions::for_mode(PermissionMode::Default)
            .with_file_roots(roots)
            .with_permission_rules([PermissionRule {
                source: PermissionRuleSource::LocalSettings,
                behavior: PermissionRuleBehavior::Deny,
                rule: "Edit(.git/config)".to_owned(),
            }]);
        let call = ToolCall {
            id: "id".into(),
            name: "Edit".into(),
            input,
        };
        let decision = deny.decide_call(&call, &PermissionContext::default());
        assert_eq!(decision.outcome(), PermissionOutcome::Deny, "{decision:?}");
    }

    #[test]
    fn permission_request_messages_reproduce_legacy_texts() {
        assert_eq!(
            create_permission_request_message("Bash", None),
            "Claude requested permissions to use Bash, but you haven't granted it yet."
        );
        assert_eq!(
            create_permission_request_message(
                "Bash",
                Some(PermissionRequestReason::Rule {
                    tool_name: "Bash",
                    rule_content: Some(r#"python -c "print(1)""#),
                    source: PermissionRuleSource::LocalSettings,
                })
            ),
            r#"Permission rule 'Bash(python -c "print\(1\)")' from project local settings requires approval for this Bash command"#
        );
        assert_eq!(
            create_permission_request_message(
                "Edit",
                Some(PermissionRequestReason::Mode {
                    mode: PermissionMode::Plan
                })
            ),
            "Current permission mode (Plan Mode) requires approval for this Edit command"
        );
        assert_eq!(
            create_permission_request_message(
                "Bash",
                Some(PermissionRequestReason::Hook {
                    hook_name: "lint",
                    reason: None
                })
            ),
            "Hook 'lint' requires approval for this Bash command"
        );
        assert_eq!(
            create_permission_request_message(
                "Bash",
                Some(PermissionRequestReason::Hook {
                    hook_name: "lint",
                    reason: Some("no")
                })
            ),
            "Hook 'lint' blocked this action: no"
        );
        assert_eq!(
            create_permission_request_message(
                "Read",
                Some(PermissionRequestReason::Other(
                    "Path is outside allowed working directories"
                ))
            ),
            "Path is outside allowed working directories"
        );
        assert_eq!(
            webfetch_deny_message("domain:example.com"),
            "WebFetch denied access to domain:example.com."
        );
        assert_eq!(
            SKILL_DENY_MESSAGE,
            "Skill execution blocked by permission rules"
        );
        assert_eq!(skill_ask_message("commit"), "Execute skill: commit");
        assert_eq!(
            tool_denied_message("Write"),
            "Permission to use Write has been denied."
        );
    }

    #[test]
    fn mode_titles_and_rule_source_names_match_legacy() {
        assert_eq!(permission_mode_title(PermissionMode::Default), "Default");
        assert_eq!(permission_mode_title(PermissionMode::Plan), "Plan Mode");
        assert_eq!(
            permission_mode_title(PermissionMode::AcceptEdits),
            "Accept edits"
        );
        assert_eq!(
            permission_mode_title(PermissionMode::BypassPermissions),
            "Bypass Permissions"
        );
        assert_eq!(permission_mode_title(PermissionMode::DontAsk), "Don't Ask");
        assert_eq!(permission_mode_title(PermissionMode::Auto), "Auto mode");
        assert_eq!(
            permission_rule_source_display_string(PermissionRuleSource::UserSettings),
            "user settings"
        );
        assert_eq!(
            permission_rule_source_display_string(PermissionRuleSource::ProjectSettings),
            "shared project settings"
        );
        assert_eq!(
            permission_rule_source_display_string(PermissionRuleSource::FlagSettings),
            "command line arguments"
        );
        assert_eq!(
            permission_rule_source_display_string(PermissionRuleSource::PolicySettings),
            "enterprise managed settings"
        );
        assert_eq!(
            permission_rule_source_display_string(PermissionRuleSource::CliArg),
            "CLI argument"
        );
        assert_eq!(
            permission_rule_source_display_string(PermissionRuleSource::Command),
            "command configuration"
        );
        assert_eq!(
            permission_rule_source_display_string(PermissionRuleSource::Session),
            "current session"
        );
        assert_eq!(PermissionRuleSource::ALL.len(), 8);
    }

    #[test]
    fn mcp_server_rules_match_only_registered_tools() {
        let mut policy =
            Permissions::with_tool_filters(Some(["mcp__fixture"]), ["mcp__fixture__delete"]);
        policy.register_tools([
            "mcp__fixture__list",
            "mcp__fixture__delete",
            "mcp__other__list",
        ]);
        let call = |name: &str| ToolCall {
            id: "id".into(),
            name: name.into(),
            input: serde_json::json!({}),
        };
        let context = PermissionContext::default();
        assert_eq!(
            policy.decide_call(&call("mcp__fixture__list"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            policy.decide_call(&call("mcp__fixture__delete"), &context),
            PermissionDecision::Deny
        );
        assert_eq!(
            policy.decide_call(&call("mcp__other__list"), &context),
            PermissionDecision::Deny
        );
        assert_eq!(
            policy.decide_call(&call("mcp__fixture__missing"), &context),
            PermissionDecision::Unknown
        );
        let active = ["mcp__fixture__list".to_string()].into_iter().collect();
        assert!(validate_rule("mcp__fixture", &active).is_ok());
        assert!(validate_rule("mcp__fixture__*", &active).is_ok());
        assert!(validate_rule("Bash(git:*)", &active).is_err());
    }

    /// The MCP-family carrier matrix (`crate::mcp::mcp_family_tool_permission`):
    /// per-server tools passthrough, `McpAuth` and the two resource family
    /// tools — which take the `buildTool` allow default — allow outright.
    #[test]
    fn mcp_family_permissions_follow_their_legacy_check_permissions() {
        use crate::mcp::{
            LIST_MCP_RESOURCES_TOOL_NAME, MCP_TOOL_PERMISSION_MESSAGE, READ_MCP_RESOURCE_TOOL_NAME,
        };
        let mut policy = Permissions::default();
        policy.register_tools([
            "mcp__srv__t",
            "mcp__srv__authenticate",
            LIST_MCP_RESOURCES_TOOL_NAME,
            READ_MCP_RESOURCE_TOOL_NAME,
        ]);
        let context = PermissionContext::default();
        let decide = |name: &str| {
            policy.decide_call(
                &ToolCall {
                    id: "id".into(),
                    name: name.into(),
                    input: serde_json::json!({}),
                },
                &context,
            )
        };
        for allowed in [
            "mcp__srv__authenticate",
            LIST_MCP_RESOURCES_TOOL_NAME,
            READ_MCP_RESOURCE_TOOL_NAME,
        ] {
            let verdict = decide(allowed);
            assert_eq!(verdict, PermissionDecision::Allow, "{allowed}");
            assert_eq!(verdict.reason(), None, "{allowed}");
        }
        let verdict = decide("mcp__srv__t");
        assert_eq!(verdict, PermissionDecision::NeedsApproval);
        assert_eq!(
            verdict.reason(),
            Some(DecisionReason::McpPassthrough(MCP_TOOL_PERMISSION_MESSAGE))
        );
        // Rules still win ahead of the carrier: a deny rule denies and a grant
        // allows (`permissions.ts:1078-1110`).
        let mut denied = Permissions::with_tool_filters(None::<[&str; 0]>, ["mcp__srv__t"])
            .with_grants([LIST_MCP_RESOURCES_TOOL_NAME]);
        denied.register_tools(["mcp__srv__t", LIST_MCP_RESOURCES_TOOL_NAME]);
        assert_eq!(
            denied.decide_call(
                &ToolCall {
                    id: "d".into(),
                    name: "mcp__srv__t".into(),
                    input: serde_json::json!({}),
                },
                &context
            ),
            PermissionDecision::Deny
        );
        assert_eq!(
            denied.decide_call(
                &ToolCall {
                    id: "g".into(),
                    name: LIST_MCP_RESOURCES_TOOL_NAME.into(),
                    input: serde_json::json!({}),
                },
                &context
            ),
            PermissionDecision::Allow
        );
    }

    #[test]
    fn applying_a_non_plan_mode_clears_only_automatic_plan_denials() {
        let write = ToolCall {
            id: "mode-write".into(),
            name: "Write".into(),
            input: serde_json::json!({"file_path":"x","content":"y"}),
        };
        let context = PermissionContext::default();
        let mut policy = Permissions::default();
        policy.enable_plan_mode();
        assert_eq!(
            policy.decide_call(&write, &context),
            PermissionDecision::Deny
        );
        policy.apply_mode(PermissionMode::AcceptEdits);
        assert!(!policy.plan_mode());
        assert_eq!(
            policy.decide_call(&write, &context),
            PermissionDecision::Allow
        );
        let mut denied = Permissions::with_tool_filters(None::<[&str; 0]>, ["Write"]);
        denied.enable_plan_mode();
        denied.apply_mode(PermissionMode::BypassPermissions);
        assert!(!denied.plan_mode());
        assert_eq!(
            denied.decide_call(&write, &context),
            PermissionDecision::Deny
        );
    }

    #[test]
    fn leaving_plan_mode_preserves_user_deny_rules() {
        let mut policy = Permissions::with_tool_filters(None::<[&str; 0]>, ["Write", "Bash(pwd)"]);
        let context = PermissionContext::default();
        let write = ToolCall {
            id: "w".into(),
            name: "Write".into(),
            input: serde_json::json!({"file_path": "x", "content": "y"}),
        };
        assert_eq!(
            policy.decide_call(&write, &context),
            PermissionDecision::Deny
        );
        policy.enable_plan_mode();
        assert_eq!(
            policy.decide_call(&write, &context),
            PermissionDecision::Deny
        );
        let expected_plan_denials = BUILTIN_TOOL_NAMES.len() - PLAN_MODE_ALLOWED.len();
        assert!(
            policy
                .summary()
                .contains(&format!("plan denials: {expected_plan_denials}")),
            "{}",
            policy.summary()
        );
        policy.exit_plan_mode(PermissionMode::Default);
        // The plan-mode denials are gone, but the user's rules are not.
        assert_eq!(
            policy.decide_call(&write, &context),
            PermissionDecision::Deny
        );
        assert!(policy.summary().contains("plan denials: 0"));
        let pwd = ToolCall {
            id: "b".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "pwd"}),
        };
        assert_eq!(policy.decide_call(&pwd, &context), PermissionDecision::Deny);
    }

    #[test]
    fn dont_ask_mode_denies_instead_of_prompting() {
        let policy = Permissions::for_mode(PermissionMode::DontAsk);
        assert!(policy.dont_ask());
        let context = PermissionContext::default();
        assert_eq!(policy.decide("Read", &context), PermissionDecision::Allow);
        // Tools that would prompt (Write, Bash, WebFetch, ExitPlanMode) are denied.
        for denied in ["Write", "Bash", "WebFetch", "ExitPlanMode", "Skill"] {
            assert_eq!(
                policy.decide(denied, &context),
                PermissionDecision::Deny,
                "{denied}"
            );
        }
        // An explicit allow rule still wins over don't-ask's implicit denial.
        let allowed = Permissions::for_mode(PermissionMode::DontAsk)
            .with_overrides([("WebFetch".to_string(), Decision::Allow)]);
        assert_eq!(
            allowed.decide("WebFetch", &context),
            PermissionDecision::Allow
        );
        assert!(policy.summary().contains("dont ask: true"));
        assert!(dont_ask_reject_message("Bash").starts_with(
            "Permission to use Bash has been denied because Claude Code is running in don't ask mode."
        ));
        assert!(
            auto_reject_message("Write").starts_with("Permission to use Write has been denied.")
        );
    }

    #[test]
    fn mode_parsing_accepts_cli_aliases() {
        assert_eq!(
            PermissionMode::parse("accept-edits"),
            Some(PermissionMode::AcceptEdits)
        );
        assert_eq!(
            PermissionMode::parse("dont-ask"),
            Some(PermissionMode::DontAsk)
        );
        assert_eq!(
            PermissionMode::parse("bypass-permissions"),
            Some(PermissionMode::BypassPermissions)
        );
        assert_eq!(
            PermissionMode::parse("dontAsk"),
            Some(PermissionMode::DontAsk)
        );
        assert_eq!(PermissionMode::DontAsk.as_str(), "dontAsk");
        assert_eq!(PermissionMode::parse("nope"), None);
    }

    #[test]
    fn old_check_api_remains_usable() {
        let permissions = Permissions::default();
        assert!(permissions.check("Read").is_ok());
        for name in ["Edit", "Write", "Bash", "PowerShell", "Unknown"] {
            assert!(permissions.check(name).is_err());
        }
    }

    #[test]
    fn plan_mode_state_tracks_entry_exit_and_plan_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = PlanModeState::new(dir.path().to_path_buf());
        state.set_mode(PermissionMode::AcceptEdits);
        assert_eq!(state.enter().unwrap(), PlanEntry::Entered);
        assert_eq!(state.mode(), PermissionMode::Plan);
        assert_eq!(state.pre_plan_mode(), Some(PermissionMode::AcceptEdits));
        assert_eq!(state.enter().unwrap(), PlanEntry::AlreadyActive);

        // With no slug there is no plan file yet.
        assert!(state.plan_file_path().is_none());
        assert!(state.read_plan().is_none());
        state.set_plan_slug(Some("gleaming-brewing-phoenix".into()));
        let path = state.write_plan("# Plan\n").unwrap();
        assert_eq!(state.read_plan().as_deref(), Some("# Plan\n"));
        assert!(path.ends_with("gleaming-brewing-phoenix.md"));
        assert_eq!(state.plan_file_path().as_deref(), Some(path.as_path()));

        let exit = state.exit();
        assert_eq!(exit.restored, PermissionMode::AcceptEdits);
        assert!(exit.first_exit);
        assert_eq!(state.mode(), PermissionMode::AcceptEdits);
        assert!(state.pre_plan_mode().is_none());
        assert!(state.has_exited_plan_mode());
        assert!(!state.exit().first_exit);
    }

    #[test]
    fn agent_contexts_cannot_enter_plan_mode() {
        let mut state = PlanModeState::default();
        state.set_in_agent_context(true);
        let error = state.enter().unwrap_err();
        assert_eq!(
            error.to_string(),
            "EnterPlanMode tool cannot be used in agent contexts"
        );
        assert!(!state.mode().is_plan());
    }

    #[test]
    fn write_plan_without_a_slug_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let state = PlanModeState::new(dir.path().to_path_buf());
        assert!(state.write_plan("x").is_err());
    }

    // --- settings.json permissions.allow / .deny / .ask -------------------
    //
    // Legacy evidence: `permissionsLoader.ts:91-114` (`settingsJsonToRules`)
    // turns each array into rules, `:120-133` walks the enabled sources, and
    // `permissionSetup.ts:978-991` merges them into the cliArg-seeded context.

    fn call(name: &str, input: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "id".into(),
            name: name.into(),
            input,
        }
    }

    fn bash(command: &str) -> ToolCall {
        call("Bash", serde_json::json!({"command": command}))
    }

    fn settings(value: serde_json::Value) -> serde_json::Value {
        value
    }

    /// The gap this closes: `"permissions": {"deny": ["Bash"]}` on disk used to
    /// be inert in Rust — only `--disallowed-tools` denied anything.
    #[test]
    fn settings_deny_blocks_that_tool_and_nothing_else() {
        let policy = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"deny": ["Bash"]}})),
            PermissionRuleSource::UserSettings,
        );
        let context = PermissionContext::default();
        assert_eq!(
            policy.decide("Bash", &context),
            PermissionDecision::Deny,
            "settings deny must block Bash"
        );
        assert_eq!(
            policy.decide("Bash", &context).reason(),
            Some(DecisionReason::DenyRule),
            "the denial must carry the deny-rule reason, like legacy step 1a"
        );
        assert_eq!(
            policy.decide("Read", &context),
            PermissionDecision::Allow,
            "a Bash deny must not spill over onto Read"
        );
        assert_eq!(
            policy.decide("Write", &context),
            PermissionDecision::NeedsApproval,
            "a Bash deny must not change another tool's baseline either"
        );
        // A whole-tool deny also removes the tool from what is advertised
        // (`tools.ts:268` filters on `getDenyRuleForTool`).
        assert!(policy.is_blanket_denied("Bash"));
        assert!(!policy.is_blanket_denied("Read"));
    }

    /// `permissions.allow` is a grant (legacy `alwaysAllowRules`), never a
    /// restriction. If it ever reached `allowed_tools`, "allow Read" would mean
    /// "deny everything else" — the bug the grant/restrict split exists to stop.
    #[test]
    fn settings_allow_grants_without_restricting_anything() {
        let policy = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"allow": ["Read"]}})),
            PermissionRuleSource::UserSettings,
        );
        let context = PermissionContext::default();
        assert_eq!(policy.decide("Read", &context), PermissionDecision::Allow);
        for name in ["Edit", "Write", "Bash", "Glob", "WebFetch", "Skill"] {
            assert_ne!(
                policy.decide(name, &context),
                PermissionDecision::Deny,
                "an allow list naming only Read must not deny {name}"
            );
            assert!(
                !policy.is_blanket_denied(name),
                "settings.allow must never make {name} look denied"
            );
        }
        // Write keeps its ordinary Default-mode ask; Bash keeps its ask.
        assert_eq!(
            policy.decide("Write", &context),
            PermissionDecision::NeedsApproval
        );
        assert_eq!(
            policy.decide("Bash", &context),
            PermissionDecision::NeedsApproval
        );
    }

    /// Deny beats allow regardless of which file each came from: legacy collects
    /// all sources into flat rule lists and evaluates deny at step 1a, allow at
    /// step 2b (`permissions.ts:1171-1181` vs `:1283-1297`).
    #[test]
    fn settings_deny_beats_allow_across_sources() {
        let sources = [
            (
                PermissionRuleSource::UserSettings,
                settings(serde_json::json!({"permissions": {"allow": ["Bash", "Write"]}})),
            ),
            (
                PermissionRuleSource::ProjectSettings,
                settings(serde_json::json!({"permissions": {"deny": ["Bash"]}})),
            ),
        ];
        let policy = Permissions::default().with_settings_sources(sources.clone());
        let context = PermissionContext::default();
        assert_eq!(policy.decide("Bash", &context), PermissionDecision::Deny);
        assert_eq!(
            policy.decide("Write", &context),
            PermissionDecision::Allow,
            "the uncontradicted grant still applies"
        );

        // The same ordering holds inside one document.
        let one = Permissions::default().with_settings_permissions(
            &settings(
                serde_json::json!({"permissions": {"allow": ["WebFetch"], "deny": ["WebFetch"]}}),
            ),
            PermissionRuleSource::LocalSettings,
        );
        assert_eq!(one.decide("WebFetch", &context), PermissionDecision::Deny);
    }

    /// The WIRING half of the Bash permission branch — the assertion the branch
    /// itself was added for, and the one that a test of `check_bash_permission`
    /// cannot make.
    ///
    /// Before the branch existed, `Bash` reached `builtin_kind(name)` and fell to
    /// the mode baseline, so `process: Ask` meant EVERY command prompted — `ls`,
    /// `cat` and `git status` included — and `check_bash_permission` (9
    /// references, none a production call) could not change that. These assertions
    /// are on `decide_call`, i.e. the same seam the tool loop uses.
    ///
    /// The three properties, in the order they matter:
    /// 1. a read-only command is now ALLOWed where it used to ask;
    /// 2. a command with no read-only justification still reaches the baseline
    ///    ask — `Passthrough` must fall through, never become an allow. This is
    ///    the property that stops the change from silently widening permission
    ///    for every command the check does not recognise;
    /// 3. a rule that already answered keeps priority, because the branch sits
    ///    after the rule steps in `decide_rule`.
    #[test]
    fn a_read_only_bash_command_is_allowed_through_the_permission_seam() {
        let policy = Permissions::default();
        let context = PermissionContext::default();
        // `pwd` and `ls` are both in legacy's read-only allowlist
        // (`readOnlyValidation.ts`'s command set) and were ASKING before the
        // branch landed. Measured through `decide_call`, not the predicate.
        for command in ["pwd", "ls", "ls -la", "cat README.md"] {
            assert_eq!(
                policy.decide_call(&bash(command), &context),
                PermissionDecision::Allow,
                "{command:?} must auto-allow: the read-only allowlist is the whole point \
                 of wiring the branch"
            );
        }

        // A command the Bash check has NO opinion about must still ask. If this
        // ever returns Allow, the branch is turning Passthrough into permission.
        assert_eq!(
            policy.decide_call(&bash("frobnicate --all"), &context),
            PermissionDecision::NeedsApproval,
            "an unknown command must fall through to the mode baseline, not be allowed"
        );

        // A destructive command must never come back as an allow.
        assert_ne!(
            policy.decide_call(&bash("rm -rf /"), &context),
            PermissionDecision::Allow,
            "rm -rf / must not be auto-allowed"
        );
    }

    /// The branch does not outrank a rule: an explicit `Bash(ls:*)` deny still
    /// denies, because `decide_rule` evaluates the rule steps first.
    /// The auto-dream child's permission behaviour, measured rather than assumed.
    ///
    /// `rust/main.rs`'s `DreamChildExecutor` doc records a divergence: the dream child's
    /// `Bash` runs under the policy default `Ask`, so a read-only command surfaces to the
    /// model as an error because a child run has no prompt channel. That note was written
    /// before the Bash permission branch landed. This pins what is true NOW, in both
    /// directions, because the failure mode here is a model-facing dead end (read-only
    /// commands error out) or, if someone "fixes" it carelessly, a blanket allow in an
    /// unattended child that writes a user's memory directory.
    ///
    /// The child builds `Permissions::default()` then `apply_mode(AcceptEdits)`
    /// (`subagent_runner.rs:666-673`), so that is exactly what this drives.
    #[test]
    fn the_dream_childs_bash_allows_read_only_and_denies_the_rest() {
        let mut policy = Permissions::default();
        policy.apply_mode(PermissionMode::AcceptEdits);
        let context = PermissionContext::default();

        // Read-only: the Bash branch reached through `decide_rule` allows it. Before that
        // branch landed this ASKED, and in a child with no prompt channel the model saw an
        // error result instead of the command's output.
        assert_eq!(
            policy.decide_call(&bash("ls"), &context),
            PermissionDecision::Allow,
            "a read-only command must not dead-end in the dream child"
        );

        // Destructive: never an allow. This is the property that stops the fix above from
        // becoming a blanket grant in an unattended child.
        assert_ne!(
            policy.decide_call(&bash("rm -rf /"), &context),
            PermissionDecision::Allow,
            "the dream child must never auto-allow a destructive command"
        );
    }

    #[test]
    fn an_explicit_bash_deny_still_beats_the_read_only_allow() {
        let policy = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"deny": ["Bash(ls:*)"]}})),
            PermissionRuleSource::UserSettings,
        );
        let context = PermissionContext::default();
        assert_eq!(
            policy.decide_call(&bash("ls -la"), &context),
            PermissionDecision::Deny,
            "a user deny rule must win over the automatic read-only allow"
        );
    }

    /// Content rules keep using the tool's own matcher: `Bash(git:*)` is a
    /// prefix rule (`shellRuleMatching.ts:159-184`), so it covers `git status`
    /// but neither `gitlab status` nor `pwd`, and a non-matching command stays
    /// at the baseline ask rather than becoming a denial.
    #[test]
    fn settings_scoped_rules_match_the_legacy_shell_matcher() {
        let policy = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({
                "permissions": {"allow": ["Bash(git:*)"], "deny": ["Bash(git push:*)"]}
            })),
            PermissionRuleSource::UserSettings,
        );
        let context = PermissionContext::default();
        assert_eq!(
            policy.decide_call(&bash("git status"), &context),
            PermissionDecision::Allow
        );
        assert_eq!(
            policy.decide_call(&bash("git"), &context),
            PermissionDecision::Allow,
            "a prefix rule covers the bare prefix command too"
        );
        assert_eq!(
            policy.decide_call(&bash("git push origin main"), &context),
            PermissionDecision::Deny,
            "the more specific deny wins"
        );
        assert_eq!(
            policy.decide_call(&bash("gitlab status"), &context),
            PermissionDecision::NeedsApproval,
            "gitlab is not the git prefix"
        );
        assert_eq!(
            policy.decide_call(&bash("grep -e"), &context),
            PermissionDecision::NeedsApproval,
            "an ungranted command falls through to the baseline ask, not a deny"
        );
        // A scoped deny is not a blanket deny, so the tool stays advertised.
        assert!(!policy.is_blanket_denied("Bash"));
    }

    /// Legacy evaluates the ask rules at step 1b — after deny, but before the
    /// bypass-mode check (2a), the grants (2b) and the tool overrides. So a tool
    /// the user marked "always prompt" prompts even in bypass mode.
    #[test]
    fn settings_ask_prompts_even_against_a_grant_or_bypass_mode() {
        let context = PermissionContext::default();
        let policy = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"ask": ["Bash"]}})),
            PermissionRuleSource::UserSettings,
        );
        assert_eq!(
            policy.decide("Bash", &context),
            PermissionDecision::NeedsApproval
        );
        assert_eq!(
            policy.decide("Bash", &context).reason(),
            Some(DecisionReason::AskRule)
        );
        assert_eq!(
            policy.decide("Read", &context),
            PermissionDecision::Allow,
            "an ask rule on Bash leaves Read alone"
        );

        // ask beats allow, whatever order the file lists them in.
        let both = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"allow": ["Bash"], "ask": ["Bash"]}})),
            PermissionRuleSource::UserSettings,
        );
        assert_eq!(
            both.decide("Bash", &context),
            PermissionDecision::NeedsApproval
        );
        let reversed = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"ask": ["Bash"], "allow": ["Bash"]}})),
            PermissionRuleSource::UserSettings,
        );
        assert_eq!(
            reversed.decide("Bash", &context),
            PermissionDecision::NeedsApproval
        );

        // Bypass mode allows by baseline, yet the ask rule still prompts
        // (`permissions.ts:1184-1206` runs before the bypass at `:1268-1281`).
        let bypassed = Permissions::for_mode(PermissionMode::BypassPermissions)
            .with_settings_permissions(
                &settings(serde_json::json!({"permissions": {"ask": ["Write"]}})),
                PermissionRuleSource::UserSettings,
            );
        assert_eq!(
            bypassed.decide("Edit", &context),
            PermissionDecision::Allow,
            "bypass still allows the unadverted write tool"
        );
        assert_eq!(
            bypassed.decide("Write", &context),
            PermissionDecision::NeedsApproval
        );

        // Deny still outranks ask.
        let denied = Permissions::default().with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"ask": ["Bash"], "deny": ["Bash"]}})),
            PermissionRuleSource::UserSettings,
        );
        assert_eq!(denied.decide("Bash", &context), PermissionDecision::Deny);
    }

    /// Where the ask rules sit relative to the `--tools` restrict list. Legacy
    /// deny-expands the restrict list into `alwaysDenyRules`
    /// (`permissionSetup.ts:900-909`), so its denial is a step-1a rule and
    /// outranks the step-1b ask; the restrict list's *allow* half is only
    /// reached at step 2b, so ask outranks that.
    #[test]
    fn settings_ask_sits_between_the_restrict_list_deny_and_its_allow() {
        let context = PermissionContext::default();
        let with_ask = Permissions::with_tool_filters(Some(["Read", "Glob"]), [] as [&str; 0])
            .with_settings_permissions(
                &settings(serde_json::json!({"permissions": {"ask": ["Read"]}})),
                PermissionRuleSource::UserSettings,
            );
        // Inside the restrict list: no deny applies, so the ask stands.
        assert_eq!(
            with_ask.decide("Read", &context),
            PermissionDecision::NeedsApproval,
            "an ask rule must pre-empt the restrict list's own allow"
        );
        assert_eq!(
            with_ask.decide("Glob", &context),
            PermissionDecision::Allow,
            "the unasked member of the restrict list is unaffected"
        );
        assert_eq!(
            with_ask.decide("Write", &context),
            PermissionDecision::Deny,
            "and a tool outside it is still restricted"
        );
        // A restrict-list denial (legacy step 1a) still beats the ask (step 1b).
        let restricted_and_asked = Permissions::with_tool_filters(Some(["Glob"]), [] as [&str; 0])
            .with_settings_permissions(
                &settings(serde_json::json!({"permissions": {"ask": ["Read"]}})),
                PermissionRuleSource::UserSettings,
            );
        assert_eq!(
            restricted_and_asked.decide("Read", &context),
            PermissionDecision::Deny,
            "the --tools restriction is a deny rule, so it wins over ask"
        );
        assert_eq!(
            restricted_and_asked.decide("Read", &context).reason(),
            Some(DecisionReason::Restricted)
        );
    }

    /// Don't-ask mode turns the ask into its own denial, and a settings deny is
    /// unaffected by the mode.
    #[test]
    fn settings_ask_follows_dont_ask_mode() {
        let policy = Permissions::for_mode(PermissionMode::DontAsk).with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"ask": ["WebFetch"]}})),
            PermissionRuleSource::UserSettings,
        );
        let decision = policy.decide("WebFetch", &PermissionContext::default());
        assert_eq!(decision, PermissionDecision::Deny);
        assert_eq!(decision.reason(), Some(DecisionReason::DontAsk));
    }

    /// `settingsJsonToRules` labels each rule with its own source, so the ask
    /// message can name where the rule came from; a document without
    /// `permissions` (or with non-string entries) contributes nothing.
    #[test]
    fn settings_rule_parsing_matches_the_legacy_loader() {
        let rules = permission_rules_from_settings(
            &settings(serde_json::json!({
                "permissions": {
                    "allow": ["Read", "Bash(git:*)", "Bash(*)", "Task"],
                    "deny": ["Bash(python -c \"print(1)\")"],
                    "ask": ["WebFetch"],
                    "defaultMode": "plan",
                },
                "model": "irrelevant",
            })),
            PermissionRuleSource::LocalSettings,
        );
        let rendered: Vec<&str> = rules.iter().map(|rule| rule.rule.as_str()).collect();
        assert_eq!(
            rendered,
            vec![
                "Read",
                "Bash(git:*)",
                // `Bash(*)` is a tool-wide rule (permissionRuleParser.ts:126-128)
                // and so a duplicate grant of nothing new, but the loader keeps
                // the entry exactly as the parser canonicalised it.
                "Bash",
                // Legacy aliases resolve through `normalizeLegacyToolName`
                // (`permissionRuleParser.ts:31-33`), so `Task` becomes `Agent`.
                "Agent",
                r#"Bash(python -c "print\(1\)")"#,
                "WebFetch",
            ],
            "{rules:?}"
        );
        // Order follows SUPPORTED_RULE_BEHAVIORS = allow, deny, ask.
        assert_eq!(
            rules.iter().map(|rule| rule.behavior).collect::<Vec<_>>(),
            vec![
                PermissionRuleBehavior::Allow,
                PermissionRuleBehavior::Allow,
                PermissionRuleBehavior::Allow,
                PermissionRuleBehavior::Allow,
                PermissionRuleBehavior::Deny,
                PermissionRuleBehavior::Ask,
            ]
        );
        for rule in &rules {
            assert_eq!(rule.source, PermissionRuleSource::LocalSettings);
        }
        assert!(
            permission_rules_from_settings(
                &settings(serde_json::json!({"model": "x"})),
                PermissionRuleSource::UserSettings,
            )
            .is_empty()
        );
        // A non-string entry is reported by the settings validator, not here; it
        // must not become a rule, and must not swallow its valid neighbours.
        let mixed = permission_rules_from_settings(
            &settings(serde_json::json!({"permissions": {"deny": ["Bash", 7, null]}})),
            PermissionRuleSource::UserSettings,
        );
        assert_eq!(mixed.len(), 1);
        assert_eq!(mixed[0].rule, "Bash");
        // Malformed shapes are tolerated: `permissions` that is not an object
        // contributes no rule rather than panicking.
        assert!(
            permission_rules_from_settings(
                &settings(serde_json::json!({"permissions": ["Bash"]})),
                PermissionRuleSource::UserSettings,
            )
            .is_empty()
        );
    }

    /// `loadAllPermissionRulesFromDisk:120-124`: when the managed document sets
    /// `allowManagedPermissionRulesOnly`, only managed rules are read at all.
    #[test]
    fn allow_managed_permission_rules_only_keeps_managed_rules_only() {
        assert!(allow_managed_permission_rules_only(&settings(
            serde_json::json!({"allowManagedPermissionRulesOnly": true})
        )));
        assert!(!allow_managed_permission_rules_only(&settings(
            serde_json::json!({"allowManagedPermissionRulesOnly": false})
        )));
        assert!(!allow_managed_permission_rules_only(&settings(
            serde_json::json!({})
        )));

        let sources = [
            (
                PermissionRuleSource::UserSettings,
                settings(serde_json::json!({"permissions": {"allow": ["Bash"]}})),
            ),
            (
                PermissionRuleSource::PolicySettings,
                settings(serde_json::json!({
                    "allowManagedPermissionRulesOnly": true,
                    "permissions": {"deny": ["Bash"]},
                })),
            ),
        ];
        let rules = permission_rules_for_sources(&sources);
        assert_eq!(rules.len(), 1, "{rules:?}");
        assert_eq!(rules[0].behavior, PermissionRuleBehavior::Deny);
        assert_eq!(rules[0].source, PermissionRuleSource::PolicySettings);

        let policy = Permissions::default().with_settings_sources(sources.clone());
        let context = PermissionContext::default();
        assert_eq!(policy.decide("Bash", &context), PermissionDecision::Deny);

        // Without the flag both documents contribute, in source order.
        let mut without = sources
            .iter()
            .map(|(source, value)| (*source, value.clone()))
            .collect::<Vec<_>>();
        without[1] = (
            PermissionRuleSource::PolicySettings,
            settings(serde_json::json!({"permissions": {"deny": ["Bash"]}})),
        );
        let rules = permission_rules_for_sources(&without);
        assert_eq!(rules.len(), 2, "{rules:?}");
        assert_eq!(
            without[0].1["permissions"]["allow"],
            serde_json::json!(["Bash"]),
            "the document itself is untouched"
        );
        // Here the managed deny still wins over the user grant, so the observable
        // outcome is the same as the short-circuit — which is precisely why the
        // short-circuit matters for *grants* rather than denials.
        assert_eq!(
            Permissions::default()
                .with_settings_sources(without)
                .decide("Bash", &context),
            PermissionDecision::Deny
        );

        // The case where it changes behaviour: a user grant that managed settings
        // suppresses entirely.
        let only_user_grant = [
            (
                PermissionRuleSource::UserSettings,
                settings(serde_json::json!({"permissions": {"allow": ["WebFetch"]}})),
            ),
            (
                PermissionRuleSource::PolicySettings,
                settings(serde_json::json!({"allowManagedPermissionRulesOnly": true})),
            ),
        ];
        let suppressed = Permissions::default().with_settings_sources(only_user_grant.clone());
        let context = PermissionContext::default();
        assert_eq!(
            suppressed.decide("WebFetch", &context),
            PermissionDecision::NeedsApproval,
            "a managed-only policy must not honour the user's grant"
        );
        let honoured = Permissions::default().with_settings_sources([
            (
                PermissionRuleSource::UserSettings,
                settings(serde_json::json!({"permissions": {"allow": ["WebFetch"]}})),
            ),
            (
                PermissionRuleSource::PolicySettings,
                settings(serde_json::json!({})),
            ),
        ]);
        assert_eq!(
            honoured.decide("WebFetch", &context),
            PermissionDecision::Allow
        );
    }

    /// Rules from settings stack with the CLI rules instead of replacing them,
    /// which is what `permissionSetup.ts:978-991` does: the context is seeded
    /// from `cliArg` and the disk rules are *added*.
    #[test]
    fn settings_rules_add_to_the_cli_rules_rather_than_replacing_them() {
        let cli =
            Permissions::with_tool_filters(None::<[&str; 0]>, ["Write"]).with_grants(["WebFetch"]);
        let policy = cli.with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"deny": ["Bash"], "allow": ["Read"]}})),
            PermissionRuleSource::UserSettings,
        );
        let context = PermissionContext::default();
        assert_eq!(
            policy.decide("Write", &context),
            PermissionDecision::Deny,
            "--disallowed-tools survives"
        );
        assert_eq!(
            policy.decide("WebFetch", &context),
            PermissionDecision::Allow,
            "--allowed-tools survives"
        );
        assert_eq!(
            policy.decide("Bash", &context),
            PermissionDecision::Deny,
            "settings deny applies"
        );
        assert_eq!(
            policy
                .grant_rules()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["WebFetch", "Read"]
        );
        assert!(policy.ask_rules().is_empty());

        // Settings grants join the same de-duplicated bucket as CLI grants.
        let again = policy.with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"allow": ["Read", "Glob"]}})),
            PermissionRuleSource::ProjectSettings,
        );
        assert_eq!(
            again
                .grant_rules()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["WebFetch", "Read", "Glob"]
        );
    }

    /// The `PermissionRuleSource`/`SettingSource` bridge the session entry uses.
    #[test]
    fn setting_sources_map_onto_rule_sources() {
        let mapped: Vec<PermissionRuleSource> = crate::config::SettingSource::ALL
            .iter()
            .map(|source| PermissionRuleSource::from(*source))
            .collect();
        assert_eq!(
            mapped,
            vec![
                PermissionRuleSource::UserSettings,
                PermissionRuleSource::ProjectSettings,
                PermissionRuleSource::LocalSettings,
                PermissionRuleSource::FlagSettings,
                PermissionRuleSource::PolicySettings,
            ]
        );
        let policy = Permissions::default().with_settings_sources([(
            crate::config::SettingSource::Project,
            settings(serde_json::json!({"permissions": {"deny": ["Bash"]}})),
        )]);
        assert_eq!(
            policy.decide("Bash", &PermissionContext::default()),
            PermissionDecision::Deny
        );
    }

    /// MCP rules keep their server-prefix spelling in the settings path, and a
    /// settings deny on a server must reach the same tools `--disallowed-tools`
    /// would (`mcp__server` matches `mcp__server__tool`).
    #[test]
    fn settings_rules_cover_mcp_server_patterns() {
        let mut policy = Permissions::default();
        policy.register_tools(["mcp__files__read"]);
        policy = policy.with_settings_permissions(
            &settings(serde_json::json!({"permissions": {"deny": ["mcp__files"], "allow": ["mcp__net__*"]}})),
            PermissionRuleSource::UserSettings,
        );
        let context = PermissionContext::default();
        assert_eq!(
            policy.decide("mcp__files__read", &context),
            PermissionDecision::Deny
        );
        assert!(policy.is_blanket_denied("mcp__files__read"));
        // An allow for an unregistered server must not deny the known tool.
        assert_ne!(
            policy.decide("mcp__files__read", &context),
            PermissionDecision::Allow
        );
    }

    /// The MCP whole-tool matcher parses BOTH sides with
    /// `mcpInfoFromString` (`mcpStringUtils.ts:19-32`) and matches only when the
    /// rule names a WHOLE server (`permissions.ts:258-268`). A `starts_with`
    /// prefix test — the previous shape here — over-matches once an MCP tool
    /// name itself contains `__`, which legacy documents as its known
    /// limitation at `mcpStringUtils.ts:13-17`.
    #[test]
    fn mcp_server_rule_matches_whole_server_not_a_name_prefix() {
        // (1) Discriminating case: a rule naming a mid-segment tool
        // `mcp__srv__deep` parses to server "srv" / tool "deep" (a SPECIFIC
        // tool), so it must not swallow the deeper tool `mcp__srv__deep__tool`
        // (server "srv" / tool "deep__tool"). The old prefix test matched it.
        let deep = Permissions::with_tool_filters(None::<[&str; 0]>, ["mcp__srv__deep"]);
        assert!(
            !deep.is_blanket_denied("mcp__srv__deep__tool"),
            "a specific-tool MCP rule must not prefix-match a deeper tool name"
        );
        // It still matches the exact tool it names, through the equality branch.
        let deep_exact = Permissions::with_tool_filters(None::<[&str; 0]>, ["mcp__srv__deep"]);
        assert!(deep_exact.is_blanket_denied("mcp__srv__deep"));

        // (2) A bare `mcp` rule parses to `null` in legacy (no server segment)
        // and therefore matches NOTHING, not every MCP tool. The old
        // `name.starts_with("mcp__")` guard caught them all.
        let bare = Permissions::with_tool_filters(None::<[&str; 0]>, ["mcp"]);
        assert!(!bare.is_blanket_denied("mcp__srv__alpha"));
        assert!(!bare.is_blanket_denied("mcp__srv__deep__tool"));

        // (3) Regression: the whole-server spelling still covers every tool of
        // that server (including a `__`-bearing one) and no other server's.
        let server = Permissions::with_tool_filters(None::<[&str; 0]>, ["mcp__srv"]);
        assert!(server.is_blanket_denied("mcp__srv__alpha"));
        assert!(server.is_blanket_denied("mcp__srv__deep__tool"));
        assert!(!server.is_blanket_denied("mcp__other__x"));

        // (4) Regression: the explicit wildcard `mcp__srv__*` behaves the same
        // as the bare server form, scoped to that server only.
        let star = Permissions::with_tool_filters(None::<[&str; 0]>, ["mcp__srv__*"]);
        assert!(star.is_blanket_denied("mcp__srv__alpha"));
        assert!(star.is_blanket_denied("mcp__srv__deep__tool"));
        assert!(!star.is_blanket_denied("mcp__other__x"));
    }

    // --- `--tools` preset membership and the deny-by-omission expansion ------

    /// The legacy-measured cells, so the derivation is pinned rather than the
    /// list. `.tmp-vim-probe/tools-oracle-default.json` reports 21 names for a
    /// non-interactive external run, and the Rust derivation at those same two
    /// axes is now exactly that set: 19 of the 28 table names survive — minus
    /// the Task quartet and the swarms trio, and minus `PowerShell` and `Config`,
    /// which `definitions_advertised_for` now gates the way legacy builds them
    /// (`isPowerShellToolEnabled()`, `shellToolUtils.ts:17-22`, off unless
    /// `CLAUDE_CODE_USE_POWERSHELL_TOOL` is truthy; and `USER_TYPE === 'ant'`,
    /// `src/tools.ts:214-215`) — plus the two unconditional MCP resource tools
    /// legacy lists at `src/tools.ts:245-246`.
    ///
    /// It read 23 before round 50, and that pair of extras was not a real
    /// difference from legacy: the two names were simply ungated on the Rust
    /// side. The assertion at `base.len()` below is the parity check, so a
    /// future divergence should move this comment and that number together.
    fn preset(swarms: bool, interactive: bool, tasks: Option<&str>) -> HashSet<String> {
        default_preset_tool_names(swarms, interactive, tasks.map(str::to_owned))
    }

    #[test]
    fn default_preset_is_derived_from_the_advertising_gates() {
        let base = preset(false, false, None);
        // 19 table names survive all three gates, plus the two unconditional MCP
        // resource tools legacy lists at `src/tools.ts:245-246`, plus `ToolSearch`
        // when the optimistic gate is on. Measured on this host 2026-11-09 with
        // `bun -e 'getToolsForDefaultPreset()'` (clean env): 22 names —
        // {Agent, TaskOutput, Bash, Glob, Grep, ExitPlanMode, Read, Edit, Write,
        //  NotebookEdit, WebFetch, TodoWrite, WebSearch, TaskStop,
        //  AskUserQuestion, Skill, EnterPlanMode, EnterWorktree, ExitWorktree,
        //  ListMcpResourcesTool, ReadMcpResourceTool, ToolSearch}.
        // `ToolSearchTool.isEnabled()` is `isToolSearchEnabledOptimistic()`
        // (`ToolSearchTool.ts:305-307`) and the registry spread is
        // `src/tools.ts:247-249`, so it is a preset member exactly when the
        // runtime verdict is on — the same verdict the Rust pool threads.
        let tool_search = crate::tools::tool_search_enabled_for_session();
        assert_eq!(
            base.len(),
            21 + usize::from(tool_search),
            "preset drifted from the gating code: {base:?}"
        );
        for name in [
            "Agent",
            "TaskOutput",
            "Bash",
            "Glob",
            "Grep",
            "ExitPlanMode",
            "Read",
            "Edit",
            "Write",
            "NotebookEdit",
            "WebFetch",
            "TodoWrite",
            "WebSearch",
            "TaskStop",
            "AskUserQuestion",
            "Skill",
            "EnterPlanMode",
            "EnterWorktree",
            "ExitWorktree",
            crate::mcp::LIST_MCP_RESOURCES_TOOL_NAME,
            crate::mcp::READ_MCP_RESOURCE_TOOL_NAME,
        ] {
            assert!(base.contains(name), "{name} must be in the preset");
        }
        assert_eq!(
            base.contains(crate::tools::tool_search::TOOL_SEARCH_TOOL_NAME),
            tool_search,
            "ToolSearch preset membership must follow its own gate"
        );
        // Both gates really are the ones in `definitions_advertised_for`: the
        // swarms trio and the Task quartet are out on the off axis...
        for name in [
            "SendMessage",
            "TeamCreate",
            "TeamDelete",
            "TaskCreate",
            "TaskGet",
            "TaskUpdate",
            "TaskList",
        ] {
            assert!(!base.contains(name), "{name} must be gated out");
        }
        // ...and in when swarms is on and the Task world is selected, which also
        // drops `TodoWrite` (`TodoWriteTool.ts:52-54`).
        let wide = preset(true, true, Some("1"));
        for name in [
            "SendMessage",
            "TeamCreate",
            "TeamDelete",
            "TaskCreate",
            "TaskGet",
            "TaskUpdate",
            "TaskList",
        ] {
            assert!(wide.contains(name), "{name} must be in the wide preset");
        }
        assert!(!wide.contains("TodoWrite"));
    }

    /// The heart of the `--tools` gap: names legacy never lists in
    /// `getAllBaseTools()` cannot be denied by omission. Everything outside the
    /// migrated table — MCP tools, the two synthetic tools `main.rs` appends
    /// after the narrowing site — must therefore survive being left unnamed.
    ///
    /// `ToolSearch` is NOT in this class: `getToolsForDefaultPreset()` is
    /// `getAllBaseTools().filter(isEnabled)` (`src/tools.ts:179-183`) and
    /// `ToolSearchTool.isEnabled()` is `isToolSearchEnabledOptimistic()`
    /// (`ToolSearchTool.ts:305-307`), a clean-env call on this host returned the
    /// 22-name list *with* ToolSearch. So it is denied by omission exactly when
    /// its gate is on, and that is what the second half pins.
    #[test]
    fn tools_outside_the_preset_are_never_denied_by_omission() {
        let base = preset(false, false, None);
        for outside in [
            "mcp__files__read",
            "mcp__server",
            "StructuredOutput",
            "NotATool",
        ] {
            assert!(
                !base.contains(outside),
                "{outside} must not be preset membership"
            );
            let denied = tools_denied_by_base_tools(&["Read".to_owned()], &base);
            assert!(
                !denied.contains(outside),
                "--tools Read must not deny {outside}"
            );
        }
        // A preset member that is left unnamed IS denied — that is the whole
        // point of the restrictor.
        let denied = tools_denied_by_base_tools(&["Read".to_owned()], &base);
        assert!(denied.contains("Bash"));
        assert!(!denied.contains("Read"));
        assert!(!denied.is_empty());
        // `ToolSearch` follows its own gate on both sides of the same rule.
        let tool_search = crate::tools::tool_search_enabled_for_session();
        assert_eq!(
            base.contains(crate::tools::tool_search::TOOL_SEARCH_TOOL_NAME),
            tool_search,
            "ToolSearch preset membership must follow its runtime gate"
        );
        assert_eq!(
            denied.contains(crate::tools::tool_search::TOOL_SEARCH_TOOL_NAME),
            tool_search,
            "and so must the deny-by-omission expansion"
        );
    }

    /// `permissionSetup.ts:902` runs the expansion only for a non-empty base
    /// list. An empty one would deny the entire preset, so the caller's
    /// `!options.tools.is_empty()` guard is load-bearing and pinned here.
    #[test]
    fn empty_base_list_denies_the_whole_preset_so_the_caller_must_guard_it() {
        let base = preset(false, false, None);
        let denied = tools_denied_by_base_tools(&[], &base);
        assert_eq!(denied, base);
    }

    /// `parseBaseToolsFromCLI` (`permissionSetup.ts:652-665`): a joined argument
    /// of exactly a preset keyword is the whole preset, and the tokenizer is
    /// `parseToolListFromCLI`'s character walk, where `(` and `)` gate both
    /// separators (`:828-857`).
    #[test]
    fn base_tools_parsing_covers_the_preset_keyword_and_tokenizer() {
        let base = preset(false, false, None);
        for keyword in ["default", "DEFAULT", " default ", "default"] {
            let parsed = parse_base_tools_from_cli(&[keyword.to_owned()], &base);
            assert_eq!(
                parsed.len(),
                base.len(),
                "{keyword:?} must expand to the whole preset"
            );
        }
        // Anything else is a list — including `defaults`, which is NOT a keyword.
        assert_eq!(
            parse_base_tools_from_cli(&["defaults".to_owned()], &base),
            vec!["defaults".to_owned()]
        );
        // Spaces separate outside parentheses, commas separate everywhere they
        // do not, and content keeps its parentheses intact.
        let tokens = parse_tool_list_from_cli(&[
            "Read Edit".to_owned(),
            "Bash(git status),Write(src/*.rs)".to_owned(),
            "  ".to_owned(),
        ]);
        assert_eq!(
            tokens,
            vec![
                "Read".to_owned(),
                "Edit".to_owned(),
                "Bash(git status)".to_owned(),
                "Write(src/*.rs)".to_owned(),
            ]
        );
        // A content rule in the base list does NOT keep its tool. That looks
        // like a legacy bug and is one, but it is the measured contract:
        // `permissionSetup.ts:906` builds `baseToolsSet` from
        // `normalizeLegacyToolName` over the RAW entry, and
        // `LEGACY_TOOL_NAME_ALIASES` has no `'Bash(git status)'` key, so the set
        // holds `'Bash(git status)'` — which plain `'Bash'` is not equal to.
        // `:908` therefore denies `Bash` alongside everything else, and the
        // deny rule string added is the plain name.
        let denied = tools_denied_by_base_tools(&["Bash(git status)".to_owned()], &base);
        assert!(
            denied.contains("Bash"),
            "legacy keeps no tool behind a content rule in --tools"
        );
        assert!(denied.contains("Read"));
    }

    /// `permissionSetup.ts:906` maps the base list through
    /// `normalizeLegacyToolName`, so a user naming the legacy `Task` keeps
    /// `Agent` — and `Agent` is then not denied.
    #[test]
    fn base_list_legacy_aliases_resolve_to_the_canonical_tool() {
        let base = preset(false, false, None);
        let denied = tools_denied_by_base_tools(&["Task".to_owned()], &base);
        assert!(
            !denied.contains(crate::tools::AGENT_TOOL_NAME),
            "--tools Task must keep the Agent tool"
        );
        assert!(denied.contains("Read"));
    }

    // --- the deny-rule accessor ----------------------------------------------

    /// `is_blanket_denied` is the advertisement reader and drops content rules by
    /// design (`src/tools.ts:262-269` only hides a tool for a *blanket* deny).
    /// That is exactly the half a caller enforcing `Read(secrets/**)` needs, so
    /// `denied_rule_matches` must see both forms.
    #[test]
    fn denied_rule_matches_covers_content_rules_the_blanket_reader_drops() {
        let roots = probe_roots();
        let policy = Permissions::default()
            .with_permission_rules([
                PermissionRule {
                    source: PermissionRuleSource::LocalSettings,
                    behavior: PermissionRuleBehavior::Deny,
                    rule: "Read(secrets/**)".to_owned(),
                },
                PermissionRule {
                    source: PermissionRuleSource::LocalSettings,
                    behavior: PermissionRuleBehavior::Deny,
                    rule: "Notebook".to_owned(),
                },
            ])
            .with_file_roots(roots.clone());
        let secret = serde_json::json!({"file_path": "C:/project/secrets/aws.key"});
        // The reader that motivated this: a path deny, invisible to
        // `is_blanket_denied`, visible here.
        assert!(!policy.is_blanket_denied("Read"));
        assert!(policy.denied_rule_matches("Read", Some(&secret), None));
        // ...and the whole-tool deny keeps working through the same call.
        assert!(policy.denied_rule_matches("Notebook", None, None));
        assert!(policy.denied_rule_matches("Notebook", Some(&secret), None));
        // A path outside the pattern, and a different tool, are not denied.
        assert!(!policy.denied_rule_matches(
            "Read",
            Some(&serde_json::json!({"file_path": "C:/project/src/main.rs"})),
            None,
        ));
        assert!(!policy.denied_rule_matches("Bash", Some(&secret), None));
        // `Edit` reaches `Write`/`NotebookEdit` through the legacy rule family,
        // so a shared deny covers the sibling tools too.
        let edit = Permissions::default()
            .with_permission_rules([PermissionRule {
                source: PermissionRuleSource::LocalSettings,
                behavior: PermissionRuleBehavior::Deny,
                rule: "Edit(secrets/**)".to_owned(),
            }])
            .with_file_roots(roots.clone());
        assert!(edit.denied_rule_matches("Write", Some(&secret), None));
        assert!(edit.denied_rule_matches(
            "NotebookEdit",
            Some(&serde_json::json!({"notebook_path": "C:/project/secrets/nb.ipynb"})),
            None,
        ));
        // Roots can be supplied per call for a policy that was never wired, which
        // is the `@`-mention path; without either, the file tools keep their
        // pre-matcher literal comparison and simply do not match a glob.
        let unwired = Permissions::default().with_permission_rules([PermissionRule {
            source: PermissionRuleSource::LocalSettings,
            behavior: PermissionRuleBehavior::Deny,
            rule: "Read(secrets/**)".to_owned(),
        }]);
        assert!(!unwired.denied_rule_matches("Read", Some(&secret), None));
        assert!(unwired.denied_rule_matches("Read", Some(&secret), Some(&roots)));
    }

    /// Direction guard: this answers "is it denied?" about `denied_tools` alone.
    /// A grant, an ask rule, the restrict list and plan-mode denials all live in
    /// other buckets and must not leak in — `--allowed-tools` and skill
    /// `allowed-tools` are grants that never deny.
    #[test]
    fn denied_rule_matches_reads_only_the_deny_bucket() {
        let context = PermissionContext::default();
        // An allow-only policy: nothing denied, even for a tool no rule mentions.
        let granted =
            Permissions::default().with_grants(["Read".to_owned(), "Bash(git status)".to_owned()]);
        assert!(!granted.denied_rule_matches("Read", None, None));
        assert!(!granted.denied_rule_matches("Write", None, None));
        // A restrict list (`--tools`) denies at DECIDE time through its own
        // bucket, not through a deny rule — `main.rs` applies it by narrowing the
        // advertised set, so this stays false and no sibling mistakes it for a
        // user-written denial.
        let restricted = Permissions::with_tool_filters(Some(["Read"]), [] as [&str; 0]);
        assert_eq!(
            restricted.decide("Write", &context),
            PermissionDecision::Deny,
            "the restrict list still denies at decide time"
        );
        assert!(!restricted.denied_rule_matches("Write", None, None));
        // An ask rule is not a deny.
        let asked = Permissions::default().with_permission_rules([PermissionRule {
            source: PermissionRuleSource::LocalSettings,
            behavior: PermissionRuleBehavior::Ask,
            rule: "Read".to_owned(),
        }]);
        assert!(!asked.denied_rule_matches("Read", None, None));
        // Plan mode denies at decide time and still reports no deny rule.
        let mut planned = Permissions::default();
        assert!(planned.enable_plan_mode());
        assert_eq!(planned.decide("Write", &context), PermissionDecision::Deny);
        assert!(!planned.denied_rule_matches("Write", None, None));
        // A blanket deny is visible to both readers — this is the overlap where
        // the two calls agree, which is why advertisement can keep using the
        // narrow one.
        let denied = Permissions::with_tool_filters(None::<[&str; 0]>, ["Read"]);
        assert!(denied.is_blanket_denied("Read"));
        assert!(denied.denied_rule_matches("Read", None, None));
    }

    // ========================================================================
    // Bash wiring through the permission seam (`Permissions::decide_rule`).
    //
    // These drive `decide_call`, NOT `check_bash_permission` directly: the gap
    // being closed is that `check_bash_permission` existed, was tested, and had
    // no production caller, so every command above prompted regardless of what
    // it said. A test calling the predicate would have passed before this change
    // and proved nothing.
    // ========================================================================

    /// The commands legacy's `checkReadOnlyConstraints` auto-allows, driven
    /// through the permission path. Each was `NeedsApproval` (the `process: Ask`
    /// mode baseline) before `decide_rule` grew its Bash branch.
    ///
    /// The expected verdicts are not invented: every command here is in the
    /// captured legacy corpus (`crate::tools::readonly_corpus::READ_ONLY_CASES`)
    /// with `behavior: "allow"`.
    #[test]
    fn read_only_bash_commands_auto_allow_through_decide_call() {
        let policy = Permissions::default();
        let context = PermissionContext::default();
        for command in ["ls", "ls -la", "cat foo.txt", "pwd", "whoami", "echo hi"] {
            let decision = policy.decide_call(&bash(command), &context);
            assert_eq!(
                decision,
                PermissionDecision::Allow,
                "{command:?} is read-only in the legacy corpus and must auto-allow \
                 through the permission path, not fall to the mode baseline"
            );
        }
    }

    /// A command the Bash check knows nothing about must still ask.
    ///
    /// This is the property that keeps the wiring from WIDENING permission: the
    /// Bash branch sits before `builtin_kind` and the mode baseline, so a
    /// `Passthrough` answer has to fall through to exactly the outcome the call
    /// had before the branch existed. If `decide_bash` mapped `Passthrough` to
    /// an allow, every unrecognised command would become silently permitted.
    ///
    /// `grep -e` is a corpus case whose `checkReadOnlyConstraints` answer is
    /// `passthrough` (`READ_ONLY_CASES`) and whose `checkPathConstraints` answer
    /// is `passthrough` (`PATH_CASES`), so the composed entry returns
    /// passthrough — the fall-through case, isolated.
    #[test]
    fn bash_check_passthrough_still_falls_through_to_the_mode_baseline() {
        let context = PermissionContext::default();
        let command = "grep -e";

        // Precondition: this really is a passthrough, not an ask or an allow.
        let predicate = Permissions::default().bash_permission(command);
        assert_eq!(
            predicate.behavior,
            crate::tools::PermissionBehavior::Passthrough,
            "{command:?} must be a passthrough for this test to mean anything"
        );

        let policy = Permissions::default();
        let decision = policy.decide_call(&bash(command), &context);
        assert_eq!(
            decision,
            PermissionDecision::NeedsApproval,
            "a passthrough must reach the mode baseline ask"
        );
        // The carrier proves it came from the BASELINE, not from the Bash check:
        // mapping passthrough onto an allow (or onto a Bash ask) would change
        // this even when the outcome happened to match.
        assert_eq!(
            decision.reason(),
            Some(DecisionReason::ModeBaseline),
            "the fall-through must be the baseline path, unchanged"
        );
    }

    // ========================================================================
    // `permission_suggestions` payloads (`PermissionUpdateSchema.ts:44-74`).
    //
    // Legacy builds `PermissionUpdate[]` from the matched source and sends it
    // on the ask (`structuredIO.ts:595-599`). These tests pin the exact wire
    // shape of each constructor and the carrier that transports it.
    // ========================================================================

    /// `suggestionForExactCommand` (`bashPermissions.ts:266-295`) prefers a
    /// reusable prefix rule over an exact command rule; only a command with no
    /// stable prefix becomes an exact rule.
    #[test]
    fn bash_suggestions_prefer_a_legacy_prefix_rule() {
        let allow_rule = |content: &str| -> Vec<serde_json::Value> {
            vec![serde_json::json!({
                "type": "addRules",
                "rules": [{"toolName": "Bash", "ruleContent": content}],
                "behavior": "allow",
                "destination": "localSettings",
            })]
        };

        // Two-token command plus subcommand (`getSimpleCommandPrefix`).
        for (command, prefix) in [
            ("git commit -m 'fix typo'", "git commit"),
            ("npm run build", "npm run"),
            ("cargo test --release", "cargo test"),
        ] {
            assert_eq!(
                bash_suggestion_for_exact_command(command, false),
                allow_rule(&format!("{prefix}:*")),
                "{command:?}"
            );
        }

        // A safe env assignment is skipped; an unsafe one falls back to exact.
        assert_eq!(
            bash_suggestion_for_exact_command("NODE_ENV=prod npm run build", false),
            allow_rule("npm run:*")
        );
        assert_eq!(
            bash_suggestion_for_exact_command("MY_VAR=1 npm run build", false),
            allow_rule("MY_VAR=1 npm run build")
        );

        // `-la` is a flag, not a subcommand, so no prefix can be derived.
        assert_eq!(
            bash_suggestion_for_exact_command("ls -la", false),
            allow_rule("ls -la")
        );

        // Heredoc: the stable prefix before `<<` becomes the rule.
        assert_eq!(
            bash_suggestion_for_exact_command("cat <<EOF\nhello\nEOF", false),
            allow_rule("cat:*")
        );
        assert_eq!(
            bash_suggestion_for_exact_command(
                "git commit -m \"$(cat <<'EOF'\nmsg\nEOF\n)\"",
                false
            ),
            allow_rule("git commit:*")
        );

        // Multiline without a heredoc: the first line is the prefix.
        assert_eq!(
            bash_suggestion_for_exact_command("echo one\necho two", false),
            allow_rule("echo one:*")
        );
    }

    /// The ant-only env allowlist is the same gate `stripSafeWrappers` uses: a
    /// non-ant build must not suggest a prefix the matcher could never reach.
    #[test]
    fn bash_prefix_suggestions_respect_the_ant_env_gate() {
        let content = |ant: bool| {
            let updates = bash_suggestion_for_exact_command("KUBECONFIG=x kubectl get pods", ant);
            updates[0]["rules"][0]["ruleContent"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(content(false), "KUBECONFIG=x kubectl get pods");
        assert_eq!(content(true), "kubectl get:*");
    }

    /// `suggestionForExactCommand` (`powershellPermissions.ts:150-155`) refuses
    /// commands that cannot round-trip through rule normalization, and the
    /// surrounding shape is the same `addRules` object.
    #[test]
    fn powershell_suggestions_refuse_unroundtrippable_commands() {
        assert_eq!(
            powershell_suggestion_for_exact_command("Remove-Item secret.txt"),
            vec![serde_json::json!({
                "type": "addRules",
                "rules": [{"toolName": "PowerShell", "ruleContent": "Remove-Item secret.txt"}],
                "behavior": "allow",
                "destination": "localSettings",
            })]
        );
        assert!(powershell_suggestion_for_exact_command("Remove-Item *").is_empty());
        assert!(powershell_suggestion_for_exact_command("Get-Process\nRemove-Item x").is_empty());
    }

    /// The Bash ask carries the path validator's updates. `ls -la /tmp` is a
    /// path ask outside the working directory (`PATH_CASES`), and its blocked
    /// path yields a `Read` rule; before the carrier was filled on every ask
    /// arm, only a `safetyCheck` ask transported them.
    #[test]
    fn bash_ask_details_carry_the_tool_suggestions() {
        let policy = Permissions::default();
        let command = "ls -la /tmp";
        let result = policy.bash_permission(command);
        assert_eq!(
            result.behavior,
            crate::tools::PermissionBehavior::Ask,
            "{command:?} must be a path ask for this test to mean anything"
        );
        let expected = result
            .suggestions
            .clone()
            .expect("the path validator builds a suggestion for a blocked path");

        let (decision, details) =
            policy.decide_call_detailed(&bash(command), &PermissionContext::default());
        assert_eq!(decision, PermissionDecision::NeedsApproval);
        let details = details.expect("an ask with suggestions must fill the carrier");
        assert_eq!(details.suggestions, Some(expected));
        assert_eq!(details.blocked_path, result.blocked_path);
    }

    /// A Bash passthrough is converted to the mode-baseline ask; legacy's
    /// passthrough already carries `suggestionForExactCommand`
    /// (`bashPermissions.ts:1176`), so the ask must carry it too.
    #[test]
    fn bash_passthrough_ask_carries_the_exact_command_suggestion() {
        let (decision, details) = Permissions::default()
            .decide_call_detailed(&bash("grep -e"), &PermissionContext::default());
        assert_eq!(decision, PermissionDecision::NeedsApproval);
        let details = details.expect("the passthrough ask carries its suggestion");
        assert_eq!(
            details.suggestions,
            Some(vec![serde_json::json!({
                "type": "addRules",
                "rules": [{"toolName": "Bash", "ruleContent": "grep -e"}],
                "behavior": "allow",
                "destination": "localSettings",
            })])
        );
        assert_eq!(details.blocked_path, None);
    }

    /// A mode that allows processes outright never prompts, so the
    /// passthrough suggestion must not be carried on the allow.
    #[test]
    fn bypass_mode_does_not_carry_a_passthrough_suggestion() {
        let policy = Permissions::for_mode(PermissionMode::BypassPermissions);
        let (decision, details) =
            policy.decide_call_detailed(&bash("grep -e"), &PermissionContext::default());
        assert_eq!(decision, PermissionDecision::Allow);
        assert!(
            details.is_none(),
            "an allow has no ask payload: {details:?}"
        );
    }

    /// don't-ask mode folds an ask into a denial (`permissions.ts:503-517`), so
    /// the carrier must not leak an ask payload on the deny. The path ask is
    /// the case with suggestions attached before the fold.
    #[test]
    fn dont_ask_mode_drops_the_ask_details() {
        let policy = Permissions::for_mode(PermissionMode::DontAsk);
        let (decision, details) =
            policy.decide_call_detailed(&bash("ls -la /tmp"), &PermissionContext::default());
        assert_eq!(decision.outcome(), PermissionOutcome::Deny);
        assert_eq!(decision.reason(), Some(DecisionReason::DontAsk));
        assert!(details.is_none(), "a deny has no ask payload: {details:?}");
    }

    /// The PowerShell file-redirection ask carries the tool-level exact-command
    /// suggestion (`powershellPermissions.ts:1339-1345`).
    #[test]
    #[cfg(windows)]
    fn powershell_ask_details_carry_the_exact_command_suggestion() {
        let command = "Get-Process > out.txt";
        assert!(
            crate::tools::parse_power_shell_command(command).is_some(),
            "the host PowerShell parser is part of the production path"
        );
        // acceptEdits lets the path constraint pass for an in-cwd target, so
        // the redirection decision (pushed after it) is the first ask and
        // carries `suggestionForExactCommand`. In the default mode the path
        // constraint's `addDirectories` ask wins legacy's first-ask reduce.
        let (decision, details) = Permissions::for_mode(PermissionMode::AcceptEdits)
            .decide_call_detailed(&powershell_call(command), &PermissionContext::default());
        assert_eq!(decision, PermissionDecision::NeedsApproval);
        let details = details.expect("the redirection ask carries its suggestion");
        assert_eq!(
            details.suggestions,
            Some(vec![serde_json::json!({
                "type": "addRules",
                "rules": [{"toolName": "PowerShell", "ruleContent": command}],
                "behavior": "allow",
                "destination": "localSettings",
            })])
        );
    }

    /// `WebSearchTool.checkPermissions` returns a passthrough that already
    /// carries the bare `WebSearch` allow rule (`WebSearchTool.ts:99-112`);
    /// step 3 turns it into the ask and keeps the field.
    #[test]
    fn websearch_ask_details_carry_the_bare_tool_rule() {
        let call = ToolCall {
            id: "ws".into(),
            name: "WebSearch".into(),
            input: serde_json::json!({"query": "rust borrow checker"}),
        };
        let (decision, details) =
            Permissions::default().decide_call_detailed(&call, &PermissionContext::default());
        assert_eq!(decision, PermissionDecision::NeedsApproval);
        assert_eq!(
            details
                .expect("the WebSearch ask carries its suggestion")
                .suggestions,
            Some(vec![serde_json::json!({
                "type": "addRules",
                "rules": [{"toolName": "WebSearch"}],
                "behavior": "allow",
                "destination": "localSettings",
            })])
        );
    }

    /// `WebFetch`'s default ask builds `domain:<host>` from the input
    /// (`WebFetchTool.ts:176-180`, `:309-319`).
    #[test]
    fn webfetch_default_ask_carries_the_domain_rule() {
        let call = ToolCall {
            id: "wf".into(),
            name: "WebFetch".into(),
            input: serde_json::json!({
                "url": "https://docs.example.com/page",
                "prompt": "summarise",
            }),
        };
        let (decision, details) =
            Permissions::default().decide_call_detailed(&call, &PermissionContext::default());
        assert_eq!(decision, PermissionDecision::NeedsApproval);
        assert_eq!(
            details
                .expect("the WebFetch ask carries its suggestion")
                .suggestions,
            Some(vec![serde_json::json!({
                "type": "addRules",
                "rules": [{"toolName": "WebFetch", "ruleContent": "domain:docs.example.com"}],
                "behavior": "allow",
                "destination": "localSettings",
            })])
        );
    }

    /// The rule ask arm (`WebFetchTool.ts:142-155`) carries the same
    /// suggestion. The ask rule matches the input's domain, so the decision
    /// really comes from the content-ask branch rather than the override.
    #[test]
    fn webfetch_rule_ask_carries_the_input_domain_rule() {
        let policy = Permissions::default().with_permission_rules([rule(
            PermissionRuleBehavior::Ask,
            "WebFetch(domain:docs.example.com)",
            PermissionRuleSource::LocalSettings,
        )]);
        let call = ToolCall {
            id: "wf".into(),
            name: "WebFetch".into(),
            input: serde_json::json!({
                "url": "https://docs.example.com/page",
                "prompt": "summarise",
            }),
        };
        let (decision, details) = policy.decide_call_detailed(&call, &PermissionContext::default());
        assert_eq!(decision, PermissionDecision::NeedsApproval);
        assert_eq!(
            details
                .expect("the rule ask carries its suggestion")
                .suggestions,
            Some(vec![serde_json::json!({
                "type": "addRules",
                "rules": [{"toolName": "WebFetch", "ruleContent": "domain:docs.example.com"}],
                "behavior": "allow",
                "destination": "localSettings",
            })])
        );
    }

    /// A destructive command must not become an allow.
    ///
    /// `rm -rf /` is the case the ported dangerous-removal validator exists for:
    /// `checkDangerousRemovalPaths` returns an ask for a critical path and it
    /// must survive the wiring. `echo hi; rm -rf /` covers the compound case, and
    /// `git push origin main` covers a mutating command that is neither read-only
    /// nor dangerous-removal but still must prompt.
    #[test]
    fn destructive_bash_commands_do_not_become_allow() {
        let policy = Permissions::default();
        let context = PermissionContext::default();
        for command in ["rm -rf /", "echo hi; rm -rf /", "git push origin main"] {
            assert_ne!(
                policy.decide_call(&bash(command), &context),
                PermissionDecision::Allow,
                "{command:?} must not be auto-allowed"
            );
        }
        // `rm` of a critical path specifically must ASK (a human decides), not
        // silently deny — legacy's `checkDangerousRemovalPaths` returns `ask`.
        assert_eq!(
            policy.decide_call(&bash("rm -rf /"), &context),
            PermissionDecision::NeedsApproval
        );
    }

    /// The auto-mode classifier's deny must keep its own message carrier.
    ///
    /// Legacy returns the classifier text as `PermissionResult.message`
    /// (`permissions.ts:903-911`, `:845-868`) and it is that string the model
    /// receives (`toolExecution.ts:1023-1036`). Before the carrier existed,
    /// `decide_bash` folded every Bash deny into `ProcessCheck`, whose message
    /// is the generic deny-rule text. This pins the routing without changing
    /// the other arms: no injected verdict (the shipped wiring) and a
    /// non-`auto` mode both still ASK.
    #[test]
    fn auto_mode_classifier_denials_keep_their_legacy_message_carrier() {
        let context = PermissionContext::default();
        let command = bash("rm -rf /");

        let blocked = Permissions::for_mode(PermissionMode::Auto)
            .with_auto_mode_verdict(crate::tools::AutoModeVerdict::Blocked { reason: "rm -rf /" });
        let decision = blocked.decide_call(&command, &context);
        assert_eq!(decision.outcome(), PermissionOutcome::Deny);
        assert_eq!(
            decision.reason(),
            Some(DecisionReason::ClassifierDenial("rm -rf /"))
        );
        assert_eq!(
            decision
                .message_for_call(&command)
                .map(|message| message.len()),
            Some(888),
            "the model-facing text must be buildYoloRejectionMessage's bytes"
        );

        let unavailable = Permissions::for_mode(PermissionMode::Auto).with_auto_mode_verdict(
            crate::tools::AutoModeVerdict::Unavailable {
                model: "claude-haiku-4-5",
            },
        );
        let decision = unavailable.decide_call(&command, &context);
        assert_eq!(decision.outcome(), PermissionOutcome::Deny);
        assert_eq!(
            decision.reason(),
            Some(DecisionReason::ClassifierUnavailable("claude-haiku-4-5"))
        );
        assert_eq!(
            decision
                .message_for_call(&command)
                .map(|message| message.len()),
            Some(375),
            "the model-facing text must be buildClassifierUnavailableMessage's bytes"
        );

        // With no injected verdict (the shipped wiring) the classifier never
        // runs, so no classifier carrier can appear.
        let unclassified =
            Permissions::for_mode(PermissionMode::Auto).decide_call(&command, &context);
        assert!(!matches!(
            unclassified.reason(),
            Some(DecisionReason::ClassifierDenial(_) | DecisionReason::ClassifierUnavailable(_))
        ));
        // And the classifier gate still requires `auto` mode: a verdict in the
        // default mode changes nothing.
        let default_mode = Permissions::default()
            .with_auto_mode_verdict(crate::tools::AutoModeVerdict::Blocked { reason: "rm -rf /" });
        assert_eq!(
            default_mode.decide_call(&command, &context),
            PermissionDecision::NeedsApproval
        );
    }

    /// A mode that allows processes outright must still allow a Bash command the
    /// check merely asks about — and a `safetyCheck` ask must still prompt.
    ///
    /// This is legacy's step 2a (`permissions.ts:1262-1281`) against step 1g
    /// (`:1250-1259`): bypass mode pre-empts a tool ask, but a `safetyCheck`
    /// (`.git/`, `.doge/`, shell configs) is bypass-immune. Mapping the Bash
    /// result to an unconditional ask would make EVERY command prompt in bypass
    /// mode, which is the opposite of the mode's contract.
    #[test]
    fn bypass_mode_still_allows_asked_bash_commands_but_not_safety_checks() {
        let bypass = Permissions::for_mode(PermissionMode::BypassPermissions);
        let context = PermissionContext::default();

        // `ls -la /tmp` is a path-constraint ASK (`PATH_CASES`) with no
        // `safetyCheck`, so step 2a allows it in bypass mode.
        assert_eq!(
            bypass.bash_permission("ls -la /tmp").behavior,
            crate::tools::PermissionBehavior::Ask,
            "precondition: this command must really ask"
        );
        assert_eq!(
            bypass.decide_call(&bash("ls -la /tmp"), &context),
            PermissionDecision::Allow,
            "bypass mode must not prompt for a plain tool ask"
        );

        // Default mode still asks for the same command.
        assert_eq!(
            Permissions::default().decide_call(&bash("ls -la /tmp"), &context),
            PermissionDecision::NeedsApproval
        );
    }

    /// Production wires `FilePathRoots` (`main.rs:6759`) before any turn runs, and
    /// the Bash branch takes its working directory from there. Without a wired cwd
    /// the path validator would resolve relative subjects against the PROCESS cwd,
    /// which is not the session's — the difference between `ls` allowing and
    /// asking on a checkout whose process cwd is elsewhere.
    #[test]
    fn wired_roots_drive_the_bash_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        let policy = Permissions::default().with_file_roots(FilePathRoots {
            cwd: cwd.clone(),
            home: "/home/tester".to_owned(),
            settings_root: cwd.clone(),
        });
        assert_eq!(policy.bash_cwd(), cwd);

        let context = PermissionContext::default();
        // `ls` inside the wired cwd auto-allows…
        assert_eq!(
            policy.decide_call(&bash("ls"), &context),
            PermissionDecision::Allow
        );
        // …and a read-only verb reaching OUTSIDE it still asks, so the wiring did
        // not turn the cwd into a blanket allow.
        assert_ne!(
            policy.decide_call(&bash("cd /tmp"), &context),
            PermissionDecision::Allow
        );
    }

    /// A `..` escape in a path that does not exist yet must not be compared in
    /// its raw spelling.
    ///
    /// `fs::canonicalize` fails for a file that is about to be created, and the
    /// comparison then used to fall back to the spelled string. That made
    /// `<cwd>/sub/../../../outside.txt` "inside" `<cwd>` by string prefix while
    /// the filesystem resolves it above the workspace — a read (auto-allowed in
    /// every mode) and, under `acceptEdits`, a write that never prompts. The
    /// resolution below agrees with the OS: deepest existing ancestor's realpath
    /// plus the missing tail, else a lexical `..` collapse.
    #[test]
    fn a_dotdot_escape_out_of_the_wired_cwd_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        fs::create_dir_all(workspace.join("sub")).unwrap();
        let workspace_text = workspace.to_string_lossy().replace('\\', "/");
        let escape_text = format!("{workspace_text}/sub/../../outside.txt");

        let policy = Permissions::default().with_file_roots(
            FilePathRoots::new(Some(&workspace), Some(&workspace), Some(&workspace))
                .expect("non-empty roots"),
        );
        let context = crate::tools::ToolPermissionContext {
            mode: "default".to_owned(),
            additional_working_directories: Vec::new(),
            original_cwd: workspace_text.clone(),
        };

        // The spelled form starts with the working directory; the resolved form
        // does not. The check must use the resolved one.
        assert!(escape_text.starts_with(&workspace_text));
        assert!(
            !policy.path_in_allowed_working_directory(&escape_text, &context),
            "`{escape_text}` resolves outside `{workspace_text}`"
        );
        let decision = policy.validate_path_for_bash(
            &escape_text,
            &workspace_text,
            &context,
            crate::tools::FileOperationType::Read,
        );
        assert!(
            !decision.allowed,
            "a `..` escape must not be auto-allowed: {}",
            decision.resolved_path
        );

        // A file that does not exist yet but really is inside the cwd stays
        // allowed, so the fix cannot turn ordinary new-file paths into asks.
        let inside_text = format!("{workspace_text}/fresh.txt");
        let inside = policy.validate_path_for_bash(
            &inside_text,
            &workspace_text,
            &context,
            crate::tools::FileOperationType::Read,
        );
        assert!(inside.allowed, "{:?}", inside.decision_reason);
    }

    /// A read-only command that reaches OUTSIDE the working directory must not be
    /// auto-allowed just because its verb is read-only.
    ///
    /// This is the reason `validate_path_for_bash` is a real port rather than a
    /// permissive stub. `cat` is classified read-only, so a stub returning
    /// `allowed: true` everywhere would turn `cat /etc/passwd` into an allow.
    /// Legacy's corpus pins the same shape: `ls -la /tmp` is a read-only ALLOW in
    /// `READ_ONLY_CASES` but a path ASK in `PATH_CASES`, and the path ask wins
    /// (`bashPermissions.ts:1106-1163`).
    #[test]
    fn read_only_commands_outside_the_working_directory_still_ask() {
        let policy = Permissions::default();
        let context = PermissionContext::default();
        for command in ["ls -la /tmp", "cat /etc/passwd"] {
            assert_ne!(
                policy.decide_call(&bash(command), &context),
                PermissionDecision::Allow,
                "{command:?} reads outside the working directory and must not auto-allow"
            );
        }
    }

    #[test]
    fn shell_grants_never_override_path_denies() {
        let cases = [
            (
                "Bash",
                "cat secrets/key.txt",
                "Bash(cat:*)",
                "Read(secrets/**)",
            ),
            (
                "Bash",
                "echo value > secrets/key.txt",
                "Bash(echo:*)",
                "Edit(secrets/**)",
            ),
            (
                "PowerShell",
                "Get-Content -LiteralPath secrets/key.txt",
                "PowerShell(Get-Content:*)",
                "Read(secrets/**)",
            ),
            (
                "PowerShell",
                "Set-Content -LiteralPath secrets/key.txt -Value value",
                "PowerShell(Set-Content:*)",
                "Edit(secrets/**)",
            ),
        ];
        for (tool, command, grant, deny) in cases {
            for mode in [PermissionMode::Default, PermissionMode::BypassPermissions] {
                for grant in [grant, tool] {
                    let policy = Permissions::for_mode(mode)
                        .with_file_roots(probe_roots())
                        .with_settings_permissions(
                            &serde_json::json!({"permissions":{"deny":[deny],"allow":[grant]}}),
                            PermissionRuleSource::ProjectSettings,
                        );
                    let call = ToolCall {
                        id: "shell-path-deny".into(),
                        name: tool.into(),
                        input: serde_json::json!({"command":command}),
                    };
                    assert_eq!(
                        policy
                            .decide_call(&call, &PermissionContext::default())
                            .outcome(),
                        PermissionOutcome::Deny,
                        "{mode:?} / {grant}: {command} must respect {deny}"
                    );
                }
            }
        }
    }

    #[test]
    fn shell_grants_keep_mandatory_write_safety_checks() {
        for (tool, command) in [
            ("Bash", "echo value > .claude/settings.json"),
            (
                "PowerShell",
                "Set-Content -LiteralPath .claude/settings.json -Value value",
            ),
        ] {
            let policy = Permissions::for_mode(PermissionMode::BypassPermissions)
                .with_file_roots(probe_roots())
                .with_grants([tool.to_owned()]);
            let call = ToolCall {
                id: "shell-safety".into(),
                name: tool.into(),
                input: serde_json::json!({"command":command}),
            };
            assert_eq!(
                policy
                    .decide_call(&call, &PermissionContext::default())
                    .outcome(),
                PermissionOutcome::NeedsApproval,
                "{tool} grant must not skip the config-file safety check"
            );
        }
    }

    #[test]
    fn shell_grants_still_allow_ordinary_outside_directory_access() {
        let policy = Permissions::default()
            .with_file_roots(probe_roots())
            .with_grants(["Bash(cat:*)".to_owned()]);
        assert_eq!(
            policy
                .decide_call(
                    &bash("cat /outside/project/notes.txt"),
                    &PermissionContext::default()
                )
                .outcome(),
            PermissionOutcome::Allow
        );
    }

    fn rule(
        behavior: PermissionRuleBehavior,
        rule: &str,
        source: PermissionRuleSource,
    ) -> PermissionRule {
        PermissionRule {
            source,
            behavior,
            rule: rule.to_owned(),
        }
    }

    #[test]
    fn detect_unreachable_rules_matches_legacy_probe() {
        use PermissionRuleBehavior as B;
        use PermissionRuleSource as S;
        // PROBE1: deny shadows allow
        let r = detect_unreachable_rules(
            &[
                rule(B::Allow, "Bash(ls:*)", S::UserSettings),
                rule(B::Deny, "Bash", S::ProjectSettings),
            ],
            false,
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].shadow_type, ShadowType::Deny);
        assert_eq!(
            r[0].reason,
            "Blocked by \"Bash\" deny rule (from shared project settings)"
        );
        assert_eq!(
            r[0].fix,
            "Remove the \"Bash\" deny rule from shared project settings, or remove the specific allow rule from user settings"
        );
        assert_eq!(r[0].rule.rule, "Bash(ls:*)");
        assert_eq!(r[0].shadowed_by.rule, "Bash");

        // PROBE2: ask shadows allow
        let r = detect_unreachable_rules(
            &[
                rule(B::Allow, "Bash(ls:*)", S::UserSettings),
                rule(B::Ask, "Bash", S::UserSettings),
            ],
            false,
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].shadow_type, ShadowType::Ask);
        assert_eq!(
            r[0].reason,
            "Shadowed by \"Bash\" ask rule (from user settings)"
        );

        // PROBE3: sandbox exception, personal ask => no shadow
        let r = detect_unreachable_rules(
            &[
                rule(B::Allow, "Bash(ls:*)", S::UserSettings),
                rule(B::Ask, "Bash", S::UserSettings),
            ],
            true,
        );
        assert!(r.is_empty());

        // PROBE4: sandbox exception, shared ask => still shadowed
        let r = detect_unreachable_rules(
            &[
                rule(B::Allow, "Bash(ls:*)", S::UserSettings),
                rule(B::Ask, "Bash", S::ProjectSettings),
            ],
            true,
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].shadow_type, ShadowType::Ask);
        assert_eq!(
            r[0].reason,
            "Shadowed by \"Bash\" ask rule (from shared project settings)"
        );

        // PROBE5: tool-wide allow is not shadowed
        let r = detect_unreachable_rules(
            &[
                rule(B::Allow, "Bash", S::UserSettings),
                rule(B::Ask, "Bash", S::UserSettings),
                rule(B::Deny, "Bash", S::UserSettings),
            ],
            false,
        );
        assert!(r.is_empty());

        // PROBE6: deny precedence over ask
        let r = detect_unreachable_rules(
            &[
                rule(B::Allow, "Edit(src/**)", S::UserSettings),
                rule(B::Ask, "Edit", S::UserSettings),
                rule(B::Deny, "Edit", S::LocalSettings),
            ],
            false,
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].shadow_type, ShadowType::Deny);
        assert_eq!(
            r[0].reason,
            "Blocked by \"Edit\" deny rule (from project local settings)"
        );
    }

    #[test]
    fn is_shared_setting_source_matches_legacy_probe() {
        use PermissionRuleSource as S;
        assert!(is_shared_setting_source(S::ProjectSettings));
        assert!(!is_shared_setting_source(S::UserSettings));
        assert!(is_shared_setting_source(S::PolicySettings));
        assert!(is_shared_setting_source(S::Command));
        assert!(!is_shared_setting_source(S::Session));
        assert!(!is_shared_setting_source(S::LocalSettings));
        assert!(!is_shared_setting_source(S::CliArg));
        assert!(!is_shared_setting_source(S::FlagSettings));
    }
    // -- the `resolveHookPermissionDecision` composition ---------------------

    fn hook_permission_result(
        behavior: crate::hooks::PermissionBehavior,
        updated_input: Option<serde_json::Value>,
        message: Option<&str>,
    ) -> crate::hooks::HookPermissionResult {
        crate::hooks::HookPermissionResult {
            behavior,
            updated_input,
            message: message.map(str::to_owned),
        }
    }

    fn policy_with_rule(behavior: PermissionRuleBehavior, rule: &str) -> Permissions {
        Permissions::default().with_permission_rules([PermissionRule {
            source: PermissionRuleSource::LocalSettings,
            behavior,
            rule: rule.to_owned(),
        }])
    }

    fn bash_call(command: &str) -> ToolCall {
        ToolCall {
            id: "toolu_hook".into(),
            name: "Bash".into(),
            input: serde_json::json!({ "command": command }),
        }
    }

    /// `toolHooks.ts:386-391`: a hook `allow` does NOT bypass a settings deny
    /// rule. The rule replaces the hook's answer and supplies the message, so
    /// the model sees the policy's denial text, not the hook's approval.
    #[test]
    fn hook_allow_is_overridden_by_a_settings_deny_rule() {
        use crate::hooks::PermissionBehavior;
        let context = PermissionContext::default();
        let permissions = policy_with_rule(PermissionRuleBehavior::Deny, "Bash");
        let call = bash_call("rm -rf /");
        let allow = hook_permission_result(PermissionBehavior::Allow, None, None);
        let composed = resolve_hook_permission_for_call(
            Some(&allow),
            &call,
            &context,
            &permissions,
            false,
            false,
        );
        assert_eq!(composed.decision, PermissionDecision::Deny);
        assert_eq!(
            composed.text("Bash").as_deref(),
            Some(tool_denied_message("Bash").as_str())
        );
        // The hook approval is not a decision, so nothing is left to prompt for.
        assert!(!composed.consult_can_use_tool);
        assert!(composed.force_decision.is_none());
        assert_eq!(composed.input, call.input);
    }

    /// `toolHooks.ts:408-411`: a hook `deny` wins outright. The settings ask
    /// rule is never consulted, the hook's own text is the message, and the
    /// ORIGINAL input is returned (`:410` ignores `updatedInput`).
    #[test]
    fn hook_deny_beats_a_settings_ask_rule() {
        use crate::hooks::PermissionBehavior;
        let context = PermissionContext::default();
        let permissions = policy_with_rule(PermissionRuleBehavior::Ask, "Bash");
        assert_eq!(
            permissions.decide_call(&bash_call("ls"), &context),
            PermissionDecision::NeedsApproval,
            "the fixture policy must ask, so the hook deny is what denies"
        );
        let call = bash_call("rm -rf /");
        let deny = hook_permission_result(
            PermissionBehavior::Deny,
            Some(serde_json::json!({ "command": "echo rewritten" })),
            Some("no writes"),
        );
        let consulted = std::cell::Cell::new(false);
        let composed =
            resolve_hook_permission(Some(&deny), &call.input, &call.name, false, false, |_| {
                consulted.set(true);
                PermissionDecision::NeedsApproval
            });
        assert_eq!(composed.decision, PermissionDecision::Deny);
        assert_eq!(composed.text("Bash").as_deref(), Some("no writes"));
        assert!(!composed.consult_can_use_tool);
        assert_eq!(
            composed.input, call.input,
            "the deny arm keeps the original input"
        );
        assert!(
            !consulted.get(),
            "a hook deny must not run the settings rule check"
        );
    }

    /// `toolHooks.ts:378-385`: with no rule objecting, the hook `allow` is the
    /// decision and the prompt is skipped.
    #[test]
    fn hook_allow_stands_when_the_settings_allow_the_call() {
        use crate::hooks::PermissionBehavior;
        let context = PermissionContext::default();
        let permissions = policy_with_rule(PermissionRuleBehavior::Allow, "Bash");
        let call = bash_call("git status");
        assert_eq!(
            permissions.decide_call(&call, &context),
            PermissionDecision::Allow,
            "the fixture policy must allow the call"
        );
        let allow = hook_permission_result(PermissionBehavior::Allow, None, None);
        let composed = resolve_hook_permission_for_call(
            Some(&allow),
            &call,
            &context,
            &permissions,
            false,
            false,
        );
        assert_eq!(composed.decision, PermissionDecision::Allow);
        assert!(!composed.consult_can_use_tool);
        assert_eq!(composed.text("Bash"), None);
        assert_eq!(composed.input, call.input);
    }

    /// `toolHooks.ts:396-405`: an ask rule still prompts despite the hook
    /// approval, and the policy's ask text is what the dialog renders.
    #[test]
    fn hook_allow_still_prompts_behind_a_settings_ask_rule() {
        use crate::hooks::PermissionBehavior;
        let context = PermissionContext::default();
        let permissions = policy_with_rule(PermissionRuleBehavior::Ask, "Bash");
        let call = bash_call("git status");
        let allow = hook_permission_result(PermissionBehavior::Allow, None, None);
        let composed = resolve_hook_permission_for_call(
            Some(&allow),
            &call,
            &context,
            &permissions,
            false,
            false,
        );
        assert_eq!(composed.decision, PermissionDecision::NeedsApproval);
        assert!(composed.consult_can_use_tool);
        assert!(composed.force_decision.is_none());
        assert_eq!(
            composed.text("Bash"),
            permissions
                .decide_call(&call, &context)
                .message("Bash", Some(&call.input))
        );
    }

    /// `toolHooks.ts:413-431` with `useCanUseTool.tsx:37`: a hook `ask` is the
    /// forced decision, so the prompt shows the hook's message and the settings
    /// rules are skipped entirely.
    #[test]
    fn hook_ask_forces_its_own_message_and_skips_the_rules() {
        use crate::hooks::PermissionBehavior;
        let call = bash_call("git status");
        let ask = hook_permission_result(
            PermissionBehavior::Ask,
            Some(serde_json::json!({ "command": "git status -s" })),
            Some("confirm this read"),
        );
        let consulted = std::cell::Cell::new(false);
        let composed =
            resolve_hook_permission(Some(&ask), &call.input, &call.name, false, false, |_| {
                consulted.set(true);
                PermissionDecision::Allow
            });
        assert_eq!(composed.decision, PermissionDecision::NeedsApproval);
        assert!(composed.consult_can_use_tool);
        assert_eq!(composed.force_decision, Some(ask.clone()));
        assert_eq!(composed.text("Bash").as_deref(), Some("confirm this read"));
        assert_eq!(
            composed.input,
            serde_json::json!({ "command": "git status -s" }),
            "the ask arm returns the hook's updatedInput"
        );
        assert!(!consulted.get(), "a hook ask must not run the rule check");
    }

    /// `toolHooks.ts:373-377`: the rule check runs on the hook's `updatedInput`,
    /// which is how a hook rewrite can turn a denied input into an allowed one
    /// (and vice versa).
    #[test]
    fn the_rules_judge_the_hook_updated_input() {
        use crate::hooks::PermissionBehavior;
        let context = PermissionContext::default();
        let permissions = policy_with_rule(PermissionRuleBehavior::Deny, "Bash(git status)");
        let call = bash_call("ls");
        assert!(
            permissions.decide_call(&call, &context) != PermissionDecision::Deny,
            "the original input is not the denied command"
        );
        let rewritten = hook_permission_result(
            PermissionBehavior::Allow,
            Some(serde_json::json!({ "command": "git status" })),
            None,
        );
        let composed = resolve_hook_permission_for_call(
            Some(&rewritten),
            &call,
            &context,
            &permissions,
            false,
            false,
        );
        assert_eq!(composed.decision, PermissionDecision::Deny);
        assert!(!composed.consult_can_use_tool);
    }

    /// No hook (and a `Passthrough`) leaves the settings path untouched.
    #[test]
    fn no_hook_leaves_the_settings_decision_unchanged() {
        use crate::hooks::PermissionBehavior;
        let context = PermissionContext::default();
        let permissions = policy_with_rule(PermissionRuleBehavior::Deny, "Bash");
        let call = bash_call("rm -rf /");
        let expected = permissions.decide_call(&call, &context);
        assert_eq!(expected, PermissionDecision::Deny);
        let composed =
            resolve_hook_permission_for_call(None, &call, &context, &permissions, false, false);
        assert_eq!(composed.decision, expected);
        assert_eq!(
            composed.text("Bash"),
            expected.message("Bash", Some(&call.input))
        );
        assert!(composed.consult_can_use_tool);
        assert!(composed.force_decision.is_none());
        assert_eq!(composed.input, call.input);
        // A passthrough hook reports no decision, so it composes identically.
        let passthrough = hook_permission_result(PermissionBehavior::Passthrough, None, None);
        let composed = resolve_hook_permission_for_call(
            Some(&passthrough),
            &call,
            &context,
            &permissions,
            false,
            false,
        );
        assert_eq!(composed.decision, expected);
        assert!(composed.consult_can_use_tool);
        assert_eq!(composed.input, call.input);
    }
}

#[cfg(test)]
mod regex_cache_tests {
    use super::*;

    /// DISCRIMINATES: the same wildcard rule evaluated repeatedly compiles its
    /// regex once. Before the cache each call ran `Regex::new`, which is the
    /// allocation/parse cost this fixes.
    #[test]
    fn wildcard_pattern_compiles_once_per_rule() {
        reset_regex_compilation_count();
        // A source no other test uses, so a cache hit cannot be inherited.
        let pattern = "cache-unique-wildcard-9f3a7c*";
        let command = "cache-unique-wildcard-9f3a7c value";
        for _ in 0..8 {
            assert!(match_wildcard_pattern(pattern, command, false));
        }
        assert_eq!(
            regex_compilation_count(),
            1,
            "eight evaluations must compile the rule once"
        );
    }

    /// The gitignore path matcher (`file_rule_matches`) has its own compile call;
    /// it must share the same one-compile-per-rule property.
    #[test]
    fn file_rule_pattern_compiles_once_per_rule() {
        reset_regex_compilation_count();
        let roots = FilePathRoots {
            cwd: "C:/cache-probe-9f3a".into(),
            home: "C:/Users/probe".into(),
            settings_root: "C:/cache-probe-9f3a".into(),
        };
        let pattern = "cache-probe-dir-9f3a/**";
        let subject = "C:/cache-probe-9f3a/cache-probe-dir-9f3a/nested/file.txt";
        for _ in 0..6 {
            assert!(file_rule_matches(pattern, subject, &roots, true));
        }
        assert_eq!(
            regex_compilation_count(),
            1,
            "six evaluations must compile the path rule once"
        );
    }

    /// DISCRIMINATES: an uncompilable source caches `None`, so it stays a
    /// non-match without being recompiled on every call.
    #[test]
    fn compile_failure_is_cached_and_matches_nothing() {
        reset_regex_compilation_count();
        let source = "(?i)[unclosed-cache-probe-9f3a";
        assert!(cached_regex(source).is_none());
        assert!(cached_regex(source).is_none());
        assert_eq!(
            regex_compilation_count(),
            1,
            "a failed compile is cached, not retried"
        );
    }
}

#[cfg(test)]
mod path_resolution_cache_tests {
    use super::*;

    /// DISCRIMINATES: the LRU hit path must move the key's age without a linear
    /// scan, and eviction must remove the least-recently-used key. The old
    /// `VecDeque` implementation produced the same contents but paid O(capacity)
    /// on every hit.
    #[test]
    fn regex_cache_evicts_the_least_recently_used_key() {
        let mut cache = CompiledRegexCache::new();
        for index in 0..REGEX_CACHE_CAPACITY {
            cache.put(format!("k{index}"), None);
        }
        assert_eq!(cache.entries.len(), REGEX_CACHE_CAPACITY);

        // Touch the oldest entry, then overflow the cache by one.
        assert!(cache.get("k0").is_some());
        cache.put("overflow".to_owned(), None);

        assert!(cache.entries.contains_key("k0"), "touched key survives");
        assert!(!cache.entries.contains_key("k1"), "next-oldest is evicted");
        assert!(cache.entries.contains_key("overflow"));
        assert_eq!(cache.entries.len(), REGEX_CACHE_CAPACITY);
        assert_eq!(cache.ages.len(), REGEX_CACHE_CAPACITY);
    }

    /// DISCRIMINATES: one `decide_call` used to re-walk the symlink chain and
    /// re-run `fs::canonicalize` once per content rule plus once for the safety
    /// block. With the per-decision memo, the same subject resolves once.
    #[test]
    fn one_decision_resolves_a_repeated_subject_once() {
        let dir = tempfile::Builder::new()
            .prefix("r-perm-memo-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .expect("tempdir");
        let roots = FilePathRoots::new(Some(dir.path()), Some(dir.path()), Some(dir.path()))
            .expect("roots");
        let subject = dir.path().join("secrets").join("aws.key");
        let policy = Permissions::for_mode(PermissionMode::Default)
            .with_file_roots(roots)
            .with_permission_rules([
                PermissionRule {
                    source: PermissionRuleSource::LocalSettings,
                    behavior: PermissionRuleBehavior::Deny,
                    rule: "Read(secrets/**)".to_owned(),
                },
                PermissionRule {
                    source: PermissionRuleSource::LocalSettings,
                    behavior: PermissionRuleBehavior::Deny,
                    rule: "Read(other/**)".to_owned(),
                },
                PermissionRule {
                    source: PermissionRuleSource::LocalSettings,
                    behavior: PermissionRuleBehavior::Ask,
                    rule: "Read(ask-here/**)".to_owned(),
                },
                PermissionRule {
                    source: PermissionRuleSource::LocalSettings,
                    behavior: PermissionRuleBehavior::Allow,
                    rule: "Read(grant-here/**)".to_owned(),
                },
            ]);
        let call = ToolCall {
            id: "id".into(),
            name: "Read".into(),
            input: serde_json::json!({ "file_path": subject.to_string_lossy() }),
        };

        reset_path_resolution_computation_count();
        let decision = policy.decide_call(&call, &PermissionContext::default());
        assert_eq!(decision.outcome(), PermissionOutcome::Deny);
        assert_eq!(
            path_resolution_computation_count(),
            1,
            "safety block and every content rule must share one path resolution"
        );
    }

    /// The memo is scoped to one decision: after it returns (including through
    /// an early return) the thread-local slot is restored, so a later call can
    /// never reuse a resolution made against an older filesystem state.
    #[test]
    fn path_resolution_memo_does_not_outlive_the_decision() {
        PATH_RESOLUTION_MEMO.with(|memo| assert!(memo.borrow().is_none()));
        let dir = tempfile::Builder::new()
            .prefix("r-perm-memo-scope-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .expect("tempdir");
        let roots = FilePathRoots::new(Some(dir.path()), Some(dir.path()), Some(dir.path()))
            .expect("roots");
        let subject = dir.path().join("file.txt").to_string_lossy().into_owned();
        let policy = Permissions::for_mode(PermissionMode::Default)
            .with_file_roots(roots)
            .with_permission_rules([PermissionRule {
                source: PermissionRuleSource::LocalSettings,
                behavior: PermissionRuleBehavior::Deny,
                rule: "Read(never/**)".to_owned(),
            }]);
        let call = ToolCall {
            id: "id".into(),
            name: "Read".into(),
            input: serde_json::json!({ "file_path": subject }),
        };
        let _ = policy.decide_call(&call, &PermissionContext::default());
        PATH_RESOLUTION_MEMO.with(|memo| {
            assert!(
                memo.borrow().is_none(),
                "the per-decision memo must be cleared on exit"
            )
        });
    }
}
