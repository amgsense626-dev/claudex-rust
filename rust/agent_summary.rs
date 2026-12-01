//! Agent Summary — port of the pure decision core of
//! `src/services/AgentSummary/agentSummary.ts` (179 physical lines, LF in the
//! committed blob, one file in the directory — not two as some inventory rows
//! say).
//!
//! Legacy behaviour: every 30 s a coordinator/SDK-gated sub-agent's transcript
//! is re-read from disk, cleaned, and handed to a *cache-sharing fork* that is
//! asked to describe its most recent action in 3-5 words. The result lands on
//! `AgentProgress.summary` for the SDK subagent panel.
//!
//! ## Reachability (verified this round against legacy, not assumed)
//!
//! There are three physical `startAgentSummarization(` call sites —
//! `agentToolUtils.ts:545`, `AgentTool.tsx:854` and `AgentTool.tsx:936` (the
//! latter two are `.tsx`, so a `*.ts`-only grep misses them). Their gates are
//! not identical:
//!
//! * `agentToolUtils.ts:544` runs only when its `enableSummarization`
//!   parameter is true, and both suppliers pass the same OR of three
//!   predicates — `AgentTool.tsx:750` and `resumeAgent.ts:250-253`:
//!   `isCoordinatorMode() || isForkSubagentEnabled() ||
//!   getSdkAgentProgressSummariesEnabled()`.
//! * `AgentTool.tsx:851` and `:933` gate on
//!   `getSdkAgentProgressSummariesEnabled()` alone (plus a task id at `:851`),
//!   so those two are *narrower* than the OR, never wider.
//!
//! So the SDK predicate is the only one that can open any of the three sites
//! on its own, and every site is closed unless at least one predicate holds:
//!
//! * `isCoordinatorMode()` — `src/coordinator/coordinatorMode.ts:36` returns
//!   `false` unless `feature('COORDINATOR_MODE')`. Reported by the previous
//!   lane as **build-time OFF**; `feature()` is not defined anywhere under
//!   `src/`/`shims/`/`vendor/` in this restored tree, so that half of the
//!   claim is not re-verifiable from source here — only that the guard
//!   exists.
//! * `isForkSubagentEnabled()` — `src/tools/AgentTool/forkSubagent.ts:32`
//!   returns `false` unless `feature('FORK_SUBAGENT')`. Probed: **build-time
//!   OFF** (and it additionally bails for non-interactive sessions).
//! * `getSdkAgentProgressSummariesEnabled()` — `src/bootstrap/state.ts:1077`,
//!   initialised `false` at `state.ts:303` and set `true` from exactly one
//!   place: `src/cli/print.ts:2908`, inside
//!   `if (message.request.agentProgressSummaries &&
//!   getFeatureValue_CACHED_MAY_BE_STALE('tengu_slate_prism', true))`.
//!
//! The third is the only non-constant one: it is a *runtime* SDK-init opt-in
//! (`agentProgressSummaries` in an `initialize` control request) with a
//! remote-toggle default of `true`, so the service is genuinely reachable —
//! but only to an SDK consumer that asks for it, never from the TUI or from
//! `--print`. `tengu_slate_prism` itself was not observed live; the remote
//! value is unknown from this tree.
//!
//! Consequently this module is **IMPLEMENTED, not VERIFIED**: the pure core
//! matches legacy byte-for-byte under a bun differential, but no external
//! caller exists in an ordinary build to be driven against it.
//!
//! ## r138 — the resume caller landed; the summary consumer still has not
//!
//! `SendMessage`'s in-process resume branch now exists
//! (`tools::agent_tool::LocalTools::try_resume_in_process_agent` →
//! `api::subagent_runner::SubagentRunnerImpl::resume_background`), so legacy's
//! call site at `resumeAgent.ts:250-253` finally has a Rust counterpart. Its
//! `enableSummarization` argument is deliberately **not** ported:
//!
//! * `isCoordinatorMode()` needs `feature('COORDINATOR_MODE')`, hard `false`
//!   here (`skills::build_feature_enabled`).
//! * `isForkSubagentEnabled()` needs `feature('FORK_SUBAGENT')`, also hard
//!   `false`, and this tree has no fork-subagent path at all.
//! * `getSdkAgentProgressSummariesEnabled()` is written only by the SDK
//!   `initialize` control request (`cli/print.ts:2904-2909`), which this
//!   binary does not serve.
//!
//! So `summarization_enabled` is `false` for every input the resume can supply,
//! and there is no `AgentProgress.summary` consumer to receive a result. The
//! gate is pinned by
//! `subagent_runner::resume_tests::resume_start_does_not_request_agent_summaries`.
//! If an SDK control channel is ever added, this is the second place (after
//! `AgentTool`'s async path) that must call `startAgentSummarization`.
//!
//! ## What is NOT ported here (and why)
//!
//! The effecting half of `startAgentSummarization` — `getAgentTranscript`,
//! `runForkedAgent`, `AbortController`, `setTimeout`, `updateAgentSummary`,
//! `logForDebugging`/`logError` — stays unbuilt. `SummaryLoop` below models
//! the *scheduling semantics* of that half as a pure state machine so they can
//! be tested, but it owns no timer. See the module-end note for the machinery
//! a real wiring commit needs.
//!
//! ## Model selection — an observable fact, and it is "no override"
//!
//! The summary fork deliberately does **not** pick a small/fast model.
//! `agentSummary.ts` contains no `model` reference at all (grep for
//! `model|Haiku|haiku` over the file: 0 hits); the fork inherits
//! `cacheSafeParams.toolUseContext.options.mainLoopModel` — i.e. **the parent
//! sub-agent's own model** — because the whole point of the design is a
//! byte-identical cache key. The file says so twice: the header comment
//! (`agentSummary.ts:8-10`) and the `DO NOT set maxOutputTokens` block
//! (`agentSummary.ts:100-104`), which explains that any thinking-config
//! change "invalidates the cache". So the model-selection expression is:
//! none, by design. A port that "optimises" this by routing summaries to
//! Haiku would break the cache sharing that makes the feature affordable.
//!
//! ## r98 confirmation — the RESUME_NEXT park claim still holds (do not re-open)
//!
//! `docs/rust-rewrite/RESUME_NEXT.md:38-40` records this module under "Dead
//! premises — DELETED, do not re-open": *"`agent_summary.rs` is an unwired gap
//! to fix — FALSE, and it stays parked. … 23 dead-code suppressions that are
//! honest disclosure, not defect."* Re-measured r98 at this HEAD:
//! `grep -c 'allow(dead_code)' rust/agent_summary.rs` → **23** (exact match), and
//! `grep -rn '\bagent_summary::' rust --include=*.rs` outside this file → **0**
//! hits. The gate half of the claim is structural, not live-tested: both build
//! feature flags reach this CLI as hard `false` (`build_feature_enabled` at
//! `rust/skills.rs` returns a literal `false`; no bun feature bundle), and the
//! SDK predicate `getSdkAgentProgressSummariesEnabled()` is an SDK-init opt-in no
//! TUI/`--print` route can set. Verdict unchanged: **parked, no re-open.**

/// `agentSummary.ts:26` — `const SUMMARY_INTERVAL_MS = 30_000`.
#[allow(dead_code)]
pub const SUMMARY_INTERVAL_MS: u64 = 30_000;

/// `agentSummary.ts:69` — `transcript.messages.length < 3` skips the tick.
/// Together with the `!transcript` guard on the same line, this is the whole
/// trigger predicate: no transcript, or fewer than three messages, and the
/// summary is not attempted.
#[allow(dead_code)]
pub const MIN_TRANSCRIPT_MESSAGES: usize = 3;

// ---------------------------------------------------------------------------
// Reachability gates — `coordinatorMode.ts:36`, `forkSubagent.ts:32`,
// `state.ts:1077`
// ---------------------------------------------------------------------------

/// The inputs the three legacy gate predicates read, injected explicitly as
/// arguments rather than reached for, following the
/// `crate::attribution::AttributionInputs` idiom (`rust/attribution.rs:85`).
/// Each field names the legacy expression it stands in for.
///
/// A caller in a real build supplies the two `*_feature` fields from
/// `crate::skills::build_feature_enabled` (`rust/skills.rs:2269`, which returns a
/// literal `false`), so it is hard `false` in this Rust CLI (no bun feature
/// bundle) — the same documented posture other Rust modules take for `KAIROS`
/// (`rust/command_queue.rs:813-823`, whose own citation of
/// `rust/commands.rs:7976-7980` is stale: those lines are `comparison_keys`, and
/// `skills.rs:2267-2268` repeats it). They are parameters anyway so both
/// branches of each gate are testable, which a constant accessor would not be.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SummaryGateInputs<'a> {
    /// `feature('COORDINATOR_MODE')` — the build flag guarding
    /// `coordinatorMode.ts:37`.
    pub coordinator_mode_feature: bool,
    /// Raw `process.env.CLAUDE_CODE_COORDINATOR_MODE`, tested for truthiness
    /// by `coordinatorMode.ts:38`. `None` is an unset variable.
    pub coordinator_mode_env: Option<&'a str>,
    /// `feature('FORK_SUBAGENT')` — the build flag guarding
    /// `forkSubagent.ts:33`.
    pub fork_subagent_feature: bool,
    /// `getIsNonInteractiveSession()` (`src/bootstrap/state.ts:1057-1059`),
    /// which is `!STATE.isInteractive`. Read at `forkSubagent.ts:35`.
    pub is_non_interactive_session: bool,
    /// `STATE.sdkAgentProgressSummariesEnabled`
    /// (`src/bootstrap/state.ts:78`, initialised `false` at `state.ts:303`).
    /// The only field any of the three gates can flip at runtime.
    pub sdk_agent_progress_summaries: bool,
}

