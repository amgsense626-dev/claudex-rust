//! Multi-agent teammate spawning: `src/tools/shared/spawnMultiAgent.ts` (982).
//!
//! Three spawn handlers and the mode decision that picks between them:
//!
//! * [`handle_spawn`] — the entry point (`spawnTeammate`), which consults
//!   [`is_in_process_enabled`] and the pane-backend pre-flight
//!   (`spawnMultiAgent.ts:1040-1078`).
//! * [`handle_spawn_in_process`] — registers the teammate and returns the runner
//!   config in [`SpawnOutcome::runner_config`]; starting the turn loop is the
//!   caller's responsibility. No terminal is involved.
//! * [`handle_spawn_splitpane`] / [`handle_spawn_separate_window`] — the two
//!   tmux/iTerm2 shapes, which build the *exact* command line legacy pastes into
//!   a pane and then ask a [`PaneBackend`] to run it.
//!
//! ## Why a backend trait instead of porting `backends/`
//!
//! `src/utils/swarm/backends/` shells out to `tmux` / `it2` to create real
//! panes. Running that from a migration test would pop terminals on the
//! operator's machine, which the runbook forbids (hard rule 6). So every pane
//! operation is a trait method, and [`RecordingBackend`] captures the argv and
//! the command string the spawn *would* send. The behaviour under test —
//! ordering, naming, the team-file mutation, the mailbox prompt, the output
//! shape, and which error fires when — is the ported code's own, not a stub's.

use super::runner::{RunnerConfig, TeammateRuntime};
use super::state::{Clock, MailboxEntry, SwarmStore, TeamMember, iso_from_millis, wall_clock};
use super::teammate::{
    ColorPool, SpawnInheritance, build_pane_spawn_command, build_spawn_inherited_cli_flags,
    build_teammate_identity_args, clear_teammate_colors, get_assigned_teammate_color,
    resolve_teammate_model, teammate_window_name,
};
use super::{SWARM_SESSION_NAME, TEAM_LEAD_NAME, shell_quote_arg};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

// ---------------------------------------------------------------------------
// input / output
// ---------------------------------------------------------------------------

/// `SpawnInput` (`spawnMultiAgent.ts:139-150`) — the shape the Teammate tool's
/// `spawn` operation and `AgentTool` both funnel into
/// `spawnTeammate(config, context)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SpawnInput {
    pub name: String,
    pub prompt: String,
    pub team_name: Option<String>,
    pub cwd: Option<String>,
    /// `use_splitpane`. Legacy tests `input.use_splitpane !== false`, so an
    /// absent value means split-pane.
    pub use_splitpane: Option<bool>,
    pub plan_mode_required: Option<bool>,
    /// The requested model, or the literal `"inherit"`.
    pub model: Option<String>,
    pub agent_type: Option<String>,
    pub description: Option<String>,
    /// `invokingRequestId` — for `tengu_api_*` lineage.
    pub invoking_request_id: Option<String>,
}

/// `SpawnOutput` (`spawnMultiAgent.ts:107-120`). Every key of the legacy
/// literal is representable; `None` fields are dropped when the output is
/// serialized because `JSON.stringify` drops `undefined`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SpawnOutput {
    pub teammate_id: String,
    pub agent_id: String,
    pub agent_type: Option<String>,
    pub model: Option<String>,
    pub name: String,
    pub color: Option<String>,
    pub tmux_session_name: String,
    pub tmux_window_name: String,
    pub tmux_pane_id: String,
    pub team_name: Option<String>,
    pub is_splitpane: Option<bool>,
    pub plan_mode_required: Option<bool>,
}

impl SpawnOutput {
    /// `mapToolResultToToolResultBlockParam` JSON-stringifies this object, so
    /// key order is the literal's order at `spawnMultiAgent.ts:523-538`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> super::Json {
        let mut object = super::Object::new()
            .set("teammate_id", self.teammate_id.as_str())
            .set("agent_id", self.agent_id.as_str());
        object = object.set_some("agent_type", self.agent_type.as_deref());
        object = object.set_some("model", self.model.as_deref());
        object = object.set("name", self.name.as_str());
        object = object.set_some("color", self.color.as_deref());
        object = object.set("tmux_session_name", self.tmux_session_name.as_str());
        object = object.set("tmux_window_name", self.tmux_window_name.as_str());
        object = object.set("tmux_pane_id", self.tmux_pane_id.as_str());
        object = object.set_some("team_name", self.team_name.as_deref());
        object = object.set_some("is_splitpane", self.is_splitpane);
        object = object.set_some("plan_mode_required", self.plan_mode_required);
        object.finish()
    }
}

// ---------------------------------------------------------------------------
// in-memory team context — AppState.teamContext
// ---------------------------------------------------------------------------

/// One `teamContext.teammates[id]` entry
/// (`spawnMultiAgent.ts:459-470`, `:971-983`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeammateRecord {
    pub name: String,
    pub agent_type: Option<String>,
    pub color: String,
    pub tmux_session_name: String,
    pub tmux_pane_id: String,
    pub cwd: String,
    pub spawned_at: u64,
}

/// The part of `AppState` these handlers mutate. `team_name`/`lead_agent_id`/
/// `team_file_path` are the fields the three handlers preserve with `??`
/// fallbacks, so they must be optional and not reset by a spawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeamContextState {
    pub team_name: Option<String>,
    pub team_file_path: Option<String>,
    pub lead_agent_id: Option<String>,
    pub teammates: BTreeMap<String, TeammateRecord>,
}

// ---------------------------------------------------------------------------
// the pane backend seam
// ---------------------------------------------------------------------------

/// `CreatePaneResult` (`backends/types.ts:29-37`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CreatePaneResult {
    pub pane_id: String,
    pub is_first_teammate: bool,
}

/// A recorded command line, so a test can assert what would have run.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RecordedCall {
    /// Program name, e.g. `tmux`.
    pub program: String,
    pub args: Vec<String>,
}

/// `PaneBackend` (`backends/types.ts:45+`), narrowed to the operations the spawn
/// path performs. Object-safe so callers hold `Arc<dyn PaneBackend>`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait PaneBackend: Send + Sync {
    /// `backend.type` — `'tmux'` or `'iterm2'`.
    fn backend_type(&self) -> String;

    /// `isInsideTmux()` (`teammateLayoutManager.ts:57-60`).
    fn is_inside_tmux(&self) -> bool;

    /// `createTeammatePaneInSwarmView(name, color)`.
    fn create_teammate_pane_in_swarm_view(
        &self,
        name: &str,
        color: &str,
    ) -> Result<CreatePaneResult>;

    /// `sendCommandToPane(paneId, command, useSwarmSocket)`.
    fn send_command_to_pane(
        &self,
        pane_id: &str,
        command: &str,
        use_swarm_socket: bool,
    ) -> Result<()>;

    /// `enablePaneBorderStatus(windowTarget?, useSwarmSocket)`.
    fn enable_pane_border_status(
        &self,
        window_target: Option<&str>,
        use_swarm_socket: bool,
    ) -> Result<()>;

    /// `killPane(paneId, useExternalSession)` — used by the abort path of
    /// `registerOutOfProcessTeammateTask` (`spawnMultiAgent.ts:825-833`).
    fn kill_pane(&self, pane_id: &str, use_external_session: bool) -> bool;

    /// `has-session -t <name>` (`spawnMultiAgent.ts:159-166`).
    fn has_session(&self, session_name: &str) -> Result<bool>;

    /// `new-session -d -s <name>` (`spawnMultiAgent.ts:171-186`). The error text
    /// for a failure carries the program's stderr, so this returns it.
    fn new_session(&self, session_name: &str) -> Result<std::result::Result<(), String>>;

    /// `new-window -t <session> -n <name> -P -F '#{pane_id}'`
    /// (`spawnMultiAgent.ts:587-604`). Yields `(pane_id, stderr_on_failure)`.
    fn new_window(
        &self,
        session_name: &str,
        window_name: &str,
    ) -> Result<std::result::Result<String, String>>;

    /// `send-keys -t <session>:<window> <command> Enter`
    /// (`spawnMultiAgent.ts:650-656`).
    fn send_keys(&self, target: &str, command: &str) -> Result<std::result::Result<(), String>>;

    /// Everything captured, oldest first.
    fn calls(&self) -> Vec<RecordedCall>;
}

/// The [`PaneBackend`] every test in this lane uses: records each call and hands
/// out deterministic pane ids.
#[derive(Debug, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct RecordingBackend {
    backend: String,
    inside_tmux: bool,
    calls: Mutex<Vec<RecordedCall>>,
    panes: Mutex<usize>,
    /// `Some(Err(..))` to make a step fail, e.g. "no such server" for has-session.
    fail_new_session: Mutex<Option<String>>,
    fail_new_window: Mutex<Option<String>>,
    fail_send_keys: Mutex<Option<String>>,
}

/// Lock a stub backend's bookkeeping, recovering from a poisoned guard. A
/// panic in one recorded call must not make every later capture panic.
fn lock_or_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl RecordingBackend {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(backend: &str, inside_tmux: bool) -> Self {
        Self {
            backend: backend.to_owned(),
            inside_tmux,
            ..Default::default()
        }
    }

    pub fn with_failures(
        backend: &str,
        inside_tmux: bool,
        new_session: Option<&str>,
        new_window: Option<&str>,
        send_keys: Option<&str>,
    ) -> Self {
        Self {
            backend: backend.to_owned(),
            inside_tmux,
            fail_new_session: Mutex::new(new_session.map(str::to_owned)),
            fail_new_window: Mutex::new(new_window.map(str::to_owned)),
            fail_send_keys: Mutex::new(send_keys.map(str::to_owned)),
            ..Default::default()
        }
    }

    fn record(&self, program: &str, args: &[&str]) {
        lock_or_recover(&self.calls).push(RecordedCall {
            program: program.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        });
    }

    fn next_pane(&self) -> String {
        let mut counter = lock_or_recover(&self.panes);
        *counter += 1;
        format!("%{counter}")
    }
}

impl PaneBackend for RecordingBackend {
    fn backend_type(&self) -> String {
        if self.backend.is_empty() {
            "tmux".to_owned()
        } else {
            self.backend.clone()
        }
    }

    fn is_inside_tmux(&self) -> bool {
        self.inside_tmux
    }

    fn create_teammate_pane_in_swarm_view(
        &self,
        name: &str,
        color: &str,
    ) -> Result<CreatePaneResult> {
        let first = {
            let counter = lock_or_recover(&self.panes);
            *counter == 0
        };
        self.record(
            "tmux",
            &[
                "split-window",
                "-h",
                "-t",
                "{last}",
                "-P",
                "-F",
                "%pane_id%",
                name,
                color,
            ],
        );
        Ok(CreatePaneResult {
            pane_id: self.next_pane(),
            is_first_teammate: first,
        })
    }

    fn send_command_to_pane(
        &self,
        pane_id: &str,
        command: &str,
        use_swarm_socket: bool,
    ) -> Result<()> {
        let socket = if use_swarm_socket {
            vec!["-L", "claude-swarm-PID"]
        } else {
            Vec::new()
        };
        let mut args = socket;
        args.extend(["send-keys", "-t", pane_id, command, "Enter"]);
        self.record("tmux", &args);
        Ok(())
    }

    fn enable_pane_border_status(
        &self,
        window_target: Option<&str>,
        use_swarm_socket: bool,
    ) -> Result<()> {
        let target = window_target.unwrap_or("{active}");
        self.record(
            "tmux",
            &[
                "set-option",
                "-t",
                target,
                "pane-border-status",
                if use_swarm_socket { "top" } else { "off" },
            ],
        );
        Ok(())
    }

    fn kill_pane(&self, pane_id: &str, use_external_session: bool) -> bool {
        let mut args: Vec<&str> = Vec::new();
        if use_external_session {
            args.extend(["-L", "claude-swarm-PID"]);
        }
        args.extend(["kill-pane", "-t", pane_id]);
        self.record("tmux", &args);
        true
    }

    fn has_session(&self, session_name: &str) -> Result<bool> {
        self.record("tmux", &["has-session", "-t", session_name]);
        // A fresh server has no sessions, which is what makes `ensureSession`
        // create one; a recorded `new-session` means it exists.
        Ok(lock_or_recover(&self.calls).iter().any(|call| {
            call.args.first().map(String::as_str) == Some("new-session")
                && call.args.last().map(String::as_str) == Some(session_name)
        }))
    }

    fn new_session(&self, session_name: &str) -> Result<std::result::Result<(), String>> {
        self.record("tmux", &["new-session", "-d", "-s", session_name]);
        Ok(match lock_or_recover(&self.fail_new_session).take() {
            Some(stderr) => Err(stderr),
            None => Ok(()),
        })
    }

    fn new_window(
        &self,
        session_name: &str,
        window_name: &str,
    ) -> Result<std::result::Result<String, String>> {
        self.record(
            "tmux",
            &[
                "new-window",
                "-t",
                session_name,
                "-n",
                window_name,
                "-P",
                "-F",
                "#{pane_id}",
            ],
        );
        Ok(match lock_or_recover(&self.fail_new_window).take() {
            Some(stderr) => Err(stderr),
            None => Ok(self.next_pane()),
        })
    }

    fn send_keys(&self, target: &str, command: &str) -> Result<std::result::Result<(), String>> {
        self.record("tmux", &["send-keys", "-t", target, command, "Enter"]);
        Ok(match lock_or_recover(&self.fail_send_keys).take() {
            Some(stderr) => Err(stderr),
            None => Ok(()),
        })
    }

    fn calls(&self) -> Vec<RecordedCall> {
        lock_or_recover(&self.calls).clone()
    }
}

// ---------------------------------------------------------------------------
// everything a handler needs from the session
// ---------------------------------------------------------------------------

