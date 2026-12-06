//! In-process teammate runtime and task state: the *registration and lifecycle*
//! half of `src/utils/swarm/spawnInProcess.ts` (294), plus the mailbox/format
//! helpers of `src/utils/swarm/inProcessRunner.ts` (1,441).
//!
//! ## What is ported here, and what is not
//!
//! **Ported and tested** — everything `spawnInProcess.ts` does:
//!
//! * [`TeammateRuntime`] / [`RunnerIdentity`] / [`RunnerConfig`] /
//!   [`RunnerResult`] — the task state `createTaskStateBase` +
//!   `InProcessTeammateTaskState` produce;
//! * [`spawn_in_process_teammate`] (`spawnInProcessTeammate`, `:104-216`) and
//!   [`TeammateRuntime::spawn_in_process`];
//! * [`TeammateRuntime::register_out_of_process`]
//!   (`registerOutOfProcessTeammateTask`, `spawnMultiAgent.ts:760-834`) — the
//!   background-task entry a tmux / iTerm2 teammate gets;
//! * [`kill_in_process_teammate`] (`killInProcessTeammate`, `:227-328`) and the
//!   process-global task registry (`registerTask`/`getTask`/
//!   `evictTerminalTask`/`updateTaskState`);
//! * [`AbortHandle`] controllers, [`append_capped_message`], the
//!   idle-notification and teammate-message builders (`teammateMailbox.ts`),
//!   shutdown detection, and
//!   [`TeammateContextGuard`] (the AsyncLocalStorage stand-in).
//!
//! **The turn loop** — [`run_in_process_teammate`] /
//! [`start_in_process_teammate`] are `runInProcessTeammate` /
//! `startInProcessTeammate` (`inProcessRunner.ts:883-1552`): the initial
//! `<teammate-message>` wrapper, the per-prompt work abort, the mailbox poll
//! that keeps an idle teammate alive, shutdown-request prioritisation, idle
//! notifications and the completed/failed terminal bookkeeping.
//!
//! The subsystems the loop calls are each owned by another lane and are
//! injected, not faked: `runAgent()` (`tools/AgentTool/runAgent.ts`) through
//! [`TurnExecutor`], and the team task list (`utils/tasks.ts`) through
//! [`TurnLoopOptions::claim_next_task`]. A missing seam is a hard error.
//!
//! System-prompt assembly (`constants/prompts.ts`, `:923-970`), auto-compaction
//! (`compactConversation`, `:1071-1126`), the progress tracker
//! (`tasks/LocalAgentTask`) and Perfetto unregister are **not** modelled: they
//! belong to the prompts/runtime lanes, and the loop's state transitions do not
//! depend on them.
//!
//! ## No AsyncLocalStorage
//!
//! Legacy isolates identity with `runWithTeammateContext()` /
//! `runWithAgentContext()`. This tree has no per-frame storage, so the identity is
//! passed explicitly on [`RunnerConfig`] and the process-global in
//! [`super::teammate::set_in_process_teammate_context`] stands in for the
//! "one teammate per turn" case. [`TeammateContextGuard`] sets it and clears it on
//! drop, which is the same scoping `runWithTeammateContext` gives its callback.

use super::permission_bridge::parse_typed_message;
use super::spawn::SpawnError;
use super::state::{Clock, MailboxEntry, SwarmStore, iso_from_millis, now_millis, wall_clock};
use super::teammate::{DynamicTeamContext, TeammateContext};
use super::{ERROR_MESSAGE_USER_ABORT, Json, Object, TEAM_LEAD_NAME, TEAMMATE_MESSAGE_TAG};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

// ---------------------------------------------------------------------------
// identity + configuration — inProcessRunner.ts:471-514, spawnInProcess.ts:56-90
// ---------------------------------------------------------------------------

/// `TeammateIdentity` (`src/tasks/InProcessTeammateTask/types.ts:15-22`), the
/// plain-data twin of `TeammateContext` that lives in the task state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunnerIdentity {
    /// `agentId` — `name@team`.
    pub agent_id: String,
    pub agent_name: String,
    pub team_name: String,
    /// `color?: string` — legacy's optional, so `None` rather than `""`: the
    /// worker badge is built only when a colour exists
    /// (`inProcessRunner.ts:234-236`).
    pub color: Option<String>,
    pub plan_mode_required: bool,
    pub parent_session_id: String,
}

impl RunnerIdentity {
    /// The `TeammateContext` shape the mailbox and permission paths take.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_context(&self) -> TeammateContext {
        TeammateContext {
            agent_id: self.agent_id.clone(),
            agent_name: self.agent_name.clone(),
            team_name: self.team_name.clone(),
            color: self.color.clone().unwrap_or_default(),
            plan_mode_required: self.plan_mode_required,
            parent_session_id: self.parent_session_id.clone(),
        }
    }
}

/// `systemPromptMode?: 'default' | 'replace' | 'append'`
/// (`inProcessRunner.ts:491`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum SystemPromptMode {
    /// Compose the base prompt + the teammate addendum (+ the agent's own prompt).
    #[default]
    Default,
    /// Use `system_prompt` alone (`:925-926`).
    Replace,
    /// Base + addendum, then `system_prompt` last (`:965-967`).
    Append,
}

impl SystemPromptMode {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn parse(value: Option<&str>) -> Self {
        match value.unwrap_or("default") {
            "replace" => Self::Replace,
            "append" => Self::Append,
            _ => Self::Default,
        }
    }
}

/// `InProcessRunnerConfig` (`inProcessRunner.ts:471-502`).
///
/// `agentDefinition?: CustomAgentDefinition` is narrowed to `agent_tools` (the
/// only field the loop reads: `:982` `agentDefinition?.tools` and `:1000`
/// `agentDefinition?.model`) plus [`RunnerConfig::agent_prompt`]/[`RunnerConfig::agent_memory`]
/// for `:941-962`. The rest of a definition belongs to the agents lane.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RunnerConfig {
    pub identity: RunnerIdentity,
    /// `taskId` — the key in the task registry.
    pub task_id: String,
    pub prompt: String,
    pub description: Option<String>,
    pub model: Option<String>,
    /// `agentDefinition?.tools` (`:982`). `None` is legacy's "no definition",
    /// which yields the `['*']` tool list.
    pub agent_tools: Option<Vec<String>>,
    /// `agentDefinition.getSystemPrompt()` result (`:941-945`).
    pub agent_prompt: Option<String>,
    /// `agentDefinition.memory` (`:948`) — drives the
    /// `tengu_agent_memory_loaded` analytics event, and `agentType` the
    /// `USER_TYPE === 'ant'` branch of it.
    pub agent_memory: Option<String>,
    pub agent_type: Option<String>,
    /// `agentDefinition.model` (`:1000`) — the fallback a caller uses when
    /// `model` is absent.
    pub agent_model: Option<String>,
    /// `teammateContext` — the AsyncLocalStorage payload.
    pub teammate_context: TeammateContext,
    /// `abortController` (lifecycle: kills the whole teammate).
    pub abort: AbortHandle,
    /// `allowedTools` (`:493`).
    pub allowed_tools: Option<Vec<String>>,
    /// `allowPermissionPrompts` (`:496`); legacy default `true` at `:1194`.
    pub allow_permission_prompts: Option<bool>,
    pub system_prompt: Option<String>,
    pub system_prompt_mode: Option<SystemPromptMode>,
    /// `invokingRequestId` (`:501`) — for `tengu_api_*` lineage.
    pub invoking_request_id: Option<String>,
}

/// `InProcessRunnerResult` (`inProcessRunner.ts:507-514`). `messages` is the
/// accumulated transcript, so it is the JSON form of each message this tree can
/// already represent.
#[derive(Clone, Debug, Default, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RunnerResult {
    pub success: bool,
    pub error: Option<String>,
    pub messages: Vec<Json>,
}

// ---------------------------------------------------------------------------
// inProcessRunner.ts — the prompt loop (`runInProcessTeammate`, :883-1534)
// ---------------------------------------------------------------------------

/// `PERMISSION_POLL_INTERVAL_MS` (`inProcessRunner.ts:114`) and the loop's own
/// `POLL_INTERVAL_MS` (`:697`) — the only cadence the prompt loop has.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TURN_POLL_INTERVAL_MS: u64 = 500;

/// `runAgent()` (`src/tools/AgentTool/runAgent.ts`) as the prompt loop consumes
/// it: one prompt in, the turn's messages out, `Err` for legacy's `catch`
/// (`inProcessRunner.ts:1465-1533`).
///
/// The real tool loop lives in `subagent_runner.rs`; injecting it keeps the
/// message pump, the two abort scopes and the terminal bookkeeping testable
/// without a model.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait TurnExecutor {
    fn run_turn(&mut self, request: &TurnRequest<'_>) -> Result<Vec<Json>, String>;
}

/// The per-turn arguments of `runAgent({...})` (`inProcessRunner.ts:1175-1203`)
/// the loop owns.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TurnRequest<'a> {
    pub identity: &'a RunnerIdentity,
    /// `currentPrompt` — the XML-wrapped teammate message, or a raw user prompt.
    pub prompt: &'a str,
    /// `forkContextMessages` — the accumulated transcript before this prompt
    /// (`:1128-1131`).
    pub context_messages: &'a [Json],
    /// `currentWorkAbortController` — Escape stops this turn, not the teammate
    /// (`:1053-1056`).
    pub work_abort: &'a AbortHandle,
    /// `abortController` — the lifecycle controller, which kills the teammate.
    pub lifecycle_abort: &'a AbortHandle,
    pub model: Option<&'a str>,
    pub agent_tools: Option<&'a [String]>,
    pub allowed_tools: Option<&'a [String]>,
    /// `canShowPermissionPrompts: allowPermissionPrompts ?? true` (`:1194`).
    pub can_show_permission_prompts: bool,
    pub agent_type: Option<&'a str>,
    /// The task's current `permissionMode` (`:1144-1154`).
    pub permission_mode: &'a str,
    pub invoking_request_id: Option<&'a str>,
}

/// The two knobs legacy hard-codes: the 500 ms poll and
/// `tryClaimNextTask(taskListId, agentName)` (`:624-657`, `:854-861`). Both are
/// injected so a test runs the pump without sleeping and observes the claims.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TurnLoopOptions {
    pub poll_interval: Duration,
    pub claim_next_task: Option<Box<dyn FnMut(&str, &str) -> Option<String> + Send>>,
}

impl Default for TurnLoopOptions {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_millis(TURN_POLL_INTERVAL_MS),
            claim_next_task: None,
        }
    }
}

// ---------------------------------------------------------------------------
// abort controllers — src/utils/abortController.ts as the runner uses it
// ---------------------------------------------------------------------------

/// An `AbortController` + `signal.aborted`. The runner needs three per
/// teammate: the lifecycle controller (spawn), `currentWorkAbortController`
/// (one per prompt, so Escape stops a turn and not the teammate, `:1056`), and
/// the shutdown flag the kill path sets.
#[derive(Clone, Debug, Default)]
pub struct AbortHandle {
    aborted: Arc<AtomicBool>,
}

impl PartialEq for AbortHandle {
    /// Identity, not value: two handles are equal only when they drive the *same*
    /// flag. Comparing the booleans instead would make a fresh handle of a
    /// respawned teammate `==` the original one, so a [`RunnerConfig`] diff would
    /// report two different teammates as the same config.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.aborted, &other.aborted)
    }
}

impl Eq for AbortHandle {}

impl AbortHandle {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self::default()
    }

    /// `signal.aborted`.
    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    /// `abort()`. Idempotent, like the DOM one (`{ once: true }` listeners).
    pub fn abort(&self) {
        self.aborted.store(true, Ordering::SeqCst);
    }
}

/// `registerCleanup` (`src/utils/cleanupRegistry.ts`) as the single unregister
/// closure `spawnInProcess.ts:183-188` stores on the task, and
/// `onIdleCallbacks` (`:1867`/`InProcessTeammateTaskState`) as a shared list the
/// kill path drains.
#[derive(Clone, Default)]
struct IdleCallbacks {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    items: Arc<Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>>,
}

impl IdleCallbacks {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn push(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.items.lock() {
            guard.push(callback);
        }
    }

    /// Legacy `task.onIdleCallbacks?.forEach(cb => cb())` followed by
    /// `onIdleCallbacks: []`. Drained first so a callback cannot re-enter itself.
    fn fire_and_clear(&self) {
        let pending = self
            .items
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        for callback in pending {
            callback();
        }
    }
}

// ---------------------------------------------------------------------------
// task ids and the task registry — Task.ts:78-125, task/framework.ts
// ---------------------------------------------------------------------------