/// Port of `isCoordinatorMode()` (`src/coordinator/coordinatorMode.ts:36-41`).
///
/// Two-level gate: the build flag first, then `isEnvTruthy` on
/// `CLAUDE_CODE_COORDINATOR_MODE`. A truthy env var with the flag off is
/// still `false` — the env var alone never opens coordinator mode.
#[allow(dead_code)]
pub fn is_coordinator_mode(inputs: &SummaryGateInputs<'_>) -> bool {
    // `coordinatorMode.ts:37-40`.
    inputs.coordinator_mode_feature && crate::attribution::env_truthy(inputs.coordinator_mode_env)
}

/// Port of `isForkSubagentEnabled()` (`src/tools/AgentTool/forkSubagent.ts:32-39`).
///
/// The build flag is necessary but not sufficient: the fork path is
/// mutually exclusive with coordinator mode (`forkSubagent.ts:34`, and the
/// doc comment at `:29-30` says the coordinator "already owns the
/// orchestration role"), and it never runs in a non-interactive session
/// (`forkSubagent.ts:35`). Note that the coordinator check inside is
/// `is_coordinator_mode`, so it is itself gated by
/// `coordinator_mode_feature` — with that flag off, a truthy
/// `CLAUDE_CODE_COORDINATOR_MODE` does *not* close the fork gate.
#[allow(dead_code)]
pub fn is_fork_subagent_enabled(inputs: &SummaryGateInputs<'_>) -> bool {
    // `forkSubagent.ts:33-36`.
    if !inputs.fork_subagent_feature {
        return false;
    }
    if is_coordinator_mode(inputs) {
        return false;
    }
    if inputs.is_non_interactive_session {
        return false;
    }
    true
}

/// Port of `getSdkAgentProgressSummariesEnabled()`
/// (`src/bootstrap/state.ts:1077-1079`).
///
/// In legacy this is a bare read of process state; the interesting part is
/// who writes it, ported as [`sdk_agent_progress_summaries_requested`].
/// Kept as its own predicate because two of the three
/// `startAgentSummarization` sites gate on it *alone* — see
/// [`summarization_enabled`].
#[allow(dead_code)]
pub fn get_sdk_agent_progress_summaries_enabled(inputs: &SummaryGateInputs<'_>) -> bool {
    inputs.sdk_agent_progress_summaries
}

/// The single writer of the SDK flag: `src/cli/print.ts:2904-2909` sets
/// `setSdkAgentProgressSummariesEnabled(true)` only inside
/// `if (message.request.agentProgressSummaries &&
/// getFeatureValue_CACHED_MAY_BE_STALE('tengu_slate_prism', true))`.
///
/// Both halves must hold — an SDK `initialize` request that asks for
/// summaries is refused if the remote toggle comes back false. The remote
/// default is `true` (third argument at `print.ts:2906`), so in practice the
/// request field decides; `tengu_slate_prism` was not observed live from this
/// tree. Legacy never sets the flag back to `false`, so this is a one-way
/// latch on top of the `state.ts:303` initial `false`.
#[allow(dead_code)]
pub fn sdk_agent_progress_summaries_requested(
    request_field: bool,
    tengu_slate_prism: bool,
) -> bool {
    request_field && tengu_slate_prism
}

/// The OR form used by the `enableSummarization` parameter at
/// `src/tools/AgentTool/AgentTool.tsx:750` and
/// `src/tools/AgentTool/resumeAgent.ts:250-253`, consumed by the gate at
/// `src/tools/AgentTool/agentToolUtils.ts:543`.
///
/// Do not read this as "the" gate for the feature. Only the async / resume
/// path passes through it; the two `AgentTool.tsx` sites consult
/// [`get_sdk_agent_progress_summaries_enabled`] *alone*
/// (`AgentTool.tsx:852`, `AgentTool.tsx:934`), so this OR is strictly wider
/// than they are. `AgentTool.tsx:750` inlines the coordinator half as
/// `isCoordinator` (`AgentTool.tsx:553`, an env check guarded by the same
/// build flag, deliberately not the function to dodge a circular import) —
/// semantically identical to [`is_coordinator_mode`], and [`is_coordinator`]
/// below is that equivalence pinned down.
#[allow(dead_code)]
pub fn summarization_enabled(inputs: &SummaryGateInputs<'_>) -> bool {
    is_coordinator_mode(inputs)
        || is_fork_subagent_enabled(inputs)
        || get_sdk_agent_progress_summaries_enabled(inputs)
}

/// `AgentTool.tsx:553`'s inlined `isCoordinator`, spelled out so the parity
/// with `isCoordinatorMode()` at `AgentTool.tsx:750` is checkable rather than
/// asserted.
#[allow(dead_code)]
pub fn is_coordinator(inputs: &SummaryGateInputs<'_>) -> bool {
    inputs.coordinator_mode_feature && crate::attribution::env_truthy(inputs.coordinator_mode_env)
}

