//! Teammate identity, model resolution, spawn-inheritance builders and the
//! initialization addendum: `src/utils/swarm/teammateModel.ts` (9),
//! `teammateLayoutManager.ts` (96), `teammateInit.ts` (116), `spawnUtils.ts`
//! (132) and `src/utils/teammate.ts` / `teammateContext.ts` as they are needed
//! by the spawn and runner paths.
//!
//! ## Two look-alike flag builders, deliberately
//!
//! Legacy has *two* `buildInheritedCliFlags` with different bodies:
//!
//! * `spawnUtils.ts:38-89` — pushes `--teammate-mode <mode>`, has no `auto`
//!   permission-mode branch.
//! * `spawnMultiAgent.ts:208-260` — has the `auto` branch (`:226-231`), does
//!   **not** push `--teammate-mode`.
//!
//! `handleSpawnSplitPane`/`handleSpawnSeparateWindow` call the local one
//! (`spawnMultiAgent.ts:418`, `:625`), so a teammate spawned through the pane
//! path gets `--permission-mode auto` but no `--teammate-mode`. Both are ported
//! as separate functions; collapsing them would change what a spawned teammate
//! inherits.

use super::state::{Clock, MailboxEntry, SwarmStore, TeamFile, iso_from_millis, wall_clock};
use super::{Json, is_env_truthy, shell_quote_arg};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

// ---------------------------------------------------------------------------
// identity — src/utils/teammate.ts + teammateContext.ts
// ---------------------------------------------------------------------------

/// `TeammateContext` (`src/utils/teammateContext.ts`), the record
/// `createTeammateContext` builds and `runWithTeammateContext` puts in
/// AsyncLocalStorage.
///
/// Rust has no per-async-frame storage in this build, so an *in-process*
/// teammate's identity is carried explicitly on the runner config
/// ([`crate::swarm::runner::RunnerIdentity`]) and this module's process-global
/// stands in for the "one teammate per process" case a tmux-spawned teammate
/// actually is. Every reader below follows legacy's priority order:
/// in-process context, then the CLI-arg context, then the environment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TeammateContext {
    pub agent_id: String,
    pub agent_name: String,
    pub team_name: String,
    pub color: String,
    pub plan_mode_required: bool,
    pub parent_session_id: String,
}

/// `dynamicTeamContext` (`teammate.ts:44-51`), set from CLI args in `main.tsx`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DynamicTeamContext {
    pub agent_id: String,
    pub agent_name: String,
    pub team_name: String,
    pub color: String,
    pub plan_mode_required: bool,
    pub parent_session_id: String,
}

fn dynamic_context() -> &'static Mutex<Option<DynamicTeamContext>> {
    static CTX: OnceLock<Mutex<Option<DynamicTeamContext>>> = OnceLock::new();
    CTX.get_or_init(|| Mutex::new(None))
}

fn in_process_context() -> &'static Mutex<Option<TeammateContext>> {
    static CTX: OnceLock<Mutex<Option<TeammateContext>>> = OnceLock::new();
    CTX.get_or_init(|| Mutex::new(None))
}

fn snapshot<T: Clone>(slot: &Mutex<Option<T>>) -> Option<T> {
    // A poisoned identity lock must not panic a reader: the stored value is
    // still the last complete context, and every writer below replaces the
    // whole Option under this same lock. Recover the guard instead.
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// `setDynamicTeamContext` (`teammate.ts:56-67`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn set_dynamic_team_context(context: Option<DynamicTeamContext>) {
    let mut guard = dynamic_context()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = context;
}

/// `clearDynamicTeamContext` (`teammate.ts:72-74`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn clear_dynamic_team_context() {
    set_dynamic_team_context(None);
}

/// `getDynamicTeamContext` (`teammate.ts:79-81`).
pub fn get_dynamic_team_context() -> Option<DynamicTeamContext> {
    snapshot(dynamic_context())
}

/// `createTeammateContext` + the AsyncLocalStorage store
/// (`teammateContext.ts`); the runner installs it around a teammate's turn and
/// clears it after.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn set_in_process_teammate_context(context: Option<TeammateContext>) {
    let mut guard = in_process_context()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = context;
}

/// `getTeammateContext()` (`teammateContext.ts`).
pub fn get_in_process_teammate_context() -> Option<TeammateContext> {
    snapshot(in_process_context())
}

/// `isInProcessTeammate()` (`teammateContext.ts`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_in_process_teammate() -> bool {
    get_in_process_teammate_context().is_some()
}

/// Environment reader shared by the fallbacks below. Legacy treats an empty
/// string as absent for `process.env[X]` truthiness checks but not for
/// `getTeamName()`; the identity types in this tree
/// (`tools/team.rs::TeamIdentity::from_env`) trim and drop empties, so this
/// matches them.
fn env_or_empty(name: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_default()
}

/// `getAgentId()` (`teammate.ts:88-92`) with the environment fallback a
/// process-based teammate gets when the orchestrator has not yet installed the
/// CLI-arg context.
pub fn get_agent_id() -> String {
    if let Some(context) = get_in_process_teammate_context() {
        return context.agent_id;
    }
    if let Some(context) = get_dynamic_team_context() {
        return context.agent_id;
    }
    env_or_empty(super::AGENT_ID_ENV_VAR)
}

/// `getAgentName()` (`teammate.ts:98-102`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_agent_name() -> String {
    if let Some(context) = get_in_process_teammate_context() {
        return context.agent_name;
    }
    if let Some(context) = get_dynamic_team_context() {
        return context.agent_name;
    }
    env_or_empty(super::AGENT_NAME_ENV_VAR)
}

/// `getTeamName(teamContext?)` (`teammate.ts:111-118`). `fallback` is
/// `AppState.teamContext.teamName`, the last priority.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_team_name(fallback: Option<&str>) -> String {
    if let Some(context) = get_in_process_teammate_context() {
        return context.team_name;
    }
    if let Some(context) = get_dynamic_team_context() {
        if !context.team_name.is_empty() {
            return context.team_name;
        }
    }
    if let Some(fallback) = fallback {
        return fallback.to_owned();
    }
    env_or_empty(super::TEAM_NAME_ENV_VAR)
}

/// `getTeammateColor()` (`teammate.ts:138-142`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_teammate_color() -> String {
    if let Some(context) = get_in_process_teammate_context() {
        return context.color;
    }
    if let Some(context) = get_dynamic_team_context() {
        return context.color;
    }
    env_or_empty(super::TEAMMATE_COLOR_ENV_VAR)
}

/// `getParentSessionId()` (`teammate.ts:34-38`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_parent_session_id() -> String {
    if let Some(context) = get_in_process_teammate_context() {
        return context.parent_session_id;
    }
    get_dynamic_team_context()
        .map(|context| context.parent_session_id)
        .unwrap_or_default()
}

/// `isTeammate()` (`teammate.ts:125-131`): an in-process context, or BOTH an
/// agent id and a team name.
///
/// The two readers are used rather than just the dynamic context because a
/// pane-spawned (out-of-process) teammate has no in-process/dynamic context at
/// all: its identity arrives as `CLAUDE_CODE_AGENT_ID` /
/// `CLAUDE_CODE_TEAM_NAME` (`spawnUtils.ts`'s identity flags become the env
/// pair), and [`get_agent_id`]/[`get_team_name`] are what see it. Checking the
/// context alone reported every process-based teammate as a non-teammate.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_teammate() -> bool {
    if is_in_process_teammate() {
        return true;
    }
    !get_agent_id().is_empty() && !get_team_name(None).is_empty()
}