/// `TASK_ID_ALPHABET` (`Task.ts:96`) — digits + lowercase, so ids survive
/// case-insensitive comparison.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const TASK_ID_ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// `TASK_ID_PREFIXES` (`Task.ts:79-87`) with `getTaskIdPrefix`'s `?? 'x'`
/// fallback (`:90-92`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn task_id_prefix(task_type: &str) -> &'static str {
    match task_type {
        "local_bash" => "b",
        "local_agent" => "a",
        "remote_agent" => "r",
        "in_process_teammate" => "t",
        "local_workflow" => "w",
        "monitor_mcp" => "m",
        "dream" => "d",
        _ => "x",
    }
}

/// `generateTaskId(type)` (`Task.ts:98-106`): prefix + 8 characters taken from
/// 8 random bytes modulo the alphabet length.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn generate_task_id(task_type: &str, bytes: &[u8; 8]) -> String {
    let mut id = String::with_capacity(9);
    id.push_str(task_id_prefix(task_type));
    for byte in bytes {
        id.push(TASK_ID_ALPHABET[(*byte as usize) % TASK_ID_ALPHABET.len()] as char);
    }
    id
}

/// The `randomBytes(8)` of `Task.ts:100`. Falls back to a clock-derived value if
/// the OS RNG is unavailable — an id collision is not worth aborting a spawn.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn random_task_bytes() -> [u8; 8] {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = now_millis().wrapping_mul(1_000_000) ^ (std::process::id() as u64) << 17;
        bytes.copy_from_slice(&nanos.to_le_bytes());
    }
    bytes
}

/// `TaskStatus` (`src/Task.ts`) restricted to the values the teammate states
/// take: `pending` from `createTaskStateBase` (`:117`), then `running`,
/// `completed`, `failed`, `killed`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskStatus {
    #[default]
    Pending,
    Running,
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    Completed,
    Failed,
    Killed,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl TaskStatus {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Killed => "killed",
        }
    }

    /// A terminal task must not be flipped by a late runner.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Killed)
    }
}

/// `InProcessTeammateTaskState` (`types.ts:24-72`) plus the `TaskStateBase`
/// fields (`Task.ts:45-57`). Runtime-only members are represented where legacy
/// keeps them: `abortController`/`currentWorkAbortController` as [`AbortHandle`]s,
/// `onIdleCallbacks` as [`IdleCallbacks`], `unregisterCleanup` as a closure.
///
/// `messages` is the *capped UI mirror* (`appendCappedMessage`, `types.ts:88-101`),
/// not the full transcript — the full one is the runner's local `allMessages`.
#[derive(Clone)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeammateRuntime {
    // TaskStateBase
    pub task_id: String,
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub task_type: &'static str,
    pub status: TaskStatus,
    pub description: String,
    pub tool_use_id: Option<String>,
    pub start_time: u64,
    pub end_time: Option<u64>,
    pub total_paused_ms: u64,
    pub output_file: String,
    pub output_offset: u64,
    pub notified: bool,
    // in_process_teammate
    pub identity: RunnerIdentity,
    pub prompt: String,
    pub model: Option<String>,
    pub error: Option<String>,
    pub progress: Option<Json>,
    pub messages: Vec<Json>,
    pub in_progress_tool_use_ids: Vec<String>,
    pub pending_user_messages: Vec<String>,
    /// `spinnerVerb` / `pastTenseVerb` (`spawnInProcess.ts:171-172`).
    /// `sample()` over the constants module, which is not this lane's; the
    /// caller injects both and this type only stores them.
    pub spinner_verb: Option<String>,
    pub past_tense_verb: Option<String>,
    pub awaiting_plan_approval: bool,
    pub permission_mode: String,
    pub is_idle: bool,
    pub shutdown_requested: bool,
    pub last_reported_tool_count: u64,
    pub last_reported_token_count: u64,
    pub abort: AbortHandle,
    /// `currentWorkAbortController` — set fresh per prompt (`:1056-1063`).
    pub work_abort: AbortHandle,
    idle_callbacks: IdleCallbacks,
    unregister_cleanup: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
    /// The `registerCleanup` handle's own abort half
    /// (`spawnInProcess.ts:183-187`: the cleanup aborts the teammate).
    cleanup_abort: AbortHandle,
    /// What the teammate's abort listener would do, recorded as data.
    ///
    /// `registerOutOfProcessTeammateTask` ends with
    /// `abortController.signal.addEventListener('abort', () => { if
    /// (isPaneBackend(backendType)) void
    /// getBackendByType(backendType).killPane(paneId, !insideTmux) })`
    /// (`spawnMultiAgent.ts:825-833`). This tree's [`AbortHandle`] is a plain
    /// flag with no listener list, and running a pane command from here would
    /// break the lane's "stub the spawn, assert what would run" rule, so the
    /// intent is stored for the caller that owns the real controller wiring.
    /// `None` for an in-process teammate, whose abort is handled by
    /// `killInProcessTeammate`.
    pub pane_kill_intent: Option<PaneKillOnAbort>,
}

impl std::fmt::Debug for TeammateRuntime {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("TeammateRuntime")
            .field("task_id", &self.task_id)
            .field("status", &self.status)
            .field("identity", &self.identity)
            .field("is_idle", &self.is_idle)
            .field("messages", &self.messages.len())
            .finish()
    }
}

impl PartialEq for TeammateRuntime {
    fn eq(&self, other: &Self) -> bool {
        self.task_id == other.task_id
            && self.status == other.status
            && self.identity == other.identity
            && self.is_idle == other.is_idle
            && self.messages == other.messages
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl TeammateRuntime {
    /// `createTeammateContext` (`teammateContext.ts`) as the plain record the
    /// runner installs around a turn.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn context(&self) -> TeammateContext {
        RunnerIdentity {
            ..self.identity.clone()
        }
        .to_context()
    }

    /// `registerTask`'s observable half: the task is in the registry under its id.
    pub fn registered(&self) -> bool {
        registry_lock().contains_key(&self.task_id)
    }

    /// `updateTaskState` for this runtime's own field set: `onIdleCallbacks`
    /// registration (`:1867`'s leader-side wait) and the cleanup unregister.
    pub fn register_idle_callback(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        self.idle_callbacks.push(callback);
    }

    /// `teammateTask.unregisterCleanup?.()` (`spawnInProcess.ts:259`,
    /// `inProcessRunner.ts:1434`, `:1485`).
    pub fn unregister_cleanup(&self) {
        let handle = self
            .unregister_cleanup
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(handle) = handle {
            handle();
        }
    }
}

fn task_registry() -> &'static Mutex<BTreeMap<String, TeammateRuntime>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<String, TeammateRuntime>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Lock the registry, recovering from a poisoned guard.
///
/// The map is a set of independent task records. A panic while one record was
/// being updated leaves no partially-written key behind (`BTreeMap` operations
/// are not observable mid-update), so recovering the guard is strictly better
/// than the old `if let Ok` / `.ok()`, which silently dropped a spawn (the
/// teammate ran but was untracked) or made `get_task` report "missing".
fn registry_lock() -> std::sync::MutexGuard<'static, BTreeMap<String, TeammateRuntime>> {
    task_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `registerTask` (`src/utils/task/framework.ts`): insert under `task.id`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn register_task(runtime: TeammateRuntime) {
    registry_lock().insert(runtime.task_id.clone(), runtime);
}

/// Remove a task whose owner never completed registration successfully.
///
/// This is deliberately narrower than [`evict_terminal_task`]: it is for a
/// caller that has just created the record and knows it owns the failed spawn,
/// not for a consumer observing terminal state.
pub(crate) fn unregister_task(task_id: &str) -> bool {
    registry_lock().remove(task_id).is_some()
}

/// `getTask(taskId)`; `None` for an unknown id.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_task(task_id: &str) -> Option<TeammateRuntime> {
    registry_lock().get(task_id).cloned()
}

/// Every registered teammate task, in id order. Used by the leader-side waiters
/// and by tests.
pub fn list_teammate_tasks() -> Vec<TeammateRuntime> {
    registry_lock().values().cloned().collect()
}

/// `updateTaskState` (`inProcessRunner.ts:519-541`) against the registry:
///
/// * unknown id, or a task whose `type` is not `in_process_teammate` -> no-op
///   (`:526-528`);
/// * an updater that changes nothing -> no-op (legacy's `updated === task`
///   identity check, `:530-532`; here the caller says so by returning `false`);
/// * otherwise the record is replaced.
///
/// Returns whether the updater ran, which is what the guards in the runner need.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn update_task_state<F>(task_id: &str, updater: F) -> bool
where
    F: FnOnce(&mut TeammateRuntime) -> bool,
{
    let mut tasks = registry_lock();
    let Some(task) = tasks.get_mut(task_id) else {
        return false;
    };
    if task.task_type != "in_process_teammate" {
        return false;
    }
    let changed = updater(task);
    // Legacy returns `prev` untouched when the updater produced the same object;
    // `evictTerminalTask`/`appendCappedMessage` rely on the no-op being a no-op.
    changed
}

/// `findInProcessTeammateTaskId` (`src/utils/inProcessTeammateHelpers.ts:33`–`:46`):
/// the first registered task whose type is `in_process_teammate` and whose
/// `identity.agentName` matches. Agent names are unique per team, so the first
/// match is the only match; ids are visited in `BTreeMap` order rather than
/// legacy's insertion order, the one difference the registry's shape forces.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn find_in_process_teammate_task_id(agent_name: &str) -> Option<String> {
    list_teammate_tasks()
        .into_iter()
        .find(|task| {
            task.task_type == "in_process_teammate" && task.identity.agent_name == agent_name
        })
        .map(|task| task.task_id)
}

/// `setAwaitingPlanApproval` (`src/utils/inProcessTeammateHelpers.ts:55`–`:64`).
///
/// Legacy spreads the task into a new object, so the updater always replaces
/// the record and reports `true`; the `false` return is reserved for a task id
/// the registry does not hold (or holds under another type), matching
/// `updateTaskState`'s guard (`:526`–`:528`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn set_awaiting_plan_approval(task_id: &str, awaiting: bool) -> bool {
    update_task_state(task_id, |task| {
        task.awaiting_plan_approval = awaiting;
        true
    })
}

/// `handlePlanApprovalResponse` (`src/utils/inProcessTeammateHelpers.ts:77`–`:83`):
/// a response always clears the flag. The response payload itself is unused
/// there (`_response`) and is not threaded here.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn handle_plan_approval_response(task_id: &str) -> bool {
    set_awaiting_plan_approval(task_id, false)
}

/// `evictTerminalTask` (`src/utils/task/framework.ts`): drop the record so the
/// pill stops showing it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn evict_terminal_task(task_id: &str) -> bool {
    registry_lock().remove(task_id).is_some()
}

/// Everything the registry holds, for a lane that needs to reset between cases.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn clear_task_registry() {
    registry_lock().clear();
}

/// Serialize tests that own the task registry, and own it *exclusively*.
///
/// Why this one global stayed global: `task_registry()` backs legacy's
/// `AppState.tasks` (`src/utils/task/framework.ts`), which is one map per
/// process and per session — the pane pill and the leader-side waiters both read
/// it through these free functions with no context argument to pass. Making it
/// injectable would mean a registry handle on every `TeammateRuntime` plus a
/// parameter on `get_task`/`update_task_state`/`evict_terminal_task`, i.e.
/// reshaping an API the unported runner loop is written against.
///
/// So instead of leaving the tests to race it (a sibling's
/// `clear_task_registry()` wiping a runtime mid-assertion — which is a real
/// flake, not a hypothetical), each test takes this guard first. It is strictly
/// better than `--test-threads=1`: only the registry-touching tests serialize
/// against each other, everything else still runs in parallel, and a test that
/// forgets the guard fails loudly rather than inheriting a neighbour's state.
#[cfg(test)]
pub(crate) fn registry_guard() -> std::sync::MutexGuard<'static, ()> {
    static GUARD: OnceLock<Mutex<()>> = OnceLock::new();
    GUARD
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `appendCappedMessage` (`types.ts:93-101`): always a new vec; at the cap, keep
/// the last `CAP-1` and append.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn append_capped_message(messages: &[Json], message: Json) -> Vec<Json> {
    let cap = super::state::TEAMMATE_MESSAGES_UI_CAP;
    if messages.is_empty() {
        return vec![message];
    }
    if messages.len() >= cap {
        let mut next = messages[messages.len() - (cap - 1)..].to_vec();
        next.push(message);
        return next;
    }
    let mut next = messages.to_vec();
    next.push(message);
    next
}

// ---------------------------------------------------------------------------
// spawnInProcess.ts
// ---------------------------------------------------------------------------

/// `InProcessSpawnConfig` (`spawnInProcess.ts:59-72`), minus `name`/`teamName`
/// which the caller already has as the resolved `agentId`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct InProcessSpawnConfig {
    pub name: String,
    pub team_name: String,
    pub prompt: String,
    pub color: Option<String>,
    pub plan_mode_required: bool,
    pub model: Option<String>,
    /// `spinnerVerbs` / `turnCompletionVerbs` (`:171-172`), injected: the
    /// constants module is not part of this lane.
    pub spinner_verbs: Vec<String>,
    pub past_tense_verbs: Vec<String>,
    /// The RNG source for `generateTaskId` and `sample()`; tests inject a fixed
    /// one so a task id is assertable.
    pub random: Option<Vec<u8>>,
}