/// The `ToolUseContext` slice these handlers read: identity, environment, the
/// team context, and the injected backend. Kept as one struct so the three
/// handlers are pure functions of `(input, context)`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SpawnContext {
    pub store: SwarmStore,
    pub backend: Arc<dyn PaneBackend>,
    /// `getSessionId()`.
    pub session_id: String,
    /// `getCwd()`.
    pub cwd: String,
    /// Effective deployment of the leader that requested this spawn.
    pub leader_model: Option<String>,
    /// `getGlobalConfig().teammateDefaultModel`.
    pub teammate_default_model: super::teammate::TeammateDefaultModel,
    /// CLI/session state the inherited flags are built from.
    pub inheritance: SpawnInheritance,
    /// `context.options.agentDefinitions.activeAgents` filtered to a custom
    /// agent's tool list; `None` means "no definition found / general-purpose".
    pub agent_tools: Option<Vec<String>>,
    /// The `teammateColorAssignments`/`colorIndex` pair this session hands
    /// colours out of. Production passes [`ColorPool::global`] — legacy keeps
    /// those two at module scope (`teammateLayoutManager.ts:8-9`), so one
    /// process must share one pool. A test builds its own with
    /// [`ColorPool::new`] and therefore asserts against a round-robin nobody
    /// else has advanced.
    pub colors: ColorPool,
    /// The millisecond clock `spawnedAt`/`joinedAt` and mailbox `timestamp` are
    /// read from. Production passes [`wall_clock`]; legacy's `Date.now()` is
    /// exactly that. Injecting it means a test that wants to pin a *whole* spawn
    /// payload byte-for-byte (key order included) has one instant to name
    /// instead of racing the wall clock between the code under test and its own
    /// expectation.
    ///
    /// [`wall_clock`]: super::state::wall_clock
    pub clock: Clock,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SpawnContext {
    /// The context production uses: the process-global colour pool. See
    /// [`SpawnContext::with_colors`] to own one.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(
        store: SwarmStore,
        backend: Arc<dyn PaneBackend>,
        session_id: &str,
        cwd: &str,
    ) -> Self {
        Self::with_colors(store, backend, session_id, cwd, ColorPool::global())
    }

    /// The same, with an injected [`ColorPool`] and the real wall clock. See
    /// [`SpawnContext::with_colors_and_clock`] to pin the clock too.
    pub fn with_colors(
        store: SwarmStore,
        backend: Arc<dyn PaneBackend>,
        session_id: &str,
        cwd: &str,
        colors: ColorPool,
    ) -> Self {
        Self::with_colors_and_clock(store, backend, session_id, cwd, colors, wall_clock())
    }

    /// The fully-injected form: everything a spawn handler derives — the colour
    /// it hands out and the instant it stamps — comes from the context.
    pub fn with_colors_and_clock(
        store: SwarmStore,
        backend: Arc<dyn PaneBackend>,
        session_id: &str,
        cwd: &str,
        colors: ColorPool,
        clock: Clock,
    ) -> Self {
        Self {
            store,
            backend,
            session_id: session_id.to_owned(),
            cwd: cwd.to_owned(),
            leader_model: None,
            teammate_default_model: super::teammate::TeammateDefaultModel::Unset,
            inheritance: SpawnInheritance::default(),
            agent_tools: None,
            colors,
            clock,
        }
    }

    /// The current millisecond reading from this context's clock. Named so a
    /// call site reads as an instant, not as `((context.clock)())`.
    pub fn clock_millis(&self) -> u64 {
        (self.clock)()
    }

    /// The colour this context's pool already gave `teammate_id`, if it gave one.
    ///
    /// This, not the free [`teammate_color`], is what a caller holding a context
    /// should read: [`teammate_color`] is hard-wired to the global pool, so it
    /// reports nothing about a spawn that drew from an injected one.
    pub fn assigned_color(&self, teammate_id: &str) -> Option<String> {
        self.colors.get(teammate_id)
    }

    /// A copy of every input field. `SpawnContext` is pure input — no counter,
    /// no cache, nothing a spawn mutates — so calling a clone "stateless" is the
    /// point: reusing it for a second spawn is safe. The store comes along
    /// (it is a path handle, `Clone` by value); a caller that swapped in a
    /// different home overwrites the `store` field.
    ///
    /// The colour pool is the one exception, and it is deliberate: cloning shares
    /// the pool (`Arc` clone, not a fresh one) because that is legacy's
    /// module-scope pair — two spawns from one context must keep drawing
    /// different colours. A test wanting isolation calls [`ColorPool::new`] on a
    /// fresh context, not this.
    ///
    /// [`ColorPool::new`]: super::teammate::ColorPool::new
    pub fn clone_stateless(&self) -> Self {
        Self {
            store: self.store.clone(),
            backend: Arc::clone(&self.backend),
            session_id: self.session_id.clone(),
            cwd: self.cwd.clone(),
            leader_model: self.leader_model.clone(),
            teammate_default_model: self.teammate_default_model.clone(),
            inheritance: self.inheritance.clone(),
            agent_tools: self.agent_tools.clone(),
            colors: self.colors.clone(),
            clock: Arc::clone(&self.clock),
        }
    }
}

/// `handleSpawn`'s mode decision inputs, resolved by the caller from
/// `backends/registry.ts` (which is not ported — see the module doc).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct BackendAvailability {
    /// `getIsNonInteractiveSession()`.
    pub is_non_interactive: bool,
    /// `getTeammateModeFromSnapshot()`: `auto` | `tmux` | `in-process`.
    pub teammate_mode: String,
    /// `isInsideTmuxSync()`.
    pub inside_tmux: bool,
    /// `isInITerm2()`.
    pub in_iterm2: bool,
    /// `inProcessFallbackActive` (`registry.ts:52`).
    pub in_process_fallback_active: bool,
    /// Whether `detectAndGetBackend()` would find a usable pane backend.
    pub pane_backend_available: bool,
    /// The type `detectAndGetBackend()` resolves to, when it can.
    pub pane_backend_type: Option<String>,
}

/// `isInProcessEnabled()` (`registry.ts:351-389`), as a pure function of the
/// environment facts the real one reads.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_in_process_enabled(availability: &BackendAvailability) -> bool {
    if availability.is_non_interactive {
        return true;
    }
    match availability.teammate_mode.as_str() {
        "in-process" => true,
        "tmux" => false,
        // 'auto' (and anything else — legacy's `else` branch).
        _ => {
            if availability.in_process_fallback_active {
                return true;
            }
            !availability.inside_tmux && !availability.in_iterm2
        }
    }
}

/// `getResolvedTeammateMode()` (`registry.ts:396-398`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_resolved_teammate_mode(availability: &BackendAvailability) -> &'static str {
    if is_in_process_enabled(availability) {
        "in-process"
    } else {
        "tmux"
    }
}

/// `detectAndGetBackend()`'s decision as far as the spawn path depends on it
/// (`registry.ts:136-260`): which backend, whether it2 setup must be prompted,
/// and the one hard error. `Err` carries legacy's message verbatim.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn detect_backend(
    availability: &BackendAvailability,
    prefer_tmux_over_iterm2: bool,
) -> Result<DetectionResult, String> {
    if availability.inside_tmux {
        return Ok(DetectionResult {
            backend_type: "tmux".to_owned(),
            is_native: true,
            needs_it2_setup: false,
        });
    }
    if availability.in_iterm2 {
        if prefer_tmux_over_iterm2 {
            // Only reachable through the `getPreferTmuxOverIterm2()` branch,
            // which falls through to tmux and does NOT re-prompt.
            return Ok(DetectionResult {
                backend_type: "tmux".to_owned(),
                is_native: false,
                needs_it2_setup: false,
            });
        }
        if availability.pane_backend_available
            && availability.pane_backend_type.as_deref() == Some("iterm2")
        {
            return Ok(DetectionResult {
                backend_type: "iterm2".to_owned(),
                is_native: true,
                needs_it2_setup: false,
            });
        }
        if availability.pane_backend_available {
            return Ok(DetectionResult {
                backend_type: "tmux".to_owned(),
                is_native: false,
                needs_it2_setup: true,
            });
        }
        return Err(
            "iTerm2 detected but it2 CLI not installed. Install it2 with: pip install it2"
                .to_owned(),
        );
    }
    if availability.pane_backend_available {
        return Ok(DetectionResult {
            backend_type: availability
                .pane_backend_type
                .clone()
                .unwrap_or_else(|| "tmux".to_owned()),
            is_native: false,
            needs_it2_setup: false,
        });
    }
    // `getTmuxInstallInstructions()` path: no message pinned here because the
    // caller only needs "no backend" to decide on the in-process fallback.
    Err("No pane backend available. Install tmux to run teammates in split panes, or set teammateMode to \"in-process\".".to_owned())
}

/// `BackendDetectionResult` (`backends/types.ts`), narrowed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct DetectionResult {
    pub backend_type: String,
    pub is_native: bool,
    pub needs_it2_setup: bool,
}

// ---------------------------------------------------------------------------
// name generation
// ---------------------------------------------------------------------------

/// `generateUniqueTeammateName` (`spawnMultiAgent.ts:267-294`): a duplicate gets
/// `-2`, then `-3`, … compared case-insensitively against the team's members.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn generate_unique_teammate_name(
    base_name: &str,
    team_name: Option<&str>,
    store: &SwarmStore,
) -> String {
    let Some(team_name) = team_name else {
        return base_name.to_owned();
    };
    let Some(team_file) = store.read_team_file(team_name) else {
        return base_name.to_owned();
    };
    let existing: Vec<String> = team_file
        .members
        .iter()
        .map(|member| member.name.to_lowercase())
        .collect();
    if !existing.contains(&base_name.to_lowercase()) {
        return base_name.to_owned();
    }
    let mut suffix = 2u32;
    while existing.contains(&format!("{base_name}-{suffix}").to_lowercase()) {
        suffix += 1;
    }
    format!("{base_name}-{suffix}")
}

// ---------------------------------------------------------------------------
// the three handlers
// ---------------------------------------------------------------------------

/// Errors the spawn path produces, with legacy's message text.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SpawnError(pub String);

impl std::fmt::Display for SpawnError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

impl std::error::Error for SpawnError {}

/// What a successful spawn returns to the caller: the tool output plus the
/// updated in-memory team context plus (for the in-process mode) the runner
/// config that must be started.
#[derive(Debug)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SpawnOutcome {
    pub output: SpawnOutput,
    pub context: TeamContextState,
    /// `Some` only for the in-process handler, for [`super::runner::run_in_process_teammate`].
    pub runner_config: Option<RunnerConfig>,
    /// The task-registration side effect for a pane teammate
    /// (`registerOutOfProcessTeammateTask`). `Some` only for the pane handlers.
    pub registered_task: Option<TeammateRuntime>,
}

/// `spawnMultiAgent.ts:321-328` / `:561-568` / `:856-862` — the three handlers
/// share this shape exactly: `const teamName = input.team_name ||
/// appState.teamContext?.teamName`, then throw when it is falsy.
///
/// The caller resolves that `||` before calling, so `team_name` here already *is*
/// legacy's `teamName`. There is deliberately no third fallback: legacy has none,
/// and a "store knows the current team" lookup would let a spawn silently join a
/// team the leader's app state never named.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn validate_common(input: &SpawnInput, team_name: Option<String>) -> Result<String, SpawnError> {
    if input.name.is_empty() || input.prompt.is_empty() {
        // `spawnMultiAgent.ts:315-317`, checked AFTER model resolution.
        return Err(SpawnError(
            "name and prompt are required for spawn operation".to_owned(),
        ));
    }
    match team_name {
        Some(team_name) if !team_name.is_empty() => Ok(team_name),
        _ => Err(SpawnError(
            "team_name is required for spawn operation. Either provide team_name in input or call spawnTeam first to establish team context."
                .to_owned(),
        )),
    }
}

/// Rolls back a teammate registration when a later step of the spawn fails.
///
/// A pane is already a live process at the point the team-file and mailbox
/// writes run, and an in-process runtime is already in the task registry. An
/// error there used to return to the model with both still present: the pane
/// kept running with no team membership, and `TaskOutput`/the tasks pill showed
/// a teammate that could never start.
struct PendingTeammateSpawn<'a> {
    store: &'a SwarmStore,
    team_name: String,
    agent_id: String,
    task_id: Option<String>,
    pane: Option<(&'a dyn PaneBackend, String, bool)>,
    armed: bool,
}

impl<'a> PendingTeammateSpawn<'a> {
    fn new(store: &'a SwarmStore, team_name: &str, agent_id: &str) -> Self {
        Self {
            store,
            team_name: team_name.to_owned(),
            agent_id: agent_id.to_owned(),
            task_id: None,
            pane: None,
            armed: true,
        }
    }

    fn with_pane(
        mut self,
        backend: &'a dyn PaneBackend,
        pane_id: String,
        use_external_session: bool,
    ) -> Self {
        self.pane = Some((backend, pane_id, use_external_session));
        self
    }

    fn set_task_id(&mut self, task_id: &str) {
        self.task_id = Some(task_id.to_owned());
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingTeammateSpawn<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(task_id) = self.task_id.take() {
            super::runner::unregister_task(&task_id);
        }
        let _ = self
            .store
            .remove_member_by_agent_id(&self.team_name, &self.agent_id);
        if let Some((backend, pane_id, use_external_session)) = self.pane.take() {
            // A failed spawn must not leave a live pane behind. This is the
            // same kill the out-of-process abort listener records.
            let _ = backend.kill_pane(&pane_id, use_external_session);
        }
    }
}

/// `handleSpawnSplitPane` (`spawnMultiAgent.ts:305-539`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn handle_spawn_splitpane(
    input: &SpawnInput,
    context: &SpawnContext,
    state: &TeamContextState,
) -> Result<SpawnOutcome, SpawnError> {
    // 1. model (313) — before any validation.
    let model = resolve_teammate_model(
        input.model.as_deref(),
        context.leader_model.as_deref(),
        &context.teammate_default_model,
    );
    // 2. name/prompt (315) and team name (320-327).
    let team_name = validate_common(
        input,
        input.team_name.clone().or_else(|| state.team_name.clone()),
    )?;
    // 3. unique + sanitized name, deterministic id (330-336).
    let unique_name = generate_unique_teammate_name(&input.name, Some(&team_name), &context.store);
    let sanitized_name = super::state::sanitize_agent_name(&unique_name);
    let teammate_id = super::state::format_agent_id(&sanitized_name, &team_name);
    let working_dir = input.cwd.clone().unwrap_or_else(|| context.cwd.clone());

    // 4. backend detection already happened in handleSpawn; `detectionResult`
    //    here supplies `backend.type` for the member record and task entry.
    let backend_type = context.backend.backend_type();

    // 5. inside-tmux + colour (379-382).
    let inside_tmux = context.backend.is_inside_tmux();
    let teammate_color = context.colors.assign(&teammate_id);

    // 6. create the pane (388-392).
    let pane = context
        .backend
        .create_teammate_pane_in_swarm_view(&sanitized_name, &teammate_color)
        .map_err(|error| SpawnError(error.to_string()))?;
    let mut pending = PendingTeammateSpawn::new(&context.store, &team_name, &teammate_id)
        .with_pane(context.backend.as_ref(), pane.pane_id.clone(), !inside_tmux);

    // 7. border status on the first teammate, inside tmux only (395-397).
    if pane.is_first_teammate && inside_tmux {
        let _ = context.backend.enable_pane_border_status(None, false);
    }

    // 8. the spawn command (401-440).
    let command = build_teammate_command(
        input,
        context,
        &teammate_id,
        &sanitized_name,
        &team_name,
        &teammate_color,
        &working_dir,
        model.as_deref(),
        state.permission_mode(),
    );

    // 9. send it (444). Outside tmux the external swarm socket is used.
    if let Err(error) = context
        .backend
        .send_command_to_pane(&pane.pane_id, &command, !inside_tmux)
    {
        return Err(SpawnError(error.to_string()));
    }

    // 10. session/window names for the output (447-448).
    let session_name = if inside_tmux {
        "current"
    } else {
        SWARM_SESSION_NAME
    };
    let window_name = if inside_tmux { "current" } else { "swarm-view" };

    // 11. AppState teamContext (452-472).
    let mut next_state = state.clone();
    if next_state.team_name.is_none() {
        next_state.team_name = Some(team_name.clone());
    }
    if next_state.team_file_path.is_none() {
        next_state.team_file_path = Some(String::new());
    }
    if next_state.lead_agent_id.is_none() {
        next_state.lead_agent_id = Some(String::new());
    }
    next_state.teammates.insert(
        teammate_id.clone(),
        TeammateRecord {
            name: sanitized_name.clone(),
            agent_type: input.agent_type.clone(),
            color: teammate_color.clone(),
            tmux_session_name: session_name.to_owned(),
            tmux_pane_id: pane.pane_id.clone(),
            cwd: working_dir.clone(),
            spawned_at: context.clock_millis(),
        },
    );

    // 12. background-task entry so the teammate shows in the tasks pill (475-486).
    let registered = TeammateRuntime::register_out_of_process(
        &teammate_id,
        &sanitized_name,
        &team_name,
        &teammate_color,
        &input.prompt,
        input.plan_mode_required.unwrap_or(false),
        &pane.pane_id,
        inside_tmux,
        &backend_type,
        &context.session_id,
    );
    pending.set_task_id(&registered.task_id);

    // 13. team-file registration AFTER the pane work (489-509) — legacy really
    //     does send the command before checking the team exists.
    let member = build_member(
        input,
        model.as_deref(),
        &teammate_id,
        &sanitized_name,
        &teammate_color,
        &pane.pane_id,
        &working_dir,
        &backend_type,
        context.clock_millis(),
    );
    context
        .store
        .push_member(&team_name, &member)
        .map_err(|error| SpawnError(error.to_string()))?;

    // 14. initial prompt via mailbox (513-521).
    let entry = MailboxEntry {
        from: TEAM_LEAD_NAME.to_owned(),
        text: input.prompt.clone(),
        timestamp: iso_from_millis(context.clock_millis()),
        read: false,
        color: None,
        summary: None,
    };
    context
        .store
        .write_to_mailbox(&sanitized_name, &entry, &team_name)
        .map_err(|error| SpawnError(error.to_string()))?;

    pending.disarm();
    Ok(SpawnOutcome {
        output: SpawnOutput {
            teammate_id: teammate_id.clone(),
            agent_id: teammate_id,
            agent_type: input.agent_type.clone(),
            model,
            name: sanitized_name,
            color: Some(teammate_color),
            tmux_session_name: session_name.to_owned(),
            tmux_window_name: window_name.to_owned(),
            tmux_pane_id: pane.pane_id,
            team_name: Some(team_name),
            is_splitpane: Some(true),
            plan_mode_required: input.plan_mode_required,
        },
        context: next_state,
        runner_config: None,
        registered_task: Some(registered),
    })
}