/// `isPlanModeRequired()` (`teammate.ts:149-156`), whose last resort is
/// `isEnvTruthy(process.env.CLAUDE_CODE_PLAN_MODE_REQUIRED)`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_plan_mode_required() -> bool {
    if let Some(context) = get_in_process_teammate_context() {
        return context.plan_mode_required;
    }
    if let Some(context) = get_dynamic_team_context() {
        return context.plan_mode_required;
    }
    is_env_truthy(
        std::env::var(super::PLAN_MODE_REQUIRED_ENV_VAR)
            .ok()
            .as_deref(),
    )
}

/// `isTeamLead(teamContext)` (`teammate.ts:171-198`).
pub fn is_team_lead(lead_agent_id: Option<&str>) -> bool {
    let Some(lead_agent_id) = lead_agent_id.filter(|id| !id.is_empty()) else {
        return false;
    };
    let my_agent_id = get_agent_id();
    if my_agent_id == lead_agent_id {
        return true;
    }
    // Backwards compat: no agent id at all means this is the session that
    // created the team.
    my_agent_id.is_empty()
}

/// The whole identity, resolved once — what the spawn and permission paths pass
/// around instead of calling five readers.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn current_identity() -> TeammateContext {
    TeammateContext {
        agent_id: get_agent_id(),
        agent_name: get_agent_name(),
        team_name: get_team_name(None),
        color: get_teammate_color(),
        plan_mode_required: is_plan_mode_required(),
        parent_session_id: get_parent_session_id(),
    }
}

// ---------------------------------------------------------------------------
// teammateLayoutManager.ts — colour assignment
// ---------------------------------------------------------------------------

/// `teammateColorAssignments` + `colorIndex` (`teammateLayoutManager.ts:8-9`).
///
/// Legacy holds these at module scope, so a *process* has exactly one pair and
/// production must keep that: two teammates spawned by the same session have to
/// get different colours, and a respawn of the same id has to get its old one
/// (`:22-26`'s early return). That singleton is [`ColorPool::global`].
///
/// The pair is nevertheless mutable state, which is why it is behind a cloneable
/// handle instead of only behind free functions: [`super::spawn::SpawnContext`]
/// carries one, exactly as it carries an `Arc<dyn PaneBackend>`, so a test owns
/// its own round-robin rather than racing the process singleton for slot 0.
#[derive(Clone)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ColorPool {
    state: Arc<Mutex<ColorState>>,
}

impl Default for ColorPool {
    /// A fresh pool, not the process singleton — `Default` must never silently
    /// reach across threads. Production names [`ColorPool::global`] explicitly.
    fn default() -> Self {
        Self::new()
    }
}

impl ColorPool {
    /// An empty, private round-robin.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ColorState::default())),
        }
    }

    /// Legacy's module-level pair: the pool every production caller shares.
    pub fn global() -> Self {
        static POOL: OnceLock<ColorPool> = OnceLock::new();
        POOL.get_or_init(|| ColorPool {
            state: color_state_lock(),
        })
        .clone()
    }

    /// `assignTeammateColor` (`teammateLayoutManager.ts:22-33`): first call for
    /// an id wins; later calls return the stored colour, so a respawn of the
    /// same teammate keeps its pane title.
    pub fn assign(&self, teammate_id: &str) -> String {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = state.assignments.get(teammate_id) {
            return existing.clone();
        }
        let color = super::AGENT_COLORS[state.index % super::AGENT_COLORS.len()].to_owned();
        state
            .assignments
            .insert(teammate_id.to_owned(), color.clone());
        state.index += 1;
        color
    }

    /// `getTeammateColor(teammateId)` (`teammateLayoutManager.ts:38-42`).
    pub fn get(&self, teammate_id: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .assignments
            .get(teammate_id)
            .cloned()
    }

    /// `clearTeammateColors` (`teammateLayoutManager.ts:48-51`).
    pub fn clear(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.assignments.clear();
        state.index = 0;
    }
}

/// The one shared `ColorState`; [`ColorPool::global`] wraps this, and the
/// free functions below read and write it for callers with no context to pass.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn color_state_lock() -> Arc<Mutex<ColorState>> {
    static STATE: OnceLock<Arc<Mutex<ColorState>>> = OnceLock::new();
    STATE
        .get_or_init(|| Arc::new(Mutex::new(ColorState::default())))
        .clone()
}

#[derive(Default)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
struct ColorState {
    assignments: HashMap<String, String>,
    index: usize,
}

/// `assignTeammateColor` against the process-global pool. A caller that holds a
/// [`super::spawn::SpawnContext`] uses [`ColorPool::assign`] on its
/// `colors` field instead, so the assignment is scoped to that session.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn assign_teammate_color(teammate_id: &str) -> String {
    ColorPool::global().assign(teammate_id)
}

/// `getTeammateColor(teammateId)` (`teammateLayoutManager.ts:38-42`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_assigned_teammate_color(teammate_id: &str) -> Option<String> {
    ColorPool::global().get(teammate_id)
}

/// `clearTeammateColors` (`teammateLayoutManager.ts:48-51`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn clear_teammate_colors() {
    ColorPool::global().clear()
}

/// Serialize tests that touch [`ColorPool::global`], and hand the holder a
/// drained pool.
///
/// The global pool itself is correct — it is legacy's module-scope pair, and a
/// production process must share it — so this is the (b) treatment rather than
/// the (a) one: the seam for callers that *can* inject is [`ColorPool::new`], and
/// this guard is for the two tests whose whole subject is the shared singleton.
/// Draining on acquisition is what lets them assert exact palette slots ("the
/// first draw is red") without depending on which sibling ran first, which is
/// precisely the assumption that made the original assertions order-sensitive.
#[cfg(test)]
pub(crate) fn colour_guard() -> std::sync::MutexGuard<'static, ()> {
    static GUARD: OnceLock<Mutex<()>> = OnceLock::new();
    let held = GUARD
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    ColorPool::global().clear();
    held
}

// ---------------------------------------------------------------------------
// teammateModel.ts + spawnMultiAgent.ts model resolution
// ---------------------------------------------------------------------------

/// Stored forms of `teammateDefaultModel`. Missing and null both inherit.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TeammateDefaultModel {
    Unset,
    FollowLeader,
    Configured(String),
}

/// `inherit` refers to the leader's resolved deployment, not its CLI selection.
/// All other explicit deployment IDs are opaque to the team subsystem.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn resolve_teammate_model(
    input_model: Option<&str>,
    leader_model: Option<&str>,
    configured: &TeammateDefaultModel,
) -> Option<String> {
    let selection = input_model
        .filter(|id| !id.trim().is_empty())
        .or_else(|| match configured {
            TeammateDefaultModel::Configured(id) if !id.trim().is_empty() => Some(id.as_str()),
            _ => None,
        });
    match selection {
        None | Some("inherit") => leader_model.filter(|id| !id.trim().is_empty()),
        id => id,
    }
    .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// spawnUtils.ts — command and inherited-flag/env builders
// ---------------------------------------------------------------------------

/// Session state `buildInheritedCliFlags` reads out of
/// `src/bootstrap/state.ts`. Injected as a struct so the builders are pure and
/// testable, and so the orchestrator's single source of truth (parsed CLI args)
/// is explicit at the call site.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct SpawnInheritance {
    /// `getSessionBypassPermissionsMode()`.
    pub session_bypass_permissions: bool,
    /// `getFlagSettingsPath()` — `--settings`.
    pub settings_path: Option<String>,
    /// `getInlinePlugins()` — every `--plugin-dir`.
    pub inline_plugins: Vec<String>,
    /// `getChromeFlagOverride()`: `Some(true)` `--chrome`, `Some(false)`
    /// `--no-chrome`, `None` nothing.
    pub chrome_override: Option<bool>,
    /// `getTeammateModeFromSnapshot()` — `auto` | `tmux` | `in-process`.
    pub teammate_mode: Option<String>,
    /// The leader's current permission mode (`appState.toolPermissionContext.mode`).
    pub permission_mode: Option<String>,
    /// `options.planModeRequired`.
    pub plan_mode_required: bool,
}