/// `spawnInProcessTeammate` (`spawnInProcess.ts:104-216`). Registers the task in
/// the process-global registry (legacy's `AppState.tasks`) and returns the
/// runtime, which is what [`RunnerConfig`] is assembled from.
///
/// `parent_session_id` is legacy's `getSessionId()` (`:125`); `tool_use_id` is
/// `context.toolUseId` (`:52-54`, `:162`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn spawn_in_process_teammate(
    config: &InProcessSpawnConfig,
    parent_session_id: &str,
    tool_use_id: Option<&str>,
) -> Result<TeammateRuntime, SpawnError> {
    let agent_id = super::state::format_agent_id(&config.name, &config.team_name);
    let task_id = match config.random.as_deref() {
        Some(bytes) if bytes.len() >= 8 => {
            let mut fixed = [0u8; 8];
            fixed.copy_from_slice(&bytes[..8]);
            generate_task_id("in_process_teammate", &fixed)
        }
        _ => generate_task_id("in_process_teammate", &random_task_bytes()),
    };

    // The whole body is inside legacy's try (`:119-215`); a panic-free Rust port
    // has no throw site here, so the failure branch is kept for the one case the
    // source can actually hit — a name that makes the id ambiguous is rejected by
    // the caller's sanitizer, so an empty id means "spawn config was wrong".
    if config.name.is_empty() || config.team_name.is_empty() {
        return Err(SpawnError("Failed to spawn in-process teammate".to_owned()));
    }

    let identity = RunnerIdentity {
        agent_id: agent_id.clone(),
        agent_name: config.name.clone(),
        team_name: config.team_name.clone(),
        color: config.color.clone().filter(|color| !color.is_empty()),
        plan_mode_required: config.plan_mode_required,
        parent_session_id: parent_session_id.to_owned(),
    };

    // `description = `${name}: ${prompt.substring(0, 50)}${prompt.length > 50 ? '...' : ''}``
    // (`:155`). `substring` is by UTF-16 unit; see `js_substring`.
    let description = format!("{}: {}", config.name, truncate_js(&config.prompt, 50))
        + if chars_utf16_len(&config.prompt) > 50 {
            "..."
        } else {
            ""
        };

    let abort = AbortHandle::new();
    // `createAbortController()` linked to nothing: a teammate survives the
    // leader's query interruption (`:120-122`).
    let cleanup_abort = abort.clone();
    let unregister_cleanup: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>> =
        Arc::new(Mutex::new(Some(Arc::new(move || {
            // `registerCleanup(async () => { ...; abortController.abort() })`
            // (`:183-187`).
            cleanup_abort.abort();
        }))));

    let runtime = TeammateRuntime {
        // `createTaskStateBase` (`Task.ts:108-125`) — `status` starts `pending`
        // and is immediately overridden below, exactly as the spread order does.
        task_id: task_id.clone(),
        task_type: "in_process_teammate",
        status: TaskStatus::Running, // `:165`
        description,
        tool_use_id: tool_use_id.map(str::to_owned),
        start_time: now_millis(),
        end_time: None,
        total_paused_ms: 0,
        output_file: task_output_path(&task_id),
        output_offset: 0,
        notified: false,
        identity,
        prompt: config.prompt.clone(),
        model: config.model.clone(),
        error: None,
        progress: None,
        messages: Vec::new(), // `:179` "Initialize to empty array so getDisplayedMessages works"
        in_progress_tool_use_ids: Vec::new(),
        pending_user_messages: Vec::new(),
        spinner_verb: sample(&config.spinner_verbs, config.random.as_deref(), 0),
        past_tense_verb: sample(&config.past_tense_verbs, config.random.as_deref(), 1),
        awaiting_plan_approval: false, // `:170`
        // `permissionMode: planModeRequired ? 'plan' : 'default'` (`:173`)
        permission_mode: if config.plan_mode_required {
            "plan".to_owned()
        } else {
            "default".to_owned()
        },
        is_idle: false,               // `:174`
        shutdown_requested: false,    // `:175`
        last_reported_tool_count: 0,  // `:176`
        last_reported_token_count: 0, // `:177`
        abort: abort.clone(),
        work_abort: AbortHandle::new(),
        idle_callbacks: IdleCallbacks::default(),
        unregister_cleanup,
        cleanup_abort: abort,
        // `spawnInProcessTeammate` has no pane-kill listener: an in-process
        // teammate is stopped by `killInProcessTeammate` (`:227-328`).
        pane_kill_intent: None,
    };

    register_task(runtime.clone());
    Ok(runtime)
}

/// What a teammate's abort listener would do, recorded instead of run
/// (`spawnMultiAgent.ts:825-833`). See
/// [`TeammateRuntime::pane_kill_intent`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneKillOnAbort {
    /// `backendType` — the backend that created the pane.
    pub backend_type: String,
    /// `paneId`.
    pub pane_id: String,
    /// `!insideTmux` — legacy's `use_external_session` argument.
    pub use_external_session: bool,
}

impl TeammateRuntime {
    /// `registerOutOfProcessTeammateTask` (`spawnMultiAgent.ts:760-834`): the
    /// background-task entry a tmux / iTerm2 teammate gets, so it shows in the
    /// tasks pill like an in-process one.
    ///
    /// Same `createTaskStateBase` + `generateTaskId('in_process_teammate')` shape
    /// as [`spawn_in_process_teammate`], and deliberately three differences,
    /// each straight from the source:
    ///
    /// * **no `model`** — the literal at `:791-817` never sets it (the pane
    ///   process got `--model` on its command line instead), so
    ///   `RunnerResult`/UI reads `None` here where an in-process teammate has
    ///   `Some`.
    /// * **no `spinnerVerb`/`pastTenseVerb`** — `sample()` is only in
    ///   `spawnInProcessTeammate:171-172`.
    /// * **no `registerCleanup`** — only the in-process path registers one
    ///   (`spawnInProcess.ts:183-188`), so [`TeammateRuntime::unregister_cleanup`]
    ///   is a no-op for these.
    ///
    /// Its abort listener (`:825-833`) is recorded as
    /// [`PaneKillOnAbort`] guarded by `isPaneBackend(backendType)` (`:828`),
    /// which is what keeps this lane from running `tmux kill-pane` in a test.
    ///
    /// `toolUseId` is not passed: legacy reads `context.toolUseId`
    /// (`:485`, `:699`) and this lane's [`super::spawn::SpawnContext`] does not
    /// carry it yet. The caller that wires the tool use can set the field.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn register_out_of_process(
        teammate_id: &str,
        sanitized_name: &str,
        team_name: &str,
        teammate_color: &str,
        prompt: &str,
        plan_mode_required: bool,
        pane_id: &str,
        inside_tmux: bool,
        backend_type: &str,
        parent_session_id: &str,
    ) -> Self {
        let task_id = generate_task_id("in_process_teammate", &random_task_bytes());
        let identity = RunnerIdentity {
            agent_id: teammate_id.to_owned(),
            agent_name: sanitized_name.to_owned(),
            team_name: team_name.to_owned(),
            color: Some(teammate_color.to_owned()).filter(|color| !color.is_empty()),
            plan_mode_required,
            parent_session_id: parent_session_id.to_owned(),
        };
        // `description = `${sanitizedName}: ${prompt.substring(0, 50)}${prompt.length > 50 ? '...' : ''}`` (`:787`).
        let description = format!("{}: {}", sanitized_name, truncate_js(prompt, 50))
            + if chars_utf16_len(prompt) > 50 {
                "..."
            } else {
                ""
            };
        let abort = AbortHandle::new();
        let runtime = TeammateRuntime {
            task_id: task_id.clone(),
            task_type: "in_process_teammate",
            status: TaskStatus::Running, // `:799`
            description,
            tool_use_id: None,
            start_time: now_millis(),
            end_time: None,
            total_paused_ms: 0,
            output_file: task_output_path(&task_id),
            output_offset: 0,
            notified: false,
            identity,
            prompt: prompt.to_owned(),
            // `:791-817` sets none of these four; the spread of
            // `createTaskStateBase` does not either.
            model: None,
            error: None,
            progress: None,
            spinner_verb: None,
            past_tense_verb: None,
            messages: Vec::new(),
            in_progress_tool_use_ids: Vec::new(),
            pending_user_messages: Vec::new(),
            awaiting_plan_approval: false, // `:810`
            // `permissionMode: plan_mode_required ? 'plan' : 'default'` (`:811`).
            permission_mode: if plan_mode_required {
                "plan".to_owned()
            } else {
                "default".to_owned()
            },
            is_idle: false,               // `:812`
            shutdown_requested: false,    // `:813`
            last_reported_tool_count: 0,  // `:814`
            last_reported_token_count: 0, // `:815`
            abort: abort.clone(),
            work_abort: AbortHandle::new(),
            idle_callbacks: IdleCallbacks::default(),
            // `unregisterCleanup` is never assigned on this path.
            unregister_cleanup: Arc::new(Mutex::new(None)),
            cleanup_abort: abort,
            pane_kill_intent: super::state::is_pane_backend(backend_type).then(|| {
                PaneKillOnAbort {
                    backend_type: backend_type.to_owned(),
                    pane_id: pane_id.to_owned(),
                    use_external_session: !inside_tmux,
                }
            }),
        };
        // `registerTask(taskState, setAppState)` (`:819`).
        register_task(runtime.clone());
        runtime
    }

    /// [`spawn_in_process_teammate`] reached as an associated function, which is
    /// the shape the spawn handler calls it in. `config`'s `name`/`team_name`
    /// are the already-resolved sanitized name and team; legacy's
    /// `setAppState` half is this lane's process-global registry, so no store is
    /// threaded through here.
    pub fn spawn_in_process(
        name: &str,
        team_name: &str,
        prompt: &str,
        color: Option<&str>,
        plan_mode_required: bool,
        model: Option<&str>,
        parent_session_id: &str,
        tool_use_id: Option<&str>,
    ) -> Result<Self, SpawnError> {
        let config = InProcessSpawnConfig {
            name: name.to_owned(),
            team_name: team_name.to_owned(),
            prompt: prompt.to_owned(),
            color: color.map(str::to_owned),
            plan_mode_required,
            model: model.map(str::to_owned),
            ..InProcessSpawnConfig::default()
        };
        spawn_in_process_teammate(&config, parent_session_id, tool_use_id)
    }
}

/// `getTaskOutputPath(id)` (`src/utils/task/diskOutput.ts`) narrowed to what the
/// teammate state stores: the path string under the swarm home, so the shape is
/// assertable without touching the disk. `framework.rs` in the session lane owns
/// the real writer; this lane only records the field.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn task_output_path(task_id: &str) -> String {
    let dir = super::state::task_output_dir_override().unwrap_or_else(|| "tasks".to_owned());
    format!("{dir}/{task_id}.output")
}

/// `lodash sample()` over an injected slice and RNG bytes (`:171-172`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn sample(items: &[String], random: Option<&[u8]>, offset: usize) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let byte = match random {
        Some(bytes) => bytes.get(offset % bytes.len().max(1)).copied().unwrap_or(0),
        None => random_task_bytes()[offset % 8],
    };
    Some(items[(byte as usize) % items.len()].clone())
}

/// Atomically claim a `running` task for its one terminal transition.
///
/// The claim both aborts the task and stamps it `Killed`, under the registry
/// lock. The status change is load-bearing: the first phase of
/// [`kill_in_process_teammate`] used to leave the status at `Running` while it
/// released the lock, so two concurrent kills could both pass the `Running`
/// check and each emit a terminal SDK event / remove the team member. (Legacy's
/// JS is single-threaded, so its two-phase shape had no such window.) Setting
/// the terminal status here makes the second kill observe `Killed` and return
/// `false`.
fn claim_running_task(task_id: &str) -> Option<TeammateRuntime> {
    let mut snapshot: Option<TeammateRuntime> = None;
    let claimed = update_task_state(task_id, |task| {
        if task.status != TaskStatus::Running {
            return false;
        }
        // Capture identity for the file work done outside the lock.
        snapshot = Some(task.clone());
        task.abort.abort();
        task.status = TaskStatus::Killed;
        true
    });
    if claimed { snapshot } else { None }
}