/// Where the result of any of this can land. **Read this before concluding the
/// feature is inert-by-design: it is not.** Nothing here reaches an analytics
/// sink. `agentSummary.ts` never calls `logEvent` (measured: 0 hits for
/// `logEvent` in the whole file), so the analytics/OTLP inertness that makes
/// other ports unobservable does NOT apply here — for contrast, the r56-gitop
/// lane measured `git_operation.rs` as mostly inert because 4 of its 5 statements
/// die in `logEvent` (`src/services/analytics/index.ts:135-144`, that lane's own
/// measurement, not re-derived here). This module's value has somewhere to go.
/// The places it goes, and note that one of them is itself dead in THIS build:
///
/// * `updateAgentSummary` writes it to
///   `appState.tasks[taskId].progress.summary`
///   (`src/tasks/LocalAgentTask/LocalAgentTask.tsx:359-386`) — the store, not a
///   sink on its own; everything below reads it;
/// * `CoordinatorAgentStatus.tsx:183` renders that field as
///   `displayDescription = task.progress?.summary || task.description` in the
///   `CoordinatorTaskPanel` — but the panel's only mount site is
///   `{"external" === 'ant' && <CoordinatorTaskPanel />}`
///   (`src/components/PromptInput/PromptInputFooter.tsx:150`), and this restored
///   tree carries the build marker substituted to `external` in all 88 such sites,
///   so **that arm is dead-code-eliminated here**. It is a real row in the
///   internal build only. Do not treat the TUI as a destination for parity work;
///   I did, in the first draft of this note, and it was wrong.
/// * `compact.ts:1593` feeds it to the MODEL as a `task_status` attachment's
///   `deltaSummary` for every running async agent, and its two call sites
///   (`compact.ts:538`, `:932`) carry no build gate at all — so this is a live,
///   model-visible destination in an external build;
/// * and, gated on the SDK flag alone, `LocalAgentTask.tsx:390-406` calls
///   `emitTaskProgress({description: summary, summary, …})` — note it passes the
///   summary as BOTH fields — which becomes a `task_progress` SDK wire event
///   (`src/utils/task/sdkProgress.ts:10-36`, `sdkEventQueue.ts:17-34`). The
///   in-source comment at `:387` says "No-op in TUI", so that arm only matters to
///   an SDK consumer.
///
/// So the feature is genuinely observable in legacy — via the compact attachment
/// and the SDK event, in a build where the SDK flag is latched. It is parked in
/// Rust for a different and much blunter reason: **none of those sinks, the
/// timer, or the cache-sharing fork exists in `rust/`.** Measured at this commit,
/// each grep over `rust/ --include=*.rs` excluding this file:
///
/// * `agent_summary::` → 0 hits (its only outside appearance is the
///   `mod agent_summary;` declaration at `rust/main.rs:1`);
/// * `enqueueSdkEvent|drainSdkEvents|task_progress|last_tool_name` → 0. There is
///   no SDK event queue in this port at all, so the wire arm has nowhere to go;
/// * `emitTaskProgress` → 0; `agentProgressSummaries` → 0 (nothing parses the
///   field, so nothing can call [`sdk_agent_progress_summaries_requested`]);
/// * `AgentProgress|update_agent_summary` → 0. `updateAgentSummary`, the setter
///   above, and the `LocalAgentTaskState` store behind it are all unported;
/// * `CoordinatorTaskPanel|getVisibleAgentTasks` → 0. No live agent panel — which
///   costs nothing to port parity, since that sink is ant-only upstream anyway;
/// * `forkContextMessages|CacheSafeParams|run_forked_agent` → 0 outside comments.
///   `rust/main.rs:1139` states the same for the dream fork: "Rust has no
///   fork-with-prompt-cache path". Cache-key-identical forking is the whole
///   premise of `agentSummary.ts:8-10` and `:100-104`, so a summary loop cannot
///   even be built without it;
/// * `createAsyncAgentAttachmentsIfNeeded` → 0, so the compact attachment that
///   would read the value has no producer either. `Attachment::TaskStatus`
///   exists as a *renderable* variant (`rust/attachments.rs:836`, with
///   `delta_summary` at `:841`), but its only construction sites are the
///   renderer's own `match` arms — no Rust code ever builds one.
///
/// The gate that opens the feature is unreachable too, and that half is proven by
/// running the binary rather than by grep — see
/// `tests/agent_summary_wiring_fixture.rs`. The only writer of the one runtime
/// predicate is legacy's `initialize` control_request handler
/// (`src/cli/print.ts:2904-2909`). In Rust the sole stdin-JSON entry point is
/// `stream_prompt` (`rust/main.rs:3314-3320`), which bails unless `type` is
/// `user` or `message`; feeding it
/// `{"type":"control_request","request":{"subtype":"initialize",
/// "agentProgressSummaries":true}}` exits 1 with
/// `unsupported stream-json input type`, while a `user` envelope on the same
/// command gets as far as the API. The Rust handler that *does* parse an
/// `initialize`-shaped control request, `server_control_response`
/// (`rust/commands.rs:5672`), never reads `agentProgressSummaries`: it branches
/// only on `can_use_tool` (`:5688`) and answers every other subtype with
/// `Unsupported control request subtype` (`:5713-5720`).
///
/// **Correction, measured in lane r73-sumwire:** an earlier revision of this
/// note claimed `server_control_response` "is itself `#[cfg(unix)]` … so it is
/// compiled out here". That is false. The `#[cfg(unix)]` at
/// `rust/commands.rs:5650` gates `connect_unix_websocket` (`:5651`);
/// `server_control_response` is at `:5672`, outside it, and is reachable on
/// Windows through `server_command` (`:5077`) → `server_connect` →
/// `connect_websocket` (`:5249`) → `run_direct_connect_socket` (`:5591`, whose
/// reader loop calls it at `:5621`). The conclusion still holds, for the reason
/// above — that path simply never parses the gate field — but it holds on
/// different evidence, so the wrong citation is replaced rather than kept.
///
/// The other two gate halves stay closed by build posture, and must not be
/// "wired" by flipping them: `is_coordinator_mode` and `is_fork_subagent_enabled`
/// both require `feature(...)`, which `crate::skills::build_feature_enabled`
/// (`rust/skills.rs:2269`) answers with a literal `false` for every name. Note
/// the corroborating detail on the fork half: legacy's gate-OFF branch for an
/// omitted `subagent_type` is `GENERAL_PURPOSE_AGENT`
/// (`AgentTool.tsx:323`), and that is exactly what Rust already hard-defaults to
/// (`rust/agents.rs:1719`). Rust therefore *behaves as if* `FORK_SUBAGENT` were
/// off, so flipping this module's fork predicate would contradict the tool, not
/// just the flag.
///
/// **What an un-park commit actually needs**, in dependency order — none of it in
/// this file:
///
/// 1. `CacheSafeParams` + `runForkedAgent` with the parent's cache key, and the
///    tools-present-but-denied `canUseTool` trick (`agentSummary.ts:93-98`);
///    passing `tools: []` busts the cache, per `:93`'s comment;
/// 2. `getAgentTranscript(agentId)` — a per-agent transcript read, which is what
///    `:68` re-runs every tick rather than closing over messages;
/// 3. the `LocalAgentTaskState` store + `AgentProgress` + `updateAgentSummary`
///    (status `running` guard included, `:367`);
/// 4. an SDK event queue, or the TUI panel, or the compact attachment producer —
///    any ONE of these makes the value observable;
/// 5. a runtime `initialize` handler that reads `agentProgressSummaries` and
///    latches the flag through [`sdk_agent_progress_summaries_requested`];
/// 6. the timer. `SummaryLoop` models `:150-153`'s reset-on-completion so ticks
///    cannot overlap, but it owns no clock; legacy arms
///    `setTimeout(runSummary, SUMMARY_INTERVAL_MS)` at `:159`.
///
/// ## Why no call site was added (lane r73-sumwire)
///
/// The obvious place to wire this is legacy's own seam: `runAgent`'s
/// `onCacheSafeParams` (`runAgent.ts:722-730`), which fires once per run right
/// after the child's system prompt, context and tools are assembled. **Rust has
/// no such seam**, and the gap is structural rather than cosmetic — all measured
/// at this commit:
///
/// * [`crate::agents::SubagentRunner`] is one method, `run(&self, &SubagentRequest)
///   -> Result<SubagentOutcome>` (`rust/agents.rs:2013-2015`). A grep for
///   `on_cache_safe|observer|on_turn|on_message|on_progress` across
///   `subagent_runner.rs`, `agents.rs` and `tools/agent_tool.rs` returns **0**;
///   there is nowhere mid-run to hand out cache-safe params.
/// * `SubagentRequest` (15 fields, `rust/agents.rs:1963-1998`) carries no fork
///   context — no `fork_context_messages`, no cache params.
/// * `SubagentRunnerImpl::run` (`rust/subagent_runner.rs:610`) starts the child
///   from `request.system_prompt` + `first_user_message(request)` (`:589-597`):
///   a fresh conversation, not a fork of the parent's prefix.
/// * `rich_options` hard-sets `thinking_mode: Some("disabled")`
///   (`rust/subagent_runner.rs:586`) while the parent forwards
///   `options.thinking.clone()` (`rust/main.rs:5061`). Per `agentSummary.ts:100-104`
///   a thinking-config mismatch "invalidates the cache", so the existing child
///   path does not merely lack cache sharing — it actively breaks the key this
///   feature exists to share. `RichOptions` (`rust/api.rs:344-351`) has no field
///   that could carry one.
///
/// So the single capability to build first is a **cache-key-identical mid-run
/// fork**, and it belongs to the model-call domain (`rust/api.rs` /
/// `rust/providers.rs`), not here. Wiring a call site behind the always-closed
/// gate would not make this module reachable — it would only park machinery that
/// fires extra model requests the moment a later lane flips a flag, which costs a
/// real user money. That is why this lane stopped at the trace. Full reasoning:
/// `NOTES.md` at the repo root.
///
/// Parked, with the predicates and this list in place to un-park it.

#[cfg(test)]
mod gate_tests {
    use super::*;

    fn inputs() -> SummaryGateInputs<'static> {
        SummaryGateInputs::default()
    }

    #[test]
    fn is_coordinator_mode_true_when_flag_and_env_agree_coordinatormodets36() {
        // coordinatorMode.ts:37-38 — flag on, env "YES" (case/space folded by
        // isEnvTruthy, envUtils.ts:32-37).
        let mut i = inputs();
        i.coordinator_mode_feature = true;
        i.coordinator_mode_env = Some(" YES ");
        assert!(is_coordinator_mode(&i));
        // AgentTool.tsx:553's inlined copy agrees.
        assert_eq!(is_coordinator(&i), is_coordinator_mode(&i));
    }

    #[test]
    fn is_coordinator_mode_false_either_half_missing_coordinatormodets36() {
        // Flag off, env truthy: the env var alone never opens it (:40).
        let mut i = inputs();
        i.coordinator_mode_env = Some("true");
        assert!(!is_coordinator_mode(&i));
        // Flag on, env not in the allowlist (:38).
        let mut i = inputs();
        i.coordinator_mode_feature = true;
        i.coordinator_mode_env = Some("1nsecure");
        assert!(!is_coordinator_mode(&i));
        // Flag on, env unset.
        let mut i = inputs();
        i.coordinator_mode_feature = true;
        assert!(!is_coordinator_mode(&i));
    }

    #[test]
    fn is_fork_subagent_enabled_true_on_a_plain_tty_forksubagentts32() {
        let mut i = inputs();
        i.fork_subagent_feature = true;
        assert!(is_fork_subagent_enabled(&i));
    }

    #[test]
    fn is_fork_subagent_enabled_three_ways_shut_forksubagentts32() {
        // (a) build flag off — the :38 `return false`.
        assert!(!is_fork_subagent_enabled(&inputs()));

        // (b) coordinator mode wins the mutual exclusion at :34. Note the
        // coordinator half must actually be open: flag off + env truthy is
        // NOT enough, because isCoordinatorMode() itself is flag-gated.
        let mut both = inputs();
        both.coordinator_mode_feature = true;
        both.coordinator_mode_env = Some("on");
        both.fork_subagent_feature = true;
        assert!(is_coordinator_mode(&both));
        assert!(!is_fork_subagent_enabled(&both));

        let mut env_only = inputs();
        env_only.coordinator_mode_env = Some("on");
        env_only.fork_subagent_feature = true;
        assert!(!is_coordinator_mode(&env_only));
        assert!(is_fork_subagent_enabled(&env_only));

        // (c) non-interactive bail at :35.
        let mut non_interactive = inputs();
        non_interactive.fork_subagent_feature = true;
        non_interactive.is_non_interactive_session = true;
        assert!(!is_fork_subagent_enabled(&non_interactive));
    }

    #[test]
    fn sdk_predicate_reads_the_latched_flag_state_ts1077() {
        // state.ts:1077-1079 is a bare getter over state initialised false at
        // state.ts:303.
        assert!(!get_sdk_agent_progress_summaries_enabled(&inputs()));
        let mut i = inputs();
        i.sdk_agent_progress_summaries = true;
        assert!(get_sdk_agent_progress_summaries_enabled(&i));
    }

    #[test]
    fn sdk_flag_needs_both_halves_of_the_print_writer_printts2904() {
        // print.ts:2904-2909: request field AND tengu_slate_prism (default
        // true) both have to hold before setSdkAgentProgressSummariesEnabled.
        assert!(sdk_agent_progress_summaries_requested(true, true));
        assert!(!sdk_agent_progress_summaries_requested(true, false));
        assert!(!sdk_agent_progress_summaries_requested(false, true));
        assert!(!sdk_agent_progress_summaries_requested(false, false));
    }

    #[test]
    fn the_or_site_is_wider_than_the_two_sdk_only_sites_agenttoolutils543() {
        // agentToolUtils.ts:543 consumes enableSummarization, supplied by the
        // OR at AgentTool.tsx:750 / resumeAgent.ts:250-253. AgentTool.tsx:852
        // and :934 consult the SDK predicate alone. So a coordinator-only
        // session opens the async path and leaves the two narrow sites shut —
        // collapsing them into one predicate would flip behaviour at all three.
        let mut coordinator_only = inputs();
        coordinator_only.coordinator_mode_feature = true;
        coordinator_only.coordinator_mode_env = Some("true");
        assert!(summarization_enabled(&coordinator_only));
        assert!(!get_sdk_agent_progress_summaries_enabled(&coordinator_only));

        // Same asymmetry for the fork half.
        let mut fork_only = inputs();
        fork_only.fork_subagent_feature = true;
        assert!(summarization_enabled(&fork_only));
        assert!(!get_sdk_agent_progress_summaries_enabled(&fork_only));

        // The SDK half is the only one that opens all three sites, and all
        // three stay shut with nothing set.
        let mut sdk_only = inputs();
        sdk_only.sdk_agent_progress_summaries = true;
        assert!(summarization_enabled(&sdk_only));
        assert!(get_sdk_agent_progress_summaries_enabled(&sdk_only));
        assert!(!summarization_enabled(&inputs()));
    }
}