/// Command shared by split-pane and separate-window launches.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn build_teammate_command(
    input: &SpawnInput,
    context: &SpawnContext,
    teammate_id: &str,
    sanitized_name: &str,
    team_name: &str,
    color: &str,
    working_dir: &str,
    model: Option<&str>,
    permission_mode: Option<String>,
) -> String {
    let binary = super::teammate::get_teammate_command(
        std::env::var(super::TEAMMATE_COMMAND_ENV_VAR)
            .ok()
            .as_deref(),
        false,
        &std::env::current_exe()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "codeness".to_owned()),
        Some("codeness"),
    );
    let identity = build_teammate_identity_args(
        teammate_id,
        sanitized_name,
        team_name,
        color,
        &context.session_id,
        input.plan_mode_required.unwrap_or(false),
        input.agent_type.as_deref(),
    );
    let inheritance = SpawnInheritance {
        plan_mode_required: input.plan_mode_required.unwrap_or(false),
        permission_mode,
        ..context.inheritance.clone()
    };
    let flags = build_spawn_inherited_cli_flags(&inheritance, model);
    let env_str = super::teammate::build_inherited_env_vars();
    build_pane_spawn_command(working_dir, &env_str, &binary, &identity, &flags)
}

impl TeamContextState {
    /// `appState.toolPermissionContext.mode`, which the pane handlers propagate.
    /// The Rust session keeps that in `permissions.rs`, not here, so the value
    /// rides in `inheritance.permission_mode` — see [`SpawnInheritance`].
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn permission_mode(&self) -> Option<String> {
        None
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn build_member(
    input: &SpawnInput,
    model: Option<&str>,
    teammate_id: &str,
    sanitized_name: &str,
    color: &str,
    pane_id: &str,
    working_dir: &str,
    backend_type: &str,
    joined_at: u64,
) -> TeamMember {
    TeamMember {
        agent_id: teammate_id.to_owned(),
        name: sanitized_name.to_owned(),
        agent_type: input.agent_type.clone(),
        model: model.map(str::to_owned),
        prompt: Some(input.prompt.clone()),
        color: Some(color.to_owned()),
        plan_mode_required: input.plan_mode_required,
        joined_at,
        tmux_pane_id: pane_id.to_owned(),
        cwd: working_dir.to_owned(),
        worktree_path: None,
        session_id: None,
        subscriptions: Vec::new(),
        backend_type: Some(backend_type.to_owned()),
        is_active: None,
        mode: None,
    }
}

/// `handleSpawnSeparateWindow` (`spawnMultiAgent.ts:545-753`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn handle_spawn_separate_window(
    input: &SpawnInput,
    context: &SpawnContext,
    state: &TeamContextState,
) -> Result<SpawnOutcome, SpawnError> {
    let model = resolve_teammate_model(
        input.model.as_deref(),
        context.leader_model.as_deref(),
        &context.teammate_default_model,
    );
    let team_name = validate_common(
        input,
        input.team_name.clone().or_else(|| state.team_name.clone()),
    )?;
    let unique_name = generate_unique_teammate_name(&input.name, Some(&team_name), &context.store);
    let sanitized_name = super::state::sanitize_agent_name(&unique_name);
    let teammate_id = super::state::format_agent_id(&sanitized_name, &team_name);
    let window_name = teammate_window_name(&sanitized_name);
    let working_dir = input.cwd.clone().unwrap_or_else(|| context.cwd.clone());

    // ensureSession(SWARM_SESSION_NAME) (`:581`, `:171-186`).
    ensure_session(context, SWARM_SESSION_NAME)?;

    let color = context.colors.assign(&teammate_id);

    // new-window -P -F '#{pane_id}' (`:587-604`).
    let pane_id = context
        .backend
        .new_window(SWARM_SESSION_NAME, &window_name)
        .map_err(|error| SpawnError(error.to_string()))?
        .map_err(|stderr| SpawnError(format!("Failed to create tmux window: {stderr}")))?;
    // Separate-window spawns always use the external swarm session
    // (`spawnMultiAgent.ts:688-700`), so rollback kills through that socket.
    let mut pending = PendingTeammateSpawn::new(&context.store, &team_name, &teammate_id)
        .with_pane(context.backend.as_ref(), pane_id.clone(), true);

    let command = build_teammate_command(
        input,
        context,
        &teammate_id,
        &sanitized_name,
        &team_name,
        &color,
        &working_dir,
        model.as_deref(),
        context.inheritance.permission_mode.clone(),
    );

    // send-keys -t <session>:<window> ... Enter (`:650-662`).
    let target = format!("{SWARM_SESSION_NAME}:{window_name}");
    context
        .backend
        .send_keys(&target, &command)
        .map_err(|error| SpawnError(error.to_string()))?
        .map_err(|stderr| SpawnError(format!("Failed to send command to tmux window: {stderr}")))?;

    let mut next_state = state.clone();
    if next_state.team_name.is_none() {
        next_state.team_name = Some(team_name.clone());
    }
    if next_state.team_file_path.is_none() {
        next_state.team_file_path = Some(String::new());
    }
    if next_state.lead_agent_id.is_none() {
        next_state.lead_agent_id = Some(String::new());
    }
    next_state.teammates.insert(
        teammate_id.clone(),
        TeammateRecord {
            name: sanitized_name.clone(),
            agent_type: input.agent_type.clone(),
            color: color.clone(),
            tmux_session_name: SWARM_SESSION_NAME.to_owned(),
            tmux_pane_id: pane_id.clone(),
            cwd: working_dir.clone(),
            spawned_at: context.clock_millis(),
        },
    );

    // "Separate window spawns are always outside tmux" (`:688-700`).
    let registered = TeammateRuntime::register_out_of_process(
        &teammate_id,
        &sanitized_name,
        &team_name,
        &color,
        &input.prompt,
        input.plan_mode_required.unwrap_or(false),
        &pane_id,
        false,
        "tmux",
        &context.session_id,
    );
    pending.set_task_id(&registered.task_id);

    let member = build_member(
        input,
        model.as_deref(),
        &teammate_id,
        &sanitized_name,
        &color,
        &pane_id,
        &working_dir,
        "tmux",
        context.clock_millis(),
    );
    context
        .store
        .push_member(&team_name, &member)
        .map_err(|error| SpawnError(error.to_string()))?;

    let entry = MailboxEntry {
        from: TEAM_LEAD_NAME.to_owned(),
        text: input.prompt.clone(),
        timestamp: iso_from_millis(context.clock_millis()),
        read: false,
        color: None,
        summary: None,
    };
    context
        .store
        .write_to_mailbox(&sanitized_name, &entry, &team_name)
        .map_err(|error| SpawnError(error.to_string()))?;

    pending.disarm();
    Ok(SpawnOutcome {
        output: SpawnOutput {
            teammate_id: teammate_id.clone(),
            agent_id: teammate_id,
            agent_type: input.agent_type.clone(),
            model,
            name: sanitized_name,
            color: Some(color),
            tmux_session_name: SWARM_SESSION_NAME.to_owned(),
            tmux_window_name: window_name,
            tmux_pane_id: pane_id,
            team_name: Some(team_name),
            is_splitpane: Some(false),
            plan_mode_required: input.plan_mode_required,
        },
        context: next_state,
        runner_config: None,
        registered_task: Some(registered),
    })
}

/// `ensureSession` (`spawnMultiAgent.ts:171-186`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn ensure_session(context: &SpawnContext, session_name: &str) -> Result<(), SpawnError> {
    if context
        .backend
        .has_session(session_name)
        .map_err(|error| SpawnError(error.to_string()))?
    {
        return Ok(());
    }
    context
        .backend
        .new_session(session_name)
        .map_err(|error| SpawnError(error.to_string()))?
        .map_err(|stderr| {
            SpawnError(format!(
                "Failed to create tmux session '{session_name}': {}",
                if stderr.is_empty() {
                    "Unknown error".to_owned()
                } else {
                    stderr
                }
            ))
        })
}

/// `handleSpawnInProcess` (`spawnMultiAgent.ts:840-1032`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn handle_spawn_in_process(
    input: &SpawnInput,
    context: &SpawnContext,
    state: &TeamContextState,
) -> Result<SpawnOutcome, SpawnError> {
    let model = resolve_teammate_model(
        input.model.as_deref(),
        context.leader_model.as_deref(),
        &context.teammate_default_model,
    );
    let team_name = validate_common(
        input,
        input.team_name.clone().or_else(|| state.team_name.clone()),
    )?;
    let unique_name = generate_unique_teammate_name(&input.name, Some(&team_name), &context.store);
    let sanitized_name = super::state::sanitize_agent_name(&unique_name);
    let teammate_id = super::state::format_agent_id(&sanitized_name, &team_name);
    let color = context.colors.assign(&teammate_id);

    // spawnInProcessTeammate creates the identity, task state and controllers.
    let runtime = TeammateRuntime::spawn_in_process(
        &sanitized_name,
        &team_name,
        &input.prompt,
        Some(&color),
        input.plan_mode_required.unwrap_or(false),
        model.as_deref(),
        &context.session_id,
        None,
    )?;
    let mut pending = PendingTeammateSpawn::new(&context.store, &team_name, &teammate_id);
    pending.set_task_id(&runtime.task_id);

    // startInProcessTeammate (`:912-937`). Legacy only starts it when taskId,
    // teammateContext and abortController all exist, which they do on success.
    let runner_config = RunnerConfig {
        identity: runtime.identity.clone(),
        task_id: runtime.task_id.clone(),
        prompt: input.prompt.clone(),
        description: input.description.clone(),
        model: model.clone(),
        agent_tools: context.agent_tools.clone(),
        // `agentDefinition` is narrowed at the boundary to what the loop reads:
        // `tools` (`inProcessRunner.ts:982`), `getSystemPrompt()` (`:941-945`),
        // `memory` (`:948`) and `model` (`:1000`). This context carries only the
        // tool list, so the other three are `None` = "no custom definition",
        // which is exactly legacy's `agentDefinition === undefined` branch.
        agent_prompt: None,
        agent_memory: None,
        agent_type: input.agent_type.clone(),
        agent_model: None,
        teammate_context: runtime.context(),
        abort: runtime.abort.clone(),
        invoking_request_id: input.invoking_request_id.clone(),
        allow_permission_prompts: None,
        allowed_tools: None,
        system_prompt: None,
        system_prompt_mode: None,
    };

    // Auto-register the leader when spawning without a prior spawnTeam
    // (`:942-986`).
    let needs_leader_setup = state.lead_agent_id.as_deref().unwrap_or("").is_empty();
    let lead_agent_id = if needs_leader_setup {
        super::state::format_agent_id(TEAM_LEAD_NAME, &team_name)
    } else {
        state
            .lead_agent_id
            .clone()
            .expect("non-empty by the check above")
    };
    let mut next_state = state.clone();
    next_state.lead_agent_id = Some(lead_agent_id.clone());
    if next_state.team_name.is_none() {
        next_state.team_name = Some(team_name.clone());
    }
    if next_state.team_file_path.is_none() {
        next_state.team_file_path = Some(String::new());
    }
    if needs_leader_setup {
        next_state.teammates.insert(
            lead_agent_id.clone(),
            TeammateRecord {
                name: TEAM_LEAD_NAME.to_owned(),
                agent_type: Some(TEAM_LEAD_NAME.to_owned()),
                color: context.colors.assign(&lead_agent_id),
                tmux_session_name: "in-process".to_owned(),
                tmux_pane_id: "leader".to_owned(),
                cwd: context.cwd.clone(),
                spawned_at: context.clock_millis(),
            },
        );
    }
    next_state.teammates.insert(
        teammate_id.clone(),
        TeammateRecord {
            name: sanitized_name.clone(),
            agent_type: input.agent_type.clone(),
            color: color.clone(),
            tmux_session_name: "in-process".to_owned(),
            tmux_pane_id: "in-process".to_owned(),
            cwd: context.cwd.clone(),
            spawned_at: context.clock_millis(),
        },
    );

    let member = build_member(
        input,
        model.as_deref(),
        &teammate_id,
        &sanitized_name,
        &color,
        "in-process",
        &context.cwd,
        "in-process",
        context.clock_millis(),
    );
    context
        .store
        .push_member(&team_name, &member)
        .map_err(|error| SpawnError(error.to_string()))?;

    // `:1011-1014` — deliberately NOT written to the mailbox: the in-process
    // runner receives the prompt directly, and doing both duplicates the intro.
    pending.disarm();
    Ok(SpawnOutcome {
        output: SpawnOutput {
            teammate_id: teammate_id.clone(),
            agent_id: teammate_id,
            agent_type: input.agent_type.clone(),
            model,
            name: sanitized_name,
            color: Some(color),
            tmux_session_name: "in-process".to_owned(),
            tmux_window_name: "in-process".to_owned(),
            tmux_pane_id: "in-process".to_owned(),
            team_name: Some(team_name),
            is_splitpane: Some(false),
            plan_mode_required: input.plan_mode_required,
        },
        context: next_state,
        runner_config: Some(runner_config),
        registered_task: Some(runtime),
    })
}

/// `handleSpawn` (`spawnMultiAgent.ts:1040-1078`) — the dispatcher, including
/// the auto-mode in-process fallback and the "explicit tmux mode lets the error
/// propagate" rule.
///
/// `it2_choice` stands in for `It2SetupPrompt`'s user decision (a React dialog,
/// not ported): `None` behaves like "no UI available" — legacy only prompts when
/// `context.setToolJSX` exists (`:343`), so the spawn proceeds on the detected
/// backend. `Some('cancelled')` reproduces the cancellation error.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn handle_spawn(
    input: &SpawnInput,
    context: &SpawnContext,
    state: &TeamContextState,
    availability: &BackendAvailability,
    it2_choice: Option<It2Choice>,
) -> Result<SpawnOutcome, SpawnError> {
    if is_in_process_enabled(availability) {
        return handle_spawn_in_process(input, context, state);
    }

    // Pre-flight: no pane backend at all.
    let detection = match detect_backend(availability, false) {
        Ok(detection) => detection,
        Err(error) => {
            // Only fall back silently in auto mode; an explicit tmux setting
            // must surface the install instructions (`:1059-1061`).
            if availability.teammate_mode != "auto" {
                return Err(SpawnError(error));
            }
            return handle_spawn_in_process(input, context, state);
        }
    };

    let _detection = if detection.needs_it2_setup {
        if let Some(choice) = it2_choice {
            match choice {
                It2Choice::Cancelled => {
                    return Err(SpawnError(
                        "Teammate spawn cancelled - iTerm2 setup required".to_owned(),
                    ));
                }
                // 'installed' and 'use-tmux' both re-detect so the local result
                // matches the backend that will actually spawn (`:372-375`).
                It2Choice::Installed | It2Choice::UseTmux => {
                    let re = BackendAvailability {
                        in_process_fallback_active: false,
                        ..availability.clone()
                    };
                    detect_backend(&re, choice == It2Choice::UseTmux).map_err(SpawnError)?
                }
            }
        } else {
            detection
        }
    } else {
        detection
    };

    if input.use_splitpane.unwrap_or(true) {
        handle_spawn_splitpane(input, context, state)
    } else {
        handle_spawn_separate_window(input, context, state)
    }
}