impl Default for SpawnInheritance {
    /// Legacy's default for an unset teammate mode is `'auto'`
    /// (`teammateModeSnapshot.ts:86`).
    fn default() -> Self {
        Self {
            session_bypass_permissions: false,
            settings_path: None,
            inline_plugins: Vec::new(),
            chrome_override: None,
            teammate_mode: Some("auto".to_owned()),
            permission_mode: None,
            plan_mode_required: false,
        }
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn push_permission_mode_flags(flags: &mut Vec<String>, inheritance: &SpawnInheritance, auto: bool) {
    // `spawnUtils.ts:47-56` / `spawnMultiAgent.ts:216-231`. Plan mode wins:
    // with it set, no bypass inheritance happens at all.
    if inheritance.plan_mode_required {
        return;
    }
    let mode = inheritance.permission_mode.as_deref().unwrap_or("");
    if mode == "bypassPermissions" || inheritance.session_bypass_permissions {
        flags.push("--dangerously-skip-permissions".to_owned());
    } else if mode == "acceptEdits" {
        flags.push("--permission-mode acceptEdits".to_owned());
    } else if auto && mode == "auto" {
        // Only the spawnMultiAgent copy has this branch.
        flags.push("--permission-mode auto".to_owned());
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn push_model_flag(flags: &mut Vec<String>, model: Option<&str>) {
    if let Some(id) = model.filter(|id| !id.trim().is_empty()) {
        flags.push(format!("--model {}", shell_quote_arg(id)));
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn push_common_flags(flags: &mut Vec<String>, inheritance: &SpawnInheritance) {
    if let Some(path) = inheritance.settings_path.as_deref() {
        flags.push(format!("--settings {}", shell_quote_arg(path)));
    }
    for plugin in &inheritance.inline_plugins {
        flags.push(format!("--plugin-dir {}", shell_quote_arg(plugin)));
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn push_chrome_flag(flags: &mut Vec<String>, inheritance: &SpawnInheritance) {
    match inheritance.chrome_override {
        Some(true) => flags.push("--chrome".to_owned()),
        Some(false) => flags.push("--no-chrome".to_owned()),
        None => {}
    }
}

/// `buildInheritedCliFlags` from `spawnUtils.ts:38-89`: includes
/// `--teammate-mode`, excludes the `auto` permission branch.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_inherited_cli_flags(inheritance: &SpawnInheritance, model: Option<&str>) -> String {
    let mut flags = Vec::new();
    push_permission_mode_flags(&mut flags, inheritance, false);
    push_model_flag(&mut flags, model);
    push_common_flags(&mut flags, inheritance);
    // `:76-78` — unconditional, unlike every other flag here.
    flags.push(format!(
        "--teammate-mode {}",
        inheritance
            .teammate_mode
            .as_deref()
            .filter(|mode| !mode.is_empty())
            .unwrap_or("auto")
    ));
    push_chrome_flag(&mut flags, inheritance);
    flags.join(" ")
}

/// `buildInheritedCliFlags` from `spawnMultiAgent.ts:208-260`: includes the
/// `auto` permission branch, excludes `--teammate-mode`. This is the one the
/// pane spawn handlers use.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_spawn_inherited_cli_flags(
    inheritance: &SpawnInheritance,
    model: Option<&str>,
) -> String {
    let mut flags = Vec::new();
    push_permission_mode_flags(&mut flags, inheritance, true);
    push_common_flags(&mut flags, inheritance);
    push_chrome_flag(&mut flags, inheritance);
    push_model_flag(&mut flags, model);
    flags.join(" ")
}

/// `TEAMMATE_ENV_VARS` (`spawnUtils.ts:96-128`), in source order. Tmux may start
/// a login shell that does not inherit the parent's environment, so these are
/// forwarded explicitly. The order is load-bearing: the generated `env A=1 B=2`
/// prefix is compared in tests and appears verbatim in the pane command.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAMMATE_ENV_VARS: [&str; 19] = [
    // The pane passes identity on the CLI, but a nested child inherits these.
    "CLAUDE_CODE_AGENT_ID",
    "CLAUDE_CODE_TEAM_NAME",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_REMOTE",
    "CLAUDE_CODE_REMOTE_MEMORY_DIR",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
];

/// `buildInheritedEnvVars` (`spawnUtils.ts:135-146`), with the environment
/// injected rather than read, so the always-on pair and the filtered remainder
/// are both assertable without mutating `std::env`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_inherited_env_vars_with(env: &HashMap<String, String>) -> String {
    let mut vars = vec![
        "CLAUDECODE=1".to_owned(),
        "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1".to_owned(),
    ];
    for key in TEAMMATE_ENV_VARS {
        if let Some(value) = env.get(key) {
            // `value !== undefined && value !== ''`.
            if !value.is_empty() {
                vars.push(format!("{key}={}", shell_quote_arg(value)));
            }
        }
    }
    vars.join(" ")
}

/// [`build_inherited_env_vars_with`] against the real process environment.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_inherited_env_vars() -> String {
    let env: HashMap<String, String> = std::env::vars().collect();
    build_inherited_env_vars_with(&env)
}

/// `getTeammateCommand()` (`spawnUtils.ts:23-28` and the identical local copy at
/// `spawnMultiAgent.ts:193-198`), with the process facts injected.
///
/// * `env_override` — `CLAUDE_CODE_TEAMMATE_COMMAND`.
/// * `is_bundled` — `isInBundledMode()`.
/// * `exec_path` — `process.execPath`.
/// * `argv1` — `process.argv[1]` (the script path when not bundled).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_teammate_command(
    env_override: Option<&str>,
    is_bundled: bool,
    exec_path: &str,
    argv1: Option<&str>,
) -> String {
    if let Some(command) = env_override.filter(|value| !value.is_empty()) {
        return command.to_owned();
    }
    if is_bundled {
        return exec_path.to_owned();
    }
    argv1.unwrap_or(exec_path).to_owned()
}

/// `handleSpawnSeparateWindow`'s window name (`spawnMultiAgent.ts:577`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn teammate_window_name(sanitized_name: &str) -> String {
    format!("teammate-{}", super::state::sanitize_name(sanitized_name))
}

/// The teammate-identity CLI args `handleSpawnSplitPane` builds
/// (`spawnMultiAgent.ts:404-414`). Empty entries are dropped by legacy's
/// `.filter(Boolean)`, which is why `plan_mode_required` and `agent_type` are
/// conditional.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_teammate_identity_args(
    teammate_id: &str,
    sanitized_name: &str,
    team_name: &str,
    color: &str,
    parent_session_id: &str,
    plan_mode_required: bool,
    agent_type: Option<&str>,
) -> String {
    let parts: Vec<Option<String>> = vec![
        Some(format!("--agent-id {}", shell_quote_arg(teammate_id))),
        Some(format!("--agent-name {}", shell_quote_arg(sanitized_name))),
        Some(format!("--team-name {}", shell_quote_arg(team_name))),
        Some(format!("--agent-color {}", shell_quote_arg(color))),
        Some(format!(
            "--parent-session-id {}",
            shell_quote_arg(parent_session_id)
        )),
        plan_mode_required.then(|| "--plan-mode-required".to_owned()),
        agent_type
            .filter(|value| !value.is_empty())
            .map(|value| format!("--agent-type {}", shell_quote_arg(value))),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" ")
}