/// `killInProcessTeammate` (`spawnInProcess.ts:227-328`).
///
/// Returns `false` (and changes nothing) when the task is missing, is not an
/// in-process teammate, or is not `running` (`:238-247`). On a kill: aborts,
/// unregisters cleanup, drains idle callbacks, drops the `teamContext.teammates`
/// entry, stamps the terminal state, removes the member from the team file, and
/// reports the SDK bookend + eviction the source schedules.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn kill_in_process_teammate(
    task_id: &str,
    store: Option<&SwarmStore>,
    teammates: Option<&mut super::spawn::TeamContextState>,
    emit: &mut dyn FnMut(SdkTaskTerminated),
) -> bool {
    let Some(previous) = claim_running_task(task_id) else {
        return false;
    };

    // `teammateTask.unregisterCleanup?.()` (`:259`) — aborts via the closure
    // `registerCleanup` handed back.
    let _ = store;
    update_task_state(task_id, |task| {
        task.unregister_cleanup_inner();
        // `onIdleCallbacks?.forEach(cb => cb())` then `onIdleCallbacks: []`
        // (`:265`, `:287`).
        task.idle_callbacks.fire_and_clear();
        task.status = TaskStatus::Killed;
        task.notified = true;
        task.end_time = Some(now_millis());
        // `messages: teammateTask.messages?.length ? [last] : undefined` (`:288-290`)
        task.messages = task.messages.last().cloned().into_iter().collect();
        task.pending_user_messages.clear();
        task.in_progress_tool_use_ids.clear();
        task.work_abort = AbortHandle::new();
        true
    });

    // `delete prev.teamContext.teammates[agentId]` (`:268-275`).
    if let Some(teammates) = teammates {
        teammates.teammates.remove(&previous.identity.agent_id);
    }

    // `removeMemberByAgentId(teamName, agentId)` (`:302-304`).
    if let Some(store) = store {
        let _ = store
            .remove_member_by_agent_id(&previous.identity.team_name, &previous.identity.agent_id);
    }

    // `void evictTaskOutput(taskId)` (`:307`) — the writer owns the file; this is
    // the observable record of the intent.
    emit(SdkTaskTerminated {
        task_id: task_id.to_owned(),
        status: "stopped".to_owned(),
        tool_use_id: previous.tool_use_id.clone(),
        // `summary: description` (`:312-315`) — note this is the *task*
        // description (`name: prompt…`), unlike the runner's own `agentId`.
        summary: Some(previous.description.clone()),
        evict_after_ms: Some(super::state::STOPPED_DISPLAY_MS),
    });
    // `setTimeout(evictTerminalTask.bind(null, taskId, setAppState),
    // STOPPED_DISPLAY_MS)` (`:316-319`): deferred, so the record survives the
    // "stopped" display window and is then removed. A detached timer matches
    // legacy's handle and does not require a consumer to notice the field.
    let evict_id = task_id.to_owned();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(
            super::state::STOPPED_DISPLAY_MS,
        ));
        evict_terminal_task(&evict_id);
    });
    true
}

impl TeammateRuntime {
    /// Field-level access to the cleanup unregister for the paths in this file
    /// that call it through the task record.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn unregister_cleanup_inner(&self) {
        self.unregister_cleanup()
    }
}

/// `emitTaskTerminatedSdk(taskId, status, {toolUseId, summary})`
/// (`src/utils/sdkEventQueue.ts`), as data: the SDK lane turns it into the
/// `task_notification` event. `evict_after_ms` is `None` when the runner closes
/// the bookend without a deferred eviction (`spawnInProcess.ts:316-319` is the
/// only site that schedules one).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SdkTaskTerminated {
    pub task_id: String,
    pub status: String,
    pub tool_use_id: Option<String>,
    pub summary: Option<String>,
    pub evict_after_ms: Option<u64>,
}

// ---------------------------------------------------------------------------
// teammateMailbox.ts — idle notification + XML formatting
// ---------------------------------------------------------------------------

/// `createIdleNotification(agentId, options)`
/// (`src/utils/teammateMailbox.ts:410-430`). Key order is the literal's:
/// `type, from, timestamp, idleReason, summary, completedTaskId,
/// completedStatus, failureReason`; an `undefined` field is dropped by
/// `JSON.stringify`, which is what [`Object::set_some`] models.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn create_idle_notification(
    agent_id: &str,
    idle_reason: Option<&str>,
    summary: Option<&str>,
    completed_task_id: Option<&str>,
    completed_status: Option<&str>,
    failure_reason: Option<&str>,
) -> Json {
    create_idle_notification_at(
        &wall_clock(),
        agent_id,
        idle_reason,
        summary,
        completed_task_id,
        completed_status,
        failure_reason,
    )
}

/// The clock-injected form. `timestamp` is the one field of this payload that is
/// not a pure function of the arguments, so the seam is a millisecond clock
/// rather than a whole `SwarmStore`: a test pins the instant and can then
/// compare the serialised object byte-for-byte, which is the only way to pin
/// legacy's *literal key order* (`teammateMailbox.ts`'s object-literal shape).
/// Leaving the clock to the wall clock here would make that assertion
/// order-sensitive by one millisecond.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn create_idle_notification_at(
    clock: &Clock,
    agent_id: &str,
    idle_reason: Option<&str>,
    summary: Option<&str>,
    completed_task_id: Option<&str>,
    completed_status: Option<&str>,
    failure_reason: Option<&str>,
) -> Json {
    Object::new()
        .set("type", "idle_notification")
        .set("from", agent_id)
        .set("timestamp", iso_from_millis(clock()))
        .set_some("idleReason", idle_reason)
        .set_some("summary", summary)
        .set_some("completedTaskId", completed_task_id)
        .set_some("completedStatus", completed_status)
        .set_some("failureReason", failure_reason)
        .finish()
}

/// `sendMessageToLeader(from, text, color, teamName)`
/// (`inProcessRunner.ts:547-563`): a plain [`MailboxEntry`] to `team-lead`'s
/// inbox. `read` is added by the store, matching legacy's `{...message, read:false}`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn send_message_to_leader(
    store: &SwarmStore,
    from: &str,
    text: &str,
    color: Option<&str>,
    team_name: &str,
) -> bool {
    send_message_to_leader_at(&wall_clock(), store, from, text, color, team_name)
}

/// The clock-injected form: the entry's `timestamp` is the only field that is
/// not a function of the arguments.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn send_message_to_leader_at(
    clock: &Clock,
    store: &SwarmStore,
    from: &str,
    text: &str,
    color: Option<&str>,
    team_name: &str,
) -> bool {
    let entry = MailboxEntry {
        from: from.to_owned(),
        text: text.to_owned(),
        timestamp: iso_from_millis(clock()),
        read: false,
        color: color.filter(|value| !value.is_empty()).map(str::to_owned),
        summary: None,
    };
    store
        .write_to_mailbox(TEAM_LEAD_NAME, &entry, team_name)
        .is_ok()
}

/// `sendIdleNotification(agentName, agentColor, teamName, options)`
/// (`inProcessRunner.ts:569-589`). The payload is `jsonStringify(notification)`
/// — compact, not pretty — and the sender is `agentName`, not `agentId`
/// (`:567`'s comment: consistency with process-based teammates).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn send_idle_notification(
    store: &SwarmStore,
    agent_name: &str,
    agent_color: Option<&str>,
    team_name: &str,
    idle_reason: Option<&str>,
    summary: Option<&str>,
    completed_task_id: Option<&str>,
    completed_status: Option<&str>,
    failure_reason: Option<&str>,
) -> bool {
    send_idle_notification_at(
        &wall_clock(),
        store,
        agent_name,
        agent_color,
        team_name,
        idle_reason,
        summary,
        completed_task_id,
        completed_status,
        failure_reason,
    )
}

/// The clock-injected form, so a test can pin both the payload `timestamp` and
/// the enclosing mailbox entry `timestamp` from one instant.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn send_idle_notification_at(
    clock: &Clock,
    store: &SwarmStore,
    agent_name: &str,
    agent_color: Option<&str>,
    team_name: &str,
    idle_reason: Option<&str>,
    summary: Option<&str>,
    completed_task_id: Option<&str>,
    completed_status: Option<&str>,
    failure_reason: Option<&str>,
) -> bool {
    let notification = create_idle_notification_at(
        clock,
        agent_name,
        idle_reason,
        summary,
        completed_task_id,
        completed_status,
        failure_reason,
    );
    send_message_to_leader_at(
        clock,
        store,
        agent_name,
        &notification.to_string_indent(0),
        agent_color,
        team_name,
    )
}

/// `formatAsTeammateMessage(from, content, color?, summary?)`
/// (`inProcessRunner.ts:457-466`). Attribute order and the two newlines are
/// model-facing text, so they are byte-exact; `teammateMailbox.ts:386` builds the
/// same tag for the mailbox-read path.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn format_as_teammate_message(
    from: &str,
    content: &str,
    color: Option<&str>,
    summary: Option<&str>,
) -> String {
    let color_attr = match color {
        Some(color) if !color.is_empty() => format!(" color=\"{color}\""),
        _ => String::new(),
    };
    let summary_attr = match summary {
        Some(summary) if !summary.is_empty() => format!(" summary=\"{summary}\""),
        _ => String::new(),
    };
    format!(
        "<{TEAMMATE_MESSAGE_TAG} teammate_id=\"{from}\"{color_attr}{summary_attr}>\n{content}\n</{TEAMMATE_MESSAGE_TAG}>"
    )
}

/// `isShutdownRequest(text)` (`teammateMailbox.ts:868-880`): unvalidated, so any
/// object with the matching `type` passes and the caller reads `from`/`requestId`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_shutdown_request(text: &str) -> Option<Json> {
    parse_typed_message(text, "shutdown_request")
}

/// `waitForNextPromptOrShutdown`'s return (`inProcessRunner.ts:662-677`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
enum WaitOutcome {
    ShutdownRequest {
        from: String,
        original_message: String,
    },
    NewMessage {
        message: String,
        from: String,
        color: Option<String>,
        summary: Option<String>,
    },
    Aborted,
}