/// `It2SetupPrompt`'s three outcomes (`spawnMultiAgent.ts:347-349`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum It2Choice {
    Installed,
    UseTmux,
    Cancelled,
}

/// `spawnTeammate` (`spawnMultiAgent.ts:1088-1093`) — the shared entry point for
/// the Teammate tool and AgentTool.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn spawn_teammate(
    input: &SpawnInput,
    context: &SpawnContext,
    state: &TeamContextState,
    availability: &BackendAvailability,
) -> Result<SpawnOutcome, SpawnError> {
    handle_spawn(input, context, state, availability, None)
}

// ---------------------------------------------------------------------------
// the product entry point — what `AgentTool`'s teammate branch calls
// ---------------------------------------------------------------------------
//
// Everything above is the port of `spawnMultiAgent.ts` and is reachable, but
// until this section existed nothing in the binary called it: `AgentTool`'s
// `name` + team branch answered a refusal (`AgentRefusal::
// TeammateSpawnNeedsTeamDomain`) instead of spawning, so the whole subsystem was
// code-with-tests-and-no-caller. This section is the seam that makes the branch
// real, in the order the tool needs it:
//
// 1. [`is_teammate_spawn`] — `AgentTool.tsx:284`'s routing condition, so the
//    "ordinary subagent" path is provably untouched.
// 2. [`AgentTeammateSpawnRequest`] — the config `AgentTool.tsx:290-300` builds.
// 3. [`availability_from_facts`] / [`availability_from_env`] — the environment
//    facts `isInProcessEnabled()` / `detectAndGetBackend()` read, collected in
//    one place instead of being scattered through the tool.
// 4. [`spawn_teammate_for_agent_tool`] — the call itself, returning legacy's
//    `teammate_spawned` output shape.
// 5. [`TeammateSpawner`] / [`SpawnerHandle`] / [`SessionTeammateSpawner`] — the
//    object-safe form the tool layer holds, so `rust/tools/` needs one field and
//    one call rather than owning a backend, a store and a colour pool.
// 6. [`UnavailablePaneBackend`] — the `PaneBackend` a build with no ported
//    tmux/iTerm2 implementation holds, on which auto mode falls back to
//    in-process exactly as legacy's `detectAndGetBackend()` miss does.

/// `AgentTool.tsx:263` — the plan gate's refusal, byte for byte.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAMS_NOT_AVAILABLE: &str = "Agent Teams is not yet available on your plan.";

/// Refusal for a name that is non-empty but entirely whitespace.
///
/// A Rust-side boundary, not legacy text: `spawnMultiAgent.ts:315` only rejects
/// a falsy `name`, so `"   "` reaches `formatAgentId` and produces the id
/// `"   @alpha"`. That id is unusable in the two places a teammate name is
/// actually consumed — `SendMessage({to: name})` addressing and
/// `teammate_window_name` (whose `sanitizeName` maps every character of it to
/// `-`) — and it is not something the model can produce deliberately. Refusing
/// it costs no legacy behaviour and stops a spawn that no one could address.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const INVALID_TEAMMATE_NAME: &str =
    "invalid teammate name: it must contain at least one non-whitespace character";

/// `AgentTool.tsx:284` — `teamName && name` is a teammate spawn; anything else
/// runs the ordinary subagent path.
///
/// `team_name` here is the value [`crate::tools::agent_tool::resolve_team_name`]
/// produced, i.e. already `undefined` when swarms are off, so the two arguments
/// are exactly the two `&&` operands in legacy.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_teammate_spawn(team_name: Option<&str>, name: Option<&str>) -> bool {
    team_name.is_some_and(|team| !team.is_empty()) && name.is_some_and(|name| !name.is_empty())
}

/// The config `AgentTool.call()` hands `spawnTeammate` (`AgentTool.tsx:290-300`),
/// plus the runtime gate the tool has already evaluated.
///
/// Legacy passes `use_splitpane: true` unconditionally and derives
/// `plan_mode_required` from `spawnMode === 'plan'`; both are reproduced in
/// [`AgentTeammateSpawnRequest::to_spawn_input`] rather than being fields, so a
/// caller cannot hand this entry point a shape the tool could not produce.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct AgentTeammateSpawnRequest {
    pub name: String,
    pub prompt: String,
    /// `resolveTeamName({team_name}, appState)` — already resolved, never the
    /// raw argument.
    pub team_name: Option<String>,
    pub description: Option<String>,
    pub agent_type: Option<String>,
    /// `model ?? agentDef?.model`.
    pub model: Option<String>,
    /// `spawnMode` (`permissionModeSchema()`); `Some("plan")` is the plan mode.
    pub mode: Option<String>,
    pub cwd: Option<String>,
    pub invoking_request_id: Option<String>,
    /// `isAgentSwarmsEnabled()`. Re-checked here so a caller that skipped the
    /// `:262` guard cannot spawn a teammate anyway.
    pub swarms_enabled: bool,
}

impl AgentTeammateSpawnRequest {
    /// `AgentTool.tsx:290-300`'s literal, as a [`SpawnInput`].
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_spawn_input(&self) -> SpawnInput {
        SpawnInput {
            name: self.name.clone(),
            prompt: self.prompt.clone(),
            team_name: self.team_name.clone(),
            cwd: self.cwd.clone(),
            // `use_splitpane: true` — hard-coded at the one AgentTool call site.
            use_splitpane: Some(true),
            // `plan_mode_required: spawnMode === 'plan'` — always a boolean.
            plan_mode_required: Some(self.mode.as_deref() == Some("plan")),
            model: self.model.clone(),
            agent_type: self.agent_type.clone(),
            description: self.description.clone(),
            invoking_request_id: self.invoking_request_id.clone(),
        }
    }
}

/// `TeammateSpawnedOutput` (`AgentTool.tsx:161-176`): the `spawnTeammate` data
/// with the status tag and the prompt spread in front of it (`:306-310`).
///
/// Deliberately not part of any exported output schema — legacy keeps it out of
/// `Output` for dead-code elimination too — so it lives here rather than in the
/// tool's result model.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeammateSpawnedOutput {
    pub prompt: String,
    pub spawn: SpawnOutput,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl TeammateSpawnedOutput {
    /// `status: 'teammate_spawned'`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub const STATUS: &'static str = "teammate_spawned";

    /// `{status: 'teammate_spawned', prompt, ...result.data}` — key order is the
    /// literal's, because this object is JSON-stringified into the SDK stream.
    pub fn to_json(&self) -> super::Json {
        let mut object = super::Object::new()
            .set("status", Self::STATUS)
            .set("prompt", self.prompt.as_str())
            .set("teammate_id", self.spawn.teammate_id.as_str())
            .set("agent_id", self.spawn.agent_id.as_str());
        object = object.set_some("agent_type", self.spawn.agent_type.as_deref());
        object = object.set_some("model", self.spawn.model.as_deref());
        object = object.set("name", self.spawn.name.as_str());
        object = object.set_some("color", self.spawn.color.as_deref());
        object = object.set("tmux_session_name", self.spawn.tmux_session_name.as_str());
        object = object.set("tmux_window_name", self.spawn.tmux_window_name.as_str());
        object = object.set("tmux_pane_id", self.spawn.tmux_pane_id.as_str());
        object = object.set_some("team_name", self.spawn.team_name.as_deref());
        object = object.set_some("is_splitpane", self.spawn.is_splitpane);
        object = object.set_some("plan_mode_required", self.spawn.plan_mode_required);
        object.finish()
    }

    /// `mapToolResultToToolResultBlockParam`'s `teammate_spawned` arm
    /// (`AgentTool.tsx:1301-1314`) — the text the model actually reads.
    pub fn to_text(&self) -> String {
        format!(
            "Spawned successfully.\nagent_id: {}\nname: {}\nteam_name: {}\nThe agent is now running and will receive instructions via mailbox.",
            self.spawn.teammate_id,
            self.spawn.name,
            // Legacy interpolates the value directly, so an absent team prints
            // `undefined` rather than an empty string.
            self.spawn.team_name.as_deref().unwrap_or("undefined"),
        )
    }
}

/// What a successful Agent-tool spawn hands back: the model-facing output plus
/// everything the caller must fold into its own state, in one place so the tool
/// cannot persist half of it and drop the rest.
#[derive(Debug)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct AgentTeammateSpawn {
    pub output: TeammateSpawnedOutput,
    /// `setAppState(prev => ({...prev, teamContext: …}))` — the tool writes this
    /// back. `spawn/teammate.rs`'s colour pool is process-global, so a caller
    /// that keeps its own context map loses only the record, not the colour.
    pub context: TeamContextState,
    /// `Some` for the in-process mode: the config `startInProcessTeammate` is
    /// called with. Nothing starts it here — see the note on
    /// [`SpawnOutcome::runner_config`].
    pub runner_config: Option<RunnerConfig>,
    /// The background-task entry (`registerOutOfProcessTeammateTask` /
    /// `spawnInProcessTeammate`) that was registered in the process-global
    /// registry, so the tasks pill sees the teammate.
    pub registered_task: Option<TeammateRuntime>,
}

/// `getIsNonInteractiveSession()`, `getTeammateModeFromSnapshot()`,
/// `isInsideTmuxSync()`, `isInITerm2()` and the pane-backend probe, as a pure
/// function of the facts those read.
///
/// Split from [`availability_from_env`] so the decision is testable without
/// writing process-global environment variables — the same reason
/// [`is_in_process_enabled`] takes a struct instead of reading the process.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn availability_from_facts(
    teammate_mode: Option<&str>,
    is_non_interactive: bool,
    tmux_env: Option<&str>,
    term_program: Option<&str>,
    iterm_session_id: Option<&str>,
    pane_backend_type: Option<&str>,
) -> BackendAvailability {
    BackendAvailability {
        is_non_interactive,
        // `teammateMode ?? 'auto'` (`teammateModeSnapshot.ts:64,86`).
        teammate_mode: teammate_mode
            .filter(|mode| !mode.is_empty())
            .unwrap_or("auto")
            .to_owned(),
        inside_tmux: tmux_env.is_some_and(|value| !value.is_empty()),
        in_iterm2: term_program == Some("iTerm.app")
            || iterm_session_id.is_some_and(|value| !value.is_empty()),
        in_process_fallback_active: false,
        pane_backend_available: pane_backend_type.is_some(),
        pane_backend_type: pane_backend_type.map(str::to_owned),
    }
}

/// [`availability_from_facts`] over the real process environment
/// (`detection.ts:36-104`).
///
/// `pane_backend_type` stays a caller argument: `detectAndGetBackend()` probes
/// for a `tmux` binary, and this lane has no pane backend to probe for. A caller
/// with none passes `None`, which is exactly the state `detect_backend` already
/// models — auto mode then falls back to in-process, explicit `tmux` mode
/// surfaces the install instructions.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn availability_from_env(
    teammate_mode: Option<&str>,
    is_non_interactive: bool,
    pane_backend_type: Option<&str>,
) -> BackendAvailability {
    let tmux = std::env::var("TMUX").ok();
    let term_program = std::env::var("TERM_PROGRAM").ok();
    let iterm_session_id = std::env::var("ITERM_SESSION_ID").ok();
    availability_from_facts(
        teammate_mode,
        is_non_interactive,
        tmux.as_deref(),
        term_program.as_deref(),
        iterm_session_id.as_deref(),
        pane_backend_type,
    )
}

/// `AgentTool`'s teammate branch (`AgentTool.tsx:284-316`), start to finish.
///
/// This is `spawnTeammate(config, context)` reachable from the tool: the backend,
/// store, clock and colour pool all arrive through `context`, so nothing here
/// touches a real terminal. The dispatcher it delegates to is [`handle_spawn`],
/// which keeps the `isInProcessEnabled` → pane-preflight → split/separate order.
///
/// Errors are legacy's own strings ([`SpawnError`]); the caller reports them as
/// the tool result, exactly as legacy's `throw` becomes one.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn spawn_teammate_for_agent_tool(
    request: &AgentTeammateSpawnRequest,
    context: &SpawnContext,
    state: &TeamContextState,
    availability: &BackendAvailability,
) -> Result<AgentTeammateSpawn, SpawnError> {
    // `AgentTool.tsx:262` again, in case the caller skipped it. The message is
    // the same literal, from one place.
    if !request.swarms_enabled {
        return Err(SpawnError(TEAMS_NOT_AVAILABLE.to_owned()));
    }
    // See [`INVALID_TEAMMATE_NAME`]. Checked before any I/O so a bad name cannot
    // leave a pane or a team-file member behind.
    if request.name.trim().is_empty() && !request.name.is_empty() {
        return Err(SpawnError(INVALID_TEAMMATE_NAME.to_owned()));
    }
    let input = request.to_spawn_input();
    let outcome = spawn_teammate(&input, context, state, availability)?;
    Ok(AgentTeammateSpawn {
        output: TeammateSpawnedOutput {
            prompt: request.prompt.clone(),
            spawn: outcome.output,
        },
        context: outcome.context,
        runner_config: outcome.runner_config,
        registered_task: outcome.registered_task,
    })
}

/// Where an [`AgentTeammateSpawnRequest`] comes from for the tool, without the
/// tool having to own a [`PaneBackend`], a [`SwarmStore`] or a colour pool.
///
/// This exists so `rust/tools/agent_tool.rs` needs one field and one call to
/// become a real teammate spawn instead of a refusal: the tool layer depends on
/// this trait, and the session layer decides what backs it. Object-safe and
/// `Sync` because a forked tool executor holds it in an `Arc`, the same way
/// [`crate::agents::SubagentRunner`] is held.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub trait TeammateSpawner: Send + Sync {
    /// `spawnTeammate(config, context)` (`spawnMultiAgent.ts:1088-1093`).
    ///
    /// `state` is `AppState.teamContext` as the caller currently sees it; the
    /// returned [`AgentTeammateSpawn::context`] is what the caller stores back.
    fn spawn(
        &self,
        request: &AgentTeammateSpawnRequest,
        state: &TeamContextState,
    ) -> Result<AgentTeammateSpawn, SpawnError>;

    /// `getResolvedTeammateMode()` for this session, exposed so the tool can
    /// report which mode a spawn used without re-deriving the environment.
    fn resolved_mode(&self) -> &'static str {
        "auto"
    }
}

/// The production [`TeammateSpawner`]: every input a spawn needs, resolved once
/// at session start and held.
///
/// Not wired by this lane — the orchestrator owns the startup call — but it is
/// the value the mount passes to
/// `LocalTools::set_teammate_spawner`. Nothing in it launches a terminal: the
/// backend is whatever the session detected, and with no ported pane backend
/// that is [`UnavailablePaneBackend`], on which auto mode falls back to
/// in-process exactly as legacy's `detectAndGetBackend()` miss does.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SessionTeammateSpawner {
    pub store: SwarmStore,
    pub backend: Arc<dyn PaneBackend>,
    pub session_id: String,
    pub cwd: String,
    pub leader_model: Option<String>,
    pub teammate_default_model: super::teammate::TeammateDefaultModel,
    pub inheritance: SpawnInheritance,
    /// `getTeammateModeFromSnapshot()`.
    pub teammate_mode: String,
    /// `getIsNonInteractiveSession()`.
    pub is_non_interactive: bool,
    /// `isInsideTmuxSync()` — `detection.ts:36-38`, i.e. `!!ORIGINAL_USER_TMUX`.
    ///
    /// Stored rather than probed per spawn so a session pins the fact once, and
    /// so a test can state it instead of inheriting the host's `$TMUX`.
    pub inside_tmux: bool,
    /// `isInITerm2()` — `detection.ts:90-104`.
    pub in_iterm2: bool,
    /// `detectAndGetBackend()`'s backend type, `None` when it finds none.
    pub pane_backend_type: Option<String>,
}