// ---------------------------------------------------------------------------
// Prompt construction — `agentSummary.ts:28-44`
// ---------------------------------------------------------------------------

/// Port of `buildSummaryPrompt(previousSummary: string | null): string`
/// (`agentSummary.ts:28`).
///
/// Faithfulness notes, each pinned by a test:
///
/// * The gate on `previousSummary` is JS **truthiness**, not nullness:
///   `agentSummary.ts:29` is a bare ternary, so an empty string also yields
///   the no-previous form. `Some("")` therefore behaves like `None`.
/// * The separator is an em dash (U+2014) with a space on each side, exactly
///   as written in the source, and the previous summary is wrapped in
///   straight double quotes with no escaping — a `"` inside the summary
///   renders raw.
/// * `prevLine` carries a leading and a trailing `\n`. Since the template
///   already has a `\n` on each side of the interpolation site, each boundary
///   resolves to exactly `\n\n` — one blank line — in BOTH branches. So the
///   only difference between the branches is the inserted paragraph
///   `Previous: "<s>" — say something NEW.` and its surrounding blank line;
///   there is no extra-blank-line asymmetry, which is the first thing the
///   bun probe disproved of my reading.
#[allow(dead_code)]
pub fn build_summary_prompt(previous_summary: Option<&str>) -> String {
    let prev_line = match previous_summary {
        // JS falsy strings: only "" is falsy among strings.
        Some(s) if !s.is_empty() => format!("\nPrevious: \"{s}\" \u{2014} say something NEW.\n"),
        _ => String::new(),
    };

    format!(
        "Describe your most recent action in 3-5 words using present tense (-ing). Name the file or function, not the branch. Do not use tools.\n{prev_line}\nGood: \"Reading runAgent.ts\"\nGood: \"Fixing null check in validate.ts\"\nGood: \"Running auth module tests\"\nGood: \"Adding retry logic to fetchUser\"\n\nBad (past tense): \"Analyzed the branch diff\"\nBad (too vague): \"Investigating the issue\"\nBad (too long): \"Reviewing full branch diff and AgentTool.tsx integration\"\nBad (branch name): \"Analyzed adam/background-summary branch diff\""
    )
}

// ---------------------------------------------------------------------------
// Trigger predicate — `agentSummary.ts:69-75`
// ---------------------------------------------------------------------------

/// `agentSummary.ts:69` — `if (!transcript || transcript.messages.length < 3)`.
///
/// `None` models a missing/failed transcript read (`getAgentTranscript`
/// returning falsy), which takes the same early-return branch as a short one.
/// The count is an array length, so it counts *messages*, not turns or
/// tokens; the raw count including incomplete-tool-call garbage is what the
/// gate sees, because `filterIncompleteToolCalls` runs *after* it
/// (`agentSummary.ts:68` reads, `:69` gates, `:78` filters).
#[allow(dead_code)]
pub fn should_attempt_summary(message_count: Option<usize>) -> bool {
    matches!(message_count, Some(n) if n >= MIN_TRANSCRIPT_MESSAGES)
}

/// The debug line legacy logs when it skips (`agentSummary.ts:71-73`),
/// reproduced because the count it prints is `transcript?.messages.length ??
/// 0` — a missing transcript logs `0`, a short one logs its real length.
#[allow(dead_code)]
pub fn skip_reason_log(message_count: Option<usize>) -> String {
    let n = message_count.unwrap_or(0);
    format!("not enough messages ({n})")
}

// ---------------------------------------------------------------------------
// Transcript cleaning — `filterIncompleteToolCalls`, runAgent.ts:866-904
// ---------------------------------------------------------------------------

/// The `Array.isArray(content)` guard in legacy (`runAgent.ts:874`, `:889`)
/// means a message whose `content` is a plain string is treated as having no
/// blocks at all. Modelled explicitly rather than smoothed over.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Content {
    /// `content` is an array of blocks — the shape the filter inspects.
    Blocks(Vec<Block>),
    /// `content` is a string (or anything non-array) — the filter skips it.
    NotArray,
    /// `message.message.content` itself absent.
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Block {
    /// `{ type: 'text', text }`
    Text { text: String },
    /// `{ type: 'tool_use', id }` — `None` models a missing/empty id, which
    /// is falsy in JS and therefore never counted as an incomplete call.
    ToolUse { id: Option<String> },
    /// `{ type: 'tool_result', tool_use_id }`
    ToolResult { tool_use_id: Option<String> },
    /// Any other block type.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Role {
    User,
    Assistant,
    /// Neither `'user'` nor `'assistant'` — `system`, `progress`, etc.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub struct Msg {
    pub role: Role,
    pub content: Content,
    /// `msg.isApiErrorMessage` (`agentSummary.ts:127`).
    pub is_api_error_message: bool,
}