/// `runInProcessTeammate` (`inProcessRunner.ts:883-1534`): the prompt loop.
///
/// One turn runs through `executor`, then the loop sends an idle notification
/// and polls the teammate's mailbox for the next prompt or a shutdown request.
/// It exits on the lifecycle abort (success), on a shutdown request the model
/// answers through the task state, or on an executor error (failure). The
/// per-turn work abort only ends the current turn.
///
/// `emit` is `emitTaskTerminatedSdk` (`src/utils/sdkEventQueue.ts`), invoked
/// once with the terminal `completed`/`failed` status exactly as the source's
/// two `catch`/success tails do.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn run_in_process_teammate(
    store: &SwarmStore,
    config: &RunnerConfig,
    executor: &mut dyn TurnExecutor,
    options: &mut TurnLoopOptions,
    emit: &mut dyn FnMut(SdkTaskTerminated),
) -> RunnerResult {
    let identity = &config.identity;
    let task_id = config.task_id.as_str();
    let lifecycle = &config.abort;

    let mut all_messages: Vec<Json> = Vec::new();
    let mut current_prompt = format_as_teammate_message(
        TEAM_LEAD_NAME,
        &config.prompt,
        None,
        config.description.as_deref(),
    );

    // `await tryClaimNextTask(identity.parentSessionId, identity.agentName)`
    // (`:1019`): the claimed prompt is discarded on purpose — the initial
    // prompt is already the one being run.
    if let Some(claim) = options.claim_next_task.as_mut() {
        let _ = claim(&identity.parent_session_id, &identity.agent_name);
    }

    update_task_state(task_id, |task| {
        task.messages = append_capped_message(&task.messages, Json::String(current_prompt.clone()));
        true
    });

    let mut should_exit = false;
    while !lifecycle.is_aborted() && !should_exit {
        // `createAbortController()` per turn (`:1056-1063`): Escape stops the
        // turn; the lifecycle controller stops the teammate.
        let work_abort = AbortHandle::new();
        // Do not resurrect a task a concurrent kill has already claimed: the
        // kill sets `Killed` (and aborts) between the loop condition above and
        // this update. Writing `Running` blindly here could then make the
        // completion path below emit "completed" for a killed teammate.
        let started = update_task_state(task_id, |task| {
            if task.status.is_terminal() {
                return false;
            }
            task.work_abort = work_abort.clone();
            task.status = TaskStatus::Running;
            task.is_idle = false;
            true
        });
        if !started {
            break;
        }

        let context_messages = all_messages.clone();
        let user_message = Json::String(current_prompt.clone());
        all_messages.push(user_message);

        let permission_mode = get_task(task_id)
            .map(|task| task.permission_mode)
            .unwrap_or_else(|| "default".to_owned());
        let request = TurnRequest {
            identity,
            prompt: &current_prompt,
            context_messages: &context_messages,
            work_abort: &work_abort,
            lifecycle_abort: lifecycle,
            model: config.model.as_deref(),
            agent_tools: config.agent_tools.as_deref(),
            allowed_tools: config.allowed_tools.as_deref(),
            can_show_permission_prompts: config.allow_permission_prompts.unwrap_or(true),
            agent_type: config.agent_type.as_deref(),
            permission_mode: &permission_mode,
            invoking_request_id: config.invoking_request_id.as_deref(),
        };

        let turn_messages = match executor.run_turn(&request) {
            Ok(messages) => messages,
            Err(error) => {
                return fail_in_process_teammate(store, config, all_messages, error, emit);
            }
        };

        for message in &turn_messages {
            // Lifecycle abort kills the teammate; work abort stops this turn.
            if lifecycle.is_aborted() {
                break;
            }
            if work_abort.is_aborted() {
                break;
            }
            all_messages.push(message.clone());
            update_task_state(task_id, |task| {
                task.messages = append_capped_message(&task.messages, message.clone());
                task.in_progress_tool_use_ids =
                    next_in_progress_tool_use_ids(&task.in_progress_tool_use_ids, message);
                true
            });
        }

        // Clear the work controller from state (it is no longer valid).
        update_task_state(task_id, |task| {
            task.work_abort = AbortHandle::new();
            true
        });

        if lifecycle.is_aborted() {
            break;
        }

        let work_was_aborted = work_abort.is_aborted();
        if work_was_aborted {
            update_task_state(task_id, |task| {
                task.messages = append_capped_message(
                    &task.messages,
                    Json::String(ERROR_MESSAGE_USER_ABORT.to_owned()),
                );
                true
            });
        }

        let was_already_idle = get_task(task_id).map(|task| task.is_idle).unwrap_or(false);
        update_task_state(task_id, |task| {
            task.idle_callbacks.fire_and_clear();
            task.is_idle = true;
            true
        });

        if !was_already_idle {
            let summary = get_last_peer_dm_summary(&all_messages);
            send_idle_notification(
                store,
                &identity.agent_name,
                identity.color.as_deref(),
                &identity.team_name,
                Some(if work_was_aborted {
                    "interrupted"
                } else {
                    "available"
                }),
                summary.as_deref(),
                None,
                None,
                None,
            );
        }

        match wait_for_next_prompt(store, identity, task_id, lifecycle, options) {
            WaitOutcome::ShutdownRequest {
                from,
                original_message,
            } => {
                current_prompt = format_as_teammate_message(&from, &original_message, None, None);
                update_task_state(task_id, |task| {
                    task.messages =
                        append_capped_message(&task.messages, Json::String(current_prompt.clone()));
                    true
                });
            }
            WaitOutcome::NewMessage {
                message,
                from,
                color,
                summary,
            } => {
                if from == "user" {
                    current_prompt = message;
                } else {
                    current_prompt = format_as_teammate_message(
                        &from,
                        &message,
                        color.as_deref(),
                        summary.as_deref(),
                    );
                    update_task_state(task_id, |task| {
                        task.messages = append_capped_message(
                            &task.messages,
                            Json::String(current_prompt.clone()),
                        );
                        true
                    });
                }
            }
            WaitOutcome::Aborted => should_exit = true,
        }
    }

    // `killInProcessTeammate` may have already stamped a terminal status; do
    // not flip killed -> completed (`:1424-1431`).
    let mut already_terminal = false;
    let mut tool_use_id = None;
    update_task_state(task_id, |task| {
        if task.status != TaskStatus::Running {
            already_terminal = true;
            return false;
        }
        tool_use_id = task.tool_use_id.clone();
        task.idle_callbacks.fire_and_clear();
        task.unregister_cleanup_inner();
        task.status = TaskStatus::Completed;
        task.notified = true;
        task.end_time = Some(now_millis());
        task.messages = task.messages.last().cloned().into_iter().collect();
        task.pending_user_messages.clear();
        task.in_progress_tool_use_ids.clear();
        task.work_abort = AbortHandle::new();
        true
    });
    if !already_terminal {
        // A kill already owns this record and asked its consumer to evict it
        // after `STOPPED_DISPLAY_MS`. Evicting here would erase the "stopped"
        // row before that window opens, so only the path that claims the
        // Running status may remove it.
        evict_terminal_task(task_id);
        emit(SdkTaskTerminated {
            task_id: task_id.to_owned(),
            status: "completed".to_owned(),
            tool_use_id,
            summary: Some(identity.agent_id.clone()),
            evict_after_ms: None,
        });
    }

    RunnerResult {
        success: true,
        error: None,
        messages: all_messages,
    }
}

/// `startInProcessTeammate` (`inProcessRunner.ts:1544-1552`): fire-and-forget
/// execution. The returned handle is the thread's `RunnerResult`, which legacy
/// only logs.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn start_in_process_teammate(
    store: SwarmStore,
    config: RunnerConfig,
    mut executor: Box<dyn TurnExecutor + Send>,
    mut options: TurnLoopOptions,
    mut emit: Box<dyn FnMut(SdkTaskTerminated) + Send>,
) -> thread::JoinHandle<RunnerResult> {
    thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_in_process_teammate(
                &store,
                &config,
                executor.as_mut(),
                &mut options,
                emit.as_mut(),
            )
        }));
        match result {
            Ok(result) => result,
            Err(_) => {
                // The detached supervisor is the only owner left to settle the
                // task when the executor panics. Without this catch the thread
                // unwound through the JoinHandle and the task stayed `running`
                // forever, with no terminal SDK bookend or leader notification.
                fail_in_process_teammate(
                    &store,
                    &config,
                    Vec::new(),
                    "in-process teammate worker panicked".to_owned(),
                    emit.as_mut(),
                )
            }
        }
    })
}

/// The `catch` tail (`inProcessRunner.ts:1465-1533`): failed status, SDK
/// bookend and the failure idle notification.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn fail_in_process_teammate(
    store: &SwarmStore,
    config: &RunnerConfig,
    all_messages: Vec<Json>,
    error: String,
    emit: &mut dyn FnMut(SdkTaskTerminated),
) -> RunnerResult {
    let identity = &config.identity;
    let task_id = config.task_id.as_str();
    let mut already_terminal = false;
    let mut tool_use_id = None;
    update_task_state(task_id, |task| {
        if task.status != TaskStatus::Running {
            already_terminal = true;
            return false;
        }
        tool_use_id = task.tool_use_id.clone();
        task.idle_callbacks.fire_and_clear();
        task.unregister_cleanup_inner();
        task.status = TaskStatus::Failed;
        task.notified = true;
        task.error = Some(error.clone());
        task.is_idle = true;
        task.end_time = Some(now_millis());
        task.messages = task.messages.last().cloned().into_iter().collect();
        task.pending_user_messages.clear();
        task.in_progress_tool_use_ids.clear();
        task.work_abort = AbortHandle::new();
        true
    });
    if !already_terminal {
        // The kill path claimed this task and already emitted its "stopped"
        // bookend plus a deferred eviction. Reusing that record here would send
        // the leader a "failed" idle notification for a teammate it stopped and
        // remove the terminal row the kill intended to show for
        // `STOPPED_DISPLAY_MS`.
        evict_terminal_task(task_id);
        emit(SdkTaskTerminated {
            task_id: task_id.to_owned(),
            status: "failed".to_owned(),
            tool_use_id,
            summary: Some(identity.agent_id.clone()),
            evict_after_ms: None,
        });
        send_idle_notification(
            store,
            &identity.agent_name,
            identity.color.as_deref(),
            &identity.team_name,
            Some("failed"),
            None,
            None,
            Some("failed"),
            Some(&error),
        );
    }

    RunnerResult {
        success: false,
        error: Some(error),
        messages: all_messages,
    }
}

/// `waitForNextPromptOrShutdown` (`inProcessRunner.ts:689-868`).
///
/// Pending in-memory user messages win immediately (from transcript viewing),
/// then unread shutdown requests are prioritised over regular messages, then
/// team-lead messages over peer messages, then FIFO, then the team task list.
/// Every consumed mailbox entry is marked read.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn wait_for_next_prompt(
    store: &SwarmStore,
    identity: &RunnerIdentity,
    task_id: &str,
    lifecycle: &AbortHandle,
    options: &mut TurnLoopOptions,
) -> WaitOutcome {
    let mut poll_count: u64 = 0;
    while !lifecycle.is_aborted() {
        if let Some(message) =
            get_task(task_id).and_then(|task| task.pending_user_messages.first().cloned())
        {
            update_task_state(task_id, |task| {
                task.pending_user_messages.remove(0);
                true
            });
            return WaitOutcome::NewMessage {
                message,
                from: "user".to_owned(),
                color: None,
                summary: None,
            };
        }

        // Skip the wait on the first poll so an already-queued prompt is
        // handled without a 500 ms delay (`:741-745`).
        if poll_count > 0 && !options.poll_interval.is_zero() {
            thread::sleep(options.poll_interval);
        }
        poll_count += 1;

        if lifecycle.is_aborted() {
            return WaitOutcome::Aborted;
        }

        let messages = store.read_mailbox(&identity.agent_name, &identity.team_name);

        let mut shutdown = None;
        for (index, entry) in messages.iter().enumerate() {
            if entry.read {
                continue;
            }
            if let Some(parsed) = is_shutdown_request(&entry.text) {
                let from = parsed
                    .get("from")
                    .and_then(Json::as_str)
                    .unwrap_or(TEAM_LEAD_NAME)
                    .to_owned();
                shutdown = Some((index, from));
                break;
            }
        }
        if let Some((index, from)) = shutdown {
            let _ = store.mark_message_as_read_by_index(
                &identity.agent_name,
                &identity.team_name,
                index,
            );
            return WaitOutcome::ShutdownRequest {
                from,
                original_message: messages[index].text.clone(),
            };
        }

        let selected = messages
            .iter()
            .position(|entry| !entry.read && entry.from == TEAM_LEAD_NAME)
            .or_else(|| messages.iter().position(|entry| !entry.read));
        if let Some(index) = selected {
            let _ = store.mark_message_as_read_by_index(
                &identity.agent_name,
                &identity.team_name,
                index,
            );
            let entry = &messages[index];
            return WaitOutcome::NewMessage {
                message: entry.text.clone(),
                from: entry.from.clone(),
                color: entry.color.clone(),
                summary: entry.summary.clone(),
            };
        }

        if let Some(claim) = options.claim_next_task.as_mut() {
            if let Some(message) = claim(&identity.parent_session_id, &identity.agent_name) {
                return WaitOutcome::NewMessage {
                    message,
                    from: "task-list".to_owned(),
                    color: None,
                    summary: None,
                };
            }
        }
    }
    WaitOutcome::Aborted
}

/// `updateProgressFromMessage`'s in-progress half (`inProcessRunner.ts:1235-1262`):
/// assistant `tool_use` ids are added, user `tool_result` ids removed.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn next_in_progress_tool_use_ids(current: &[String], message: &Json) -> Vec<String> {
    let mut ids = current.to_vec();
    let blocks = message
        .get("message")
        .and_then(|body| body.get("content"))
        .and_then(Json::as_array);
    let Some(blocks) = blocks else {
        return ids;
    };
    match message.get("type").and_then(Json::as_str) {
        Some("assistant") => {
            for block in blocks {
                if block.get("type").and_then(Json::as_str) != Some("tool_use") {
                    continue;
                }
                if let Some(id) = block.get("id").and_then(Json::as_str) {
                    if !ids.iter().any(|existing| existing == id) {
                        ids.push(id.to_owned());
                    }
                }
            }
        }
        Some("user") => {
            for block in blocks {
                if block.get("type").and_then(Json::as_str) != Some("tool_result") {
                    continue;
                }
                if let Some(id) = block.get("tool_use_id").and_then(Json::as_str) {
                    ids.retain(|existing| existing != id);
                }
            }
        }
        _ => {}
    }
    ids
}

/// `getLastPeerDmSummary` (`teammateMailbox.ts:1149-1183`): the last
/// `SendMessage` to a peer before the newest string user prompt, rendered
/// `[to <name>] <summary>`; the summary falls back to the first 80 UTF-16 units.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn get_last_peer_dm_summary(messages: &[Json]) -> Option<String> {
    for message in messages.iter().rev() {
        let message_type = message.get("type").and_then(Json::as_str);
        let content = message.get("message").and_then(|body| body.get("content"));
        if message_type == Some("user") && matches!(content, Some(Json::String(_))) {
            break;
        }
        if message_type != Some("assistant") {
            continue;
        }
        let Some(blocks) = content.and_then(Json::as_array) else {
            continue;
        };
        for block in blocks {
            if block.get("type").and_then(Json::as_str) != Some("tool_use")
                || block.get("name").and_then(Json::as_str)
                    != Some(super::state::SEND_MESSAGE_TOOL_NAME)
            {
                continue;
            }
            let Some(input) = block.get("input") else {
                continue;
            };
            let Some(to) = input.get("to").and_then(Json::as_str) else {
                continue;
            };
            if to == "*" || to.eq_ignore_ascii_case(TEAM_LEAD_NAME) {
                continue;
            }
            let Some(text) = input.get("message").and_then(Json::as_str) else {
                continue;
            };
            let summary = input
                .get("summary")
                .and_then(Json::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| truncate_js(text, 80));
            return Some(format!("[to {to}] {summary}"));
        }
    }
    None
}