/// `handleSpawn*`'s `cd <dir> && env <vars> <binary> <args><flags>` command line
/// (`spawnMultiAgent.ts:440`, `:647`).
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_pane_spawn_command(
    working_dir: &str,
    env_vars: &str,
    binary_path: &str,
    identity_args: &str,
    inherited_flags: &str,
) -> String {
    let flags = if inherited_flags.is_empty() {
        String::new()
    } else {
        format!(" {inherited_flags}")
    };
    format!(
        "cd {} && env {} {} {}{}",
        shell_quote_arg(working_dir),
        env_vars,
        shell_quote_arg(binary_path),
        identity_args,
        flags
    )
}

// ---------------------------------------------------------------------------
// inProcessRunner.ts — the team-essential tool injection
// ---------------------------------------------------------------------------

/// The tool names `inProcessRunner.ts:982-995` always adds to a teammate's tool
/// list, in that order: `SendMessage`, `TeamCreate`, `TeamDelete`, `TaskCreate`,
/// `TaskGet`, `TaskList`, `TaskUpdate`.
///
/// So a teammate can always answer a shutdown request, message the team and move
/// tasks, even when spawned with an explicit agent tool list.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAM_ESSENTIAL_TOOLS: [&str; 7] = [
    super::state::SEND_MESSAGE_TOOL_NAME,
    super::state::TEAM_CREATE_TOOL_NAME,
    super::state::TEAM_DELETE_TOOL_NAME,
    super::state::TASK_CREATE_TOOL_NAME,
    super::state::TASK_GET_TOOL_NAME,
    super::state::TASK_LIST_TOOL_NAME,
    super::state::TASK_UPDATE_TOOL_NAME,
];

/// `['*']` — the tool list a teammate gets when it has no agent definition.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const ALL_TOOLS_WILDCARD: &str = "*";

/// `agentDefinition?.tools ? [...new Set([...tools, ...essential])] : ['*']`
/// (`inProcessRunner.ts:982-995`). `Set` keeps the FIRST occurrence, so an
/// agent that already lists `TaskUpdate` does not gain a duplicate, and the
/// essential names never displace the agent's own order.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_teammate_tools(agent_tools: Option<&[String]>) -> Vec<String> {
    let Some(agent_tools) = agent_tools else {
        return vec![ALL_TOOLS_WILDCARD.to_owned()];
    };
    let mut out: Vec<String> = Vec::with_capacity(agent_tools.len() + TEAM_ESSENTIAL_TOOLS.len());
    for name in agent_tools
        .iter()
        .map(|name| name.as_str())
        .chain(TEAM_ESSENTIAL_TOOLS.iter().copied())
    {
        if !out.iter().any(|existing| existing == name) {
            out.push(name.to_owned());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// teammateInit.ts
// ---------------------------------------------------------------------------

/// The rule content `teammateInit.ts:53-55` builds for a team-wide allowed path.
///
/// Absolute paths get an EXTRA leading slash (`/${path}/**` for
/// `path = "/repo"` yields `"//repo/**"`). That is what the source says and what
/// the permission matcher sees, so it is reproduced rather than tidied.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn team_allowed_path_rule(path: &str) -> String {
    if path.starts_with('/') {
        format!("/{path}/**")
    } else {
        format!("{path}/**")
    }
}

/// An `applyPermissionUpdate` of the shape `teammateInit.ts:63-76` feeds in:
/// `addRules`, behaviour `allow`, destination `session`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn team_allowed_path_permission_update(entry: &super::state::TeamAllowedPath) -> Json {
    // The rule must outlive the `&str` the slice borrows, so build it first.
    let rule = team_allowed_path_rule(&entry.path);
    Json::parse(
        &object_with_rules(
            "addRules",
            &[(entry.tool_name.as_str(), Some(rule.as_str()))],
            "allow",
            "session",
        )
        .to_string_indent(0),
    )
    .expect("constructed json")
}

/// What `initializeTeammateHooks` (`teammateInit.ts:28-129`) decides, without
/// touching a hook registry (that is `hooks.rs`, another lane).
///
/// `PartialEq` only, never `Eq`: `updates` is a `Vec<Json>` and the ordered model
/// compares floats with `partial_cmp` semantics (JS `===` on numbers), so a total
/// equality would be a lie the tests could exploit.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum TeammateInit {
    /// `readTeamFile` found nothing: log and return (`:37-40`).
    TeamFileMissing,
    /// This agent IS the lead: apply the team-wide paths but skip the Stop hook
    /// (`:86-91`).
    Leader {
        updates: Vec<Json>,
        lead_agent_name: String,
    },
    /// A teammate: apply the team-wide paths and register the Stop hook.
    Teammate {
        updates: Vec<Json>,
        lead_agent_name: String,
        agent_name: String,
        team_name: String,
        /// `addFunctionHook`'s failure message (`:124`).
        failure_message: String,
        /// `addFunctionHook`'s options (`:126`).
        timeout_ms: u64,
    },
}

/// `initializeTeammateHooks`' decision. `agent_id` is compared against
/// `teamFile.leadAgentId` exactly as legacy does.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn plan_teammate_init(
    team_file: Option<&TeamFile>,
    agent_id: &str,
    agent_name: &str,
    team_name: &str,
) -> TeammateInit {
    let Some(team_file) = team_file else {
        return TeammateInit::TeamFileMissing;
    };
    let updates: Vec<Json> = team_file
        .team_allowed_paths
        .iter()
        .flatten()
        .map(team_allowed_path_permission_update)
        .collect();
    let lead_agent_name = team_file.leader_name();
    if agent_id == team_file.lead_agent_id {
        return TeammateInit::Leader {
            updates,
            lead_agent_name,
        };
    }
    TeammateInit::Teammate {
        updates,
        lead_agent_name,
        agent_name: agent_name.to_owned(),
        team_name: team_name.to_owned(),
        failure_message: STOP_HOOK_FAILURE_MESSAGE.to_owned(),
        timeout_ms: STOP_HOOK_TIMEOUT_MS,
    }
}

/// `addFunctionHook`'s error text (`teammateInit.ts:124`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const STOP_HOOK_FAILURE_MESSAGE: &str = "Failed to send idle notification to team leader";

/// `addFunctionHook`'s `{ timeout: 10000 }` (`teammateInit.ts:126`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const STOP_HOOK_TIMEOUT_MS: u64 = 10_000;