impl SessionTeammateSpawner {
    /// The [`SpawnContext`] a spawn is run against. Built per call rather than
    /// stored: `SpawnContext` is pure input (see [`SpawnContext::clone_stateless`]),
    /// so a fresh one costs nothing and cannot be mutated by a caller. The colour
    /// pool is the process-global one on purpose — legacy keeps
    /// `teammateColorAssignments` at module scope, and two spawns from one
    /// session must keep drawing different colours.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn spawn_context(&self) -> SpawnContext {
        SpawnContext {
            store: self.store.clone(),
            backend: Arc::clone(&self.backend),
            session_id: self.session_id.clone(),
            cwd: self.cwd.clone(),
            leader_model: self.leader_model.clone(),
            teammate_default_model: self.teammate_default_model.clone(),
            inheritance: SpawnInheritance {
                teammate_mode: Some(self.teammate_mode.clone()),
                ..self.inheritance.clone()
            },
            agent_tools: None,
            colors: crate::swarm::teammate::ColorPool::global(),
            clock: super::state::wall_clock(),
        }
    }

    /// [`availability_from_facts`] over this session's pinned facts.
    ///
    /// Deliberately not [`availability_from_env`]: a spawn's mode decision must
    /// be a property of the session (which captured `TMUX` once at startup,
    /// `detection.ts:36-38`), not of whatever environment the current thread
    /// inherits.
    pub fn availability(&self) -> BackendAvailability {
        availability_from_facts(
            Some(self.teammate_mode.as_str()),
            self.is_non_interactive,
            self.inside_tmux.then_some("tmux"),
            self.in_iterm2.then_some("iTerm.app"),
            None,
            self.pane_backend_type.as_deref(),
        )
    }
}

impl TeammateSpawner for SessionTeammateSpawner {
    fn spawn(
        &self,
        request: &AgentTeammateSpawnRequest,
        state: &TeamContextState,
    ) -> Result<AgentTeammateSpawn, SpawnError> {
        spawn_teammate_for_agent_tool(request, &self.spawn_context(), state, &self.availability())
    }

    fn resolved_mode(&self) -> &'static str {
        get_resolved_teammate_mode(&self.availability())
    }
}

/// `Arc<dyn TeammateSpawner>` in a newtype that keeps the derives on the
/// structs it is embedded in working.
///
/// `rust/tools/agent_tool.rs` stores this in `AgentRunContext`, which derives
/// `Clone, Debug, Default, PartialEq, Eq` — and `Arc<dyn Trait>` has none of
/// those. Rather than weaken those derives (they are what lets the tool's tests
/// compare contexts), the wrapper supplies them: `Debug` names the pointer so a
/// failing assertion is still readable, and equality is pointer identity, which
/// is the only meaningful comparison for an installed service.
#[derive(Clone, Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SpawnerHandle(Option<Arc<dyn TeammateSpawner>>);

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl SpawnerHandle {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(spawner: Arc<dyn TeammateSpawner>) -> Self {
        Self(Some(spawner))
    }

    /// `None` — no spawner installed, so a teammate spawn must refuse rather
    /// than report a run that never happened.
    pub fn none() -> Self {
        Self(None)
    }

    pub fn get(&self) -> Option<&dyn TeammateSpawner> {
        self.0.as_deref()
    }

    pub fn is_installed(&self) -> bool {
        self.0.is_some()
    }
}

impl std::fmt::Debug for SpawnerHandle {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(spawner) => write!(
                out,
                "SpawnerHandle({:p}, mode={})",
                Arc::as_ptr(spawner) as *const (),
                spawner.resolved_mode()
            ),
            None => out.write_str("SpawnerHandle(none)"),
        }
    }
}

impl PartialEq for SpawnerHandle {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
    }
}

impl Eq for SpawnerHandle {}

/// The [`PaneBackend`] a session holds when this build has no tmux / iTerm2
/// implementation ported (`src/utils/swarm/backends/`, see the module note).
///
/// Every pane operation fails with the reason it was constructed with, and
/// `has_session` fails rather than reporting "no such session" — a `false` there
/// would let `ensure_session` proceed to `new_session` and turn a missing
/// backend into a confusing creation error. The in-process path never calls any
/// of these, so a session can hold this value and still spawn teammates: that is
/// exactly what legacy's auto mode does when `detectAndGetBackend()` finds
/// nothing.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct UnavailablePaneBackend {
    reason: String,
}

impl UnavailablePaneBackend {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl PaneBackend for UnavailablePaneBackend {
    fn backend_type(&self) -> String {
        // The member record still needs a value; "tmux" is what legacy writes
        // when no concrete backend was detected, and no pane ever exists here so
        // nothing can act on it.
        "tmux".to_owned()
    }

    fn is_inside_tmux(&self) -> bool {
        false
    }

    fn create_teammate_pane_in_swarm_view(
        &self,
        _name: &str,
        _color: &str,
    ) -> Result<CreatePaneResult> {
        anyhow::bail!("{}", self.reason)
    }

    fn send_command_to_pane(
        &self,
        _pane_id: &str,
        _command: &str,
        _use_swarm_socket: bool,
    ) -> Result<()> {
        anyhow::bail!("{}", self.reason)
    }

    fn enable_pane_border_status(
        &self,
        _window_target: Option<&str>,
        _use_swarm_socket: bool,
    ) -> Result<()> {
        anyhow::bail!("{}", self.reason)
    }

    fn kill_pane(&self, _pane_id: &str, _use_external_session: bool) -> bool {
        // Nothing was created, so nothing is killed. `false` is the honest
        // answer and is what the caller's cleanup path treats as "already gone".
        false
    }

    fn has_session(&self, _session_name: &str) -> Result<bool> {
        anyhow::bail!("{}", self.reason)
    }

    fn new_session(&self, _session_name: &str) -> Result<std::result::Result<(), String>> {
        anyhow::bail!("{}", self.reason)
    }

    fn new_window(
        &self,
        _session_name: &str,
        _window_name: &str,
    ) -> Result<std::result::Result<String, String>> {
        anyhow::bail!("{}", self.reason)
    }

    fn send_keys(&self, _target: &str, _command: &str) -> Result<std::result::Result<(), String>> {
        anyhow::bail!("{}", self.reason)
    }

    fn calls(&self) -> Vec<RecordedCall> {
        Vec::new()
    }
}

/// The colour the leader assigned a teammate, if any — exposed so the runner can
/// re-read what `assign_teammate_color` chose without re-assigning.
///
/// Reads the **global** pool, i.e. the one `SpawnContext::new` wires up. A caller
/// holding a context whose pool was injected (a test) must use
/// [`SpawnContext::assigned_color`] instead, or it will read a pool the spawn
/// never wrote to.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn teammate_color(teammate_id: &str) -> Option<String> {
    get_assigned_teammate_color(teammate_id)
}

/// `resetBackendDetection()`'s colour half, used by team teardown paths.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn reset_spawn_state() {
    clear_teammate_colors()
}

/// `buildInheritedEnvVars` re-exported where a caller assembling a command
/// needs it, so `shell_quote_arg` does not leak as the only way to reach it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn inherited_env_vars() -> String {
    super::teammate::build_inherited_env_vars()
}

/// The identity-args builder, public for the orchestrator's own spawn wiring.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn identity_args(
    teammate_id: &str,
    name: &str,
    team_name: &str,
    color: &str,
    parent_session_id: &str,
    plan_mode_required: bool,
    agent_type: Option<&str>,
) -> String {
    build_teammate_identity_args(
        teammate_id,
        name,
        team_name,
        color,
        parent_session_id,
        plan_mode_required,
        agent_type,
    )
}

/// `quote([value])`, re-exported for command assembly at the call site.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn quote_arg(value: &str) -> String {
    shell_quote_arg(value)
}

/// Kept for the `Arc` in the struct fields above; also used by the runner.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub type SharedBackend = Arc<Mutex<dyn PaneBackend>>;

#[cfg(test)]
mod tests {
    use super::super::runner::{clear_task_registry, list_teammate_tasks, registry_guard};
    use super::super::state::{SwarmStore, TeamFile};
    use super::*;

    fn store() -> (tempfile::TempDir, SwarmStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        // `dir` is moved into the tuple, so read its path first.
        let store = SwarmStore::new(dir.path().to_path_buf());
        (dir, store)
    }

    fn seed_team(store: &SwarmStore, name: &str) {
        store
            .write_team_file(
                name,
                &TeamFile {
                    name: name.to_owned(),
                    description: None,
                    created_at: 1,
                    lead_agent_id: super::super::state::format_agent_id(TEAM_LEAD_NAME, name),
                    lead_session_id: Some("sess-lead".to_owned()),
                    hidden_pane_ids: None,
                    team_allowed_paths: None,
                    members: vec![TeamMember {
                        agent_id: super::super::state::format_agent_id(TEAM_LEAD_NAME, name),
                        name: TEAM_LEAD_NAME.to_owned(),
                        agent_type: Some(TEAM_LEAD_NAME.to_owned()),
                        model: None,
                        prompt: None,
                        color: None,
                        plan_mode_required: None,
                        joined_at: 1,
                        tmux_pane_id: String::new(),
                        cwd: "/repo".to_owned(),
                        worktree_path: None,
                        session_id: Some("sess-lead".to_owned()),
                        subscriptions: Vec::new(),
                        backend_type: None,
                        is_active: None,
                        mode: None,
                    }],
                },
            )
            .expect("seed");
    }

    /// The command a `send-keys` call carried, found by walking BACKWARD.
    ///
    /// `RecordingBackend::send_command_to_pane` emits
    /// `[-L, <socket>, ] send-keys -t <target> <command> Enter`
    /// (`TmuxBackend.ts:151-156`'s arg vector, prefixed by `runTmuxInSwarm`'s
    /// `-L` when the spawn is outside the user's session). The command therefore
    /// sits two places from the end, and `send-keys` is NOT necessarily
    /// `args[0]` — that is the bug the old `first()` + `len() - 3` pair had:
    ///
    /// * `first()` skipped every socket-prefixed call, so
    ///   `outside_tmux_uses_the_swarm_socket_and_swarm_names` failed to find a
    ///   `send-keys` at all, and where it did find one (inside tmux) it matched
    ///   the `split-window` record instead;
    /// * `len() - 3` indexes `-t`'s target, not the command, so the panic message
    ///   printed `%1` as if it were the command line.
    fn sent_keys_call(backend: &super::RecordingBackend) -> super::RecordedCall {
        let calls = backend.calls();
        calls
            .iter()
            .rev()
            .find(|call| call.args.iter().any(|arg| arg == "send-keys"))
            .expect("a send-keys call was recorded")
            .clone()
    }

    fn sent_command(backend: &super::RecordingBackend) -> String {
        let send = sent_keys_call(backend);
        let at = send
            .args
            .iter()
            .rposition(|arg| arg == "send-keys")
            .expect("send-keys present");
        // [.., send-keys, -t, target, command, Enter]
        assert_eq!(send.args[at + 1], "-t", "{:?}", send.args);
        assert_eq!(send.args[send.args.len() - 1], "Enter", "{:?}", send.args);
        send.args[send.args.len() - 2].clone()
    }

    /// Whether that same `send-keys` call went to the swarm socket (`-L`).
    fn sent_used_swarm_socket(backend: &super::RecordingBackend) -> bool {
        sent_keys_call(backend).args.iter().any(|arg| arg == "-L")
    }

    fn input() -> SpawnInput {
        SpawnInput {
            name: "tester".to_owned(),
            prompt: "write the tests".to_owned(),
            team_name: Some("alpha".to_owned()),
            ..Default::default()
        }
    }

    fn pane_availability() -> BackendAvailability {
        BackendAvailability {
            is_non_interactive: false,
            teammate_mode: "auto".to_owned(),
            inside_tmux: true,
            in_iterm2: false,
            pane_backend_available: true,
            pane_backend_type: Some("tmux".to_owned()),
            ..Default::default()
        }
    }

    #[test]
    fn is_in_process_enabled_matches_the_registry_matrix() {
        // registry.ts:351-389, all six branches.
        assert!(
            is_in_process_enabled(&BackendAvailability {
                is_non_interactive: true,
                teammate_mode: "tmux".to_owned(),
                ..Default::default()
            }),
            "non-interactive forces in-process even in tmux mode"
        );
        assert!(is_in_process_enabled(&BackendAvailability {
            teammate_mode: "in-process".to_owned(),
            inside_tmux: true,
            ..Default::default()
        }));
        assert!(
            !is_in_process_enabled(&BackendAvailability {
                teammate_mode: "tmux".to_owned(),
                ..Default::default()
            },),
            "explicit tmux never goes in-process"
        );
        // auto + inside tmux -> pane backend
        assert!(!is_in_process_enabled(&pane_availability()));
        // auto + iTerm2 -> pane backend
        assert!(!is_in_process_enabled(&BackendAvailability {
            teammate_mode: "auto".to_owned(),
            in_iterm2: true,
            ..Default::default()
        }));
        // auto + neither -> in-process
        assert!(is_in_process_enabled(&BackendAvailability {
            teammate_mode: "auto".to_owned(),
            ..Default::default()
        }));
        // auto + prior fallback -> in-process, even inside tmux
        assert!(is_in_process_enabled(&BackendAvailability {
            teammate_mode: "auto".to_owned(),
            inside_tmux: true,
            in_process_fallback_active: true,
            ..Default::default()
        }));
        // ...but the fallback is scoped to auto: explicit tmux still means tmux.
        assert!(!is_in_process_enabled(&BackendAvailability {
            teammate_mode: "tmux".to_owned(),
            inside_tmux: true,
            in_process_fallback_active: true,
            ..Default::default()
        }));
        assert_eq!(get_resolved_teammate_mode(&pane_availability()), "tmux");
        assert_eq!(
            get_resolved_teammate_mode(&BackendAvailability {
                teammate_mode: "auto".to_owned(),
                ..Default::default()
            }),
            "in-process"
        );
    }

    #[test]
    fn backend_detection_priority_and_the_iterm2_error() {
        // 1. inside tmux always wins, even in iTerm2.
        assert_eq!(
            detect_backend(
                &BackendAvailability {
                    teammate_mode: "auto".to_owned(),
                    inside_tmux: true,
                    in_iterm2: true,
                    pane_backend_available: true,
                    ..Default::default()
                },
                false,
            )
            .expect("tmux"),
            DetectionResult {
                backend_type: "tmux".to_owned(),
                is_native: true,
                needs_it2_setup: false
            }
        );
        // 2/3. iTerm2 with it2 -> native iterm2.
        assert_eq!(
            detect_backend(
                &BackendAvailability {
                    in_iterm2: true,
                    pane_backend_available: true,
                    pane_backend_type: Some("iterm2".to_owned()),
                    ..Default::default()
                },
                false,
            )
            .expect("iterm2"),
            DetectionResult {
                backend_type: "iterm2".to_owned(),
                is_native: true,
                needs_it2_setup: false
            }
        );
        // iTerm2 without it2 but with tmux -> tmux + needsIt2Setup.
        assert_eq!(
            detect_backend(
                &BackendAvailability {
                    in_iterm2: true,
                    pane_backend_available: true,
                    pane_backend_type: Some("tmux".to_owned()),
                    ..Default::default()
                },
                false,
            )
            .expect("tmux fallback"),
            DetectionResult {
                backend_type: "tmux".to_owned(),
                is_native: false,
                needs_it2_setup: true
            }
        );
        // ...and the prompt is suppressed once the user preferred tmux.
        assert!(
            !detect_backend(
                &BackendAvailability {
                    in_iterm2: true,
                    pane_backend_available: true,
                    pane_backend_type: Some("tmux".to_owned()),
                    ..Default::default()
                },
                true,
            )
            .expect("tmux, no prompt")
            .needs_it2_setup,
            "registry.ts:212-219: re-prompting would nag on every spawn"
        );
        // iTerm2, no it2, no tmux -> the verbatim install error.
        assert_eq!(
            detect_backend(
                &BackendAvailability {
                    in_iterm2: true,
                    pane_backend_available: false,
                    ..Default::default()
                },
                false,
            )
            .expect_err("must throw"),
            "iTerm2 detected but it2 CLI not installed. Install it2 with: pip install it2"
        );
        // Outside both, tmux available.
        assert_eq!(
            detect_backend(
                &BackendAvailability {
                    pane_backend_available: true,
                    ..Default::default()
                },
                false,
            )
            .expect("external tmux")
            .backend_type,
            "tmux"
        );
    }