/// JavaScript's `String.prototype.substring(0, n)` counts UTF-16 units, and the
/// `... prompt.length > 50 ? '...' : ''` guard after it compares the same unit
/// count. A Rust `chars().take(50)` would disagree for any astral character, so
/// both halves go through this pair.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn truncate_js(value: &str, limit: usize) -> String {
    let units: Vec<u16> = value.encode_utf16().collect();
    if units.len() <= limit {
        return value.to_owned();
    }
    String::from_utf16_lossy(&units[..limit])
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn chars_utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// `runWithTeammateContext(ctx, fn)` + `runWithAgentContext` (`:1160-1161`): the
/// scoped identity. Dropping the guard restores the previous value, so a nested
/// teammate (a subagent inside a teammate) behaves like legacy's frame stack.
#[must_use = "the guard restores the previous teammate context when dropped"]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeammateContextGuard {
    previous: Option<TeammateContext>,
}

impl TeammateContextGuard {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn enter(context: TeammateContext) -> Self {
        let previous = super::teammate::get_in_process_teammate_context();
        super::teammate::set_in_process_teammate_context(Some(context));
        Self { previous }
    }
}

impl Drop for TeammateContextGuard {
    fn drop(&mut self) {
        super::teammate::set_in_process_teammate_context(self.previous.clone());
    }
}