/// The body of that Stop hook (`teammateInit.ts:103-123`): mark self idle in the
/// team file, then write the idle notification into the leader's inbox. The
/// summary is `getLastPeerDmSummary(messages)`, computed by the caller because it
/// needs the transcript. Returns `false` only if the mailbox write failed —
/// legacy's hook returns `true` (do not block the Stop) regardless, which is the
/// caller's job to preserve.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn run_teammate_stop_hook(
    store: &SwarmStore,
    team_name: &str,
    agent_name: &str,
    lead_agent_name: &str,
    color: Option<&str>,
    summary: Option<&str>,
) -> bool {
    run_teammate_stop_hook_at(
        &wall_clock(),
        store,
        team_name,
        agent_name,
        lead_agent_name,
        color,
        summary,
    )
}

/// The clock-injected form. Both stamps in the written entry — the payload's
/// `timestamp` and the mailbox entry's — come from the *same* reading of one
/// clock, so a test that pins it can compare the whole inbox byte-for-byte
/// instead of only field-by-field.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn run_teammate_stop_hook_at(
    clock: &Clock,
    store: &SwarmStore,
    team_name: &str,
    agent_name: &str,
    lead_agent_name: &str,
    color: Option<&str>,
    summary: Option<&str>,
) -> bool {
    // `void setMemberActive(teamName, agentName, false)` — fire and forget.
    let _ = store.set_member_active(team_name, agent_name, false);
    let millis = clock();
    let notification = crate::swarm::runner::create_idle_notification_at(
        clock,
        agent_name,
        Some("available"),
        summary,
        None,
        None,
        None,
    );
    let entry = MailboxEntry {
        from: agent_name.to_owned(),
        text: notification.to_string_indent(0),
        timestamp: iso_from_millis(millis),
        read: false,
        color: color.filter(|value| !value.is_empty()).map(str::to_owned),
        summary: None,
    };
    store
        .write_to_mailbox(lead_agent_name, &entry, team_name)
        .is_ok()
}

/// `to_pretty_string` for a compact payload — mailbox *text* is compact, the
/// inbox *file* is pretty. Named so the two are never confused at a call site.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn compact(message: &Json) -> String {
    message.to_string_indent(0)
}

/// Builds an `applyPermissionUpdate`-shaped `{type:'addRules', rules, behavior,
/// destination}` object. Shared with [`crate::swarm::runner`], which applies the
/// leader's "always allow" rules back to the leader's own context
/// (`inProcessRunner.ts:263-281`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) fn object_with_rules(
    kind: &str,
    rules: &[(&str, Option<&str>)],
    behavior: &str,
    destination: &str,
) -> Json {
    let rules = Json::Array(
        rules
            .iter()
            .map(|(tool_name, content)| {
                super::Object::new()
                    .set("toolName", *tool_name)
                    .set_some("ruleContent", *content)
                    .finish()
            })
            .collect(),
    );
    super::Object::new()
        .set("type", kind)
        .set("rules", rules)
        .set("behavior", behavior)
        .set("destination", destination)
        .finish()
}

#[cfg(test)]
mod tests {
    use super::super::state::TeamAllowedPath;
    use super::*;

    /// Identity tests must not race the process globals, and Rust runs tests in
    /// parallel threads. The readers themselves are what we pin, so each test
    /// takes this guard.
    fn identity_guard() -> std::sync::MutexGuard<'static, ()> {
        static GUARD: OnceLock<Mutex<()>> = OnceLock::new();
        GUARD
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn clear_all_identity() {
        set_in_process_teammate_context(None);
        clear_dynamic_team_context();
    }

    #[test]
    fn dynamic_context_readers_follow_the_priority_order() {
        let _serial = crate::test_support::process_env_guard();
        let _guard = identity_guard();
        let _env = crate::test_support::EnvGuard::remove(&[
            super::super::AGENT_ID_ENV_VAR,
            super::super::TEAM_NAME_ENV_VAR,
        ]);
        clear_all_identity();
        assert_eq!(get_agent_id(), env_or_empty(super::super::AGENT_ID_ENV_VAR));
        assert!(!is_teammate(), "no context means not a teammate");

        set_dynamic_team_context(Some(DynamicTeamContext {
            agent_id: "tester@alpha".to_owned(),
            agent_name: "tester".to_owned(),
            team_name: "alpha".to_owned(),
            color: "blue".to_owned(),
            plan_mode_required: true,
            parent_session_id: "sess-9".to_owned(),
        }));
        assert_eq!(get_agent_id(), "tester@alpha");
        assert_eq!(get_agent_name(), "tester");
        assert_eq!(get_team_name(Some("ignored")), "alpha");
        assert_eq!(get_teammate_color(), "blue");
        assert!(is_teammate());
        assert!(is_plan_mode_required());
        assert_eq!(get_parent_session_id(), "sess-9");

        // The in-process context wins over the dynamic one.
        set_in_process_teammate_context(Some(TeammateContext {
            agent_id: "inner@beta".to_owned(),
            agent_name: "inner".to_owned(),
            team_name: "beta".to_owned(),
            color: "cyan".to_owned(),
            plan_mode_required: false,
            parent_session_id: "sess-1".to_owned(),
        }));
        assert_eq!(get_agent_id(), "inner@beta");
        assert_eq!(get_team_name(Some("anything")), "beta");
        assert!(!is_plan_mode_required());
        assert!(is_in_process_teammate());

        clear_all_identity();
        // getTeamName falls through to the AppState fallback last.
        assert_eq!(get_team_name(Some("from-state")), "from-state");
    }

    #[test]
    fn is_teammate_requires_both_id_and_team() {
        let _serial = crate::test_support::process_env_guard();
        let _guard = identity_guard();
        let _env = crate::test_support::EnvGuard::remove(&[
            super::super::AGENT_ID_ENV_VAR,
            super::super::TEAM_NAME_ENV_VAR,
        ]);
        clear_all_identity();
        set_dynamic_team_context(Some(DynamicTeamContext {
            agent_id: "only-id".to_owned(),
            ..Default::default()
        }));
        assert!(!is_teammate(), "legacy requires BOTH agentId and teamName");
        set_dynamic_team_context(Some(DynamicTeamContext {
            agent_id: "a@t".to_owned(),
            team_name: "t".to_owned(),
            ..Default::default()
        }));
        assert!(is_teammate());
        clear_all_identity();
    }

    /// A pane-spawned teammate has no in-process or dynamic context: its
    /// identity is the `CLAUDE_CODE_AGENT_ID` / `CLAUDE_CODE_TEAM_NAME` pair
    /// forwarded by `build_inherited_env_vars`. `isTeammate()` must see that
    /// pair (legacy reads `getAgentId()`/`getTeamName()`, both of which fall
    /// back to the environment), or every out-of-process teammate is treated
    /// as the lead.
    #[test]
    fn process_spawned_identity_is_a_teammate_through_the_environment() {
        let _serial = crate::test_support::process_env_guard();
        let _identity = identity_guard();
        clear_all_identity();
        let _restore = crate::test_support::EnvGuard::new(&[
            super::super::AGENT_ID_ENV_VAR,
            super::super::TEAM_NAME_ENV_VAR,
        ]);
        unsafe {
            std::env::set_var(super::super::AGENT_ID_ENV_VAR, "tester@alpha");
            std::env::set_var(super::super::TEAM_NAME_ENV_VAR, "alpha");
        }
        assert_eq!(get_agent_id(), "tester@alpha");
        assert_eq!(get_team_name(None), "alpha");
        assert!(is_teammate());
        // Both halves are required, exactly as in the context-based path.
        unsafe { std::env::remove_var(super::super::TEAM_NAME_ENV_VAR) };
        assert!(!is_teammate());
        clear_all_identity();
    }