    #[test]
    fn unique_names_get_numeric_suffixes_case_insensitively() {
        let (_dir, store) = store();
        // No team -> the base name.
        assert_eq!(
            generate_unique_teammate_name("tester", None, &store),
            "tester"
        );
        seed_team(&store, "alpha");
        assert_eq!(
            generate_unique_teammate_name("tester", Some("alpha"), &store),
            "tester",
            "not a member yet"
        );
        let mut file = store.read_team_file("alpha").expect("read");
        file.members.push(TeamMember {
            agent_id: "Tester@alpha".to_owned(),
            name: "Tester".to_owned(),
            ..Default::default()
        });
        store.write_team_file("alpha", &file).expect("write");
        // Existing (case-insensitive) -> -2.
        assert_eq!(
            generate_unique_teammate_name("tester", Some("alpha"), &store),
            "tester-2"
        );
        let mut file = store.read_team_file("alpha").expect("read");
        file.members.push(TeamMember {
            agent_id: "tester-2@alpha".to_owned(),
            name: "tester-2".to_owned(),
            ..Default::default()
        });
        store.write_team_file("alpha", &file).expect("write");
        assert_eq!(
            generate_unique_teammate_name("tester", Some("alpha"), &store),
            "tester-3"
        );
        // An unknown team behaves like no team.
        assert_eq!(
            generate_unique_teammate_name("solo", Some("ghost"), &store),
            "solo"
        );
    }

    /// A spawn context with a **private** colour pool and a **pinned** clock.
    ///
    /// Production wiring (`SpawnContext::new`) shares the process-global pool
    /// because legacy's `teammateColorAssignments`/`colorIndex` are module-scope
    /// (`teammateLayoutManager.ts:8-9`) — that is the behaviour, not a wart. But
    /// asserting "the first teammate is red" against the global pool asserts on
    /// whichever sibling test advanced the counter first, which is why this
    /// fixture owns both: every colour expectation below is now a property of
    /// *this* spawn, and the clock is fixed so a stamped time is comparable.
    fn isolated_context(
        store: SwarmStore,
        backend: Arc<dyn super::PaneBackend>,
        session_id: &str,
        cwd: &str,
    ) -> SpawnContext {
        SpawnContext::with_colors_and_clock(
            store,
            backend,
            session_id,
            cwd,
            super::super::teammate::ColorPool::new(),
            Arc::new(|| FIXED_CLOCK_MS),
        )
    }

    /// One fixed instant for the whole fixture: 2023-11-14T22:13:20.123Z.
    const FIXED_CLOCK_MS: u64 = 1_700_000_000_123;
    const FIXED_CLOCK_ISO: &str = "2023-11-14T22:13:20.123Z";

    #[test]
    fn colour_and_clock_survive_a_dirty_process_global() {
        // The hermeticity proof, and the test that would have caught the original
        // flake. `splitpane_spawn_...` claims the first teammate is `red`; that
        // was only true if no other test had drawn a colour first, so the
        // assertion's truth depended on scheduling. Here the *global* pool is
        // deliberately advanced — the worst state a sibling can leave it in — and
        // the spawn under test still sees `red`, because its context owns its pool.
        //
        // The guard is taken for the same reason the pool is poisoned under it:
        // `global_colour_pool_is_the_shared_pair` also asserts on global state,
        // and without serializing, this test could advance the counter between its
        // `red` check and that one's.
        let _colour = super::super::teammate::colour_guard();
        let global = super::super::teammate::ColorPool::global();
        // The guard drained the pool, so every draw below is fully determined by
        // `AGENT_COLORS` and its index modulo the palette length. Nine draws = one
        // full cycle plus one, which is the interesting case: the counter has
        // wrapped and now points *off* the first slot.
        let palette = &super::super::AGENT_COLORS;
        let draws = palette.len() + 1;
        let drawn: Vec<String> = (0..draws)
            .map(|index| global.assign(&format!("polluter-{index}")))
            .collect();
        assert_eq!(drawn.first().map(String::as_str), Some("red"), "drained");
        assert_eq!(
            drawn.get(palette.len() - 1).map(String::as_str),
            Some(palette[palette.len() - 1]),
            "a full cycle reaches the last colour"
        );
        assert_eq!(
            drawn.last().map(String::as_str),
            Some("red"),
            "the palette wrapped, so draw {} is back at slot 0",
            draws
        );
        // The next teammate the *global* pool sees gets slot 1, not slot 0. That is
        // exactly what the pre-fix test asserted was impossible for its own spawn —
        // so the only way the assertion below passes is by owning a pool.
        assert_eq!(
            global.assign("polluter-probe").as_str(),
            palette[1],
            "the global counter is off the hook"
        );
        assert_ne!(
            global.assign("polluter-probe").as_str(),
            "red",
            "stickiness: a repeat lookup must not advance the counter"
        );

        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend.clone(), "s", "/repo");
        let outcome = handle_spawn_splitpane(&input(), &context, &TeamContextState::default())
            .expect("spawn");
        assert_eq!(
            outcome.output.color.as_deref(),
            Some("red"),
            "a private pool starts at slot 0 regardless of the global one"
        );