#[allow(dead_code)]
impl Msg {
    fn tool_use_ids(&self) -> Vec<String> {
        match &self.content {
            Content::Blocks(blocks) => blocks
                .iter()
                .filter_map(|b| match b {
                    // JS: `block.type === 'tool_use' && block.id` — an empty
                    // id is falsy and does not count.
                    Block::ToolUse { id: Some(id) } if !id.is_empty() => Some(id.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    fn tool_result_ids(&self) -> Vec<String> {
        match &self.content {
            Content::Blocks(blocks) => blocks
                .iter()
                .filter_map(|b| match b {
                    Block::ToolResult {
                        tool_use_id: Some(id),
                    } if !id.is_empty() => Some(id.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Port of `filterIncompleteToolCalls` (`src/tools/AgentTool/runAgent.ts:866`,
/// called for the summary path at `agentSummary.ts:78`).
///
/// Two passes, and the first pass scans the **whole** list before the second
/// one runs — so a tool result appearing *after* its own assistant message
/// still rescues it. Only assistant messages are ever dropped; user, system
/// and unknown-role messages always survive, which is what makes the output
/// length differ from the input length in a non-obvious way.
#[allow(dead_code)]
pub fn filter_incomplete_tool_calls(messages: &[Msg]) -> Vec<Msg> {
    let mut resolved: std::collections::HashSet<String> = std::collections::HashSet::new();
    for m in messages {
        if m.role == Role::User {
            for id in m.tool_result_ids() {
                // JS `Set.add` of a truthy string; `tool_result_ids` already
                // dropped the falsy (empty) ones.
                resolved.insert(id);
            }
        }
    }

    messages
        .iter()
        .filter(|m| {
            if m.role != Role::Assistant {
                return true;
            }
            let has_incomplete = m
                .tool_use_ids()
                .iter()
                .any(|id| !resolved.contains(id.as_str()));
            !has_incomplete
        })
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Result extraction — `agentSummary.ts:124-143`
// ---------------------------------------------------------------------------

/// Port of the extraction loop at `agentSummary.ts:124-143`.
///
/// The subtleties that make this more than "first text block":
///
/// * `.find(b => b.type === 'text')` (`:133`) takes the **first** text block
///   only. If that block trims to empty the *whole message* is skipped — the
///   loop does not fall through to a later text block in the same message.
/// * API-error assistant messages are skipped outright (`:127-132`), but a
///   non-assistant message is never even considered (`:125`), so an error
///   carried on a user message would be read as content.
/// * The value stored is `text.trim()` — JS `\s`, i.e.
///   `crate::attachments::js_trim`, not `str::trim`. The two disagree at
///   U+0085 and U+FEFF; `attachments.rs:142` already enumerates the class and
///   the discrepancy is pinned there, so this reuses it rather than
///   re-deriving it.
/// * First non-empty hit wins and the loop `break`s (`:141`) — later
///   assistant messages in the same result are never read.
#[allow(dead_code)]
pub fn extract_summary(messages: &[Msg]) -> Option<String> {
    for m in messages {
        if m.role != Role::Assistant {
            continue;
        }
        if m.is_api_error_message {
            continue;
        }
        let Content::Blocks(blocks) = &m.content else {
            continue;
        };
        // `content.find(b => b.type === 'text')` — first text block only.
        let Some(Block::Text { text }) = blocks.iter().find(|b| matches!(b, Block::Text { .. }))
        else {
            continue;
        };
        let trimmed = crate::attachments::js_trim(text);
        // `textBlock.text.trim()` truthy — empty after trim skips the message.
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Scheduling semantics — `agentSummary.ts:56-60, 148-176`
// ---------------------------------------------------------------------------

/// What the loop does when its timer fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Tick {
    /// Run a summary now with this many prior messages already present
    /// (caller supplies the transcript read).
    Run,
    /// Skip this tick, keep the timer armed.
    SkipNotEnoughMessages,
    /// `stop()` has been called; do nothing and never reschedule.
    Stopped,
}

/// Pure model of the `stopped` / `previousSummary` / timer-reset state machine
/// in `startAgentSummarization`. Legacy resets the timer in the `finally`
/// block, *after* a run completes (`agentSummary.ts:150-153`), so ticks can
/// never overlap; and `runSummary` re-checks `stopped` both on entry (`:62`)
/// and again after the await (`:121`) so a `stop()` landing mid-request drops
/// the result.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub struct SummaryLoop {
    stopped: bool,
    previous_summary: Option<String>,
    in_flight: bool,
}

#[allow(dead_code)]
impl Default for SummaryLoop {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl SummaryLoop {
    /// `agentSummary.ts:56-59` — fresh loop: not stopped, no previous summary,
    /// nothing in flight. Legacy then arms the first timer at `:176`.
    pub fn new() -> Self {
        Self {
            stopped: false,
            previous_summary: None,
            in_flight: false,
        }
    }

    pub fn previous_summary(&self) -> Option<&str> {
        self.previous_summary.as_deref()
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub fn is_in_flight(&self) -> bool {
        self.in_flight
    }

    /// The prompt for the next attempt, given the loop's memory.
    pub fn next_prompt(&self) -> String {
        build_summary_prompt(self.previous_summary())
    }

    /// A timer fired. Returns what to do; `Run` puts the loop in flight.
    pub fn on_timer_fired(&mut self, message_count: Option<usize>) -> Tick {
        if self.stopped {
            return Tick::Stopped;
        }
        if !should_attempt_summary(message_count) {
            // `agentSummary.ts:70` — "the finally block will schedule next
            // attempt", so the short-circuit path still reschedules.
            return Tick::SkipNotEnoughMessages;
        }
        self.in_flight = true;
        Tick::Run
    }

    /// The `finally` half of `agentSummary.ts:148-154`: clears in-flight.
    /// The *reschedule* decision is the caller's — legacy guards it with
    /// `if (!stopped)` at `:151` and again inside `scheduleNext` at `:158`,
    /// and this model owns no timer (see the module header), so it reports
    /// nothing about rescheduling.
    pub fn on_run_finished(&mut self) {
        self.in_flight = false;
    }

    /// Record an extracted summary. Called only when `extract_summary`
    /// returned `Some` — an empty/absent result leaves `previousSummary`
    /// untouched, which is what makes the next prompt repeat the *older*
    /// line rather than dropping it (`agentSummary.ts:139`).
    pub fn record_summary(&mut self, summary: &str) {
        self.previous_summary = Some(summary.to_string());
    }

    /// `agentSummary.ts:162-173`. Idempotent: a second call changes nothing
    /// beyond what the first already did.
    pub fn stop(&mut self) {
        self.stopped = true;
    }

    /// Result of an in-flight request arriving *after* `stop()` — legacy
    /// checks `stopped` again at `:121` and returns before touching state,
    /// so the summary is discarded.
    pub fn on_result_arrived(&mut self, summary: Option<&str>) -> bool {
        if self.stopped {
            self.in_flight = false;
            return false;
        }
        if let Some(s) = summary {
            self.record_summary(s);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocks(v: Vec<Block>) -> Content {
        Content::Blocks(v)
    }

    fn user(v: Vec<Block>) -> Msg {
        Msg {
            role: Role::User,
            content: blocks(v),
            is_api_error_message: false,
        }
    }

    fn assistant(v: Vec<Block>) -> Msg {
        Msg {
            role: Role::Assistant,
            content: blocks(v),
            is_api_error_message: false,
        }
    }

    fn text(t: &str) -> Block {
        Block::Text {
            text: t.to_string(),
        }
    }

    fn tool_use(id: &str) -> Block {
        Block::ToolUse {
            id: Some(id.to_string()),
        }
    }

    fn tool_result(id: &str) -> Block {
        Block::ToolResult {
            tool_use_id: Some(id.to_string()),
        }
    }

    // -- prompt bytes -------------------------------------------------------

    /// The no-previous-summary prompt, pinned byte for byte. This literal is
    /// the golden copied out of the legacy template at `agentSummary.ts:33-43`
    /// and cross-checked against the live bun render (see the differential
    /// note at the bottom of this file).
    const PROMPT_NO_PREVIOUS: &str = "Describe your most recent action in 3-5 words using present tense (-ing). Name the file or function, not the branch. Do not use tools.\n\nGood: \"Reading runAgent.ts\"\nGood: \"Fixing null check in validate.ts\"\nGood: \"Running auth module tests\"\nGood: \"Adding retry logic to fetchUser\"\n\nBad (past tense): \"Analyzed the branch diff\"\nBad (too vague): \"Investigating the issue\"\nBad (too long): \"Reviewing full branch diff and AgentTool.tsx integration\"\nBad (branch name): \"Analyzed adam/background-summary branch diff\"";

    /// The with-previous form. Note the *three* newlines between "tools." and
    /// "Previous:" — one from the template, one leading `\n` inside `prevLine`
    /// (`agentSummary.ts:30`) — and the `\n` trailing it before the template's
    /// own newline, giving two again before "Good:".
    fn prompt_with_previous(prev: &str) -> String {
        format!(
            "Describe your most recent action in 3-5 words using present tense (-ing). Name the file or function, not the branch. Do not use tools.\n\nPrevious: \"{prev}\" \u{2014} say something NEW.\n\nGood: \"Reading runAgent.ts\"\nGood: \"Fixing null check in validate.ts\"\nGood: \"Running auth module tests\"\nGood: \"Adding retry logic to fetchUser\"\n\nBad (past tense): \"Analyzed the branch diff\"\nBad (too vague): \"Investigating the issue\"\nBad (too long): \"Reviewing full branch diff and AgentTool.tsx integration\"\nBad (branch name): \"Analyzed adam/background-summary branch diff\""
        )
    }

    #[test]
    fn prompt_without_previous_is_exact_bytes() {
        assert_eq!(build_summary_prompt(None), PROMPT_NO_PREVIOUS);
        // 508 bytes measured from the legacy function itself (bun eval of the
        // sliced source, .tmp-laneAS-probe/as-diff.ts). ASCII-only here, so
        // byte length == UTF-16 length == char length; all three are asserted
        // so a later non-ASCII edit to the template cannot pass silently.
        assert_eq!(PROMPT_NO_PREVIOUS.len(), 508);
        assert_eq!(build_summary_prompt(None).chars().count(), 508);
    }

    #[test]
    fn prompt_with_previous_is_exact_bytes() {
        let p = build_summary_prompt(Some("Reading runAgent.ts"));
        assert_eq!(p, prompt_with_previous("Reading runAgent.ts"));
        // 562 UTF-16/char units, 564 UTF-8 bytes: the em dash costs 3 bytes
        // but 1 unit, so bytes = units + 2. Corrected this round by re-probing
        // the REAL function sliced out of agentSummary.ts and eval'd under bun
        // (.tmp-laneAS2-probe/as2-probe.ts -> "Reading runAgent.ts"
        // jslen=562 bytes=564). The ported table in DIFF_INPUTS always had
        // this right; this inline assertion had row 3's numbers ("X" ->
        // 544/546) pasted onto row 4's input, and it is the only place in the
        // file that got it wrong.
        assert_eq!(p.chars().count(), 562);
        assert_eq!(p.len(), 564);
    }

    #[test]
    fn prompt_previous_branch_adds_em_dash_line() {
        let p = build_summary_prompt(Some("X"));
        assert!(p.contains("\nPrevious: \"X\" \u{2014} say something NEW.\n"),);
        // Exactly one U+2014, never an ASCII hyphen.
        assert_eq!(p.matches('\u{2014}').count(), 1);
        assert_eq!(p.matches("Previous:").count(), 1);
    }

    #[test]
    fn prompt_empty_previous_is_falsy_like_null() {
        // agentSummary.ts:29 is a truthiness ternary, not `!== null`.
        assert_eq!(build_summary_prompt(Some("")), build_summary_prompt(None));
    }

    #[test]
    fn prompt_does_not_escape_quotes_in_previous() {
        // The template interpolates raw, so a quote rides through unchanged.
        let p = build_summary_prompt(Some("a\"b"));
        assert!(p.contains("Previous: \"a\"b\" \u{2014}"));
    }

    #[test]
    fn prompt_blank_line_structure_is_two_either_side() {
        // Measured from the probe hex: both branches emit exactly
        // `tools.\n\n` ... `\n\nGood:`, i.e. one blank line on each side of
        // the (possibly empty) Previous paragraph. The naive reading "prevLine
        // adds a second newline, so the with-previous form has three" is false
        // and this test is the correction.
        for prev in [None, Some(""), Some(" "), Some("X"), Some("line1\nline2")] {
            let out = build_summary_prompt(prev);
            let head = "Do not use tools.";
            let idx = out.find(head).unwrap() + head.len();
            let run = out[idx..].chars().take_while(|c| *c == '\n').count();
            assert_eq!(run, 2, "newlines right after the head, for {prev:?}");
            let tail_idx = out.find("Good: \"Reading").unwrap();
            let run_before = out[..tail_idx]
                .chars()
                .rev()
                .take_while(|c| *c == '\n')
                .count();
            assert_eq!(run_before, 2, "newlines right before Good, for {prev:?}");
        }
    }

    #[test]
    fn prompt_previous_paragraph_is_the_only_headline_difference() {
        // Strip the inserted paragraph from the with-previous render and it
        // must collapse exactly onto the null render.
        let with = build_summary_prompt(Some("S"));
        let removed = with.replace("\nPrevious: \"S\" \u{2014} say something NEW.\n", "");
        assert_eq!(removed, build_summary_prompt(None));
    }

    /// `buildSummaryPrompt` is module-private in legacy (`agentSummary.ts:28`,
    /// no `export`), so the fixture cannot import it — it re-derives it by
    /// slicing the source and dropping only the two SIGNATURE type annotations
    /// (`: string | null`, `: string`), which are erased at runtime anyway.
    ///
    /// Each row is `{UTF-16 length legacy reports, sha256 hex of legacy's
    /// UTF-8 output, the input}`. `None` covers both JS `null` and `undefined`
    /// (same 508-unit render, so one hash). `Some("")` is the truthiness case:
    /// `agentSummary.ts:29` is a bare ternary, so the empty string must collapse
    /// onto the no-previous form, and it does — same hash below.
    ///
    /// Why hashes rather than the text: the em dash is one UTF-16 unit but three
    /// UTF-8 bytes, so JS's `.length` and Rust's `chars().count()` agree while
    /// `.len()` differs by 2 for every non-ASCII row. Pinning a hash plus the
    /// UTF-16 unit count pins BOTH encodings in one value and cannot be satisfied
    /// by a Rust-side edit that changes one encoding and not the other.
    ///
    /// The chain, with the other half in `tests/agent_summary_wiring_fixture.rs`:
    ///   Rust == this table ................ `legacy_prompt_corpus_matches_rust` (below)
    ///   live legacy == this table ......... `build_summary_prompt_matches_live_legacy_render` (fixture)
    ///   therefore Rust == live legacy ..... for every row, and the fixture re-runs
    ///     legacy at test time, so this is a drift pin, not a transcription.
    const LEGACY_PROMPT_CORPUS: &[(&str, u32, &str)] = &[
        // (sha256 of UTF-8 bytes, UTF-16 length, input label)
        (
            "a606a25f8b1366cd12797dee20395780df667b37ca8c7b05276cf086d2c335a8",
            508,
            "None",
        ),
        (
            "a606a25f8b1366cd12797dee20395780df667b37ca8c7b05276cf086d2c335a8",
            508,
            "Some(\"\")",
        ),
        (
            "d16f05a758a1e9e983d937e62dc8a8ba3eac5a12fe8f8184f20bf94354485b65",
            562,
            "Some(\"Reading runAgent.ts\")",
        ),
        (
            "b464ca2522331d22c111914d98ccd6f978d4438eeed959b68abb9d2c1872e499",
            561,
            "Some(\"has \\\"quote\\\" inside\")",
        ),
        (
            "1c31cf52ce323bbe4d78725e925331d9392e00c3a64d08ac43e9f679edc0a425",
            552,
            "Some(\"aíb—  tab\")",
        ),
        (
            "125b714f6de213b843cefbae9fabe057f6870896b2a2f59eebeef01dced7e1cd",
            553,
            "Some(\"line\\nbreak\")",
        ),
    ];

    /// The inputs behind `LEGACY_PROMPT_CORPUS`, in the same order.
    const LEGACY_PROMPT_INPUTS: [Option<&str>; 6] = [
        None,
        Some(""),
        Some("Reading runAgent.ts"),
        Some("has \"quote\" inside"),
        Some("aíb—  tab"),
        Some("line\nbreak"),
    ];

    #[test]
    fn legacy_prompt_corpus_matches_rust() {
        use sha2::{Digest, Sha256};
        assert_eq!(
            LEGACY_PROMPT_CORPUS.len(),
            LEGACY_PROMPT_INPUTS.len(),
            "corpus and input table must stay the same length"
        );
        for (row, (want_hash, want_units, label)) in LEGACY_PROMPT_CORPUS.iter().enumerate() {
            let input = LEGACY_PROMPT_INPUTS[row];
            let rendered = build_summary_prompt(input);
            let digest = Sha256::digest(rendered.as_bytes());
            let hex = digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            assert_eq!(&hex, want_hash, "sha256 mismatch for row {row} ({label})");
            // UTF-16 code units, which is what JS `.length` counts. The corpus
            // has no astral characters, so units == chars here; asserted
            // separately so an astral row added later is not silently wrong.
            assert_eq!(
                rendered.chars().count() as u32,
                *want_units,
                "UTF-16/char length mismatch for row {row} ({label})"
            );
        }
    }

    #[test]
    fn prompt_null_and_undefined_and_empty_string_share_one_render() {
        // The corpus lists None and Some("") with the same hash; that equality is
        // the JS-truthiness behaviour at agentSummary.ts:29, and it is worth
        // stating directly because it is the one row a "fix" would break: an
        // empty previous summary MUST NOT gain a `Previous: ""` paragraph.
        assert_eq!(build_summary_prompt(None), build_summary_prompt(Some("")));
        assert!(!build_summary_prompt(Some("")).contains("Previous:"));
    }

    // -- trigger predicate --------------------------------------------------

    #[test]
    fn trigger_boundary_is_three_messages_inclusive() {
        // `< 3` skips, so 3 runs and 2 does not. Missing transcript skips.
        assert!(!should_attempt_summary(None));
        assert!(!should_attempt_summary(Some(0)));
        assert!(!should_attempt_summary(Some(2)));
        assert!(should_attempt_summary(Some(3)));
        assert!(should_attempt_summary(Some(4)));
    }

    #[test]
    fn skip_log_reports_zero_for_missing_transcript() {
        // `transcript?.messages.length ?? 0` — agentSummary.ts:72.
        assert_eq!(skip_reason_log(None), "not enough messages (0)".to_string());
        assert_eq!(skip_reason_log(Some(1)), "not enough messages (1)");
    }

    #[test]
    fn interval_constant_matches_legacy() {
        assert_eq!(SUMMARY_INTERVAL_MS, 30_000);
        assert_eq!(MIN_TRANSCRIPT_MESSAGES, 3);
    }

    // -- filterIncompleteToolCalls -----------------------------------------

    #[test]
    fn filter_drops_assistant_with_unresolved_tool_use() {
        let msgs = vec![
            user(vec![text("hi")]),
            assistant(vec![tool_use("t1")]),
            assistant(vec![text("done")]),
        ];
        let out = filter_incomplete_tool_calls(&msgs);
        assert_eq!(out.len(), 2);
        assert!(
            !out.iter()
                .any(|m| m.tool_use_ids() == vec!["t1".to_string()])
        );
    }

    #[test]
    fn filter_keeps_assistant_when_result_comes_first() {
        let msgs = vec![
            user(vec![tool_result("t1")]),
            assistant(vec![tool_use("t1")]),
        ];
        assert_eq!(filter_incomplete_tool_calls(&msgs).len(), 2);
    }

    #[test]
    fn filter_resolves_result_declared_after_the_assistant() {
        // The id set is built in a full first pass, so order does not matter.
        let msgs = vec![
            assistant(vec![tool_use("t1")]),
            user(vec![tool_result("t1")]),
        ];
        assert_eq!(filter_incomplete_tool_calls(&msgs).len(), 2);
    }

    #[test]
    fn filter_drops_on_any_one_unresolved_of_a_batch() {
        // `content.some(...)` — one orphan kills the whole assistant message,
        // which is exactly the damage the `runForkedAgent` comment at
        // forkedAgent.ts:520-523 warns about for the fork path.
        let msgs = vec![
            user(vec![tool_result("t1")]),
            assistant(vec![tool_use("t1"), tool_use("t2")]),
        ];
        assert_eq!(filter_incomplete_tool_calls(&msgs).len(), 1);
    }

    #[test]
    fn filter_empty_tool_use_id_is_falsy_and_survives() {
        // `block.id &&` — an empty id never counts as incomplete.
        let msgs = vec![assistant(vec![Block::ToolUse {
            id: Some(String::new()),
        }])];
        assert_eq!(filter_incomplete_tool_calls(&msgs).len(), 1);
    }

    #[test]
    fn filter_missing_id_tool_use_is_kept() {
        let msgs = vec![assistant(vec![Block::ToolUse { id: None }])];
        assert_eq!(filter_incomplete_tool_calls(&msgs).len(), 1);
    }

    #[test]
    fn filter_non_array_content_is_never_inspected() {
        // `Array.isArray(content)` guard at runAgent.ts:889.
        let msgs = vec![Msg {
            role: Role::Assistant,
            content: Content::NotArray,
            is_api_error_message: false,
        }];
        assert_eq!(filter_incomplete_tool_calls(&msgs).len(), 1);
    }

    #[test]
    fn filter_never_drops_non_assistant_messages() {
        let msgs = vec![
            Msg {
                role: Role::Other,
                content: blocks(vec![tool_use("orphan")]),
                is_api_error_message: false,
            },
            user(vec![tool_result("a"), tool_use("b")]),
        ];
        // A user message carrying a dangling tool_use still survives.
        assert_eq!(filter_incomplete_tool_calls(&msgs).len(), 2);
    }

    #[test]
    fn filter_empty_result_id_is_not_a_resolution() {
        // Empty tool_use_id is falsy, so it never populates the resolved set.
        let msgs = vec![
            user(vec![Block::ToolResult {
                tool_use_id: Some(String::new()),
            }]),
            assistant(vec![Block::ToolUse {
                id: Some(String::new()),
            }]),
        ];
        assert_eq!(filter_incomplete_tool_calls(&msgs).len(), 2);
    }

    // -- extract_summary ----------------------------------------------------

    #[test]
    fn extract_trims_and_returns_first_non_empty_text() {
        let msgs = vec![assistant(vec![text("  Reading runAgent.ts \n")])];
        assert_eq!(extract_summary(&msgs), Some("Reading runAgent.ts".into()));
    }

    #[test]
    fn extract_uses_js_trim_not_rust_trim() {
        // Pinned by the bun probe: U+FEFF (BOM) IS JS `\s` and is stripped;
        // U+0085 (NEL) is NOT JS `\s` but IS Rust whitespace, so a Rust-`trim`
        // port would wrongly strip it. Both facts are in the vector set.
        let bom = vec![assistant(vec![text("\u{feff}X\u{feff}")])];
        assert_eq!(extract_summary(&bom), Some("X".into()));
        let nel = vec![assistant(vec![text("\u{85}Y\u{85}")])];
        assert_eq!(
            extract_summary(&nel),
            Some("\u{85}Y\u{85}".into()),
            "str::trim would have eaten the NELs"
        );
        assert_ne!(
            "\u{85}Y\u{85}".trim(),
            crate::attachments::js_trim("\u{85}Y\u{85}"),
            "the two trims must still disagree here, or this test is vacuous"
        );
    }

    #[test]
    fn extract_only_reads_the_first_text_block_of_a_message() {
        // `find(b => b.type === 'text')` then a truthiness test on THAT block:
        // a blank first block skips the message even with good text later.
        let msgs = vec![assistant(vec![text("   "), text("real answer")])];
        assert_eq!(extract_summary(&msgs), None);
    }

    #[test]
    fn extract_skips_api_error_messages() {
        let msgs = vec![
            Msg {
                role: Role::Assistant,
                content: blocks(vec![text("boom")]),
                is_api_error_message: true,
            },
            assistant(vec![text("later")]),
        ];
        assert_eq!(extract_summary(&msgs), Some("later".into()));
    }

    #[test]
    fn extract_ignores_non_assistant_roles() {
        let msgs = vec![
            user(vec![text("user said this")]),
            assistant(vec![text("a")]),
        ];
        assert_eq!(extract_summary(&msgs), Some("a".into()));
    }

    #[test]
    fn extract_stops_at_first_hit() {
        let msgs = vec![assistant(vec![text("one")]), assistant(vec![text("two")])];
        assert_eq!(extract_summary(&msgs), Some("one".into()));
    }

    #[test]
    fn extract_returns_none_for_empty_input() {
        assert_eq!(extract_summary(&[]), None);
    }

    #[test]
    fn extract_skips_messages_with_no_text_block() {
        let msgs = vec![assistant(vec![tool_use("t1")]), assistant(vec![text("x")])];
        assert_eq!(extract_summary(&msgs), Some("x".into()));
    }

    // -- SummaryLoop --------------------------------------------------------

    #[test]
    fn loop_starts_armed_with_no_previous() {
        let l = SummaryLoop::new();
        assert!(!l.is_stopped());
        assert!(!l.is_in_flight());
        assert_eq!(l.previous_summary(), None);
    }

    #[test]
    fn loop_timer_fired_respects_trigger_boundary() {
        let mut l = SummaryLoop::new();
        assert_eq!(l.on_timer_fired(Some(2)), Tick::SkipNotEnoughMessages);
        assert!(!l.is_in_flight(), "a skipped tick never starts a run");
        assert_eq!(l.on_timer_fired(Some(3)), Tick::Run);
        assert!(l.is_in_flight());
    }

    #[test]
    fn loop_stop_is_idempotent_and_final() {
        let mut l = SummaryLoop::new();
        l.stop();
        assert_eq!(l.on_timer_fired(Some(100)), Tick::Stopped);
        l.stop();
        assert!(l.is_stopped());
    }

    #[test]
    fn loop_result_after_stop_is_discarded() {
        let mut l = SummaryLoop::new();
        assert_eq!(l.on_timer_fired(Some(5)), Tick::Run);
        l.stop();
        assert!(!l.on_result_arrived(Some("too late")));
        assert_eq!(l.previous_summary(), None);
    }

    #[test]
    fn loop_previous_summary_only_advances_on_non_empty_result() {
        let mut l = SummaryLoop::new();
        l.on_timer_fired(Some(5));
        assert!(l.on_result_arrived(Some("Reading runAgent.ts")));
        l.on_run_finished();
        // An empty extraction leaves the older line in place for next tick.
        l.on_timer_fired(Some(5));
        assert!(l.on_result_arrived(None));
        assert_eq!(l.previous_summary(), Some("Reading runAgent.ts"));
        assert!(l.next_prompt().contains("Reading runAgent.ts"));
    }

    #[test]
    fn loop_next_prompt_tracks_its_own_memory() {
        let mut l = SummaryLoop::new();
        assert_eq!(l.next_prompt(), build_summary_prompt(None));
        l.record_summary("Editing tty.rs");
        assert_eq!(
            l.next_prompt(),
            build_summary_prompt(Some("Editing tty.rs"))
        );
    }

    #[test]
    fn loop_in_flight_clears_on_finish_even_after_skip_path() {
        let mut l = SummaryLoop::new();
        l.on_timer_fired(Some(9));
        l.on_run_finished();
        assert!(!l.is_in_flight());
    }

    // =========================================================================
    // Differential vectors — generated from `.tmp-laneAS-probe/as-diff.ts`,
    // which evals the REAL legacy `buildSummaryPrompt` out of
    // agentSummary.ts:28 and runs `filterIncompleteToolCalls` / the extraction
    // loop / the trigger predicate verbatim under bun. Every expected value
    // below is that probe's output, not my arithmetic.
    //
    // Coverage is ENUMERATED, not sampled: the vector lists are fixed and the
    // whole function is compared for each one.
    // =========================================================================

    /// The 20 `previousSummary` inputs the probe used, in order. Indices 0, 1
    /// and 18, 19 all render the null branch (`null`, `''`, `''`, `''`), so 17
    /// of the 20 renders are distinct — stated because the dedupe count would
    /// otherwise look like a mistake.
    const DIFF_INPUTS: [Option<&str>; 20] = [
        None,
        Some(""),
        Some(" "),
        Some("X"),
        Some("Reading runAgent.ts"),
        Some("a\"b"),
        Some("line1\nline2"),
        Some("\n"),
        Some("\u{2014}"),
        Some("  padded  "),
        Some("\u{feff}"),
        Some("\u{2009}nbsp"),
        Some("\u{85}nel"),
        Some("emoji"),
        Some("tab\there"),
        Some("back\\slash"),
        Some("$dollar ${brace}"),
        Some("bt`ck"),
        Some(""),
        Some(""),
    ];
    /// probe `## PROMPT_JSLEN` — UTF-16 code units.
    const TS_PROMPT_JSLEN: [usize; 20] = [
        508, 508, 544, 544, 562, 546, 554, 544, 544, 553, 544, 548, 547, 548, 551, 553, 559, 548,
        508, 508,
    ];
    /// probe prompt renders, UTF-8 byte length (recomputed from the same hex).
    const TS_PROMPT_BYTES: [usize; 20] = [
        508, 508, 546, 546, 564, 548, 556, 546, 548, 555, 548, 552, 550, 550, 553, 555, 561, 550,
        508, 508,
    ];

    /// The probe's `prevLine` paragraph minus the interpolated value. Byte
    /// exact: `\n` + `Previous: "` + s + `" ` + U+2014 + ` say something NEW.`
    /// + `\n`.
    fn prev_paragraph(s: &str) -> String {
        format!("\nPrevious: \"{s}\" \u{2014} say something NEW.\n")
    }

    #[test]
    fn differential_prompt_matches_legacy_for_every_vector() {
        let mut matched = 0;
        for (i, input) in DIFF_INPUTS.iter().enumerate() {
            let got = build_summary_prompt(*input);
            // Byte-exact by construction: the null template plus, when the
            // input is truthy, exactly the legacy paragraph inserted where the
            // template interpolates it.
            let want = match input {
                Some(s) if !s.is_empty() => PROMPT_NO_PREVIOUS
                    .replace("tools.\n", &format!("tools.\n{}", prev_paragraph(s))),
                _ => PROMPT_NO_PREVIOUS.to_string(),
            };
            assert_eq!(
                got, want,
                "prompt vector {i} ({input:?}) differs from legacy"
            );
            assert_eq!(got.len(), TS_PROMPT_BYTES[i], "byte length vector {i}");
            assert_eq!(
                got.chars().map(char::len_utf16).sum::<usize>(),
                TS_PROMPT_JSLEN[i],
                "JS .length vector {i}"
            );
            matched += 1;
        }
        assert_eq!(matched, 20, "all 20 prompt vectors compared byte-for-byte");
    }

    #[test]
    fn differential_prompt_insertion_site_is_the_only_delta() {
        // Independent of the test above: no input may change anything except
        // the one paragraph. Strip it and every render collapses to the null
        // template at 508 bytes.
        for input in DIFF_INPUTS {
            let got = build_summary_prompt(input);
            let stripped = match input {
                Some(s) if !s.is_empty() => got.replace(&prev_paragraph(s), ""),
                _ => got.clone(),
            };
            assert_eq!(
                stripped, PROMPT_NO_PREVIOUS,
                "delta isolation for {input:?}"
            );
        }
    }

    /// probe `## EXTRACT_HEX`, decoded to Rust escape form (never JSON
    /// round-tripped, which would drop control characters).
    const TS_EXTRACT: [Option<&str>; 15] = [
        None,
        Some("Reading runAgent.ts"),
        Some("X"),
        Some("\u{85}Y\u{85}"),
        None,
        Some("later"),
        Some("a"),
        Some("one"),
        Some("x"),
        Some("next"),
        None,
        Some("z"),
        Some("ok"),
        Some("keep  inner"),
        Some("q"),
    ];

    #[test]
    fn differential_extract_matches_legacy_for_every_vector() {
        // Mirrors the probe's EXTRACT_VECTORS in the same order.
        let msgs: Vec<Vec<Msg>> = vec![
            vec![],
            vec![asst(vec![tx("  Reading runAgent.ts \n")])],
            vec![asst(vec![tx("\u{feff}X\u{feff}")])],
            vec![asst(vec![tx("\u{85}Y\u{85}")])],
            vec![asst(vec![tx("   "), tx("real answer")])],
            vec![asst_err(vec![tx("boom")]), asst(vec![tx("later")])],
            vec![usr(vec![tx("user said this")]), asst(vec![tx("a")])],
            vec![asst(vec![tx("one")]), asst(vec![tx("two")])],
            vec![asst(vec![us("t1")]), asst(vec![tx("x")])],
            vec![asst(vec![tx("")]), asst(vec![tx("next")])],
            vec![asst(vec![])],
            vec![asst(vec![tx("\u{2009}z\u{2009}")])],
            vec![asst(vec![tx("ok")])],
            vec![asst(vec![tx("keep  inner")])],
            vec![asst(vec![tx("\t\tq\t")])],
        ];
        assert_eq!(msgs.len(), TS_EXTRACT.len());
        let mut matched = 0;
        for (i, m) in msgs.iter().enumerate() {
            assert_eq!(
                extract_summary(m),
                TS_EXTRACT[i].map(str::to_string),
                "extract vector {i}"
            );
            matched += 1;
        }
        assert_eq!(matched, 15, "all 15 extract vectors compared");
    }

    /// probe `## FILTER` — `(input length, output length)` for each vector.
    const TS_FILTER_PAIRS: [(usize, usize); 18] = [
        (0, 0),
        (1, 1),
        (3, 2),
        (2, 2),
        (2, 2),
        (2, 1),
        (1, 1),
        (1, 1),
        (1, 1),
        (2, 2),
        (2, 2),
        (2, 2),
        (2, 2),
        (2, 1),
        (3, 3),
        (2, 2),
        (1, 1),
        (3, 3),
    ];

    #[test]
    fn differential_filter_matches_legacy_for_every_vector() {
        // Mirrors the probe's FILTER_VECTORS 1:1, same order.
        let sets: Vec<Vec<Msg>> = vec![
            vec![],
            vec![usr(vec![tx("hi")])],
            vec![
                usr(vec![tx("hi")]),
                asst(vec![us("t1")]),
                asst(vec![tx("done")]),
            ],
            vec![usr(vec![rs("t1")]), asst(vec![us("t1")])],
            vec![asst(vec![us("t1")]), usr(vec![rs("t1")])],
            vec![usr(vec![rs("t1")]), asst(vec![us("t1"), us("t2")])],
            vec![asst(vec![Block::ToolUse {
                id: Some(String::new()),
            }])],
            vec![asst(vec![Block::ToolUse { id: None }])],
            vec![Msg {
                role: Role::Assistant,
                content: Content::NotArray,
                is_api_error_message: false,
            }],
            vec![
                Msg {
                    role: Role::Other,
                    content: blocks(vec![us("orphan")]),
                    is_api_error_message: false,
                },
                usr(vec![rs("a"), us("b")]),
            ],
            vec![
                usr(vec![Block::ToolResult {
                    tool_use_id: Some(String::new()),
                }]),
                asst(vec![Block::ToolUse {
                    id: Some(String::new()),
                }]),
            ],
            vec![
                Msg {
                    role: Role::User,
                    content: Content::NotArray,
                    is_api_error_message: false,
                },
                Msg {
                    role: Role::Assistant,
                    content: Content::NotArray,
                    is_api_error_message: false,
                },
            ],
            vec![asst(vec![us("t1"), us("t1")]), usr(vec![rs("t1")])],
            vec![asst(vec![tx("x"), us("t9")]), asst(vec![tx("y")])],
            vec![
                Msg {
                    role: Role::Other,
                    content: blocks(vec![us("p")]),
                    is_api_error_message: false,
                },
                usr(vec![tx("a")]),
                usr(vec![tx("b")]),
            ],
            vec![usr(vec![rs("t1"), rs("t1")]), asst(vec![us("t1")])],
            vec![asst(vec![])],
            vec![
                asst(vec![us("a"), us("b")]),
                usr(vec![rs("b")]),
                usr(vec![rs("a")]),
            ],
        ];
        assert_eq!(sets.len(), TS_FILTER_PAIRS.len());
        for (i, s) in sets.iter().enumerate() {
            let out = filter_incomplete_tool_calls(s);
            assert_eq!(
                (s.len(), out.len()),
                TS_FILTER_PAIRS[i],
                "filter vector {i}"
            );
        }
    }

    #[test]
    fn differential_trigger_and_skip_log_match() {
        // probe TRIGGER_VECTORS = [null, undefined, 0, 2, 3, 4] messages; both
        // nullish cases map to `None` here.
        let counts: [Option<usize>; 6] = [None, None, Some(0), Some(2), Some(3), Some(4)];
        let want = [false, false, false, false, true, true];
        for i in 0..counts.len() {
            assert_eq!(
                should_attempt_summary(counts[i]),
                want[i],
                "trigger vector {i}"
            );
            // The probe emitted the full log line; the parenthesised count is
            // the part this module owns.
            let n = counts[i].unwrap_or(0);
            assert_eq!(
                skip_reason_log(counts[i]),
                format!("not enough messages ({n})")
            );
        }
    }

    fn asst(v: Vec<Block>) -> Msg {
        Msg {
            role: Role::Assistant,
            content: blocks(v),
            is_api_error_message: false,
        }
    }

    fn asst_err(v: Vec<Block>) -> Msg {
        Msg {
            role: Role::Assistant,
            content: blocks(v),
            is_api_error_message: true,
        }
    }

    fn tx(t: &str) -> Block {
        Block::Text {
            text: t.to_string(),
        }
    }

    fn us(id: &str) -> Block {
        Block::ToolUse {
            id: Some(id.to_string()),
        }
    }

    fn rs(id: &str) -> Block {
        Block::ToolResult {
            tool_use_id: Some(id.to_string()),
        }
    }

    /// The differential region's user-message constructor: the same shape as
    /// the `user` helper above (`Role::User`, `Content::Blocks`, not an API
    /// error), spelled `usr` because the block helpers in this region are the
    /// two-letter `tx`/`us`/`rs` set and `us` was already taken by
    /// `Block::ToolUse`. Every call site passes `Vec<Block>` and feeds a
    /// `Vec<Msg>` of transcript messages, so this is a `Msg`, not a `Block`.
    fn usr(v: Vec<Block>) -> Msg {
        Msg {
            role: Role::User,
            content: blocks(v),
            is_api_error_message: false,
        }
    }

    #[test]
    fn gate_sees_pre_filter_count() {
        // agentSummary.ts:69 gates on transcript.messages.length, and the
        // filter at :78 runs afterwards. Five raw with three surviving still
        // attempts a summary.
        let raw = vec![
            user(vec![text("a")]),
            assistant(vec![tool_use("t1")]),
            assistant(vec![tool_use("t2")]),
            assistant(vec![tool_use("t3")]),
            user(vec![tool_result("t1")]),
        ];
        assert!(should_attempt_summary(Some(raw.len())));
        let clean = filter_incomplete_tool_calls(&raw);
        // 3, not 2: only t2 and t3 are orphaned. t1 is rescued because the
        // resolved-id set is built from `message?.type === 'user'` tool_results
        // (runAgent.ts:871) in a FULL first pass, and this port's `user`
        // helper sets exactly Role::User. Measured with the real legacy filter
        // eval'd under bun (.tmp-laneAS2-probe/as2-probe.ts -> raw_len=5
        // clean_len=3); the previous value was mis-transcribed.
        assert_eq!(clean.len(), 3);
        // The debug line at :87 reports the POST-filter length.
        assert_eq!(
            format!("messages in context: {}", clean.len()),
            "messages in context: 3"
        );
    }
}