    #[test]
    fn team_lead_detection_matches_legacy() {
        let _serial = crate::test_support::process_env_guard();
        let _guard = identity_guard();
        let _env = crate::test_support::EnvGuard::remove(&[
            super::super::AGENT_ID_ENV_VAR,
            super::super::TEAM_NAME_ENV_VAR,
        ]);
        clear_all_identity();
        assert!(!is_team_lead(None), "no leadAgentId means not a lead");
        assert!(!is_team_lead(Some("")), "empty leadAgentId is falsy");
        // No agent id + a team context -> the original session that made the team.
        assert!(is_team_lead(Some("team-lead@alpha")));
        set_dynamic_team_context(Some(DynamicTeamContext {
            agent_id: "team-lead@alpha".to_owned(),
            team_name: "alpha".to_owned(),
            ..Default::default()
        }));
        assert!(is_team_lead(Some("team-lead@alpha")), "id match wins");
        set_dynamic_team_context(Some(DynamicTeamContext {
            agent_id: "tester@alpha".to_owned(),
            team_name: "alpha".to_owned(),
            ..Default::default()
        }));
        assert!(!is_team_lead(Some("team-lead@alpha")));
        clear_all_identity();
    }

    #[test]
    fn colours_are_assigned_round_robin_and_stick_per_id() {
        // The round-robin and the per-id stickiness are properties of `ColorPool`
        // itself, so this exercises a pool of its own. Doing it against
        // `ColorPool::global()` (the old shape, via `clear_teammate_colors()`)
        // made "first draw is red" a statement about test *order*: any sibling
        // test that assigned a colour in between cleared and re-drew the shared
        // counter. The global pool is legacy's module-scope pair and production
        // shares it on purpose — see `global_colour_pool_is_the_shared_pair`.
        let pool = ColorPool::new();
        assert_eq!(pool.assign("a"), "red");
        assert_eq!(pool.assign("b"), "blue");
        assert_eq!(pool.assign("c"), "green");
        // Repeat lookup does not advance the palette.
        assert_eq!(pool.assign("a"), "red");
        assert_eq!(pool.get("b").as_deref(), Some("blue"));
        assert!(pool.get("nope").is_none());
        // Eight colours, then it wraps.
        for id in ["d", "e", "f", "g", "h"] {
            pool.assign(id);
        }
        assert_eq!(pool.assign("i"), "red");
        pool.clear();
        assert_eq!(pool.assign("a"), "red");
        assert!(pool.get("b").is_none(), "cleared");
        // Two pools are independent: the whole point of the seam.
        let other = ColorPool::new();
        assert_eq!(other.assign("z"), "red");
        assert_eq!(
            pool.assign("z"),
            "blue",
            "`pool` already burned slot 0 on a"
        );
    }