/// `setDynamicTeamContext`'s counterpart for the leader-side path
/// (`teammate.ts:56-67`), which `spawnMultiAgent` never touches but the runner's
/// badge/identity readers fall back to.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn current_dynamic_context() -> Option<DynamicTeamContext> {
    super::teammate::get_dynamic_team_context()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, SwarmStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        // `dir` is moved into the tuple, so read its path first.
        let store = SwarmStore::new(dir.path().to_path_buf());
        (dir, store)
    }

    fn config(name: &str) -> InProcessSpawnConfig {
        InProcessSpawnConfig {
            name: name.to_owned(),
            team_name: "alpha".to_owned(),
            prompt: "write the tests".to_owned(),
            color: Some("red".to_owned()),
            plan_mode_required: false,
            model: Some("claude-opus-4-6".to_owned()),
            spinner_verbs: vec!["Idle".to_owned()],
            past_tense_verbs: vec!["Worked".to_owned()],
            random: None,
        }
    }

    #[test]
    fn task_id_shape_follows_task_ts() {
        // prefix 't' for in_process_teammate, 8 alphabet chars after it
        // (Task.ts:79-106).
        assert_eq!(task_id_prefix("in_process_teammate"), "t");
        assert_eq!(task_id_prefix("local_bash"), "b");
        assert_eq!(task_id_prefix("unknown_kind"), "x");
        let all_zero = generate_task_id("in_process_teammate", &[0; 8]);
        assert_eq!(all_zero, "t00000000");
        // 255 % 36 == 3, so the alphabet character at index 3, which is '3'
        // (TASK_ID_ALPHABET is "0123456789abcdef...", digit d at index d).
        let all_max = generate_task_id("in_process_teammate", &[255; 8]);
        assert_eq!(all_max, "t33333333");
        assert_eq!(all_max.len(), 9);
    }

    #[test]
    fn spawn_in_process_builds_the_state_spawninprocess_does() {
        // Owns the process-global registry for the whole test: it clears it
        // repeatedly and asserts `runtime.registered()` in between.
        let _registry = registry_guard();
        clear_task_registry();
        let runtime =
            spawn_in_process_teammate(&config("tester"), "sess-1", Some("toolu-1")).expect("spawn");
        assert_eq!(runtime.identity.agent_id, "tester@alpha");
        assert_eq!(runtime.identity.agent_name, "tester");
        assert_eq!(runtime.identity.parent_session_id, "sess-1");
        assert_eq!(runtime.identity.color.as_deref(), Some("red"));
        assert_eq!(runtime.status, TaskStatus::Running);
        assert_eq!(runtime.permission_mode, "default");
        assert!(!runtime.is_idle);
        assert!(!runtime.shutdown_requested);
        assert!(!runtime.awaiting_plan_approval);
        assert_eq!(runtime.output_offset, 0);
        assert!(!runtime.notified);
        assert!(runtime.messages.is_empty());
        assert!(runtime.pending_user_messages.is_empty());
        assert_eq!(runtime.tool_use_id.as_deref(), Some("toolu-1"));
        assert_eq!(runtime.description, "tester: write the tests");
        assert!(
            runtime
                .output_file
                .ends_with(&format!("{}.output", runtime.task_id))
        );
        assert!(runtime.task_id.starts_with('t'));
        assert!(runtime.registered(), "`registerTask` puts it in AppState");
        assert_eq!(runtime.spinner_verb.as_deref(), Some("Idle"));
        assert_eq!(runtime.past_tense_verb.as_deref(), Some("Worked"));
        // `planModeRequired ? 'plan' : 'default'` (`:173`)
        clear_task_registry();
        let mut plan = config("planner");
        plan.plan_mode_required = true;
        let runtime = spawn_in_process_teammate(&plan, "sess-1", None).expect("plan spawn");
        assert_eq!(runtime.permission_mode, "plan");
        assert!(runtime.identity.plan_mode_required);
    }

    #[test]
    fn description_truncates_like_javascript_substring() {
        let _registry = registry_guard();
        clear_task_registry();
        let short = "x".repeat(50);
        let mut cfg = config("a");
        cfg.prompt = short.clone();
        let runtime = spawn_in_process_teammate(&cfg, "s", None).expect("spawn");
        assert_eq!(runtime.description, format!("a: {short}"), "50 is not > 50");

        clear_task_registry();
        let mut cfg = config("a");
        cfg.prompt = "x".repeat(51);
        let runtime = spawn_in_process_teammate(&cfg, "s", None).expect("spawn");
        assert_eq!(runtime.description, format!("a: {}...", "x".repeat(50)));

        // UTF-16 units, not Rust chars. Probe: with prompt = 49 'y' + U+1F600 +
        // "tail" (55 UTF-16 units), legacy's
        // `prompt.substring(0,50)` KEEPS THE LONE HIGH SURROGATE — index 50 is
        // the low surrogate, so `charCodeAt(50) === 0xd83d` is false, and the
        // result is 49 'y' followed by an unpaired U+D83D.
        //
        // A Rust `String` cannot hold an unpaired surrogate at all, so
        // `truncate_js` degrades it to U+FFFD via `from_utf16_lossy`. That is
        // the one place this port is deliberately not byte-identical to legacy,
        // and the assertion records it rather than pretending the surrogate was
        // dropped (which is what the old expectation claimed).
        clear_task_registry();
        let mut cfg = config("a");
        cfg.prompt = format!("{}😀tail", "y".repeat(49));
        let runtime = spawn_in_process_teammate(&cfg, "s", None).expect("spawn");
        assert_eq!(
            runtime.description,
            format!("a: {}\u{fffd}...", "y".repeat(49)),
            "JS keeps the lone high surrogate; Rust substitutes U+FFFD"
        );
        // The '...' guard still fires on the UTF-16 length (55 > 50), which is
        // what the tail of the assertion proves.
        assert!(runtime.description.ends_with("..."));
    }

    #[test]
    fn update_task_state_guards_unknown_and_wrong_type() {
        let _registry = registry_guard();
        clear_task_registry();
        assert!(
            !update_task_state("nope", |_| true),
            "a missing task is a no-op (Task.ts:526-528)"
        );
        let runtime = spawn_in_process_teammate(&config("tester"), "s", None).expect("spawn");
        assert!(
            !update_task_state(&runtime.task_id, |_| false),
            "no change -> no write"
        );
        assert!(update_task_state(&runtime.task_id, |task| {
            task.is_idle = true;
            true
        }));
        assert!(get_task(&runtime.task_id).expect("task").is_idle);
        clear_task_registry();
    }

    #[test]
    fn append_capped_message_keeps_the_newest_fifty() {
        let cap = super::super::state::TEAMMATE_MESSAGES_UI_CAP;
        let mut messages: Vec<Json> = Vec::new();
        for index in 0..cap {
            messages = append_capped_message(&messages, Json::String(format!("m{index}")));
        }
        assert_eq!(messages.len(), cap);
        assert_eq!(messages[0].as_str(), Some("m0"));
        messages = append_capped_message(&messages, Json::String("extra".to_owned()));
        assert_eq!(messages.len(), cap, "the oldest drops");
        assert_eq!(messages.last().and_then(Json::as_str), Some("extra"));
        assert_eq!(messages[0].as_str(), Some("m1"));
    }

    #[test]
    fn idle_notification_keeps_literal_key_order_and_drops_absent_fields() {
        // A pinned clock. The old form read `iso_timestamp()` twice — once inside
        // `create_idle_notification` and once in the expectation — so it failed
        // whenever the millisecond ticked between the two (`.285Z` vs `.286Z`)
        // and passed otherwise: a wall-clock race presented as a key-order test.
        // Pinning the instant keeps the byte-exact comparison, which is the
        // actually-load-bearing part: it is the only thing that pins legacy's
        // literal key order, so it must not be relaxed to a field-by-field check.
        let clock: Clock = Arc::new(|| 1_700_000_000_123);
        let stamp = "2023-11-14T22:13:20.123Z";
        assert_eq!(
            iso_from_millis(clock()),
            stamp,
            "the pinned instant renders"
        );

        let full = create_idle_notification_at(
            &clock,
            "tester",
            Some("available"),
            Some("[to docs] done"),
            Some("12"),
            Some("resolved"),
            Some("boom"),
        );
        assert_eq!(
            full.to_string_indent(0),
            format!(
                r#"{{"type":"idle_notification","from":"tester","timestamp":"{stamp}","idleReason":"available","summary":"[to docs] done","completedTaskId":"12","completedStatus":"resolved","failureReason":"boom"}}"#
            )
        );
        // `teammateInit.ts:103-123`'s minimal call: reason only. Every absent
        // field must be *absent*, not `null`/`""` — that is what dropping shows.
        let bare = create_idle_notification_at(
            &clock,
            "tester",
            Some("available"),
            None,
            None,
            None,
            None,
        );
        assert_eq!(
            bare.to_string_indent(0),
            format!(
                r#"{{"type":"idle_notification","from":"tester","timestamp":"{stamp}","idleReason":"available"}}"#
            )
        );
        // The two assertions above are order- *and* membership-sensitive; state
        // the guarantee outright so a future edit cannot quietly lose it.
        let keys: Vec<&str> = full
            .as_object()
            .expect("object")
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert_eq!(
            keys,
            vec![
                "type",
                "from",
                "timestamp",
                "idleReason",
                "summary",
                "completedTaskId",
                "completedStatus",
                "failureReason",
            ],
            "`teammateMailbox.ts`'s object-literal insertion order"
        );
        assert_eq!(
            bare.as_object()
                .expect("object")
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>(),
            vec!["type", "from", "timestamp", "idleReason"],
            "absent optionals are not present at all"
        );
        // Production's un-injected wrapper still stamps *now*, within a second of
        // the clock it reads itself — the seam must not change the default.
        let real = create_idle_notification("tester", Some("available"), None, None, None, None);
        let stamped = real
            .get("timestamp")
            .and_then(Json::as_str)
            .expect("timestamp");
        assert_eq!(stamped.len(), 24, "{stamped}");
        assert!(stamped.ends_with('Z'), "{stamped}");
    }

    #[test]
    fn idle_notification_lands_in_the_leaders_inbox() {
        let (_dir, store) = store();
        assert!(send_idle_notification(
            &store,
            "tester",
            Some("red"),
            "alpha",
            Some("available"),
            Some("[to docs] shipped"),
            None,
            None,
            None,
        ));
        let inbox = store.read_mailbox(TEAM_LEAD_NAME, "alpha");
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].from, "tester", "agentName, not agentId (`:567`)");
        assert_eq!(inbox[0].color.as_deref(), Some("red"));
        let parsed = Json::parse(&inbox[0].text).expect("notification json");
        assert_eq!(
            parsed.get("type").and_then(Json::as_str),
            Some("idle_notification")
        );
        assert_eq!(
            parsed.get("idleReason").and_then(Json::as_str),
            Some("available")
        );
    }

    #[test]
    fn teammate_message_xml_matches_the_source_template() {
        assert_eq!(
            format_as_teammate_message("team-lead", "hello", None, None),
            "<teammate-message teammate_id=\"team-lead\">\nhello\n</teammate-message>"
        );
        assert_eq!(
            format_as_teammate_message("docs", "hi", Some("blue"), Some("did it")),
            "<teammate-message teammate_id=\"docs\" color=\"blue\" summary=\"did it\">\nhi\n</teammate-message>"
        );
        // An empty colour/summary is falsy in JS, so no attribute.
        assert_eq!(
            format_as_teammate_message("docs", "hi", Some(""), Some("")),
            "<teammate-message teammate_id=\"docs\">\nhi\n</teammate-message>"
        );
    }

    #[test]
    fn shutdown_requests_are_detected_the_unvalidated_way() {
        let text = r#"{"type":"shutdown_request","requestId":"r1","from":"team-lead"}"#;
        assert_eq!(
            is_shutdown_request(text)
                .and_then(|json| json.get("from")?.as_str().map(str::to_owned))
                .as_deref(),
            Some("team-lead")
        );
        // A field-name mismatch still passes (`isShutdownRequest` compares `type`
        // only); a different type does not.
        assert!(is_shutdown_request(r#"{"type":"shutdown_request","weird":1}"#).is_some());
        assert!(is_shutdown_request(r#"{"type":"idle_notification"}"#).is_none());
        assert!(is_shutdown_request("not json").is_none());
    }

    #[test]
    fn kill_in_process_teammate_runs_the_spawninprocess_state_machine() {
        // Reads back through `get_task`, i.e. the process-global registry, so it
        // owns that registry for its duration (see `registry_guard`).
        let _registry = registry_guard();
        let (_dir, store) = store();
        store
            .write_team_file(
                "alpha",
                &super::super::state::TeamFile {
                    name: "alpha".to_owned(),
                    description: None,
                    created_at: 1,
                    lead_agent_id: "team-lead@alpha".to_owned(),
                    lead_session_id: None,
                    hidden_pane_ids: None,
                    team_allowed_paths: None,
                    members: vec![
                        super::super::state::TeamMember {
                            agent_id: "team-lead@alpha".to_owned(),
                            name: TEAM_LEAD_NAME.to_owned(),
                            agent_type: None,
                            model: None,
                            prompt: None,
                            color: None,
                            plan_mode_required: None,
                            joined_at: 1,
                            tmux_pane_id: String::new(),
                            cwd: "/repo".to_owned(),
                            worktree_path: None,
                            session_id: None,
                            subscriptions: Vec::new(),
                            backend_type: None,
                            is_active: None,
                            mode: None,
                        },
                        super::super::state::TeamMember {
                            agent_id: "tester@alpha".to_owned(),
                            name: "tester".to_owned(),
                            agent_type: None,
                            model: None,
                            prompt: None,
                            color: None,
                            plan_mode_required: None,
                            joined_at: 2,
                            tmux_pane_id: "in-process".to_owned(),
                            cwd: "/repo".to_owned(),
                            worktree_path: None,
                            session_id: None,
                            subscriptions: Vec::new(),
                            backend_type: Some("in-process".to_owned()),
                            is_active: Some(true),
                            mode: None,
                        },
                    ],
                },
            )
            .expect("seed");

        clear_task_registry();
        let runtime =
            spawn_in_process_teammate(&config("tester"), "s", Some("toolu-9")).expect("spawn");
        // A UI mirror with two entries, and a waiter.
        update_task_state(&runtime.task_id, |task| {
            task.messages = vec![
                Json::String("first".to_owned()),
                Json::String("last".to_owned()),
            ];
            true
        });
        let woken = Arc::new(AtomicBool::new(false));
        let woken_clone = woken.clone();
        runtime.register_idle_callback(Arc::new(move || {
            woken_clone.store(true, Ordering::SeqCst);
        }));
        assert!(!runtime.abort.is_aborted());

        let mut emitted = Vec::new();
        let mut teammates = super::super::spawn::TeamContextState {
            team_name: Some("alpha".to_owned()),
            team_file_path: None,
            lead_agent_id: None,
            teammates: BTreeMap::from([(
                "tester@alpha".to_owned(),
                super::super::spawn::TeammateRecord {
                    name: "tester".to_owned(),
                    agent_type: None,
                    color: "red".to_owned(),
                    tmux_session_name: "in-process".to_owned(),
                    tmux_pane_id: "in-process".to_owned(),
                    cwd: "/repo".to_owned(),
                    spawned_at: 1,
                },
            )]),
        };
        assert!(kill_in_process_teammate(
            &runtime.task_id,
            Some(&store),
            Some(&mut teammates),
            &mut |event| emitted.push(event),
        ));

        assert!(
            runtime.abort.is_aborted(),
            "abortController.abort() (`:256`)"
        );
        assert!(
            woken.load(Ordering::SeqCst),
            "idle callbacks unblock waiters (`:265`)"
        );
        let killed = get_task(&runtime.task_id).expect("still registered");
        assert_eq!(killed.status, TaskStatus::Killed);
        assert!(
            killed.notified,
            "notified:true suppresses the XML notification"
        );
        assert!(killed.end_time.is_some());
        assert_eq!(killed.messages.len(), 1, "only the newest message survives");
        assert_eq!(killed.messages[0].as_str(), Some("last"));
        assert!(killed.pending_user_messages.is_empty());
        assert!(killed.in_progress_tool_use_ids.is_empty());
        assert!(!teammates.teammates.contains_key("tester@alpha"));
        let file = store.read_team_file("alpha").expect("team file");
        assert_eq!(file.members.len(), 1, "removeMemberByAgentId (`:303`)");
        assert_eq!(
            emitted,
            vec![SdkTaskTerminated {
                task_id: runtime.task_id.clone(),
                status: "stopped".to_owned(),
                tool_use_id: Some("toolu-9".to_owned()),
                summary: Some("tester: write the tests".to_owned()),
                evict_after_ms: Some(super::super::state::STOPPED_DISPLAY_MS),
            }]
        );

        // A second kill is a no-op: status is no longer running (`:245-247`).
        assert!(!kill_in_process_teammate(
            &runtime.task_id,
            Some(&store),
            None,
            &mut |_| {}
        ));
        assert_eq!(emitted.len(), 1, "no double bookend");
        clear_task_registry();
    }

    /// The kill's claim is atomic: the status flips to terminal inside the one
    /// registry update that also aborts, so a second claim (a racing kill) sees
    /// `Killed` and gets `None` instead of running the terminal side effects a
    /// second time.
    #[test]
    fn a_running_task_can_be_claimed_only_once() {
        let _registry = registry_guard();
        clear_task_registry();
        let runtime =
            spawn_in_process_teammate(&config("tester"), "sess-1", Some("toolu-1")).expect("spawn");

        let first = claim_running_task(&runtime.task_id).expect("the running task is claimed");
        assert_eq!(first.task_id, runtime.task_id);
        assert!(runtime.abort.is_aborted(), "the claim aborts the task");
        assert_eq!(
            get_task(&runtime.task_id).map(|task| task.status),
            Some(TaskStatus::Killed),
            "the claim stamps the terminal state before releasing the lock"
        );
        assert!(
            claim_running_task(&runtime.task_id).is_none(),
            "a second claim must not run the terminal side effects again"
        );
        // A task that never ran is not claimable either.
        let mut pending = TeammateRuntime {
            status: TaskStatus::Pending,
            ..runtime.clone()
        };
        pending.task_id = "t-pending".to_owned();
        register_task(pending);
        assert!(claim_running_task("t-pending").is_none());
        clear_task_registry();
    }

    #[test]
    fn context_guard_scopes_like_asynclocalstorage() {
        super::super::teammate::set_in_process_teammate_context(None);
        {
            let _guard = TeammateContextGuard::enter(TeammateContext {
                agent_id: "tester@alpha".to_owned(),
                agent_name: "tester".to_owned(),
                ..Default::default()
            });
            assert!(super::super::teammate::is_in_process_teammate());
            assert_eq!(super::super::teammate::get_agent_id(), "tester@alpha");
        }
        assert!(
            !super::super::teammate::is_in_process_teammate(),
            "the guard restores the previous frame"
        );
    }

    #[test]
    fn identity_to_context_maps_the_optional_color_to_legacy_empty_string() {
        let identity = RunnerIdentity {
            agent_id: "a@t".to_owned(),
            agent_name: "a".to_owned(),
            team_name: "t".to_owned(),
            color: None,
            plan_mode_required: true,
            parent_session_id: "s".to_owned(),
        };
        let context = identity.to_context();
        assert_eq!(context.color, "");
        assert!(context.plan_mode_required);
        assert_eq!(context.agent_id, "a@t");
    }

    struct ScriptedExecutor<F> {
        turn: usize,
        prompts: Vec<String>,
        on_turn: F,
    }

    impl<F> TurnExecutor for ScriptedExecutor<F>
    where
        F: for<'a> FnMut(usize, &TurnRequest<'a>) -> Result<Vec<Json>, String>,
    {
        fn run_turn(&mut self, request: &TurnRequest<'_>) -> Result<Vec<Json>, String> {
            self.prompts.push(request.prompt.to_owned());
            let turn = self.turn;
            self.turn += 1;
            (self.on_turn)(turn, request)
        }
    }

    fn scripted<F>(on_turn: F) -> ScriptedExecutor<F>
    where
        F: for<'a> FnMut(usize, &TurnRequest<'a>) -> Result<Vec<Json>, String>,
    {
        ScriptedExecutor {
            turn: 0,
            prompts: Vec::new(),
            on_turn,
        }
    }

    fn runner_config(name: &str) -> RunnerConfig {
        let runtime =
            spawn_in_process_teammate(&config(name), "sess-1", Some("toolu-1")).expect("spawn");
        RunnerConfig {
            identity: runtime.identity.clone(),
            task_id: runtime.task_id.clone(),
            prompt: "write the tests".to_owned(),
            description: Some("first task".to_owned()),
            model: Some("claude-opus-4-6".to_owned()),
            teammate_context: runtime.context(),
            abort: runtime.abort.clone(),
            ..Default::default()
        }
    }

    #[test]
    fn turn_loop_runs_multiple_prompts_until_lifecycle_abort() {
        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let config = runner_config("tester");
        let task_id = config.task_id.clone();

        for text in ["first follow-up", "second follow-up"] {
            store
                .write_to_mailbox("tester", &MailboxEntry::new("team-lead", text), "alpha")
                .expect("seed");
        }

        let mut executor = scripted(|turn, request| {
            if turn == 2 {
                request.lifecycle_abort.abort();
                return Ok(Vec::new());
            }
            Ok(vec![Json::String(format!("reply-{turn}"))])
        });
        let mut events = Vec::new();
        let result = run_in_process_teammate(
            &store,
            &config,
            &mut executor,
            &mut TurnLoopOptions {
                poll_interval: Duration::ZERO,
                ..Default::default()
            },
            &mut |event| events.push(event),
        );

        assert!(result.success);
        assert_eq!(executor.prompts.len(), 3);
        assert_eq!(
            executor.prompts[0],
            format_as_teammate_message(TEAM_LEAD_NAME, "write the tests", None, Some("first task"))
        );
        assert_eq!(
            executor.prompts[1],
            format_as_teammate_message(TEAM_LEAD_NAME, "first follow-up", None, None)
        );
        assert_eq!(
            executor.prompts[2],
            format_as_teammate_message(TEAM_LEAD_NAME, "second follow-up", None, None)
        );
        assert_eq!(
            result.messages,
            vec![
                Json::String(executor.prompts[0].clone()),
                Json::String("reply-0".to_owned()),
                Json::String(executor.prompts[1].clone()),
                Json::String("reply-1".to_owned()),
                Json::String(executor.prompts[2].clone()),
            ]
        );
        assert_eq!(
            events,
            vec![SdkTaskTerminated {
                task_id: task_id.clone(),
                status: "completed".to_owned(),
                tool_use_id: Some("toolu-1".to_owned()),
                summary: Some("tester@alpha".to_owned()),
                evict_after_ms: None,
            }]
        );
        assert!(get_task(&task_id).is_none(), "the terminal task is evicted");
        let inbox = store.read_mailbox(TEAM_LEAD_NAME, "alpha");
        assert_eq!(inbox.len(), 2, "one idle notification per completed turn");
        let reasons: Vec<String> = inbox
            .iter()
            .map(|entry| {
                Json::parse(&entry.text)
                    .expect("json")
                    .get("idleReason")
                    .and_then(Json::as_str)
                    .expect("reason")
                    .to_owned()
            })
            .collect();
        assert_eq!(reasons, vec!["available", "available"]);
        let consumed = store.read_mailbox("tester", "alpha");
        assert!(consumed.iter().all(|entry| entry.read));
    }

    #[test]
    fn work_abort_appends_interrupt_and_returns_to_idle() {
        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let config = runner_config("tester");
        let task_id = config.task_id.clone();
        update_task_state(&task_id, |task| {
            task.pending_user_messages.push("next prompt".to_owned());
            true
        });

        let mut observed_messages: Vec<Json> = Vec::new();
        let mut executor = scripted(|turn, request| {
            if turn == 1 {
                observed_messages = get_task(&task_id).expect("registered").messages;
                request.lifecycle_abort.abort();
                return Ok(Vec::new());
            }
            request.work_abort.abort();
            Ok(vec![Json::String("interrupted reply".to_owned())])
        });
        let result = run_in_process_teammate(
            &store,
            &config,
            &mut executor,
            &mut TurnLoopOptions {
                poll_interval: Duration::ZERO,
                ..Default::default()
            },
            &mut |_| {},
        );
        let prompts = executor.prompts.clone();
        drop(executor);

        assert!(result.success);
        assert_eq!(prompts.len(), 2);
        assert_eq!(prompts[1], "next prompt", "pending user messages are raw");
        assert_eq!(
            result.messages,
            vec![
                Json::String(prompts[0].clone()),
                Json::String("next prompt".to_owned()),
            ],
            "the aborted turn's messages are dropped"
        );
        assert_eq!(
            observed_messages,
            vec![
                Json::String(prompts[0].clone()),
                Json::String(ERROR_MESSAGE_USER_ABORT.to_owned()),
            ],
            "the interrupt message is mirrored into the task transcript"
        );
        let inbox = store.read_mailbox(TEAM_LEAD_NAME, "alpha");
        assert_eq!(inbox.len(), 1);
        let payload = Json::parse(&inbox[0].text).expect("json");
        assert_eq!(
            payload.get("idleReason").and_then(Json::as_str),
            Some("interrupted")
        );
    }

    #[test]
    fn shutdown_request_is_wrapped_and_passed_to_the_model() {
        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let config = runner_config("tester");
        let shutdown = r#"{"type":"shutdown_request","from":"team-lead","requestId":"r1"}"#;
        store
            .write_to_mailbox("tester", &MailboxEntry::new("team-lead", shutdown), "alpha")
            .expect("seed");

        let mut executor = scripted(|turn, request| {
            if turn == 1 {
                request.lifecycle_abort.abort();
                return Ok(Vec::new());
            }
            Ok(vec![Json::String("ack".to_owned())])
        });
        let result = run_in_process_teammate(
            &store,
            &config,
            &mut executor,
            &mut TurnLoopOptions {
                poll_interval: Duration::ZERO,
                ..Default::default()
            },
            &mut |_| {},
        );

        assert!(result.success);
        assert_eq!(executor.prompts.len(), 2);
        assert_eq!(
            executor.prompts[1],
            format_as_teammate_message("team-lead", shutdown, None, None)
        );
        assert_eq!(
            result.messages,
            vec![
                Json::String(executor.prompts[0].clone()),
                Json::String("ack".to_owned()),
                Json::String(executor.prompts[1].clone()),
            ]
        );
        assert!(
            store.read_mailbox("tester", "alpha")[0].read,
            "the shutdown request is consumed"
        );
    }

    #[test]
    fn turn_errors_mark_the_task_failed_and_notify_the_leader() {
        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let config = runner_config("tester");
        let task_id = config.task_id.clone();
        let mut executor = scripted(|_turn, _request| Err("model exploded".to_owned()));
        let mut events = Vec::new();
        let result = run_in_process_teammate(
            &store,
            &config,
            &mut executor,
            &mut TurnLoopOptions::default(),
            &mut |event| events.push(event),
        );

        assert!(!result.success);
        assert_eq!(result.error.as_deref(), Some("model exploded"));
        assert_eq!(
            events,
            vec![SdkTaskTerminated {
                task_id: task_id.clone(),
                status: "failed".to_owned(),
                tool_use_id: Some("toolu-1".to_owned()),
                summary: Some("tester@alpha".to_owned()),
                evict_after_ms: None,
            }]
        );
        assert!(get_task(&task_id).is_none());
        let inbox = store.read_mailbox(TEAM_LEAD_NAME, "alpha");
        assert_eq!(inbox.len(), 1);
        let payload = Json::parse(&inbox[0].text).expect("json");
        assert_eq!(
            payload.get("idleReason").and_then(Json::as_str),
            Some("failed")
        );
        assert_eq!(
            payload.get("completedStatus").and_then(Json::as_str),
            Some("failed")
        );
        assert_eq!(
            payload.get("failureReason").and_then(Json::as_str),
            Some("model exploded")
        );
    }

    /// A kill that lands while a turn is executing claims the record and asks
    /// its consumer to evict it after `STOPPED_DISPLAY_MS`. The runner's own
    /// completion tail must not then flip it to `completed`, emit a second
    /// bookend, or remove the row the kill is meant to display.
    #[test]
    fn a_concurrent_kill_owns_the_completion_path_and_its_eviction() {
        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let config = runner_config("tester");
        let task_id = config.task_id.clone();
        let kill_id = task_id.clone();
        let mut executor = scripted(move |_turn, _request| {
            assert!(kill_in_process_teammate(&kill_id, None, None, &mut |_| {}));
            Ok(Vec::new())
        });
        let mut events = Vec::new();
        let result = run_in_process_teammate(
            &store,
            &config,
            &mut executor,
            &mut TurnLoopOptions {
                poll_interval: Duration::ZERO,
                ..Default::default()
            },
            &mut |event| events.push(event),
        );

        assert!(result.success, "no turn failed; the kill ended the loop");
        assert!(
            events.is_empty(),
            "the kill already emitted its stopped bookend: {events:?}"
        );
        let task = get_task(&task_id).expect("the kill's deferred eviction owns the record");
        assert_eq!(task.status, TaskStatus::Killed);
    }

    /// The `catch` tail must not turn a kill into a `failed` record plus a
    /// leader-visible failure notification. The kill path already claimed the
    /// task; the error that ended the turn is a consequence of the stop.
    #[test]
    fn a_concurrent_kill_suppresses_the_failure_notification() {
        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let config = runner_config("tester");
        let task_id = config.task_id.clone();
        let kill_id = task_id.clone();
        let mut executor = scripted(move |_turn, _request| {
            assert!(kill_in_process_teammate(&kill_id, None, None, &mut |_| {}));
            Err("model exploded".to_owned())
        });
        let mut events = Vec::new();
        let result = run_in_process_teammate(
            &store,
            &config,
            &mut executor,
            &mut TurnLoopOptions::default(),
            &mut |event| events.push(event),
        );

        assert!(!result.success);
        assert!(
            events.is_empty(),
            "only the kill emits a bookend: {events:?}"
        );
        assert_eq!(
            get_task(&task_id).expect("still registered").status,
            TaskStatus::Killed
        );
        assert!(
            store.read_mailbox(TEAM_LEAD_NAME, "alpha").is_empty(),
            "a killed teammate must not send the leader a failed idle notification"
        );
    }

    #[test]
    fn lifecycle_abort_while_waiting_exits_the_loop() {
        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let config = runner_config("tester");
        let task_id = config.task_id.clone();
        let lifecycle = config.abort.clone();
        let mut executor = scripted(|_turn, _request| Ok(Vec::new()));

        let result = thread::scope(|scope| {
            scope.spawn(move || {
                thread::sleep(Duration::from_millis(20));
                lifecycle.abort();
            });
            run_in_process_teammate(
                &store,
                &config,
                &mut executor,
                &mut TurnLoopOptions {
                    poll_interval: Duration::from_millis(1),
                    ..Default::default()
                },
                &mut |_| {},
            )
        });

        assert!(result.success);
        assert_eq!(executor.prompts.len(), 1);
        assert_eq!(result.messages.len(), 1, "the prompt, no reply");
        assert_eq!(store.read_mailbox(TEAM_LEAD_NAME, "alpha").len(), 1);
        assert!(get_task(&task_id).is_none());
    }

    #[test]
    fn start_in_process_teammate_runs_in_the_background() {
        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let config = runner_config("tester");
        let task_id = config.task_id.clone();
        let executor = scripted(|_turn, request| {
            request.lifecycle_abort.abort();
            Ok(vec![Json::String("background".to_owned())])
        });
        let handle = start_in_process_teammate(
            store.clone(),
            config,
            Box::new(executor),
            TurnLoopOptions {
                poll_interval: Duration::from_millis(1),
                ..Default::default()
            },
            Box::new(|_| {}),
        );
        let result = handle.join().expect("runner thread");

        assert!(result.success);
        assert_eq!(result.messages.len(), 1, "lifecycle abort drops the reply");
        assert!(get_task(&task_id).is_none());
    }

    #[test]
    fn a_panicking_executor_settles_the_teammate_as_failed() {
        struct PanicExecutor;

        impl TurnExecutor for PanicExecutor {
            fn run_turn(&mut self, _request: &TurnRequest<'_>) -> Result<Vec<Json>, String> {
                panic!("executor exploded");
            }
        }

        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let config = runner_config("tester");
        let task_id = config.task_id.clone();
        // The emitter outlives the borrow of `events` inside the spawned
        // supervisor thread, so the collector must be shared and locked after
        // the join rather than borrowed mutably from this frame.
        let events = Arc::new(Mutex::new(Vec::new()));
        let emitter = Arc::clone(&events);
        let handle = start_in_process_teammate(
            store.clone(),
            config,
            Box::new(PanicExecutor),
            TurnLoopOptions::default(),
            Box::new(move |event| {
                emitter
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(event);
            }),
        );

        let result = handle
            .join()
            .expect("the supervisor must contain an executor panic");
        assert!(!result.success);
        assert_eq!(
            result.error.as_deref(),
            Some("in-process teammate worker panicked")
        );
        let events = Arc::try_unwrap(events)
            .expect("the supervisor thread released its emitter")
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            events,
            vec![SdkTaskTerminated {
                task_id: task_id.clone(),
                status: "failed".to_owned(),
                tool_use_id: Some("toolu-1".to_owned()),
                summary: Some("tester@alpha".to_owned()),
                evict_after_ms: None,
            }]
        );
        assert!(
            get_task(&task_id).is_none(),
            "the failed task must not remain running forever"
        );
        let inbox = store.read_mailbox(TEAM_LEAD_NAME, "alpha");
        assert_eq!(inbox.len(), 1);
        let payload = Json::parse(&inbox[0].text).expect("json");
        assert_eq!(
            payload.get("completedStatus").and_then(Json::as_str),
            Some("failed")
        );
        assert_eq!(
            payload.get("failureReason").and_then(Json::as_str),
            Some("in-process teammate worker panicked")
        );
    }

    #[test]
    fn last_peer_dm_summary_follows_the_mailbox_scan() {
        let text =
            "a very long message that will be truncated at eighty utf-16 units for the summary";
        let message = Json::parse(&format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"SendMessage","input":{{"to":"docs","message":"{text}"}}}}]}}}}"#
        ))
        .expect("json");
        let expected = format!("[to docs] {}", &text[..80]);
        assert_eq!(
            get_last_peer_dm_summary(&[message.clone()]).as_deref(),
            Some(expected.as_str())
        );

        let with_summary = Json::parse(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"SendMessage","input":{"to":"docs","message":"long","summary":"shipped"}}]}}"#,
        )
        .expect("json");
        assert_eq!(
            get_last_peer_dm_summary(&[with_summary]).as_deref(),
            Some("[to docs] shipped")
        );

        let to_leader = Json::parse(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"SendMessage","input":{"to":"team-lead","message":"hi"}}]}}"#,
        )
        .expect("json");
        assert_eq!(get_last_peer_dm_summary(&[to_leader]), None);
        let user_prompt =
            Json::parse(r#"{"type":"user","message":{"content":"go"}}"#).expect("json");
        assert_eq!(
            get_last_peer_dm_summary(&[message, user_prompt]),
            None,
            "a string user prompt is the wake-up boundary"
        );
    }

    #[test]
    fn in_process_teammate_helpers_find_by_agent_name() {
        let _registry = registry_guard();
        clear_task_registry();
        let researcher =
            spawn_in_process_teammate(&config("researcher"), "sess-1", None).expect("spawn");
        let tester = spawn_in_process_teammate(&config("tester"), "sess-1", None).expect("spawn");
        assert_eq!(
            find_in_process_teammate_task_id("researcher").as_deref(),
            Some(researcher.task_id.as_str())
        );
        assert_eq!(
            find_in_process_teammate_task_id("tester").as_deref(),
            Some(tester.task_id.as_str())
        );
        assert_eq!(find_in_process_teammate_task_id("nobody"), None);
        evict_terminal_task(&researcher.task_id);
        assert_eq!(find_in_process_teammate_task_id("researcher"), None);
    }

    #[test]
    fn plan_approval_helpers_toggle_the_state() {
        let _registry = registry_guard();
        clear_task_registry();
        let runtime = spawn_in_process_teammate(&config("planner"), "sess-1", None).expect("spawn");
        assert!(
            !get_task(&runtime.task_id)
                .expect("task")
                .awaiting_plan_approval
        );
        assert!(set_awaiting_plan_approval(&runtime.task_id, true));
        assert!(
            get_task(&runtime.task_id)
                .expect("task")
                .awaiting_plan_approval
        );
        assert!(handle_plan_approval_response(&runtime.task_id));
        assert!(
            !get_task(&runtime.task_id)
                .expect("task")
                .awaiting_plan_approval
        );
        assert!(!set_awaiting_plan_approval("t-missing", true));
        assert!(!handle_plan_approval_response("t-missing"));
    }
}