        // The other direction: a pool shared the way production shares one must
        // keep handing out *different* colours. Without this, "owns its own pool"
        // could be satisfied by hard-coding red and the test above would still
        // pass.
        let shared = super::super::teammate::ColorPool::new();
        let first = handle_spawn_splitpane(
            &input(),
            &SpawnContext {
                store: store.clone(),
                colors: shared.clone(),
                ..context.clone_stateless()
            },
            &TeamContextState::default(),
        )
        .expect("first");
        let second = handle_spawn_splitpane(
            &input(),
            &SpawnContext {
                store: store.clone(),
                colors: shared.clone(),
                ..context.clone_stateless()
            },
            &TeamContextState::default(),
        )
        .expect("second");
        assert_ne!(
            first.output.color, second.output.color,
            "two teammates, one shared pool, two colours"
        );
        assert_eq!(second.output.color, shared.get(&second.output.teammate_id));
        global.clear();
    }

    #[test]
    fn splitpane_spawn_builds_the_command_and_registers_the_member() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend.clone(), "sess-1", "/repo");
        let outcome = handle_spawn_splitpane(&input(), &context, &TeamContextState::default())
            .expect("spawn");

        assert_eq!(outcome.output.teammate_id, "tester@alpha");
        assert_eq!(outcome.output.tmux_session_name, "current");
        assert_eq!(outcome.output.tmux_window_name, "current");
        assert_eq!(outcome.output.tmux_pane_id, "%1");
        assert_eq!(outcome.output.is_splitpane, Some(true));
        // The teammate is the FIRST member this context's pool has ever handed a
        // colour to, so slot 0 of `AGENT_COLORS` is `red`. That is the round-robin
        // contract (`teammateLayoutManager.ts:22-33`), and it now holds whatever
        // order the other swarm tests ran in — the pool is not shared with them.
        assert_eq!(outcome.output.color.as_deref(), Some("red"));
        assert_eq!(
            super::super::AGENT_COLORS[0],
            "red",
            "red is slot 0, so a first draw is red"
        );
        // And it stuck: the pool answers the same colour for the same id, which is
        // the half of the contract a respawn depends on (pane title continuity).
        assert_eq!(
            context.colors.get("tester@alpha").as_deref(),
            Some("red"),
            "assignment is recorded, not just returned"
        );
        assert_eq!(context.colors.get("tester@alpha"), outcome.output.color);

        // The pane got exactly one command, sent without the external socket
        // because we are inside tmux.
        assert!(
            !sent_used_swarm_socket(&backend),
            "inside tmux uses the user session"
        );
        let command = sent_command(&backend);
        assert!(
            command.starts_with(
                "cd /repo && env CLAUDECODE=1 CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1 "
            ),
            "{command}"
        );
        // The identity args are shell-quoted on the way in
        // (`spawnMultiAgent.ts:405`'s `quote([teammateId])`), so '@` is escaped:
        // probe `quote(['tester@alpha'])` === `tester\@alpha`.
        assert!(command.contains(r"--agent-id tester\@alpha"), "{command}");
        assert!(command.contains("--agent-name tester"), "{command}");
        assert!(command.contains("--team-name alpha"), "{command}");
        assert!(command.contains("--agent-color red"), "{command}");
        assert!(command.contains("--parent-session-id sess-1"), "{command}");
        assert!(
            !command.contains("--model"),
            "no known deployment: {command}"
        );
        assert!(
            !command.contains("--teammate-mode"),
            "the spawnMultiAgent flag builder is the one used here: {command}"
        );

        // Team file gained the member with the pane backend.
        let file = store.read_team_file("alpha").expect("read");
        assert_eq!(file.members.len(), 2);
        assert_eq!(file.members[1].agent_id, "tester@alpha");
        assert_eq!(file.members[1].tmux_pane_id, "%1");
        assert_eq!(file.members[1].backend_type.as_deref(), Some("tmux"));
        assert_eq!(file.members[1].model, None);
        // `joinedAt` is the injected instant, exactly. Before the clock seam this
        // field could only be asserted as "non-zero", so a regression that wrote
        // seconds, or wrote it from a different call than `spawnedAt`, passed.
        assert_eq!(file.members[1].joined_at, FIXED_CLOCK_MS);

        // The initial prompt went to the teammate's inbox, from team-lead.
        let inbox = store.read_mailbox("tester", "alpha");
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].from, "team-lead");
        assert_eq!(inbox[0].text, "write the tests");
        assert_eq!(inbox[0].color, None);
        // The mailbox stamp is legacy's `new Date().toISOString()` shape, taken
        // from the same clock the member record used.
        assert_eq!(inbox[0].timestamp, FIXED_CLOCK_ISO);

        // AppState-style context records it.
        assert_eq!(outcome.context.teammates.len(), 1);
        let record = &outcome.context.teammates["tester@alpha"];
        assert_eq!(record.tmux_pane_id, "%1");
        assert_eq!(record.cwd, "/repo");
        assert_eq!(
            record.spawned_at, file.members[1].joined_at,
            "one spawn stamps `spawnedAt` and `joinedAt` from the same instant"
        );

        // A background-task entry mirrors legacy's registerOutOfProcessTeammateTask.
        let task = outcome.registered_task.expect("registered");
        assert!(task.task_id.starts_with('t'), "{}", task.task_id);
        assert_eq!(task.description, "tester: write the tests");
        assert_eq!(task.permission_mode, "default");
        assert!(!task.is_idle);
    }

    #[test]
    fn resolved_deployment_reaches_every_runner_and_member_or_is_omitted() {
        use super::super::Json;
        use super::super::runner::{
            TurnExecutor, TurnLoopOptions, TurnRequest, run_in_process_teammate,
        };
        use super::super::teammate::TeammateDefaultModel::{Configured, Unset};

        struct OneTurn(Vec<Option<String>>);
        impl TurnExecutor for OneTurn {
            fn run_turn(&mut self, request: &TurnRequest<'_>) -> Result<Vec<Json>, String> {
                self.0.push(request.model.map(str::to_owned));
                request.lifecycle_abort.abort();
                Ok(Vec::new())
            }
        }

        for (split, availability) in [
            (
                None,
                BackendAvailability {
                    is_non_interactive: true,
                    ..Default::default()
                },
            ),
            (Some(true), pane_availability()),
            (Some(false), pane_availability()),
        ] {
            for (requested, configured, leader, expected) in [
                (None, Unset, None, None),
                (None, Unset, Some("Lab/QA.v2"), Some("Lab/QA.v2")),
                (Some("inherit"), Configured("other".into()), None, None),
                (
                    None,
                    Configured("haiku".into()),
                    Some("leader"),
                    Some("haiku"),
                ),
                (
                    Some("opus"),
                    Configured("other".into()),
                    Some("leader"),
                    Some("opus"),
                ),
            ] {
                let (_dir, store) = store();
                seed_team(&store, "alpha");
                let backend = Arc::new(RecordingBackend::new("tmux", true));
                let mut context = isolated_context(store.clone(), backend.clone(), "s", "/repo");
                context.leader_model = leader.map(str::to_owned);
                context.teammate_default_model = configured;
                let input = SpawnInput {
                    model: requested.map(str::to_owned),
                    use_splitpane: split,
                    ..input()
                };
                let spawn = spawn_teammate(
                    &input,
                    &context,
                    &TeamContextState::default(),
                    &availability,
                )
                .expect("spawn");
                let value = expected.map(|id| Json::String(id.to_owned()));
                assert_eq!(spawn.output.to_json().get("model"), value.as_ref());
                let file = store.read_team_file_json("alpha").expect("team");
                let members = file.get("members").unwrap().as_array().unwrap();
                assert_eq!(members[1].get("model"), value.as_ref());

                if split.is_none() {
                    assert!(backend.calls().is_empty());
                    assert_eq!(spawn.registered_task.unwrap().model.as_deref(), expected);
                    let mut capture = OneTurn(Vec::new());
                    let result = run_in_process_teammate(
                        &store,
                        &spawn.runner_config.unwrap(),
                        &mut capture,
                        &mut TurnLoopOptions::default(),
                        &mut |_| {},
                    );
                    assert!(result.success);
                    assert_eq!(capture.0, [expected.map(str::to_owned)]);
                } else {
                    let command = sent_command(&backend);
                    assert_eq!(
                        command.matches(" --model ").count(),
                        usize::from(expected.is_some())
                    );
                    if let Some(id) = expected {
                        assert!(
                            command.ends_with(&format!(" --model {}", shell_quote_arg(id))),
                            "{command}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn first_teammate_inside_tmux_enables_pane_border_status() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend.clone(), "s", "/repo");
        handle_spawn_splitpane(&input(), &context, &TeamContextState::default()).expect("first");
        assert!(
            backend
                .calls()
                .iter()
                .any(|call| call.args.first().map(String::as_str) == Some("set-option")),
            "first teammate inside tmux turns border status on"
        );

        let backend2 = Arc::new(super::RecordingBackend::new("tmux", true));
        backend2
            .create_teammate_pane_in_swarm_view("other", "blue")
            .expect("pre-created pane so this is not first");
        let context2 = isolated_context(store.clone(), backend2.clone(), "s", "/repo");
        let mut second = input();
        second.name = "docs".to_owned();
        handle_spawn_splitpane(&second, &context2, &TeamContextState::default()).expect("second");
        assert!(
            !backend2
                .calls()
                .iter()
                .any(|call| call.args.first().map(String::as_str) == Some("set-option")),
            "only the first teammate enables it: {:?}",
            backend2.calls()
        );
    }

    #[test]
    fn outside_tmux_uses_the_swarm_socket_and_swarm_names() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", false));
        let context = isolated_context(store, backend.clone(), "s", "/repo");
        let outcome = handle_spawn_splitpane(&input(), &context, &TeamContextState::default())
            .expect("spawn");
        assert_eq!(outcome.output.tmux_session_name, SWARM_SESSION_NAME);
        assert_eq!(outcome.output.tmux_window_name, "swarm-view");
        // Outside the user's tmux the command goes to the swarm socket, so the
        // recorded vector is prefixed with `-L` (`runTmuxInSwarm`).
        assert!(sent_used_swarm_socket(&backend), "{:?}", backend.calls());
    }

    #[test]
    fn spawn_without_a_team_file_sends_the_command_then_rolls_back_the_pane_and_task() {
        // Order matters: legacy creates the pane and sends the command BEFORE
        // checking the team file (spawnMultiAgent.ts:444 vs :489-494). A fix that
        // reorders these would silently change observable behaviour, so the
        // current order is pinned. The failed spawn must still undo the live
        // side effects: leaving them behind strands an unaddressable pane and a
        // `running` task that can never settle.
        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store, backend.clone(), "s", "/repo");
        let error = handle_spawn_splitpane(&input(), &context, &TeamContextState::default())
            .expect_err("must throw");
        assert_eq!(
            error.to_string(),
            "Team \"alpha\" does not exist. Call spawnTeam first to create the team."
        );
        assert!(
            backend
                .calls()
                .iter()
                .any(|call| call.args.first().map(String::as_str) == Some("send-keys")),
            "the pane command was already sent: {:?}",
            backend.calls()
        );
        assert!(
            backend.calls().iter().any(|call| {
                call.args.iter().any(|arg| arg == "kill-pane")
                    && call.args.last().map(String::as_str) == Some("%1")
            }),
            "the failed spawn must kill the pane it created: {:?}",
            backend.calls()
        );
        assert!(
            list_teammate_tasks().is_empty(),
            "the failed spawn must unregister its task"
        );
    }

    #[test]
    fn failed_in_process_spawn_unregisters_its_task() {
        let _registry = registry_guard();
        clear_task_registry();
        let (_dir, store) = store();
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store, backend, "s", "/repo");

        let error = handle_spawn_in_process(&input(), &context, &TeamContextState::default())
            .expect_err("the missing team file must fail the spawn");
        assert_eq!(
            error.to_string(),
            "Team \"alpha\" does not exist. Call spawnTeam first to create the team."
        );
        assert!(
            list_teammate_tasks().is_empty(),
            "an in-process runtime registered before the team write must be rolled back"
        );
    }

    #[test]
    fn validation_errors_are_legacy_messages_in_legacy_order() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store, backend, "s", "/repo");

        // Empty prompt -> the name/prompt error, which precedes the team check.
        let missing_prompt = SpawnInput {
            name: "tester".to_owned(),
            prompt: String::new(),
            team_name: Some("alpha".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            handle_spawn_splitpane(&missing_prompt, &context, &TeamContextState::default())
                .expect_err("throws")
                .to_string(),
            "name and prompt are required for spawn operation"
        );
        let missing_name = SpawnInput {
            name: String::new(),
            prompt: "p".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            handle_spawn_in_process(&missing_name, &context, &TeamContextState::default())
                .expect_err("throws")
                .to_string(),
            "name and prompt are required for spawn operation"
        );
        // No team name anywhere.
        let no_team = SpawnInput {
            name: "tester".to_owned(),
            prompt: "p".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            handle_spawn_separate_window(&no_team, &context, &TeamContextState::default())
                .expect_err("throws")
                .to_string(),
            "team_name is required for spawn operation. Either provide team_name in input or call spawnTeam first to establish team context."
        );
    }

    #[test]
    fn separate_window_ensures_the_session_then_sends_keys() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", false));
        let context = isolated_context(store.clone(), backend.clone(), "sess-9", "/work");
        let outcome =
            handle_spawn_separate_window(&input(), &context, &TeamContextState::default())
                .expect("spawn");
        let calls = backend.calls();
        let programs: Vec<Vec<&str>> = calls
            .iter()
            .map(|call| call.args.iter().map(String::as_str).collect::<Vec<_>>())
            .collect();
        // has-session, then new-session (it did not exist), then new-window,
        // then send-keys — in that order.
        assert_eq!(programs[0], vec!["has-session", "-t", SWARM_SESSION_NAME]);
        assert_eq!(
            programs[1],
            vec!["new-session", "-d", "-s", SWARM_SESSION_NAME]
        );
        assert_eq!(
            programs[2],
            vec![
                "new-window",
                "-t",
                SWARM_SESSION_NAME,
                "-n",
                "teammate-tester",
                "-P",
                "-F",
                "#{pane_id}"
            ]
        );
        assert_eq!(programs[3][0], "send-keys");
        assert_eq!(
            programs[3][2],
            format!("{SWARM_SESSION_NAME}:teammate-tester")
        );

        assert_eq!(outcome.output.is_splitpane, Some(false));
        assert_eq!(outcome.output.tmux_window_name, "teammate-tester");
        // "Separate window spawns are always outside tmux" -> backendType tmux.
        let file = store.read_team_file("alpha").expect("read");
        assert_eq!(file.members[1].backend_type.as_deref(), Some("tmux"));
        assert_eq!(file.members[1].tmux_pane_id, "%1");
        // The prompt still arrives by mailbox here (unlike in-process).
        assert_eq!(store.read_mailbox("tester", "alpha").len(), 1);
    }

    #[test]
    fn separate_window_session_already_exists_skips_new_session() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", false));
        // Pre-create the session so has-session reports true.
        backend
            .new_session(SWARM_SESSION_NAME)
            .expect("pre-create")
            .expect("no failure armed");
        let context = isolated_context(store, backend.clone(), "s", "/w");
        handle_spawn_separate_window(&input(), &context, &TeamContextState::default())
            .expect("spawn");
        let session_creations = backend
            .calls()
            .iter()
            .filter(|call| call.args.first().map(String::as_str) == Some("new-session"))
            .count();
        assert_eq!(session_creations, 1, "the existing session is reused");
    }

    #[test]
    fn tmux_failures_carry_the_legacy_error_texts() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");

        let backend = Arc::new(super::RecordingBackend::with_failures(
            "tmux",
            false,
            Some("no server running"),
            None,
            None,
        ));
        let context = isolated_context(store.clone(), backend, "s", "/w");
        assert_eq!(
            handle_spawn_separate_window(&input(), &context, &TeamContextState::default())
                .expect_err("fails")
                .to_string(),
            "Failed to create tmux session 'claude-swarm': no server running"
        );

        let backend = Arc::new(super::RecordingBackend::with_failures(
            "tmux",
            false,
            None,
            Some("duplicate window"),
            None,
        ));
        let context = isolated_context(store.clone(), backend, "s", "/w");
        assert_eq!(
            handle_spawn_separate_window(&input(), &context, &TeamContextState::default())
                .expect_err("fails")
                .to_string(),
            "Failed to create tmux window: duplicate window"
        );

        let backend = Arc::new(super::RecordingBackend::with_failures(
            "tmux",
            false,
            None,
            None,
            Some("no pane"),
        ));
        let context = isolated_context(store.clone(), backend, "s", "/w");
        assert_eq!(
            handle_spawn_separate_window(&input(), &context, &TeamContextState::default())
                .expect_err("fails")
                .to_string(),
            "Failed to send command to tmux window: no pane"
        );

        // Empty stderr -> legacy's 'Unknown error' placeholder.
        let backend = Arc::new(super::RecordingBackend::with_failures(
            "tmux",
            false,
            Some(""),
            None,
            None,
        ));
        let context = isolated_context(store, backend, "s", "/w");
        assert_eq!(
            handle_spawn_separate_window(&input(), &context, &TeamContextState::default())
                .expect_err("fails")
                .to_string(),
            "Failed to create tmux session 'claude-swarm': Unknown error"
        );
    }

    #[test]
    fn in_process_spawn_wires_the_runner_and_skips_the_mailbox() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend.clone(), "sess-1", "/repo");
        let outcome = handle_spawn_in_process(&input(), &context, &TeamContextState::default())
            .expect("spawn");

        assert_eq!(outcome.output.tmux_session_name, "in-process");
        assert_eq!(outcome.output.tmux_pane_id, "in-process");
        assert_eq!(outcome.output.is_splitpane, Some(false));
        // Nothing was sent to a pane.
        assert!(
            !backend
                .calls()
                .iter()
                .any(|call| call.args.first().map(String::as_str) == Some("send-keys"))
        );
        // And the prompt was NOT mailed (`:1011-1014`).
        assert!(store.read_mailbox("tester", "alpha").is_empty());
        let config = outcome.runner_config.expect("runner config");
        assert_eq!(config.identity.agent_id, "tester@alpha");
        assert_eq!(config.identity.agent_name, "tester");
        assert_eq!(config.identity.parent_session_id, "sess-1");
        assert_eq!(
            config.task_id,
            outcome.registered_task.expect("task").task_id
        );
        assert_eq!(config.prompt, "write the tests");
        assert_eq!(config.model, None);
        assert!(config.task_id.starts_with('t'));

        // The leader is auto-registered because there was no leadAgentId.
        assert_eq!(
            outcome.context.lead_agent_id.as_deref(),
            Some("team-lead@alpha")
        );
        assert!(outcome.context.teammates.contains_key("team-lead@alpha"));
        let leader = &outcome.context.teammates["team-lead@alpha"];
        assert_eq!(leader.tmux_pane_id, "leader");
        assert_eq!(leader.name, "team-lead");
        assert_eq!(leader.agent_type.as_deref(), Some(TEAM_LEAD_NAME));
        // The leader's colour is taken AFTER the teammate's, so it is blue when
        // the teammate got red (`:955` runs after `:874`).
        assert_eq!(leader.color, "blue");
        assert_eq!(outcome.context.teammates["tester@alpha"].color, "red");
    }

    #[test]
    fn in_process_spawn_keeps_an_existing_leader() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store, backend, "sess-1", "/repo");
        let existing = TeamContextState {
            team_name: Some("alpha".to_owned()),
            team_file_path: Some("/cfg/teams/alpha/config.json".to_owned()),
            lead_agent_id: Some("team-lead@alpha".to_owned()),
            teammates: BTreeMap::new(),
        };
        let outcome = handle_spawn_in_process(&input(), &context, &existing).expect("spawn");
        assert_eq!(
            outcome.context.team_file_path.as_deref(),
            Some("/cfg/teams/alpha/config.json"),
            "the ?? fallbacks preserve what is already there"
        );
        assert!(
            !outcome.context.teammates.contains_key("team-lead@alpha"),
            "no duplicate leader"
        );
    }

    #[test]
    fn plan_mode_required_and_agent_type_reach_the_command() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend.clone(), "s", "/repo");
        let mut input = input();
        input.plan_mode_required = Some(true);
        input.agent_type = Some("researcher".to_owned());
        input.model = Some("inherit".to_owned());
        input.cwd = Some("/tmp".to_owned());
        let outcome =
            handle_spawn_splitpane(&input, &context, &TeamContextState::default()).expect("spawn");
        let command = sent_command(&backend);
        assert!(command.contains("--plan-mode-required"), "{command}");
        assert!(command.contains("--agent-type researcher"), "{command}");
        assert_eq!(outcome.output.model, None);
        assert!(!command.contains("--model"), "{command}");
        assert!(command.starts_with("cd /tmp && "), "{command}");
        assert_eq!(outcome.output.plan_mode_required, Some(true));
        let task = outcome.registered_task.expect("task");
        assert_eq!(task.permission_mode, "plan", "planModeRequired -> 'plan'");
        let file = store.read_team_file("alpha").expect("read");
        assert_eq!(file.members[1].plan_mode_required, Some(true));
    }

    #[test]
    fn dispatcher_routes_in_process_before_any_backend_work() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend.clone(), "s", "/repo");
        let availability = BackendAvailability {
            is_non_interactive: true,
            teammate_mode: "tmux".to_owned(),
            pane_backend_available: true,
            ..Default::default()
        };
        let outcome = handle_spawn(
            &input(),
            &context,
            &TeamContextState::default(),
            &availability,
            None,
        )
        .expect("in-process");
        assert_eq!(outcome.output.tmux_pane_id, "in-process");
        assert!(backend.calls().is_empty(), "no tmux call at all");
    }

    #[test]
    fn dispatcher_falls_back_only_in_auto_mode() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", false));
        let context = isolated_context(store.clone(), backend, "s", "/repo");
        // auto + no pane backend -> silent in-process fallback (`:1059-1068`).
        let auto = BackendAvailability {
            teammate_mode: "auto".to_owned(),
            pane_backend_available: false,
            ..Default::default()
        };
        let outcome = handle_spawn(
            &input(),
            &context,
            &TeamContextState::default(),
            &auto,
            None,
        )
        .expect("falls back");
        assert_eq!(outcome.output.tmux_session_name, "in-process");

        // explicit tmux + no pane backend -> the error propagates (`:1059`).
        let backend = Arc::new(super::RecordingBackend::new("tmux", false));
        let context = isolated_context(store, backend, "s", "/repo");
        let explicit = BackendAvailability {
            teammate_mode: "tmux".to_owned(),
            pane_backend_available: false,
            ..Default::default()
        };
        let error = handle_spawn(
            &input(),
            &context,
            &TeamContextState::default(),
            &explicit,
            None,
        )
        .expect_err("propagates");
        assert!(
            error.to_string().contains("tmux"),
            "the install instructions surface: {error}"
        );
    }

    #[test]
    fn it2_cancellation_propagates_and_choices_re_detect() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", false));
        let context = isolated_context(store.clone(), backend.clone(), "s", "/repo");
        let availability = BackendAvailability {
            teammate_mode: "auto".to_owned(),
            in_iterm2: true,
            pane_backend_available: true,
            pane_backend_type: Some("tmux".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            handle_spawn(
                &input(),
                &context,
                &TeamContextState::default(),
                &availability,
                Some(It2Choice::Cancelled),
            )
            .expect_err("cancelled")
            .to_string(),
            "Teammate spawn cancelled - iTerm2 setup required"
        );
        // A no-prompt spawn (setToolJSX absent in legacy) proceeds on tmux.
        let outcome = handle_spawn(
            &input(),
            &context,
            &TeamContextState::default(),
            &availability,
            None,
        )
        .expect("proceeds");
        assert_eq!(outcome.output.color.as_deref(), Some("red"));
        // Installed/UseTmux both re-detect and still spawn.
        //
        // Each of the three spawns above names its teammate `tester`, so from
        // here the team already holds one and `generateUniqueTeammateName`
        // (`spawnMultiAgent.ts:243-262`) appends `-2`, `-3`, ... — legacy derives
        // the name from the team file, which this store has been writing all
        // along. `clear_teammate_colors()` resets the colour round-robin only;
        // it never touches membership, so the earlier assertion of the bare
        // `tester@alpha` was reading a name the fixture had already taken.
        for (index, choice) in [It2Choice::Installed, It2Choice::UseTmux]
            .into_iter()
            .enumerate()
        {
            let backend = Arc::new(super::RecordingBackend::new("tmux", false));
            let context = isolated_context(store.clone(), backend, "s", "/repo");
            let outcome = handle_spawn(
                &input(),
                &context,
                &TeamContextState::default(),
                &availability,
                Some(choice),
            )
            .unwrap_or_else(|error| panic!("{choice:?}: {error}"));
            assert_eq!(
                outcome.output.teammate_id,
                format!("tester-{}@alpha", index + 2),
                "membership grows one per spawn: {outcome:?}",
            );
        }
    }

    #[test]
    fn use_splitpane_false_selects_the_separate_window_handler() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store, backend.clone(), "s", "/repo");
        let mut input = input();
        input.use_splitpane = Some(false);
        let outcome = handle_spawn(
            &input,
            &context,
            &TeamContextState::default(),
            &pane_availability(),
            None,
        )
        .expect("separate window");
        assert_eq!(outcome.output.is_splitpane, Some(false));
        assert_eq!(outcome.output.tmux_window_name, "teammate-tester");
        // Inside tmux, the separate-window handler still uses the swarm session.
        assert_eq!(outcome.output.tmux_session_name, SWARM_SESSION_NAME);
    }

    #[test]
    fn output_json_keeps_the_literal_key_order() {
        let output = SpawnOutput {
            teammate_id: "t@a".to_owned(),
            agent_id: "t@a".to_owned(),
            agent_type: None,
            model: Some("m".to_owned()),
            name: "t".to_owned(),
            color: None,
            tmux_session_name: "current".to_owned(),
            tmux_window_name: "current".to_owned(),
            tmux_pane_id: "%1".to_owned(),
            team_name: Some("a".to_owned()),
            is_splitpane: Some(true),
            plan_mode_required: None,
        };
        assert_eq!(
            output.to_json().to_string_indent(0),
            r#"{"teammate_id":"t@a","agent_id":"t@a","model":"m","name":"t","tmux_session_name":"current","tmux_window_name":"current","tmux_pane_id":"%1","team_name":"a","is_splitpane":true}"#
        );
    }

    #[test]
    fn duplicate_names_in_the_same_team_get_the_suffix_end_to_end() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend, "s", "/repo");
        let state = TeamContextState::default();
        let first = handle_spawn_in_process(&input(), &context, &state).expect("first");
        let second = handle_spawn_in_process(
            &input(),
            &SpawnContext {
                store: store.clone(),
                ..context.clone_stateless()
            },
            &first.context,
        )
        .expect("second");
        assert_eq!(first.output.name, "tester");
        assert_eq!(second.output.name, "tester-2");
        assert_eq!(second.output.teammate_id, "tester-2@alpha");
        let file = store.read_team_file("alpha").expect("read");
        assert_eq!(file.members.len(), 3);
    }

    // -- the product entry point `AgentTool`'s teammate branch calls ----------

    /// The request `AgentTool.tsx:290-300` builds, with swarms on.
    fn agent_request(name: &str) -> super::AgentTeammateSpawnRequest {
        super::AgentTeammateSpawnRequest {
            name: name.to_owned(),
            prompt: "write the tests".to_owned(),
            team_name: Some("alpha".to_owned()),
            description: Some("write tests".to_owned()),
            agent_type: Some("general-purpose".to_owned()),
            model: None,
            mode: None,
            cwd: None,
            invoking_request_id: None,
            swarms_enabled: true,
        }
    }

    /// `AgentTool.tsx:284`'s routing condition. A plain subagent has no `name`,
    /// or a team name that `resolveTeamName` already reduced to `None` when
    /// swarms are off — both must stay off this path.
    #[test]
    fn teammate_branch_is_team_and_name_both_present() {
        assert!(super::is_teammate_spawn(Some("alpha"), Some("tester")));
        // Swarms off: `resolveTeamName` yields `None`, so no spawn even though
        // the argument said `name`.
        assert!(!super::is_teammate_spawn(None, Some("tester")));
        // `name` omitted is the ordinary subagent path (`:318` onward).
        assert!(!super::is_teammate_spawn(Some("alpha"), None));
        // Legacy's `&&` is truthiness: an empty string is falsy in both slots.
        assert!(!super::is_teammate_spawn(Some(""), Some("tester")));
        assert!(!super::is_teammate_spawn(Some("alpha"), Some("")));
        assert!(!super::is_teammate_spawn(None, None));
    }

    /// The whole branch: `name` + team reaches the spawn handler, and the result
    /// is `teammate_spawned` with legacy's keys in legacy's order.
    #[test]
    fn agent_tool_teammate_branch_returns_the_teammate_spawned_shape() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend.clone(), "sess-1", "/repo");

        let mut request = agent_request("tester");
        // A literal deployment is part of the serialized spawn receipt.
        request.model = Some("claude-test-model".to_owned());
        let spawned = super::spawn_teammate_for_agent_tool(
            &request,
            &context,
            &TeamContextState::default(),
            &pane_availability(),
        )
        .expect("spawn");

        // Legacy's `{status, prompt, ...result.data}` (`AgentTool.tsx:306-310`).
        assert_eq!(
            spawned.output.to_json().to_string_indent(0),
            r#"{"status":"teammate_spawned","prompt":"write the tests","teammate_id":"tester@alpha","agent_id":"tester@alpha","agent_type":"general-purpose","model":"claude-test-model","name":"tester","color":"red","tmux_session_name":"current","tmux_window_name":"current","tmux_pane_id":"%1","team_name":"alpha","is_splitpane":true,"plan_mode_required":false}"#
        );
        // And the text `mapToolResultToToolResultBlockParam` renders.
        assert_eq!(
            spawned.output.to_text(),
            "Spawned successfully.\nagent_id: tester@alpha\nname: tester\nteam_name: alpha\nThe agent is now running and will receive instructions via mailbox."
        );

        // The pane work happened through the injected backend, not a terminal.
        let command = sent_command(&backend);
        // `quote([teammateId])` escapes `@` (`spawnMultiAgent.ts:405`), the same
        // measured rule the sibling test at `:2482` pins.
        assert!(command.contains(r"--agent-id tester\@alpha"), "{command}");
        assert!(command.contains("--team-name alpha"), "{command}");

        // States the caller has to fold in: the team context, the registered
        // task, and no runner config (a pane teammate has no in-process loop).
        assert!(spawned.context.teammates.contains_key("tester@alpha"));
        assert!(spawned.registered_task.is_some());
        assert!(spawned.runner_config.is_none());
        let file = store.read_team_file("alpha").expect("team file");
        assert_eq!(file.members.len(), 2, "leader + the new member");
        assert_eq!(file.members[1].name, "tester");
    }

    /// The same call with swarms off: the plan gate's own sentence, and no pane,
    /// no task, no team-file write.
    #[test]
    fn teammate_branch_without_swarms_keeps_the_plan_rejection() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend.clone(), "s", "/repo");

        let mut request = agent_request("tester");
        request.swarms_enabled = false;
        // The task registry is process-global and another test may have spawned
        // a `tester@alpha` already, so the assertion is on the delta, not on the
        // registry being empty.
        let tasks_before = list_teammate_tasks().len();
        let error = super::spawn_teammate_for_agent_tool(
            &request,
            &context,
            &TeamContextState::default(),
            &pane_availability(),
        )
        .expect_err("swarms off must refuse");
        assert_eq!(error.to_string(), super::TEAMS_NOT_AVAILABLE);
        assert_eq!(
            error.to_string(),
            "Agent Teams is not yet available on your plan."
        );
        assert!(backend.calls().is_empty(), "no backend call at all");
        assert_eq!(
            list_teammate_tasks().len(),
            tasks_before,
            "a refused spawn must not register a task"
        );
        assert_eq!(
            store.read_team_file("alpha").expect("team").members.len(),
            1
        );
    }

    /// An ordinary subagent — a team name but no `name` — never reaches the
    /// spawn handler. This is the regression guard for the branch: it asserts on
    /// the routing predicate *and* on the entry point's own refusal surface, so
    /// neither a widened predicate nor a stray call can silently turn a subagent
    /// into a teammate.
    #[test]
    fn ordinary_subagent_is_not_a_teammate_spawn() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend.clone(), "s", "/repo");

        // What the tool hands the spawn entry point is a `SpawnInput` with no
        // name, because `is_teammate_spawn` said no and the subagent path ran.
        assert!(!super::is_teammate_spawn(Some("alpha"), None));

        // If a caller ignored the routing predicate and called anyway, the
        // handler's own validation is what stops it — same message legacy's
        // `spawnMultiAgent.ts:315` throws.
        let mut request = agent_request("");
        request.name = String::new();
        let error = super::spawn_teammate_for_agent_tool(
            &request,
            &context,
            &TeamContextState::default(),
            &pane_availability(),
        )
        .expect_err("a nameless request cannot spawn");
        assert_eq!(
            error.to_string(),
            "name and prompt are required for spawn operation"
        );
        assert!(backend.calls().is_empty());
    }

    /// Two spawns of the same request land on `tester` then `tester-2`, and the
    /// second is the one that claims the pane/team slot.
    #[test]
    fn agent_tool_spawn_reuses_the_unique_name_suffix() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));

        let first = super::spawn_teammate_for_agent_tool(
            &agent_request("tester"),
            &isolated_context(store.clone(), backend.clone(), "s", "/repo"),
            &TeamContextState::default(),
            &pane_availability(),
        )
        .expect("first");
        let second = super::spawn_teammate_for_agent_tool(
            &agent_request("tester"),
            &isolated_context(store.clone(), backend.clone(), "s", "/repo"),
            &first.context,
            &pane_availability(),
        )
        .expect("second");

        assert_eq!(first.output.spawn.name, "tester");
        assert_eq!(second.output.spawn.name, "tester-2");
        assert_eq!(second.output.spawn.teammate_id, "tester-2@alpha");
        let file = store.read_team_file("alpha").expect("team");
        assert_eq!(file.members.len(), 3);
        // Both descriptors carry the prompt, which is what makes the result
        // human-auditable in the pane's window title.
        assert_eq!(second.output.prompt, "write the tests");
    }

    /// A whitespace-only name is refused before any I/O. [`INVALID_TEAMMATE_NAME`]
    /// documents why this is a boundary rather than copied legacy text.
    #[test]
    fn whitespace_only_names_are_refused_before_any_side_effect() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::RecordingBackend::new("tmux", true));
        let context = isolated_context(store.clone(), backend.clone(), "s", "/repo");

        for name in ["   ", "\t", "\n "] {
            let error = super::spawn_teammate_for_agent_tool(
                &agent_request(name),
                &context,
                &TeamContextState::default(),
                &pane_availability(),
            )
            .expect_err("whitespace name must be refused");
            assert_eq!(error.to_string(), super::INVALID_TEAMMATE_NAME);
        }
        assert!(backend.calls().is_empty(), "no pane work for a bad name");
        assert_eq!(
            store.read_team_file("alpha").expect("team").members.len(),
            1
        );
        let tasks = list_teammate_tasks();
        for name in ["   ", "\t", "\n "] {
            assert!(
                !tasks.iter().any(|task| task.identity.agent_name == name),
                "no task registered for a refused name {name:?}"
            );
        }
    }

    /// `availability_from_env`'s decisions, driven by facts rather than the
    /// process, are the ones `isInProcessEnabled` already documents. This pins
    /// the *collection* half: which env var maps to which field.
    #[test]
    fn availability_facts_map_to_the_registry_fields() {
        // Inside tmux, auto mode: a pane backend, not in-process.
        let tmux = super::availability_from_facts(
            None,
            false,
            Some("/tmp/tmux-1000/default,123,0"),
            None,
            None,
            Some("tmux"),
        );
        assert!(tmux.inside_tmux);
        assert!(!tmux.in_iterm2);
        assert_eq!(tmux.teammate_mode, "auto", "unset mode is 'auto'");
        assert!(!is_in_process_enabled(&tmux));

        // iTerm2, detected by TERM_PROGRAM or by ITERM_SESSION_ID.
        for (term, session) in [(Some("iTerm.app"), None), (None, Some("w0t0p0"))] {
            let iterm =
                super::availability_from_facts(None, false, None, term, session, Some("iterm2"));
            assert!(iterm.in_iterm2, "{term:?}/{session:?}");
            assert!(!iterm.inside_tmux);
        }

        // Neither terminal, auto mode: in-process (`registry.ts:380-382`).
        let bare = super::availability_from_facts(None, false, None, None, None, None);
        assert!(is_in_process_enabled(&bare));
        assert_eq!(get_resolved_teammate_mode(&bare), "in-process");

        // A non-interactive session forces in-process regardless of terminal.
        let non_interactive = super::availability_from_facts(
            Some("tmux"),
            true,
            Some("/tmp/tmux"),
            None,
            None,
            Some("tmux"),
        );
        assert!(is_in_process_enabled(&non_interactive));

        // An empty TMUX value is not "inside tmux" (`detection.ts:37`'s `!!`).
        let empty_tmux = super::availability_from_facts(None, false, Some(""), None, None, None);
        assert!(!empty_tmux.inside_tmux);
    }

    /// The production path with no ported pane backend: auto mode falls back to
    /// in-process, and the entry point still answers a complete
    /// `teammate_spawned` — no terminal required, which is how this build
    /// actually runs.
    #[test]
    fn spawn_teammate_for_agent_tool_works_without_a_pane_backend() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let backend = Arc::new(super::UnavailablePaneBackend::new(
            "no pane backend in this build",
        ));
        let context = isolated_context(store.clone(), backend, "sess-x", "/repo");
        // Non-interactive forces in-process (`registry.ts:351-353`), which is the
        // one branch that cannot depend on what terminal the test host has.
        let availability = super::availability_from_facts(None, true, None, None, None, None);

        let spawned = super::spawn_teammate_for_agent_tool(
            &agent_request("tester"),
            &context,
            &TeamContextState::default(),
            &availability,
        )
        .expect("in-process fallback spawns");

        assert_eq!(spawned.output.spawn.tmux_pane_id, "in-process");
        assert_eq!(spawned.output.spawn.tmux_session_name, "in-process");
        assert!(
            spawned.runner_config.is_some(),
            "an in-process teammate hands the caller a runner config"
        );
        assert_eq!(
            spawned
                .registered_task
                .as_ref()
                .expect("registered")
                .task_type,
            "in_process_teammate"
        );
        // `:1011-1014` — no mailbox for the in-process mode.
        assert!(store.read_mailbox("tester", "alpha").is_empty());
        assert_eq!(
            store.read_team_file("alpha").expect("team").members.len(),
            2
        );
    }

    /// The object-safe seam the tool layer depends on: one call through
    /// `Arc<dyn TeammateSpawner>` produces the same result as the free function,
    /// so the patch in `agent_tool.rs` adds no behaviour of its own.
    #[test]
    fn the_spawner_trait_is_what_the_tool_layer_calls() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let spawner = Arc::new(super::SessionTeammateSpawner {
            store: store.clone(),
            backend: Arc::new(super::RecordingBackend::new("tmux", true)),
            session_id: "sess-1".to_owned(),
            cwd: "/repo".to_owned(),
            leader_model: None,
            teammate_default_model: super::super::teammate::TeammateDefaultModel::Unset,
            inheritance: super::super::teammate::SpawnInheritance::default(),
            // Auto mode + inside tmux: the pane path (`registry.ts:380-382`),
            // so the command really is built and the mode resolves to tmux.
            teammate_mode: "auto".to_owned(),
            is_non_interactive: false,
            inside_tmux: true,
            in_iterm2: false,
            pane_backend_type: Some("tmux".to_owned()),
        });
        let handle: Arc<dyn super::TeammateSpawner> = spawner.clone();
        assert_eq!(handle.resolved_mode(), "tmux");

        let spawned = handle
            .spawn(&agent_request("tester"), &TeamContextState::default())
            .expect("spawn");
        assert_eq!(spawned.output.spawn.name, "tester");
        assert_eq!(spawned.output.spawn.tmux_pane_id, "%1");
        assert!(spawned.runner_config.is_none(), "a pane teammate");

        // The same call through the free function agrees with the trait.
        let direct = super::spawn_teammate_for_agent_tool(
            &agent_request("tester-2"),
            &spawner.spawn_context(),
            &TeamContextState::default(),
            &spawner.availability(),
        )
        .expect("direct");
        assert_eq!(direct.output.spawn.name, "tester-2");
        assert_eq!(
            spawner.availability().teammate_mode,
            "auto",
            "the snapshot value rides through"
        );
    }

    /// Explicit `tmux` mode with no backend surfaces the install instructions
    /// instead of pretending to have spawned (`spawnMultiAgent.ts:1059-1061`).
    #[test]
    fn explicit_tmux_without_a_backend_surfaces_the_install_instructions() {
        let (_dir, store) = store();
        seed_team(&store, "alpha");
        let context = isolated_context(
            store,
            Arc::new(super::UnavailablePaneBackend::new("tmux missing")),
            "s",
            "/repo",
        );
        let availability =
            super::availability_from_facts(Some("tmux"), false, None, None, None, None);
        let error = super::spawn_teammate_for_agent_tool(
            &agent_request("tester"),
            &context,
            &TeamContextState::default(),
            &availability,
        )
        .expect_err("explicit tmux must not fall back");
        assert!(
            error.to_string().contains("No pane backend available"),
            "{error}"
        );
    }
}