    /// Panicking while a process-global identity/colour lock is held cannot be
    /// allowed to poison every later read: readers recover the guard and keep the
    /// last complete value.
    #[test]
    fn poisoned_identity_and_colour_locks_are_recovered() {
        // `snapshot` is generic over its slot, so poison a private one instead
        // of the process-global context and keep this test order-independent.
        let slot: Mutex<Option<String>> = Mutex::new(Some("kept".to_owned()));
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = slot.lock().expect("first lock");
            panic!("poison the lock while holding it");
        }));
        assert!(poisoned.is_err());
        assert_eq!(snapshot(&slot).as_deref(), Some("kept"));

        let pool = ColorPool::new();
        assert_eq!(pool.assign("before"), "red");
        let state = Arc::clone(&pool.state);
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = state.lock().expect("first colour lock");
            panic!("poison the colour state while holding it");
        }));
        assert!(poisoned.is_err());
        // Both a reader and a writer must survive the poisoned guard.
        assert_eq!(pool.get("before").as_deref(), Some("red"));
        assert_eq!(pool.assign("after"), "blue");
        pool.clear();
        assert_eq!(pool.get("before"), None);
    }

    #[test]
    fn global_colour_pool_is_the_shared_pair() {
        // Owns the process-global pool, which this test's subject requires; the
        // guard drains it on acquisition so `clear_teammate_colors()` at the end
        // cannot race a sibling that is mid-assertion.
        let _colour = colour_guard();
        // What the free functions owe production: one pool per process, so two
        // teammates never collide and a respawn keeps its colour. Order-sensitive
        // facts (which slot comes next) are NOT asserted here — those belong to
        // the private-pool test above, and pinning them globally is the race this
        // lane is fixing.
        let id = format!("glob-probe-{}", std::process::id());
        let first = assign_teammate_color(&id);
        assert!(
            super::super::AGENT_COLORS.contains(&first.as_str()),
            "{first} is not from the palette"
        );
        assert_eq!(
            get_assigned_teammate_color(&id).as_deref(),
            Some(first.as_str())
        );
        // A second handle to the global pool sees the same assignment: this is
        // what makes `SpawnContext::new` and a bare `assign_teammate_color` agree.
        assert_eq!(ColorPool::global().assign(&id), first);
        assert_eq!(assign_teammate_color(&id), first, "stickiness across calls");
        // Two distinct ids off the shared pool must differ while the pool is
        // under 8 members wide — legacy's guarantee, and why the pool is shared.
        let other = format!("glob-probe-{}-b", std::process::id());
        let second = ColorPool::global().assign(&other);
        assert_ne!(first, second, "two teammates, two colours");
        clear_teammate_colors();
        assert!(
            get_assigned_teammate_color(&id).is_none(),
            "clear resets the pair"
        );
    }

    #[test]
    fn no_selection_or_explicit_inherit_follows_only_the_resolved_leader() {
        use TeammateDefaultModel::{Configured, FollowLeader, Unset};
        for config in [
            Unset,
            FollowLeader,
            Configured("inherit".into()),
            Configured(" \t".into()),
        ] {
            for input in [None, Some("inherit"), Some("\t")] {
                assert_eq!(
                    resolve_teammate_model(input, Some("Lab/QA-v2"), &config).as_deref(),
                    Some("Lab/QA-v2")
                );
                for leader in [None, Some(" \t")] {
                    assert_eq!(resolve_teammate_model(input, leader, &config), None);
                }
            }
        }
        let configured = Configured("override".into());
        assert_eq!(
            resolve_teammate_model(Some("inherit"), None, &configured),
            None
        );
        assert_eq!(
            resolve_teammate_model(Some("inherit"), Some("leader"), &configured).as_deref(),
            Some("leader")
        );
    }

    #[test]
    fn explicit_requests_and_configured_ids_stay_literal() {
        for id in [
            "opus",
            "sonnet",
            "haiku",
            "fable",
            "best",
            "OpusPlan",
            "Lab/V2:blue",
        ] {
            let configured = TeammateDefaultModel::Configured(id.into());
            assert_eq!(
                resolve_teammate_model(None, Some("leader"), &configured).as_deref(),
                Some(id)
            );
            let other = TeammateDefaultModel::Configured("different deployment".into());
            assert_eq!(
                resolve_teammate_model(Some(id), Some("leader"), &other).as_deref(),
                Some(id)
            );
        }
    }

    #[test]
    fn spawn_utils_flags_include_teammate_mode_only() {
        let inheritance = SpawnInheritance {
            session_bypass_permissions: false,
            settings_path: Some("C:\\cfg\\s.json".to_owned()),
            inline_plugins: vec!["/plugins/a".to_owned()],
            chrome_override: Some(true),
            teammate_mode: Some("tmux".to_owned()),
            permission_mode: Some("acceptEdits".to_owned()),
            plan_mode_required: false,
        };
        let flags = build_inherited_cli_flags(&inheritance, Some("leader model"));
        assert!(
            flags.starts_with("--permission-mode acceptEdits "),
            "{flags}"
        );
        assert!(flags.contains("--model 'leader model'"), "{flags}");
        assert!(flags.contains("--settings 'C:\\cfg\\s.json'"), "{flags}");
        assert!(flags.contains("--plugin-dir /plugins/a"), "{flags}");
        assert!(flags.contains("--teammate-mode tmux"), "{flags}");
        assert!(flags.ends_with("--chrome"), "{flags}");

        // The spawnMultiAgent copy: no --teammate-mode, plus the auto branch.
        let auto = SpawnInheritance {
            permission_mode: Some("auto".to_owned()),
            teammate_mode: Some("auto".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            build_spawn_inherited_cli_flags(&auto, None),
            "--permission-mode auto"
        );
        assert_eq!(
            build_inherited_cli_flags(&auto, None),
            "--teammate-mode auto"
        );
    }

    #[test]
    fn plan_mode_required_suppresses_bypass_inheritance() {
        let inheritance = SpawnInheritance {
            permission_mode: Some("bypassPermissions".to_owned()),
            session_bypass_permissions: true,
            plan_mode_required: true,
            teammate_mode: Some("in-process".to_owned()),
            ..Default::default()
        };
        // No permission flag at all (`spawnUtils.ts:47-48`).
        assert_eq!(
            build_inherited_cli_flags(&inheritance, None),
            "--teammate-mode in-process"
        );
        assert_eq!(build_spawn_inherited_cli_flags(&inheritance, None), "");
    }

    #[test]
    fn bypass_wins_over_accept_edits_and_mode_order_is_checked() {
        let both = SpawnInheritance {
            permission_mode: Some("acceptEdits".to_owned()),
            session_bypass_permissions: true,
            ..Default::default()
        };
        assert_eq!(
            build_spawn_inherited_cli_flags(&both, None),
            "--dangerously-skip-permissions",
            "the session-level bypass branch comes first"
        );
        let explicit = SpawnInheritance {
            permission_mode: Some("bypassPermissions".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            build_spawn_inherited_cli_flags(&explicit, None),
            "--dangerously-skip-permissions"
        );
        // `auto` is NOT a bypass branch in the spawnUtils copy.
        let auto_only = SpawnInheritance {
            permission_mode: Some("auto".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            build_inherited_cli_flags(&auto_only, None),
            "--teammate-mode auto"
        );
    }

    #[test]
    fn chrome_override_has_three_states() {
        for (override_value, expected) in [
            (Some(true), "--chrome"),
            (Some(false), "--no-chrome"),
            (None, ""),
        ] {
            let inheritance = SpawnInheritance {
                chrome_override: override_value,
                ..Default::default()
            };
            assert_eq!(
                build_spawn_inherited_cli_flags(&inheritance, None),
                expected
            );
        }
    }

    #[test]
    fn inherited_env_vars_always_carry_the_two_flags() {
        let env = HashMap::new();
        assert_eq!(
            build_inherited_env_vars_with(&env),
            "CLAUDECODE=1 CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1"
        );
        let mut env = HashMap::new();
        env.insert("CLAUDE_CODE_USE_BEDROCK".to_owned(), "1".to_owned());
        env.insert(
            "ANTHROPIC_BASE_URL".to_owned(),
            "http://localhost:8080".to_owned(),
        );
        env.insert("HTTP_PROXY".to_owned(), "http://p:3128".to_owned());
        env.insert("NO_PROXY".to_owned(), String::new()); // empty is skipped
        env.insert("CLAUDE_CODE_NOT_A_TEAMMATE_VAR".to_owned(), "x".to_owned());
        let built = build_inherited_env_vars_with(&env);
        // Legacy wraps every value in `quote([value])` (`spawnUtils.ts:141`),
        // and shell-quote backslash-escapes `:` and `/`-adjacent specials. Probe:
        // `quote(['http://localhost:8080'])` === `http\://localhost\:8080` and
        // `quote(['http://p:3128'])` === `http\://p\:3128`, so the raw
        // `http://...` the test used to expect was never what legacy emits.
        assert_eq!(
            built,
            "CLAUDECODE=1 CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1 CLAUDE_CODE_USE_BEDROCK=1 ANTHROPIC_BASE_URL=http\\://localhost\\:8080 HTTP_PROXY=http\\://p\\:3128",
            "only the allowlist, in source order, empties skipped, values shell-quoted"
        );
        // A value with a space is quoted, since it is pasted into a shell line.
        let mut env = HashMap::new();
        env.insert("SSL_CERT_FILE".to_owned(), "/tmp/my cert.pem".to_owned());
        assert!(
            build_inherited_env_vars_with(&env).ends_with("SSL_CERT_FILE='/tmp/my cert.pem'"),
            "{}",
            build_inherited_env_vars_with(&env)
        );
        assert!(build_inherited_env_vars().starts_with("CLAUDECODE=1"));
    }

    #[test]
    fn teammate_command_prefers_env_then_bundled_then_argv() {
        assert_eq!(
            get_teammate_command(Some("/custom/bin"), true, "/exec", Some("/script")),
            "/custom/bin"
        );
        assert_eq!(
            get_teammate_command(Some(""), true, "/exec", Some("/script")),
            "/exec",
            "an empty override is falsy in legacy"
        );
        assert_eq!(get_teammate_command(None, true, "/exec", None), "/exec");
        assert_eq!(
            get_teammate_command(None, false, "/exec", Some("/script.mjs")),
            "/script.mjs"
        );
    }

    #[test]
    fn pane_flags_quote_only_the_resolved_deployment_and_preserve_other_args() {
        let inheritance = SpawnInheritance {
            settings_path: Some("/team config".into()),
            ..Default::default()
        };
        assert_eq!(
            build_spawn_inherited_cli_flags(&inheritance, Some("team model")),
            "--settings '/team config' --model 'team model'"
        );
        assert_eq!(
            build_spawn_inherited_cli_flags(&inheritance, None),
            "--settings '/team config'"
        );
    }

    #[test]
    fn identity_args_match_the_spawn_handler_shape() {
        let args = build_teammate_identity_args(
            "tester@alpha",
            "tester",
            "alpha",
            "red",
            "sess-1",
            false,
            None,
        );
        // Every value goes through `quote([...])` (`spawnMultiAgent.ts:405-409`),
        // and shell-quote escapes the '@' in `tester@alpha`. Probe:
        // `quote(['tester@alpha'])` === `tester\@alpha`, matching the
        // already-verified `shell_quote_arg` corpus in mod.rs.
        assert_eq!(
            args,
            "--agent-id tester\\@alpha --agent-name tester --team-name alpha --agent-color red --parent-session-id sess-1"
        );
        let full = build_teammate_identity_args(
            "a b@t",
            "a b",
            "t",
            "blue",
            "s",
            true,
            Some("researcher"),
        );
        assert_eq!(
            full,
            "--agent-id 'a b@t' --agent-name 'a b' --team-name t --agent-color blue --parent-session-id s --plan-mode-required --agent-type researcher"
        );
        // An empty agent_type is filtered out by `.filter(Boolean)`.
        assert!(
            !build_teammate_identity_args("i", "n", "t", "c", "s", false, Some(""))
                .contains("--agent-type")
        );
    }

    #[test]
    fn pane_spawn_command_is_the_legacy_single_line_shape() {
        let command = build_pane_spawn_command(
            "/repo work",
            "CLAUDECODE=1",
            "/bin/claude",
            "--agent-id t@a",
            "--permission-mode auto",
        );
        assert_eq!(
            command,
            "cd '/repo work' && env CLAUDECODE=1 /bin/claude --agent-id t@a --permission-mode auto"
        );
        // No inherited flags -> no trailing space (legacy's `flagsStr` ternary).
        assert_eq!(
            build_pane_spawn_command("/repo", "CLAUDECODE=1", "/bin/c", "--agent-id x", ""),
            "cd /repo && env CLAUDECODE=1 /bin/c --agent-id x"
        );
    }

    #[test]
    fn window_name_uses_the_sanitized_teammate_name() {
        assert_eq!(teammate_window_name("Researcher"), "teammate-researcher");
        assert_eq!(teammate_window_name("a b"), "teammate-a-b");
    }

    #[test]
    fn team_essential_tools_are_deduped_and_appended() {
        let plain = build_teammate_tools(None);
        assert_eq!(plain, vec![ALL_TOOLS_WILDCARD.to_owned()]);

        let agent = vec!["Bash".to_owned(), "Read".to_owned()];
        let tools = build_teammate_tools(Some(&agent));
        assert_eq!(
            tools,
            vec![
                "Bash",
                "Read",
                "SendMessage",
                "TeamCreate",
                "TeamDelete",
                "TaskCreate",
                "TaskGet",
                "TaskList",
                "TaskUpdate"
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
        );

        // A name the agent already lists keeps the FIRST position (Set semantics).
        let overlap = vec!["TaskUpdate".to_owned(), "Bash".to_owned()];
        let tools = build_teammate_tools(Some(&overlap));
        assert_eq!(tools[0], "TaskUpdate");
        assert_eq!(
            tools.iter().filter(|name| **name == "TaskUpdate").count(),
            1,
            "Set dedupes: {tools:?}"
        );
        assert!(!tools.contains(&"Read".to_owned()));
    }

    #[test]
    fn absolute_team_allowed_paths_get_the_double_slash_quirk() {
        // `teammateInit.ts:53-55` prepends another '/' for absolute paths.
        assert_eq!(team_allowed_path_rule("/repo/src"), "//repo/src/**");
        assert_eq!(team_allowed_path_rule("relative/dir"), "relative/dir/**");
        assert_eq!(team_allowed_path_rule(""), "/**");
    }

    #[test]
    fn permission_update_shape_is_what_apply_permission_update_takes() {
        let update = team_allowed_path_permission_update(&TeamAllowedPath {
            path: "/repo".to_owned(),
            tool_name: "Edit".to_owned(),
            added_by: "team-lead".to_owned(),
            added_at: 5,
        });
        assert_eq!(
            compact(&update),
            r#"{"type":"addRules","rules":[{"toolName":"Edit","ruleContent":"//repo/**"}],"behavior":"allow","destination":"session"}"#
        );
        // A rule without content omits the key, matching `ruleContent?`.
        let bare = object_with_rules("addRules", &[("Bash", None)], "deny", "localSettings");
        assert_eq!(
            compact(&bare),
            r#"{"type":"addRules","rules":[{"toolName":"Bash"}],"behavior":"deny","destination":"localSettings"}"#
        );
    }

    #[test]
    fn init_plan_distinguishes_leader_from_teammate() {
        use super::super::state::{TeamFile, TeamMember};
        let team_file = TeamFile {
            name: "alpha".to_owned(),
            description: None,
            created_at: 1,
            lead_agent_id: "team-lead@alpha".to_owned(),
            lead_session_id: None,
            hidden_pane_ids: None,
            team_allowed_paths: Some(vec![TeamAllowedPath {
                path: "/repo".to_owned(),
                tool_name: "Write".to_owned(),
                added_by: "team-lead".to_owned(),
                added_at: 1,
            }]),
            members: vec![TeamMember {
                agent_id: "team-lead@alpha".to_owned(),
                name: "boss".to_owned(),
                ..Default::default()
            }],
        };

        match plan_teammate_init(Some(&team_file), "team-lead@alpha", "boss", "alpha") {
            TeammateInit::Leader {
                updates,
                lead_agent_name,
            } => {
                assert_eq!(updates.len(), 1);
                assert_eq!(lead_agent_name, "boss", "leader name comes from members");
            }
            other => panic!("expected Leader, got {other:?}"),
        }
        match plan_teammate_init(Some(&team_file), "tester@alpha", "tester", "alpha") {
            TeammateInit::Teammate {
                lead_agent_name,
                failure_message,
                timeout_ms,
                ..
            } => {
                assert_eq!(lead_agent_name, "boss");
                assert_eq!(failure_message, STOP_HOOK_FAILURE_MESSAGE);
                assert_eq!(timeout_ms, 10_000);
            }
            other => panic!("expected Teammate, got {other:?}"),
        }
        assert_eq!(
            plan_teammate_init(None, "x", "x", "alpha"),
            TeammateInit::TeamFileMissing
        );
    }

    #[test]
    fn stop_hook_marks_idle_and_writes_the_notification() {
        use super::super::state::TeamMember;
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SwarmStore::new(dir.path().to_path_buf());
        store
            .write_team_file(
                "alpha",
                &TeamFile {
                    name: "alpha".to_owned(),
                    description: None,
                    created_at: 1,
                    lead_agent_id: "team-lead@alpha".to_owned(),
                    lead_session_id: None,
                    hidden_pane_ids: None,
                    team_allowed_paths: None,
                    members: vec![
                        TeamMember {
                            agent_id: "team-lead@alpha".to_owned(),
                            name: "team-lead".to_owned(),
                            ..Default::default()
                        },
                        TeamMember {
                            agent_id: "tester@alpha".to_owned(),
                            name: "tester".to_owned(),
                            is_active: Some(true),
                            ..Default::default()
                        },
                    ],
                },
            )
            .expect("seed");

        assert!(run_teammate_stop_hook(
            &store,
            "alpha",
            "tester",
            "team-lead",
            Some("red"),
            Some("[to peer] did work"),
        ));
        let team_file = store.read_team_file("alpha").expect("read");
        assert_eq!(
            team_file.members[1].is_active,
            Some(false),
            "setMemberActive(false) runs before the write"
        );
        let inbox = store.read_mailbox("team-lead", "alpha");
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].from, "tester");
        assert_eq!(inbox[0].color.as_deref(), Some("red"));
        let payload = Json::parse(&inbox[0].text).expect("json payload");
        assert_eq!(
            payload.get("type").and_then(Json::as_str),
            Some("idle_notification")
        );
        assert_eq!(
            payload.get("summary").and_then(Json::as_str),
            Some("[to peer] did work")
        );
        assert_eq!(
            payload.get("idleReason").and_then(Json::as_str),
            Some("available")
        );
        // A missing team does not break the hook; the mailbox write still lands
        // (legacy's `void setMemberActive` swallows its own failure).
        assert!(run_teammate_stop_hook(
            &store,
            "ghost",
            "x",
            "team-lead",
            None,
            None
        ));
    }
}
