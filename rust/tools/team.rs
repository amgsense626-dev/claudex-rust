//! Team and mailbox state for `TeamCreate`, `TeamDelete` and `SendMessage`.
//!
//! Ported from `src/utils/swarm/teamHelpers.ts`, `src/utils/teammateMailbox.ts`
//! and the two team tools. On-disk layout is the legacy layout, because a team
//! is shared between processes (a leader plus tmux/in-process teammates):
//!
//! * team file: `<config home>/teams/<sanitizeName(teamName)>/config.json`
//!   (pretty-printed JSON, 2-space indent)
//! * inbox file:
//!   `<config home>/teams/<sanitizePathComponent(teamName)>/inboxes/<sanitizePathComponent(agentName)>.json`
//!   — an array of `{from, text, timestamp, read, color?, summary?}`, created as
//!   `[]`, appended under an `<path>.lock` sidecar
//!
//! Note the two different sanitizers: `getTeamFilePath` uses `sanitizeName`
//! (lowercased, alnum only) while `getInboxPath` uses `sanitizePathComponent`
//! (case preserved, `-`/`_` allowed). Both are reproduced exactly, and the
//! unmodified team name is what the tools report back — legacy keeps the raw
//! name in `AppState.teamContext` and only sanitizes for the path.
use super::json_ordered::Json;
use super::ordered_json::{Object, array, to_pretty_string};
use super::task_store::{now_millis, sanitize_name, sanitize_path_component};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub const TEAM_CREATE_TOOL_NAME: &str = "TeamCreate";
pub const TEAM_DELETE_TOOL_NAME: &str = "TeamDelete";
pub const SEND_MESSAGE_TOOL_NAME: &str = "SendMessage";

/// `TEAM_LEAD_NAME` in `src/utils/swarm/constants.ts`.
pub const TEAM_LEAD_NAME: &str = "team-lead";

/// `LOCK_OPTIONS.retries` in `teammateMailbox.ts` is 10 at 5-100 ms; the same
/// budget expressed as a wall-clock deadline.
const MAILBOX_LOCK_BUDGET: Duration = Duration::from_millis(1_000);

/// Identity of this process within a team, mirroring `src/utils/teammate.ts`:
/// `CLAUDE_CODE_AGENT_NAME` / `CLAUDE_CODE_TEAM_NAME` /
/// `CLAUDE_CODE_AGENT_COLOR`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TeamIdentity {
    pub agent_name: Option<String>,
    pub agent_id: Option<String>,
    pub team_name: Option<String>,
    pub color: Option<String>,
}

impl TeamIdentity {
    /// `getAgentName()` / `getTeamName()` / `getTeammateColor()` /
    /// `getAgentId()`, read from the environment legacy reads.
    pub fn from_env() -> Self {
        let env = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        Self {
            agent_name: env("CLAUDE_CODE_AGENT_NAME"),
            agent_id: env("CLAUDE_CODE_AGENT_ID"),
            team_name: env("CLAUDE_CODE_TEAM_NAME"),
            color: env("CLAUDE_CODE_AGENT_COLOR"),
        }
    }

    /// The sender name `handleMessage`/`handleBroadcast` compute: the agent
    /// name, else `teammate` when this process is a teammate, else `team-lead`.
    pub fn sender_name(&self) -> String {
        if let Some(name) = &self.agent_name {
            return name.clone();
        }
        if self.is_teammate() {
            return "teammate".to_owned();
        }
        TEAM_LEAD_NAME.to_owned()
    }

    /// `isTeammate()` for the env-driven case: an agent id (or name) means this
    /// process was spawned as a teammate rather than leading the session.
    pub fn is_teammate(&self) -> bool {
        self.agent_id.is_some() || self.agent_name.is_some()
    }
}

/// Where team and task state lives. Same home directory as the task store, so
/// `<home>/teams/...` and `<home>/tasks/...` stay siblings as the legacy TeamCreate
/// prompt describes.
#[derive(Clone, Debug)]
pub struct TeamStore {
    home: PathBuf,
}

impl TeamStore {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// `getTeamDir`.
    pub fn team_dir(&self, team_name: &str) -> PathBuf {
        self.home.join("teams").join(sanitize_name(team_name))
    }

    /// `getTeamFilePath`.
    pub fn team_file(&self, team_name: &str) -> PathBuf {
        self.team_dir(team_name).join("config.json")
    }

    /// `getInboxPath`.
    pub fn inbox_path(&self, agent_name: &str, team_name: &str) -> PathBuf {
        self.home
            .join("teams")
            .join(sanitize_path_component(team_name))
            .join("inboxes")
            .join(format!("{}.json", sanitize_path_component(agent_name)))
    }

    /// `readTeamFile` for callers that inspect values (TeamDelete's member scan).
    /// [`TeamStore::read_team_file_json`] is the round-trip-safe variant.
    pub fn read_team_file(&self, team_name: &str) -> Option<Value> {
        let content = fs::read_to_string(self.team_file(team_name)).ok()?;
        serde_json::from_str(&content).ok()
    }

    /// `readTeamFile` through the ordered model, so a read-modify-write keeps the
    /// key order it read (Node's `JSON.parse` preserves object key order, and
    /// these files are shared with the TypeScript tree).
    pub fn read_team_file_json(&self, team_name: &str) -> Option<Json> {
        let content = fs::read_to_string(self.team_file(team_name)).ok()?;
        Json::parse(&content).ok()
    }

    pub fn team_exists(&self, team_name: &str) -> bool {
        self.team_file(team_name).is_file()
    }

    /// `writeTeamFileAsync` — mkdir -p then `JSON.stringify(teamFile, null, 2)`.
    pub fn write_team_file(&self, team_name: &str, team_file: &Json) -> Result<()> {
        let dir = self.team_dir(team_name);
        fs::create_dir_all(&dir)
            .with_context(|| format!("could not create team directory {}", dir.display()))?;
        let path = self.team_file(team_name);
        fs::write(&path, to_pretty_string(team_file))
            .with_context(|| format!("could not write team file {}", path.display()))
    }

    /// `cleanupTeamDirectories` for the parts this tree owns: remove the team
    /// directory and the team's task directory.
    ///
    /// Legacy is explicitly best-effort here — each `fs.rm(..., {recursive,
    /// force})` sits in its own try/catch, logs, and never throws — so two
    /// processes racing a `TeamDelete` both report `success: true`; the loser's
    /// target is simply already gone. The pre-`exists()` check this used to do
    /// was not equivalent: the directory can disappear between the check and
    /// `remove_dir_all`, and the resulting `NotFound`/`ENOTEMPTY` became a hard
    /// tool error where legacy reports success.
    ///
    /// Member worktrees belong to `EnterWorktree`/`ExitWorktree`; legacy only
    /// destroys a member worktree when the member recorded a `worktreePath`,
    /// which the Rust team file never writes.
    pub fn cleanup_team_directories(&self, team_name: &str) -> Result<()> {
        remove_tree(&self.team_dir(team_name));
        // `getTasksDir(sanitizeName(teamName))` — sanitizePathComponent is a
        // no-op on an already-sanitized name.
        remove_tree(
            &self
                .home
                .join("tasks")
                .join(sanitize_path_component(&sanitize_name(team_name))),
        );
        Ok(())
    }

    /// `readMailbox` — `[]` for a missing or unparsable inbox. Parsed through the
    /// ordered model so entries written by another process keep their key order
    /// when this one rewrites the file.
    pub fn read_mailbox(&self, agent_name: &str, team_name: &str) -> Vec<Json> {
        let Ok(content) = fs::read_to_string(self.inbox_path(agent_name, team_name)) else {
            return Vec::new();
        };
        match Json::parse(&content) {
            Ok(Json::Array(items)) => items,
            _ => Vec::new(),
        }
    }

    /// `writeToMailbox`: create the inbox as `[]` when absent, take the sidecar
    /// lock, re-read, append, rewrite.
    ///
    /// Legacy's failure discipline is asymmetric and load-bearing while a
    /// `TeamDelete` removes the same tree: `ensureInboxDir` runs *outside* the
    /// try block, so a directory failure propagates, while every later step
    /// (inbox creation other than `EEXIST`, lock acquisition, read, write) is
    /// caught, logged, and returns normally. `handleMessage` then still reports
    /// `Message sent to <name>'s inbox`. Reproduce exactly that: only the
    /// directory mkdir is an error here.
    pub fn write_to_mailbox(
        &self,
        recipient: &str,
        message: &MailboxMessage,
        team_name: &str,
    ) -> Result<()> {
        let path = self.inbox_path(recipient, team_name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("could not create inbox directory {}", parent.display())
            })?;
        }
        if !path.exists() {
            // Legacy writes `[]` with flag `wx`, swallows EEXIST, and logs and
            // returns on anything else.
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    use std::io::Write;
                    let _ = file.write_all(b"[]");
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Ok(()),
            }
        }
        // A concurrent removal can delete the inbox (and therefore the lock
        // path) between the mkdir above and this call; legacy logs that and
        // keeps the caller's success result.
        let Ok(_lock) = MailboxLock::acquire(lock_path(&path)) else {
            return Ok(());
        };
        let mut messages = self.read_mailbox(recipient, team_name);
        messages.push(message.to_json());
        let _ = fs::write(&path, to_pretty_string(&Json::Array(messages)));
        Ok(())
    }
}

/// `rm -rf` as `cleanupTeamDirectories` performs it: an absent target is
/// success, and any other failure is logged-and-continued in legacy rather
/// than turned into a tool error. Called with the already-gone directory a
/// concurrent `TeamDelete` leaves behind, this must stay a no-op.
fn remove_tree(path: &Path) {
    let _ = fs::remove_dir_all(path);
}

/// `<inbox>.json.lock` — the sidecar `writeToMailbox` passes as `lockfilePath`.
fn lock_path(inbox: &Path) -> PathBuf {
    inbox.with_extension("json.lock")
}

/// A single inbox entry (`TeammateMessage` minus `read`, which the store adds).
#[derive(Clone, Debug, PartialEq)]
pub struct MailboxMessage {
    pub from: String,
    pub text: String,
    pub timestamp: String,
    pub color: Option<String>,
    pub summary: Option<String>,
}

impl MailboxMessage {
    pub fn new(from: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            text: text.into(),
            timestamp: super::task_store::iso_timestamp(),
            color: None,
            summary: None,
        }
    }

    /// `writeToMailbox` does `{...message, read: false}`, so `read` is always the
    /// last key and the preceding order is the caller's literal. Every legacy
    /// caller builds `message` as (from, text, [summary], timestamp, [color]),
    /// which this reproduces because absent optional keys are skipped:
    ///
    /// * DM/broadcast (`handleMessage`, `handleBroadcast`): from, text, summary,
    ///   timestamp, color, read
    /// * shutdown request: from, text, timestamp, color, read
    /// * plan approval response: from, text, timestamp, read
    pub fn to_json(&self) -> Json {
        Object::new()
            .set("from", self.from.as_str())
            .set("text", self.text.as_str())
            .set_some("summary", self.summary.as_deref())
            .set("timestamp", self.timestamp.as_str())
            .set_some("color", self.color.as_deref())
            .set("read", false)
            .finish()
    }
}

struct MailboxLock {
    path: PathBuf,
}

impl MailboxLock {
    fn acquire(path: PathBuf) -> Result<Self> {
        let deadline = Instant::now() + MAILBOX_LOCK_BUDGET;
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if Instant::now() >= deadline {
                        bail!(
                            "could not lock the mailbox (stale lock): {}",
                            path.display()
                        );
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("could not lock {}", path.display()));
                }
            }
        }
    }
}

impl Drop for MailboxLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// `formatAgentId(name, team)` — `agentName@teamName`.
pub fn format_agent_id(agent_name: &str, team_name: &str) -> String {
    format!("{agent_name}@{team_name}")
}

/// `generateRequestId(type, agentId)` — `{type}-{Date.now()}@{agentId}`.
///
/// Used by [`send_structured_message`] to give a `shutdown_request` the id its
/// responder must echo (`swarm/runner.rs::is_shutdown_request` reads
/// `requestId`).
pub fn generate_request_id(request_type: &str, agent_id: &str) -> String {
    format!("{request_type}-{}@{agent_id}", now_millis())
}

/// `generateUniqueTeamName`'s collision path: `generateWordSlug()` =
/// `adjective-verb-noun` (`src/utils/words.ts:785`).
///
/// This used to carry its own three 16-entry word lists, which was not a smaller
/// version of legacy but a different feature: 16^3 = 4,096 possible names where
/// legacy has 219 x 109 x 409 = 9,763,239, so two concurrent sessions collided
/// about 2,400 times more often. It now defers to `crate::words`, which is the
/// verbatim port and is pinned index-by-index against the real legacy functions.
///
/// Draws are folded the legacy way, in `words`: one big-endian uint32 per word,
/// reduced `% len` (`src/utils/words.ts:767`), so a 4-byte draw is consumed whole
/// rather than one byte per slot. Twelve random bytes equal three `randomBytes(4)`
/// calls in distribution, so they are taken in one go and folded per slot; the
/// per-slot fallback only substitutes for a draw the OS could not provide.
fn generate_word_slug() -> String {
    let mut bytes = [0u8; 12];
    let random = getrandom::fill(&mut bytes).is_ok();
    let mut draws = [0u32; 3];
    for (index, draw) in draws.iter_mut().enumerate() {
        let slot = index * 4;
        *draw = if random {
            u32::from_be_bytes([
                bytes[slot],
                bytes[slot + 1],
                bytes[slot + 2],
                bytes[slot + 3],
            ])
        } else {
            // Deterministic stand-in for an OS entropy failure; legacy has no such
            // branch because Node's crypto does not fail here. Salted per slot so a
            // fallback still yields three distinct words.
            let mixed = (now_millis() as u32) ^ ((std::process::id() as u32) << 8) ^ (index as u32);
            mixed
        };
    }
    let mut rng = crate::words::ScriptedRng::new(&draws);
    crate::words::generate_word_slug(&mut rng)
}

/// The session state `TeamCreate`/`TeamDelete` mutate, so a later `TaskCreate`
/// lands in the team's task list and `SendMessage` resolves a team. This is the
/// Rust stand-in for `AppState.teamContext` plus the module-level
/// `leaderTeamName` in `src/utils/tasks.ts`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TeamContext {
    /// Raw (unsanitized) team name, as legacy stores it.
    pub team_name: Option<String>,
    pub team_file_path: Option<String>,
    pub lead_agent_id: Option<String>,
    /// `setLeaderTeamName`: the task list id (`sanitizeName(teamName)`) the
    /// leader writes tasks to.
    pub leader_task_list_id: Option<String>,
}

impl TeamContext {
    /// `getTaskListId()` for a process that is not an in-process teammate:
    /// `CLAUDE_CODE_TASK_LIST_ID` > teammate env team > leader team name >
    /// the caller's session id.
    pub fn resolve_task_list_id(&self, identity: &TeamIdentity, fallback: &str) -> String {
        if let Ok(value) = std::env::var("CLAUDE_CODE_TASK_LIST_ID") {
            if !value.trim().is_empty() {
                return value;
            }
        }
        identity
            .team_name
            .clone()
            .or_else(|| self.leader_task_list_id.clone())
            .unwrap_or_else(|| fallback.to_owned())
    }

    pub fn clear(&mut self) {
        *self = TeamContext::default();
    }
}

/// Node's spelling of a path on this platform: no Windows verbatim `\\?\`
/// prefix, and native separators. Legacy gets both from `path.join`/`getCwd()`,
/// which never canonicalize; the team file path and the member `cwd` are
/// persisted and reported through this so a Rust-created team diffs clean
/// against a TS-created one.
fn legacy_path_string(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        // `starts_with` keeps no borrow, so `text` can still be moved in the
        // fall-through arm (`match`/`if let` on `strip_prefix` would hold the
        // borrow across every branch).
        const UNC: &str = r"\\?\UNC\";
        const VERBATIM: &str = r"\\?\";
        let stripped = if text.starts_with(UNC) {
            format!(r"\\{}", &text[UNC.len()..])
        } else if text.starts_with(VERBATIM) {
            text[VERBATIM.len()..].to_owned()
        } else {
            text
        };
        stripped.replace('/', "\\")
    }
    #[cfg(not(windows))]
    {
        text
    }
}

fn create_team_with_model(
    store: &TeamStore,
    context: &TeamContext,
    input: &Value,
    session_id: &str,
    cwd: &Path,
    lead_model: Option<&str>,
) -> Result<TeamCreateOutcome> {
    use super::workspace::Workspace;
    let map = Workspace::validate_input(input, &["team_name"], &["description", "agent_type"])?;
    let team_name = map
        .get("team_name")
        .and_then(Value::as_str)
        .context("tool requires string team_name")?;
    if team_name.trim().is_empty() {
        // `validateInput` errorCode 9.
        bail!("team_name is required for TeamCreate");
    }
    if let Some(existing) = &context.team_name {
        bail!(
            "Already leading team \"{existing}\". A leader can only manage one team at a time. Use TeamDelete to end the current team before creating a new one."
        );
    }
    let description = map
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let agent_type = map
        .get("agent_type")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned);

    // `generateUniqueTeamName`: an existing team means a fresh slug, not an error.
    let final_team_name = if store.team_exists(team_name) {
        generate_word_slug()
    } else {
        team_name.to_owned()
    };
    let lead_agent_id = format_agent_id(TEAM_LEAD_NAME, &final_team_name);
    let lead_agent_type = agent_type.unwrap_or_else(|| TEAM_LEAD_NAME.to_owned());
    let team_file_path = store.team_file(&final_team_name);
    let now = now_millis();

    // Key order is the object literal's order in `TeamCreateTool.call`.
    let cwd_text = legacy_path_string(cwd);
    let lead = Object::new()
        .set("agentId", lead_agent_id.as_str())
        .set("name", TEAM_LEAD_NAME)
        .set("agentType", lead_agent_type.as_str())
        .set_some("model", lead_model.filter(|id| !id.trim().is_empty()))
        .set("joinedAt", now)
        .set("tmuxPaneId", "")
        .set("cwd", cwd_text.as_str())
        .set("subscriptions", Json::Array(Vec::new()));
    let team_file = Object::new()
        .set("name", final_team_name.as_str())
        .set_some("description", description.as_deref())
        .set("createdAt", now)
        .set("leadAgentId", lead_agent_id.as_str())
        .set("leadSessionId", session_id)
        .set("members", array([lead.finish()]));
    store.write_team_file(&final_team_name, &team_file.finish())?;

    let task_list_id = sanitize_name(&final_team_name);
    let reported_path = legacy_path_string(&team_file_path);
    Ok(TeamCreateOutcome {
        team_name: final_team_name.clone(),
        lead_agent_id: lead_agent_id.clone(),
        team_file_path: reported_path.clone(),
        task_list_id: task_list_id.clone(),
        context: TeamContext {
            team_name: Some(final_team_name.clone()),
            team_file_path: Some(reported_path.clone()),
            lead_agent_id: Some(lead_agent_id.clone()),
            leader_task_list_id: Some(task_list_id),
        },
        // `mapToolResultToToolResultBlockParam` JSON-stringifies the output
        // object, whose key order is the `data` literal's.
        message: Object::new()
            .set("team_name", final_team_name.as_str())
            .set("team_file_path", reported_path.as_str())
            .set("lead_agent_id", lead_agent_id.as_str())
            .to_compact_string(),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct TeamCreateOutcome {
    pub team_name: String,
    pub team_file_path: String,
    pub lead_agent_id: String,
    /// Task list id (`sanitizeName(teamName)`) the caller must reset + ensure.
    pub task_list_id: String,
    pub context: TeamContext,
    /// The `tool_result` text (a JSON string, as legacy emits).
    pub message: String,
}

/// `TeamDelete.call`. Members whose `isActive !== false` (excluding the lead)
/// block cleanup, exactly as legacy's "use requestShutdown first" gate does.
pub fn delete_team(store: &TeamStore, context: &TeamContext) -> Result<TeamDeleteOutcome> {
    let Some(team_name) = context.team_name.clone() else {
        // Legacy still clears the context and reports "nothing to clean up".
        return Ok(TeamDeleteOutcome {
            success: true,
            message: "No team name found, nothing to clean up".to_owned(),
            team_name: None,
            cleared: false,
        });
    };
    if let Some(team_file) = store.read_team_file_json(&team_name) {
        let active: Vec<String> = team_file
            .get("members")
            .and_then(Json::as_array)
            .map(|members| {
                members
                    .iter()
                    .filter_map(|member| {
                        let name = member.get("name").and_then(Json::as_str)?;
                        if name == TEAM_LEAD_NAME {
                            return None;
                        }
                        // isActive === false means idle and must not block.
                        let idle = matches!(member.get("isActive"), Some(Json::Bool(false)));
                        if idle { None } else { Some(name.to_owned()) }
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !active.is_empty() {
            return Ok(TeamDeleteOutcome {
                success: false,
                message: format!(
                    "Cannot cleanup team with {} active member(s): {}. Use requestShutdown to gracefully terminate teammates first.",
                    active.len(),
                    active.join(", ")
                ),
                team_name: Some(team_name),
                cleared: false,
            });
        }
    }
    store.cleanup_team_directories(&team_name)?;
    Ok(TeamDeleteOutcome {
        success: true,
        message: format!("Cleaned up directories and worktrees for team \"{team_name}\""),
        team_name: Some(team_name),
        cleared: true,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct TeamDeleteOutcome {
    pub success: bool,
    pub message: String,
    pub team_name: Option<String>,
    /// True when directories were removed, so the caller drops the team context
    /// and unbinds the leader task list.
    pub cleared: bool,
}

/// The output object `TeamDelete`'s `mapToolResultToToolResultBlockParam`
/// serialises: `{success, message, team_name?}`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn delete_team_output(outcome: &TeamDeleteOutcome) -> Value {
    serde_json::from_str(&delete_team_message(outcome)).unwrap_or(Value::Null)
}

/// The `tool_result` text itself: `JSON.stringify(data)` in the literal's key
/// order, with `team_name` dropped when absent.
pub fn delete_team_message(outcome: &TeamDeleteOutcome) -> String {
    Object::new()
        .set("success", outcome.success)
        .set("message", outcome.message.as_str())
        .set_some("team_name", outcome.team_name.as_deref())
        .to_compact_string()
}

/// The three definitions, schemas byte-copied from
/// `zodToJsonSchema(tool.inputSchema)` of each module.
///
/// `SendMessage` is `z.object` (not `strictObject`), so it accepts and keeps
/// extra keys; the two team tools are strict, so `TaskList`-style empty objects
/// carry `additionalProperties: false` and no `required` key.
pub fn definitions() -> Vec<super::ToolDefinition> {
    use super::ToolDefinition;
    // `shouldDefer: true` on all three legacy tools
    // (`TeamCreateTool.ts:78`, `TeamDeleteTool.ts:36`,
    // `SendMessageTool.ts:533`). Carried as `defer_loading` so
    // `LocalTools::execute_tool_search` puts them in the deferred pool.
    let mut team_create = ToolDefinition::new(
        TEAM_CREATE_TOOL_NAME,
        DESCRIPTION_CREATE,
        json!({
            "type": "object",
            "properties": {
                "team_name": {"type": "string", "description": "Name for the new team to create."},
                "description": {"type": "string", "description": "Team description/purpose."},
                "agent_type": {"type": "string", "description": "Type/role of the team lead (e.g., \"researcher\", \"test-runner\"). Used for team file and inter-agent coordination."}
            },
            "required": ["team_name"],
            "additionalProperties": false
        }),
    );
    team_create.defer_loading = true;
    let mut team_delete = ToolDefinition::new(
        TEAM_DELETE_TOOL_NAME,
        DESCRIPTION_DELETE,
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    );
    team_delete.defer_loading = true;
    let mut send_message = ToolDefinition::new(
        SEND_MESSAGE_TOOL_NAME,
        DESCRIPTION_SEND_MESSAGE,
        json!({
            "type": "object",
            "properties": {
                "to": {"type": "string", "description": "Recipient: teammate name, or \"*\" for broadcast to all teammates"},
                "summary": {"type": "string", "description": "A 5-10 word summary shown as a preview in the UI (required when message is a string)"},
                "message": {"anyOf": [
                    {"type": "string", "description": "Plain text message content"},
                    {"oneOf": [
                        {"type": "object", "properties": {"type": {"type": "string", "const": "shutdown_request"}, "reason": {"type": "string"}}, "required": ["type"], "additionalProperties": false},
                        {"type": "object", "properties": {"type": {"type": "string", "const": "shutdown_response"}, "request_id": {"type": "string"}, "approve": {"type": "boolean"}, "reason": {"type": "string"}}, "required": ["type", "request_id", "approve"], "additionalProperties": false},
                        {"type": "object", "properties": {"type": {"type": "string", "const": "plan_approval_response"}, "request_id": {"type": "string"}, "approve": {"type": "boolean"}, "feedback": {"type": "string"}}, "required": ["type", "request_id", "approve"], "additionalProperties": false}
                    ]}
                ]}
            },
            "required": ["to", "message"],
            "additionalProperties": false
        }),
    );
    send_message.defer_loading = true;
    vec![team_create, team_delete, send_message]
}

/// `DESCRIPTION` of each tool module. `TeamCreate`/`TeamDelete` report `''` as
/// their user-facing name and a plain sentence as their description.
pub const DESCRIPTION_CREATE: &str = r#"# TeamCreate

## When to Use

Use this tool proactively whenever:
- The user explicitly asks to use a team, swarm, or group of agents
- The user mentions wanting agents to work together, coordinate, or collaborate
- A task is complex enough that it would benefit from parallel work by multiple agents (e.g., building a full-stack feature with frontend and backend work, refactoring a codebase while keeping tests passing, implementing a multi-step project with research, planning, and coding phases)

When in doubt about whether a task warrants a team, prefer spawning a team.

## Choosing Agent Types for Teammates

When spawning teammates via the Agent tool, choose the `subagent_type` based on what tools the agent needs for its task. Each agent type has a different set of available tools — match the agent to the work:

- **Read-only agents** (e.g., Explore, Plan) cannot edit or write files. Only assign them research, search, or planning tasks. Never assign them implementation work.
- **Full-capability agents** (e.g., general-purpose) have access to all tools including file editing, writing, and bash. Use these for tasks that require making changes.
- **Custom agents** defined in `.doge/agents/` may have their own tool restrictions. Check their descriptions to understand what they can and cannot do.

Always review the agent type descriptions and their available tools listed in the Agent tool prompt before selecting a `subagent_type` for a teammate.

Create a new team to coordinate multiple agents working on a project. Teams have a 1:1 correspondence with task lists (Team = TaskList).

```
{
  "team_name": "my-project",
  "description": "Working on feature X"
}
```

This creates:
- A team file at `~/.doge/teams/{team-name}/config.json`
- A corresponding task list directory at `~/.doge/tasks/{team-name}/`

## Team Workflow

1. **Create a team** with TeamCreate - this creates both the team and its task list
2. **Create tasks** using the Task tools (TaskCreate, TaskList, etc.) - they automatically use the team's task list
3. **Spawn teammates** using the Agent tool with `team_name` and `name` parameters to create teammates that join the team
4. **Assign tasks** using TaskUpdate with `owner` to give tasks to idle teammates
5. **Teammates work on assigned tasks** and mark them completed via TaskUpdate
6. **Teammates go idle between turns** - after each turn, teammates automatically go idle and send a notification. IMPORTANT: Be patient with idle teammates! Don't comment on their idleness until it actually impacts your work.
7. **Shutdown your team** - when the task is completed, gracefully shut down your teammates via SendMessage with `message: {type: "shutdown_request"}`.

## Task Ownership

Tasks are assigned using TaskUpdate with the `owner` parameter. Any agent can set or change task ownership via TaskUpdate.

## Automatic Message Delivery

**IMPORTANT**: Messages from teammates are automatically delivered to you. You do NOT need to manually check your inbox.

When you spawn teammates:
- They will send you messages when they complete tasks or need help
- These messages appear automatically as new conversation turns (like user messages)
- If you're busy (mid-turn), messages are queued and delivered when your turn ends
- The UI shows a brief notification with the sender's name when messages are waiting

Messages will be delivered automatically.

When reporting on teammate messages, you do NOT need to quote the original message—it's already rendered to the user.

## Teammate Idle State

Teammates go idle after every turn—this is completely normal and expected. A teammate going idle immediately after sending you a message does NOT mean they are done or unavailable. Idle simply means they are waiting for input.

- **Idle teammates can receive messages.** Sending a message to an idle teammate wakes them up and they will process it normally.
- **Idle notifications are automatic.** The system sends an idle notification whenever a teammate's turn ends. You do not need to react to idle notifications unless you want to assign new work or send a follow-up message.
- **Do not treat idle as an error.** A teammate sending a message and then going idle is the normal flow—they sent their message and are now waiting for a response.
- **Peer DM visibility.** When a teammate sends a DM to another teammate, a brief summary is included in their idle notification. This gives you visibility into peer collaboration without the full message content. You do not need to respond to these summaries — they are informational.

## Discovering Team Members

Teammates can read the team config file to discover other team members:
- **Team config location**: `~/.doge/teams/{team-name}/config.json`

The config file contains a `members` array with each teammate's:
- `name`: Human-readable name (**always use this** for messaging and task assignment)
- `agentId`: Unique identifier (for reference only - do not use for communication)
- `agentType`: Role/type of the agent

**IMPORTANT**: Always refer to teammates by their NAME (e.g., "team-lead", "researcher", "tester"). Names are used for:
- `to` when sending messages
- Identifying task owners

Example of reading team config:
```
Use the Read tool to read ~/.doge/teams/{team-name}/config.json
```

## Task List Coordination

Teams share a task list that all teammates can access at `~/.doge/tasks/{team-name}/`.

Teammates should:
1. Check TaskList periodically, **especially after completing each task**, to find available work or see newly unblocked tasks
2. Claim unassigned, unblocked tasks with TaskUpdate (set `owner` to your name). **Prefer tasks in ID order** (lowest ID first) when multiple tasks are available, as earlier tasks often set up context for later ones
3. Create new tasks with `TaskCreate` when identifying additional work
4. Mark tasks as completed with `TaskUpdate` when done, then check TaskList for next work
5. Coordinate with other teammates by reading the task list status
6. If all available tasks are blocked, notify the team lead or help resolve blocking tasks

**IMPORTANT notes for communication with your team**:
- Do not use terminal tools to view your team's activity; always send a message to your teammates (and remember, refer to them by name).
- Your team cannot hear you if you do not use the SendMessage tool. Always send a message to your teammates if you are responding to them.
- Do NOT send structured JSON status messages like `{"type":"idle",...}` or `{"type":"task_completed",...}`. Just communicate in plain text when you need to message teammates.
- Use TaskUpdate to mark tasks completed.
- If you are an agent in the team, the system will automatically send idle notifications to the team lead when you stop."#;
pub const DESCRIPTION_DELETE: &str = r"# TeamDelete

Remove team and task directories when the swarm work is complete.

This operation:
- Removes the team directory (`~/.doge/teams/{team-name}/`)
- Removes the task directory (`~/.doge/tasks/{team-name}/`)
- Clears team context from the current session

**IMPORTANT**: TeamDelete will fail if the team still has active members. Gracefully terminate teammates first, then call TeamDelete after all teammates have shut down.

Use this when all teammates have finished their work and you want to clean up the team resources. The team name is automatically determined from the current session's team context.";
pub const DESCRIPTION_SEND_MESSAGE: &str = r#"# SendMessage

Send a message to another agent.

```json
{"to": "researcher", "summary": "assign task 1", "message": "start on task #1"}
```

| `to` | |
|---|---|
| `"researcher"` | Teammate by name |
| `"*"` | Broadcast to all teammates — expensive (linear in team size), use only when everyone genuinely needs it |

Your plain text output is NOT visible to other agents — to communicate, you MUST call this tool. Messages from teammates are delivered automatically; you don't check an inbox. Refer to teammates by name, never by UUID. When relaying, don't quote the original — it's already rendered to the user.

## Protocol responses (legacy)

If you receive a JSON message with `type: "shutdown_request"` or `type: "plan_approval_request"`, respond with the matching `_response` type — echo the `request_id`, set `approve` true/false:

```json
{"to": "team-lead", "message": {"type": "shutdown_response", "request_id": "...", "approve": true}}
{"to": "researcher", "message": {"type": "plan_approval_response", "request_id": "...", "approve": false, "feedback": "add error handling"}}
```

Approving shutdown terminates your process. Rejecting plan sends the teammate back to revise. Don't originate `shutdown_request` unless asked. Don't send structured JSON status messages — use TaskUpdate."#;

pub fn input_fields(name: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match name {
        TEAM_CREATE_TOOL_NAME => (&["team_name"], &["description", "agent_type"]),
        TEAM_DELETE_TOOL_NAME => (&[], &[]),
        SEND_MESSAGE_TOOL_NAME => (&["to", "message"], &["summary"]),
        _ => return None,
    })
}

/// `TeamCreateTool`'s execution against the session state: write the team file,
/// reset + rebind the team's task list, and adopt the new team context.
///
/// Legacy order is `writeTeamFileAsync`, `registerTeamForSessionCleanup`,
/// `resetTaskList`, `ensureTasksDir`, `setLeaderTeamName`. The session cleanup
/// registration has no Rust equivalent yet, so a team created here is only
/// removed by an explicit `TeamDelete`.
pub fn create(
    store: &TeamStore,
    context: &mut TeamContext,
    tasks: &mut super::task_store::TaskStore,
    input: &Value,
    session_id: &str,
    cwd: &Path,
    lead_model: Option<&str>,
) -> Result<String> {
    let outcome = create_team_with_model(store, context, input, session_id, cwd, lead_model)?;
    *context = outcome.context.clone();
    // `setLeaderTeamName(sanitizeName(teamName))` is what makes later TaskCreate
    // calls land in the team's list; the store binding is the Rust equivalent.
    tasks.set_list_id(&outcome.task_list_id);
    // `resetTaskList` then `ensureTasksDir`, so numbering starts at 1 for the
    // new team and the directory exists for a teammate that polls immediately.
    tasks.reset()?;
    tasks.ensure_dir()?;
    Ok(outcome.message)
}

/// `TeamDeleteTool`'s execution: clean the directories, then (only on success)
/// drop the team context and the leader task-list binding.
pub fn delete(
    store: &TeamStore,
    context: &mut TeamContext,
    tasks: &mut super::task_store::TaskStore,
    session_id: &str,
) -> Result<String> {
    let outcome = delete_team(store, context)?;
    let message = delete_team_message(&outcome);
    if outcome.cleared {
        context.clear();
        // `clearLeaderTeamName()` sends the leader back to its session list.
        tasks.set_list_id(session_id);
    }
    Ok(message)
}

/// `SendMessageTool.validateInput`, up to the checks this tree can perform. The
/// `uds:`/`bridge:` cross-session addresses belong to a transport that is not
/// ported, so those addresses are refused rather than silently accepted.
///
/// Error strings are legacy's verbatim, with `errorCode: 9` throughout.
fn validate_send_message(input: &Value) -> Result<String> {
    let to = input
        .get("to")
        .and_then(Value::as_str)
        .context("tool requires string to")?;
    if to.trim().is_empty() {
        bail!("to must not be empty");
    }
    if let Some(rest) = to.strip_prefix("bridge:").or(to.strip_prefix("uds:")) {
        if rest.trim().is_empty() {
            bail!("address target must not be empty");
        }
        bail!(
            "cross-session addresses are not available in this build: {}",
            to
        );
    }
    if to.contains('@') {
        bail!("to must be a bare teammate name or \"*\" — there is only one team per session");
    }
    let message = input.get("message").context("tool requires message")?;
    if message.is_string() {
        let summary = input.get("summary").and_then(Value::as_str);
        if summary.is_none_or(|summary| summary.trim().is_empty()) {
            bail!("summary is required when message is a string");
        }
        return Ok(to.to_owned());
    }
    if to == "*" {
        bail!("structured messages cannot be broadcast (to: \"*\")");
    }
    let structured = message
        .as_object()
        .filter(|object| object.get("type").and_then(Value::as_str).is_some())
        .with_context(|| {
            "message must be a string or one of shutdown_request, shutdown_response, plan_approval_response"
        })?;
    match structured.get("type").and_then(Value::as_str) {
        Some("shutdown_response") => {
            if to != TEAM_LEAD_NAME {
                bail!("shutdown_response must be sent to \"{TEAM_LEAD_NAME}\"");
            }
            // The advertised schema marks both fields required; the responder
            // has to echo the request id the lead generated.
            structured
                .get("request_id")
                .and_then(Value::as_str)
                .context("request_id is required for shutdown_response")?;
            let approve = structured
                .get("approve")
                .map(|value| match value {
                    Value::Bool(value) => Ok(*value),
                    // `semanticBoolean()`.
                    Value::String(text) => match text.as_str() {
                        "true" => Ok(true),
                        "false" => Ok(false),
                        other => bail!("approve must be a boolean (got {other:?})"),
                    },
                    _ => bail!("approve must be a boolean"),
                })
                .transpose()?
                .context("approve is required for shutdown_response")?;
            if !approve {
                let reason = structured.get("reason").and_then(Value::as_str);
                if reason.is_none_or(|reason| reason.trim().is_empty()) {
                    bail!("reason is required when rejecting a shutdown request");
                }
            }
        }
        Some("plan_approval_response") => {
            structured
                .get("request_id")
                .and_then(Value::as_str)
                .context("request_id is required for plan_approval_response")?;
            // The schema requires a boolean; the previous presence-only check
            // delivered `"approve": "no"` as a success.
            match structured.get("approve") {
                Some(Value::Bool(_)) => {}
                Some(Value::String(text)) if matches!(text.as_str(), "true" | "false") => {}
                Some(_) => bail!("approve must be a boolean"),
                None => bail!("approve is required for plan_approval_response"),
            }
        }
        Some("shutdown_request") => {
            // Accepted as-is: `send_structured_message` mints `requestId` and
            // stamps `from`; the advertised schema requires only `type`.
            // Without this arm the catch-all rejected every shutdown request
            // before it could reach the sender.
        }
        Some(_) | None => {
            // `call()` only reaches the structured arm for the three protocol
            // types; anything else is legacy's type error, not a message that
            // silently becomes a no-op (the previous `{}` arm accepted it and
            // then failed later with the unrelated string-message error).
            bail!(
                "message must be a string or one of shutdown_request, shutdown_response, plan_approval_response"
            );
        }
    }
    Ok(to.to_owned())
}

/// Deliver one structured protocol message (`SendMessageTool.call`'s
/// shutdown/plan-approval arm).
///
/// The mailbox stores the message's JSON as its `text`, exactly as the
/// receiving side reads it: `swarm/runner.rs::is_shutdown_request` parses
/// `text` for `type == "shutdown_request"` and reads `from`/`requestId`, while
/// a lead or teammate model receives the same JSON wrapped in the usual
/// teammate-message envelope. Before this function existed, `send_message`
/// unconditionally required `message` to be a string, so every protocol
/// response the description tells the model to send failed with
/// "tool requires string message".
///
/// The request earns a generated `requestId` (`generateRequestId("shutdown",
/// "<name>@<team>")`) because the advertised `shutdown_request` schema has no
/// id field of its own — the responder has to echo an id created here. The
/// responses carry the caller's `request_id` through as `requestId`, the
/// camelCase spelling the protocol JSON uses.
fn send_structured_message(
    store: &TeamStore,
    to: &str,
    team_name: &str,
    sender_name: &str,
    identity: &TeamIdentity,
    message: &Value,
) -> Result<String> {
    let mut value = message.clone();
    let (kind, color) = {
        let object = value
            .as_object_mut()
            .context("structured message must be an object")?;
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .context("structured message requires a string type")?
            .to_owned();
        let color = match kind.as_str() {
            "shutdown_request" => {
                object.insert(
                    "requestId".into(),
                    json!(generate_request_id(
                        "shutdown",
                        &format_agent_id(to, team_name)
                    )),
                );
                object.insert("from".into(), json!(sender_name));
                // `MailboxMessage::to_json` documents the shutdown-request
                // entry as carrying the sender's color.
                identity.color.clone()
            }
            "shutdown_response" | "plan_approval_response" => {
                if let Some(request_id) = object.remove("request_id") {
                    object.insert("requestId".into(), request_id);
                }
                object.insert("from".into(), json!(sender_name));
                None
            }
            other => bail!(
                "message must be a string or one of shutdown_request, shutdown_response, plan_approval_response (got {other:?})"
            ),
        };
        (kind, color)
    };
    let mailbox = MailboxMessage {
        from: sender_name.to_owned(),
        text: value.to_string(),
        timestamp: super::task_store::iso_timestamp(),
        color,
        // Protocol messages are one machine-readable sentence; a summary
        // preview would be a second, redundant line.
        summary: None,
    };
    store.write_to_mailbox(to, &mailbox, team_name)?;
    let label = match kind.as_str() {
        "shutdown_request" => "Shutdown request",
        "shutdown_response" => "Shutdown response",
        _ => "Plan approval response",
    };
    Ok(Object::new()
        .set("success", true)
        .set("message", format!("{label} sent to {to}"))
        .to_compact_string())
}

/// `SendMessageTool`'s text-message routes: a direct message to one teammate's
/// inbox, or a broadcast to every other member of the team.
///
/// The in-process-subagent routing branch (`queuePendingMessage` /
/// `resumeAgentBackground`) and the cross-session transports belong to the
/// subagent layer, so a plain name here always means "write to the mailbox",
/// which is what legacy does for a teammate that is not a local agent task.
pub fn send_message(
    store: &TeamStore,
    context: &TeamContext,
    identity: &TeamIdentity,
    input: &Value,
) -> Result<String> {
    // `Workspace::validate_input` is not used: `SendMessage`'s schema is a plain
    // `z.object`, and `backfillObservableInput` tolerates the extra keys the
    // legacy UI writes, so unknown keys are ignored rather than rejected.
    let to = validate_send_message(input)?;
    let team_name = resolve_team_name(context, identity);
    let sender_name = identity.sender_name();
    let message = input.get("message").context("tool requires message")?;
    // `validate_send_message` has already accepted the three protocol objects
    // and the caller-to-lead/response constraints. A non-string message is
    // therefore one of them: write its JSON to the recipient's mailbox. The
    // old code fell straight through to `as_str()` and reported "tool requires
    // string message", so shutdown/plan-approval replies could never be sent.
    let Some(content) = message.as_str() else {
        return send_structured_message(store, &to, &team_name, &sender_name, identity, message);
    };
    let summary = input
        .get("summary")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if to == "*" {
        return broadcast(
            store,
            &team_name,
            &sender_name,
            identity,
            content,
            summary.as_deref(),
        );
    }
    let message = MailboxMessage {
        from: sender_name.clone(),
        text: content.to_owned(),
        timestamp: super::task_store::iso_timestamp(),
        color: identity.color.clone(),
        summary: summary.clone(),
    };
    store.write_to_mailbox(&to, &message, &team_name)?;
    // `handleMessage`'s output, JSON-stringified by
    // `mapToolResultToToolResultBlockParam`.
    Ok(Object::new()
        .set("success", true)
        .set("message", format!("Message sent to {to}'s inbox"))
        .set(
            "routing",
            Object::new()
                .set("sender", sender_name.as_str())
                .set_some("senderColor", identity.color.as_deref())
                .set("target", format!("@{to}"))
                .set_some("summary", summary.as_deref())
                .set("content", content)
                .finish(),
        )
        .to_compact_string())
}

/// The team a message belongs to. Legacy reads
/// `getTeamName(appState.teamContext)`, which prefers the teammate env var and
/// falls back to the leader's context; `getInboxPath` then defaults to
/// `"default"` when there is none at all.
fn resolve_team_name(context: &TeamContext, identity: &TeamIdentity) -> String {
    identity
        .team_name
        .clone()
        .or_else(|| context.team_name.clone())
        .unwrap_or_else(|| "default".to_owned())
}

/// `handleBroadcast`: every member except the sender, in team-file order.
fn broadcast(
    store: &TeamStore,
    team_name: &str,
    sender_name: &str,
    identity: &TeamIdentity,
    content: &str,
    summary: Option<&str>,
) -> Result<String> {
    if !store.team_exists(team_name) {
        // Legacy checks the team context first, then the file.
        bail!(
            "Not in a team context. Create a team with Teammate spawnTeam first, or set CLAUDE_CODE_TEAM_NAME."
        );
    }
    let team_file = store
        .read_team_file_json(team_name)
        .with_context(|| format!("Team \"{team_name}\" does not exist"))?;
    let members: Vec<String> = team_file
        .get("members")
        .and_then(Json::as_array)
        .map(|members| {
            members
                .iter()
                .filter_map(|member| member.get("name").and_then(Json::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let recipients: Vec<String> = members
        .into_iter()
        .filter(|name| !name.eq_ignore_ascii_case(sender_name))
        .collect();
    if recipients.is_empty() {
        return Ok(Object::new()
            .set("success", true)
            .set(
                "message",
                "No teammates to broadcast to (you are the only team member)",
            )
            .set("recipients", Json::Array(Vec::new()))
            .to_compact_string());
    }
    for recipient in &recipients {
        let message = MailboxMessage {
            from: sender_name.to_owned(),
            text: content.to_owned(),
            timestamp: super::task_store::iso_timestamp(),
            color: identity.color.clone(),
            summary: summary.map(str::to_owned),
        };
        store.write_to_mailbox(recipient, &message, team_name)?;
    }
    Ok(Object::new()
        .set("success", true)
        .set(
            "message",
            format!(
                "Message broadcast to {} teammate(s): {}",
                recipients.len(),
                recipients.join(", ")
            ),
        )
        .set(
            "recipients",
            Json::Array(
                recipients
                    .iter()
                    .map(|name| Json::String(name.clone()))
                    .collect(),
            ),
        )
        .set(
            "routing",
            Object::new()
                .set("sender", sender_name)
                .set_some("senderColor", identity.color.as_deref())
                .set("target", "@team")
                .set_some("summary", summary)
                .set("content", content)
                .finish(),
        )
        .to_compact_string())
}

// ─── Team-memory secret guard (`src/services/teamMemorySync/teamMemSecretGuard.ts`) ───
//
// The decision half of the guard, composed from the scanner port in
// `rust/team_secret_scanner.rs`. No pattern lives here on purpose: the 36-rule
// table and its labels are machine-generated over there and replayed against
// the real TypeScript, so a second table would be the duplicate-with-drift
// failure this wave has already hit twice.
//
// Parity contract, from the two legacy call sites — both are a *refusal before
// the write*, never a redact-and-continue and never a warning:
//
//   src/tools/FileWriteTool/FileWriteTool.ts:157
//     const secretError = checkTeamMemSecrets(fullFilePath, content)
//     if (secretError) { return { result: false, message: secretError, errorCode: 0 } }
//   src/tools/FileEditTool/FileEditTool.ts:144
//     const secretError = checkTeamMemSecrets(fullFilePath, new_string)   // same shape
//
// Two properties the wiring has to preserve, both from
// `src/services/teamMemorySync/teamMemSecretGuard.ts:19-33`:
//
// * the scan is *conditional* on the target being a team-memory path
//   (`if (!isTeamMemPath(filePath)) return null`). Scanning every write would
//   invent false positives on ordinary files, which legacy deliberately avoids.
// * the scanned text is the *incoming* content, not the file after the edit:
//   FileEditTool passes `new_string`, not the merged document. So an edit that
//   merely leaves an already-stored secret in place is not refused — only
//   introducing one is. Matching that is more faithful than scanning harder.
//
// The unresolved difference is the gate itself. `isTeamMemPath` needs
// `getTeamMemPath()`, i.e. `<auto-memory dir>/team`, and the auto-memory dir
// resolver lives in `rust/prompt_memory.rs` — a file this lane does not own.
// Rather than copy that resolver (drift) or scan nothing, the root is injected:
// `CODENESS_TEAM_MEMORY_DIR` selects it explicitly and doubles as this port's
// stand-in for the bundle-time `feature('TEAMMEM')` flag, the same device
// `CODENESS_CRON_ENABLED` is for `feature('AGENT_TRIGGERS')` in
// `rust/tools/cron.rs:117`. Unset ⇒ the guard is inert, which is the *measured*
// behaviour of legacy in this tree: TEAMMEM is a `bun:bundle` flag and this
// checkout compiles it false, so `checkTeamMemSecrets` returns null even on a
// team-memory path (`.tmp-vim-probe/teammem-gate-probe.ts` prints
// `TEAMMEM=off` / `{"inertEvenOnTeamMemPath":null}`; captured output is beside
// it as `teammem-gate-off.json`, and `teammem-gate-on.json` is the
// `bun run --feature=TEAMMEM` control that shows the guard firing under the
// forced flag). An error-free Rust
// default is therefore parity today; the wiring is what the flag would enable.

/// `CODENESS_TEAM_MEMORY_DIR` — the directory whose contents sync to every
/// repository collaborator. Mirrors `getTeamMemPath()`
/// (`src/memdir/teamMemPaths.ts:84-86`, i.e. `join(getAutoMemPath(), 'team')`).
/// Presence of a non-empty value is the opt-in; see the gate note above.
pub const TEAM_MEMORY_DIR_ENV: &str = "CODENESS_TEAM_MEMORY_DIR";

/// `checkTeamMemSecrets(filePath, content)`
/// (`src/services/teamMemorySync/teamMemSecretGuard.ts:15-44`).
///
/// Returns the exact refusal text legacy returns, or `None` when legacy returns
/// `null`. `content` is the text about to be written (`content` for Write,
/// `new_string` for Edit). `team_mem_root` is the resolved team-memory
/// directory; `None` stands for the build-time flag being off, which makes the
/// whole check inert exactly as the `feature('TEAMMEM')` guard does.
pub fn check_team_mem_secrets(
    file_path: &Path,
    content: &str,
    team_mem_root: Option<&Path>,
) -> Option<String> {
    let root = team_mem_root?;
    if !is_team_mem_path(file_path, root) {
        return None;
    }
    let matches = crate::team_secret_scanner::scan_for_secrets(content);
    if matches.is_empty() {
        return None;
    }
    // `teamMemSecretGuard.ts:37-41`, byte-for-byte, labels and all; that module
    // owns the string so the refusal and the scanner cannot drift apart.
    Some(crate::team_secret_scanner::team_mem_secret_error(&matches))
}

/// The gate read from the environment, for callers that have no config object to
/// consult.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn team_mem_root_from_env() -> Option<PathBuf> {
    team_mem_root_from_raw(std::env::var(TEAM_MEMORY_DIR_ENV).ok())
}

/// [`team_mem_root_from_env`]'s predicate over a named value, so the trimming
/// rule is testable without mutating the process environment — every other test
/// in this binary reads it concurrently. Empty or whitespace-only counts as
/// unset, matching how [`TeamIdentity::from_env`] treats its variables.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn team_mem_root_from_raw(raw: Option<String>) -> Option<PathBuf> {
    raw.map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Legacy `isTeamMemorySearch` (`src/utils/teamMemoryOps.ts:10`): a search tool
/// targets team memory when its `path` input sits inside the team directory.
/// `team_mem_root` is the resolved opt-in; `None` keeps the flag-off behavior.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_team_memory_search_payload(input: &Value, team_mem_root: Option<&Path>) -> bool {
    let Some(root) = team_mem_root else {
        return false;
    };
    input
        .get("path")
        .and_then(Value::as_str)
        .is_some_and(|path| is_team_mem_path(Path::new(path), root))
}

/// Legacy `isTeamMemoryWriteOrEdit` (`src/utils/teamMemoryOps.ts:26`): only the
/// Write and Edit tools can write team memory, and the path comes from
/// `file_path` with `path` as the fallback.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_team_memory_write_or_edit(
    tool_name: &str,
    input: &Value,
    team_mem_root: Option<&Path>,
) -> bool {
    if tool_name != crate::agents::FILE_WRITE_TOOL_NAME
        && tool_name != crate::agents::FILE_EDIT_TOOL_NAME
    {
        return false;
    }
    let Some(root) = team_mem_root else {
        return false;
    };
    input
        .get("file_path")
        .and_then(Value::as_str)
        .or_else(|| input.get("path").and_then(Value::as_str))
        .is_some_and(|path| is_team_mem_path(Path::new(path), root))
}

/// The counters `getSearchReadSummaryText` hands to
/// `appendTeamMemorySummaryParts` (`src/utils/collapseReadSearch.ts:1018`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TeamMemoryCounts {
    pub read: usize,
    pub search: usize,
    pub write: usize,
}

/// Legacy `appendTeamMemorySummaryParts` (`src/utils/teamMemoryOps.ts:42`): the
/// verb is capitalized only when it opens the summary, and each count appends
/// one part with legacy's singular/plural noun.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn append_team_memory_summary_parts(
    parts: &mut Vec<String>,
    counts: TeamMemoryCounts,
    is_active: bool,
) {
    let verb = |parts: &[String],
                active: &'static str,
                past: &'static str,
                opening_active: &'static str,
                opening_past: &'static str|
     -> &'static str {
        if is_active {
            if parts.is_empty() {
                opening_active
            } else {
                active
            }
        } else if parts.is_empty() {
            opening_past
        } else {
            past
        }
    };
    if counts.read > 0 {
        let verb = verb(parts, "recalling", "recalled", "Recalling", "Recalled");
        parts.push(format!(
            "{verb} {} team {}",
            counts.read,
            if counts.read == 1 {
                "memory"
            } else {
                "memories"
            }
        ));
    }
    if counts.search > 0 {
        let verb = verb(parts, "searching", "searched", "Searching", "Searched");
        parts.push(format!("{verb} team memories"));
    }
    if counts.write > 0 {
        let verb = verb(parts, "writing", "wrote", "Writing", "Wrote");
        parts.push(format!(
            "{verb} {} team {}",
            counts.write,
            if counts.write == 1 {
                "memory"
            } else {
                "memories"
            }
        ));
    }
}

/// `isTeamMemPath(filePath)` (`src/memdir/teamMemPaths.ts:214-220`): resolve the
/// candidate lexically and require it to sit inside the team directory.
///
/// Two deliberate differences from the TypeScript:
///
/// * Comparison is per-component and, on Windows, case-insensitive. Legacy's
///   `resolvedPath.startsWith(teamDir)` is a raw string prefix compared with
///   case sensitivity, which on this platform would miss `C:\Users\X` vs
///   `c:\users\x` and silently disable the guard.
/// * The containment is strict (`…/team/x.md` yes, `…/team` itself no) and the
///   prefix must end at a component boundary, so `…/team-evil/x.md` cannot pass
///   as `…/team`. That reproduces legacy exactly: `getTeamMemPath()` returns the
///   directory *with* a trailing separator (`teamMemPaths.ts:85`), and
///   `resolve()` strips a trailing separator from the candidate — which is both
///   what makes the prefix safe and what makes the directory itself not match.
///
/// No symlink resolution, matching `resolve()` — the comment at
/// `teamMemPaths.ts:102-107` records that as a known limit of this predicate
/// (`validateTeamMemWritePath` is the symlink-aware sibling). A caller that
/// hands this an already-canonicalized path (the file tools do:
/// `Workspace::resolve_file` canonicalizes the parent and rejects an escape)
/// closes the gap from its side, which is the fail-safe direction: over-refuse,
/// never leak.
fn is_team_mem_path(file_path: &Path, team_mem_root: &Path) -> bool {
    let candidate = lexical_resolve(file_path);
    let root = lexical_resolve(team_mem_root);
    let mine: Vec<_> = candidate
        .components()
        .filter(|c| *c != std::path::Component::CurDir)
        .collect();
    let want: Vec<_> = root
        .components()
        .filter(|c| *c != std::path::Component::CurDir)
        .collect();
    // Strictly beneath: every root component must match, and the candidate must
    // have at least one more of its own.
    mine.len() > want.len()
        && want
            .iter()
            .zip(mine.iter())
            .all(|(a, b)| component_eq(*a, *b))
}

fn component_eq(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    if a == b {
        return true;
    }
    // Windows path comparison is case-insensitive; a raw `Component` compare is
    // not, and a case mismatch here would disable the guard rather than widen it.
    if !cfg!(windows) {
        return false;
    }
    match (
        a.as_os_str().to_string_lossy(),
        b.as_os_str().to_string_lossy(),
    ) {
        (x, y) => x.to_lowercase() == y.to_lowercase(),
    }
}

/// The `path.resolve()` half of `isTeamMemPath`: make the path absolute against
/// the process cwd and drop `.`/`..` segments, without touching the filesystem
/// (the target usually does not exist yet — that is the point of the check).
///
/// No symlink resolution, matching `resolve()`; see [`is_team_mem_path`] for
/// why that gap is closed from the caller's side instead.
fn lexical_resolve(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    // Drop the Windows verbatim prefix so a `\\?\` canonical form still compares
    // against an ordinary config-home path (`\\?\C:\x` -> `C:\x`,
    // `\\?\UNC\host\share` -> `\\host\share`).
    let text = absolute.to_string_lossy();
    let stripped: std::borrow::Cow<'_, str> = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => std::borrow::Cow::Owned(format!(r"\\{rest}")),
        None => match text.strip_prefix(r"\\?\") {
            Some(rest) => std::borrow::Cow::Owned(rest.to_owned()),
            None => std::borrow::Cow::Borrowed(&*text),
        },
    };
    // `PathBuf::pop` is deliberately NOT used: on `C:\` it drops the root
    // directory and leaves the bare drive prefix, so `/../../x` and `C:\..\..\x`
    // would resolve to a string that no longer shares an anchor with the team
    // root. Node's `path.resolve` clamps at the root instead (`/etc/passwd`,
    // `C:\`), which is what this reproduces: the anchor (drive prefix and/or
    // root) is kept whole, and `..` only pops normal segments.
    let mut anchor: Vec<std::path::Component<'_>> = Vec::new();
    let mut segments: Vec<std::ffi::OsString> = Vec::new();
    for component in Path::new(stripped.as_ref()).components() {
        match component {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                anchor.push(component)
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                segments.pop();
            }
            std::path::Component::Normal(name) => segments.push(name.to_os_string()),
        }
    }
    let mut out = PathBuf::new();
    for component in anchor {
        out.push(component.as_os_str());
    }
    for segment in segments {
        out.push(segment);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn store() -> (tempfile::TempDir, TeamStore) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        (dir, TeamStore::new(home))
    }

    fn cwd() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
    }

    fn create_team(
        store: &TeamStore,
        context: &TeamContext,
        input: &Value,
        session_id: &str,
        cwd: &Path,
    ) -> Result<TeamCreateOutcome> {
        create_team_with_model(store, context, input, session_id, cwd, None)
    }

    #[test]
    fn team_create_records_only_the_executing_tools_resolved_deployment() {
        for id in [None, Some(" \t"), Some("sonnet"), Some("Lab/QA-v2")] {
            let (dir, store) = store();
            let mut tools =
                crate::tools::LocalTools::new_with_config_home(dir.path(), &[], store.home())
                    .unwrap();
            if let Some(id) = id {
                tools.set_team_lead_model(id.to_owned());
            }
            let result = tools.execute(&crate::tools::ToolCall {
                id: "create".into(),
                name: TEAM_CREATE_TOOL_NAME.into(),
                input: json!({"team_name": "team"}),
            });
            assert!(!result.is_error, "{}", result.content);
            let written = store.read_team_file("team").unwrap();
            assert_eq!(
                written["members"][0].get("model"),
                id.filter(|id| !id.trim().is_empty())
                    .map(Value::from)
                    .as_ref()
            );
        }
    }

    #[test]
    fn team_definitions_should_defer_like_legacy() {
        // `shouldDefer: true` on TeamCreateTool.ts:78, TeamDeleteTool.ts:36,
        // SendMessageTool.ts:533 — carried as defer_loading so ToolSearch
        // puts these in the deferred pool.
        let definitions = definitions();
        assert_eq!(definitions.len(), 3);
        for definition in &definitions {
            assert!(
                definition.defer_loading,
                "shouldDefer: true on {}",
                definition.name
            );
        }
    }

    #[test]
    fn id_helpers_match_legacy() {
        assert_eq!(sanitize_name("My Team/v2"), "my-team-v2");
        assert_eq!(sanitize_path_component("team-lead@core"), "team-lead-core");
        assert_eq!(format_agent_id("team-lead", "core"), "team-lead@core");
        let id = generate_request_id("shutdown", "researcher@core");
        assert!(id.starts_with("shutdown-"), "{id}");
        assert!(id.ends_with("@researcher@core"), "{id}");
        let middle = &id["shutdown-".len()..id.len() - "@researcher@core".len()];
        assert!(!middle.is_empty() && middle.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn team_file_lands_at_the_legacy_path_and_shape() {
        let (dir, store) = store();
        let outcome = create_team_with_model(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "My Team", "description": "d", "agent_type": "researcher"}),
            "sess-1",
            &cwd(),
            Some("Lab/QA-v2"),
        )
        .unwrap();
        let path = dir.path().join("teams").join("my-team").join("config.json");
        assert!(path.is_file(), "{}", path.display());
        assert_eq!(outcome.team_file_path, legacy_path_string(&path));
        assert_eq!(outcome.team_name, "My Team");
        assert_eq!(outcome.lead_agent_id, "team-lead@My Team");
        assert_eq!(outcome.task_list_id, "my-team");
        assert_eq!(outcome.context.team_name.as_deref(), Some("My Team"));
        assert_eq!(
            outcome.context.leader_task_list_id.as_deref(),
            Some("my-team")
        );
        let written_text = fs::read_to_string(&path).unwrap();
        let written = Json::parse(&written_text).unwrap();
        // Key order is the literal's order, read back through the ordered parser
        // (a `serde_json::Value` would sort the keys and hide the point).
        let keys: Vec<&String> = written
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, _)| key)
            .collect();
        assert_eq!(
            keys,
            vec![
                "name",
                "description",
                "createdAt",
                "leadAgentId",
                "leadSessionId",
                "members"
            ]
        );
        assert_eq!(
            written.get("leadSessionId").and_then(Json::as_str),
            Some("sess-1")
        );
        let member = written
            .get("members")
            .and_then(Json::as_array)
            .unwrap()
            .first()
            .unwrap()
            .clone();
        let member_keys: Vec<&String> = member
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, _)| key)
            .collect();
        assert_eq!(
            member_keys,
            vec![
                "agentId",
                "name",
                "agentType",
                "model",
                "joinedAt",
                "tmuxPaneId",
                "cwd",
                "subscriptions"
            ]
        );
        assert_eq!(
            member.get("model").and_then(Json::as_str),
            Some("Lab/QA-v2")
        );
        assert_eq!(member.get("name").and_then(Json::as_str), Some("team-lead"));
        assert_eq!(
            member.get("agentType").and_then(Json::as_str),
            Some("researcher")
        );
        assert_eq!(member.get("tmuxPaneId").and_then(Json::as_str), Some(""));
        assert_eq!(
            member
                .get("subscriptions")
                .and_then(Json::as_array)
                .map(|items| items.len()),
            Some(0)
        );
        assert!(
            member
                .get("joinedAt")
                .is_some_and(|value| matches!(value, Json::Number(_)))
        );
        // The two-space pretty JSON legacy writes, starting at `name`.
        assert!(written_text.starts_with("{\n  \"name\": \"My Team\","));
        // The tool result is the compact JSON of the output object, in the
        // `data` literal's key order.
        assert_eq!(
            outcome.message,
            r#"{"team_name":"My Team","team_file_path":__PATH__,"lead_agent_id":"team-lead@My Team"}"#
                .replace(
                    "__PATH__",
                    // `Value::String::to_string` already emits the quotes.
                    &Value::String(legacy_path_string(&path)).to_string()
                )
        );
        let parsed: Value = serde_json::from_str(&outcome.message).unwrap();
        assert_eq!(parsed["team_name"], "My Team");
        assert_eq!(parsed["team_file_path"], legacy_path_string(&path).as_str());
        assert_eq!(parsed["lead_agent_id"], "team-lead@My Team");
        // Key order is already proven by the byte-exact comparison above; a
        // `serde_json::Value` cannot be used for it because it sorts keys.
    }

    /// Byte assertions for the two Windows path shapes that reach TeamCreate:
    /// the ordinary absolute cwd, and the verbatim form returned by
    /// `std::fs::canonicalize`. Expected values are the Node `getCwd()` /
    /// `path.join()` bytes measured by the legacy TeamCreate probe, not strings
    /// derived by calling `legacy_path_string`.
    #[cfg(windows)]
    #[test]
    fn windows_member_cwd_and_reported_path_have_exact_legacy_bytes() {
        for (input, expected_cwd) in [
            (r"E:\work\project", r"E:\work\project"),
            (r"\\?\E:\work\project", r"E:\work\project"),
        ] {
            let (dir, store) = store();
            let verbatim_home = PathBuf::from(format!(
                r"\\?\{}",
                dir.path().to_string_lossy().replace('/', r"\")
            ));
            let store = TeamStore::new(verbatim_home);
            let outcome = create_team_with_model(
                &store,
                &TeamContext::default(),
                &json!({"team_name": "windows-paths"}),
                "s",
                Path::new(input),
                Some("explicit-session-model"),
            )
            .unwrap();
            let written = store.read_team_file("windows-paths").unwrap();
            assert_eq!(written["members"][0]["cwd"], expected_cwd);
            assert_eq!(written["members"][0]["model"], "explicit-session-model");
            let expected_path = format!(
                r"{}\teams\windows-paths\config.json",
                dir.path().to_string_lossy().replace('/', r"\")
            );
            assert_eq!(outcome.team_file_path, expected_path);
            assert_eq!(
                outcome.message,
                format!(
                    r#"{{"team_name":"windows-paths","team_file_path":{},"lead_agent_id":"team-lead@windows-paths"}}"#,
                    Value::String(expected_path).to_string()
                )
            );
        }
    }

    /// Byte-lock of a legacy `teams/<name>/config.json` captured from the TS
    /// `TeamCreate` probe (`.loop/parity-loop/probes/home-legacy-tc/.cfg/teams/
    /// probe-team/config.json`): the lead member carries `model` between
    /// `agentType` and `joinedAt`, `cwd` is the plain (non-verbatim) path, and
    /// the file is the 2-space `JSON.stringify(..., null, 2)` form with no
    /// trailing newline.
    ///
    /// Windows-only because the two path spellings being pinned (verbatim
    /// prefix stripped, separators native) only exist there.
    #[cfg(windows)]
    #[test]
    fn team_config_bytes_match_the_legacy_probe() {
        let (dir, store) = store();
        let outcome = create_team_with_model(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "probe-team"}),
            "a072b227-f5a1-453b-8e93-667e9caebc7e",
            Path::new(r"\\?\E:\agent\doge-code-main"),
            Some("raccoon/sn-deepseek-v4-1-flash-1017[1m]"),
        )
        .unwrap();
        let path = dir
            .path()
            .join("teams")
            .join("probe-team")
            .join("config.json");
        let text = fs::read_to_string(&path).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        let now = value["createdAt"].as_i64().unwrap();
        let expected = format!(
            "{{\n  \"name\": \"probe-team\",\n  \"createdAt\": {now},\n  \"leadAgentId\": \"team-lead@probe-team\",\n  \"leadSessionId\": \"a072b227-f5a1-453b-8e93-667e9caebc7e\",\n  \"members\": [\n    {{\n      \"agentId\": \"team-lead@probe-team\",\n      \"name\": \"team-lead\",\n      \"agentType\": \"team-lead\",\n      \"model\": \"raccoon/sn-deepseek-v4-1-flash-1017[1m]\",\n      \"joinedAt\": {now},\n      \"tmuxPaneId\": \"\",\n      \"cwd\": \"E:\\\\agent\\\\doge-code-main\",\n      \"subscriptions\": []\n    }}\n  ]\n}}"
        );
        assert_eq!(text, expected);
        // The reported path is Node's native-separator form, not the mixed
        // `/` + `\` spelling a canonicalized home produced.
        assert_eq!(outcome.team_file_path, legacy_path_string(&path));
        assert!(
            !outcome.team_file_path.contains(r"\\?\"),
            "{}",
            outcome.team_file_path
        );
    }

    #[test]
    fn description_is_absent_when_not_supplied() {
        let (_dir, store) = store();
        create_team(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "core"}),
            "s",
            &cwd(),
        )
        .unwrap();
        let written = store.read_team_file("core").unwrap();
        assert!(written.get("description").is_none());
        // Default lead agentType is `team-lead`.
        assert_eq!(written["members"][0]["agentType"], "team-lead");
    }

    /// The collision slug must come from the FULL legacy vocabulary, not from the
    /// 16-entry copy this file used to carry. Discriminating because the old code
    /// could not produce this name at all: `utopian` is adjective index 177, past
    /// the 16 the truncated list held. Draws are folded in `crate::words` exactly
    /// as legacy does (`% len`), so pinning the three inputs pins the whole path.
    #[test]
    fn collision_slug_uses_the_full_legacy_word_tables() {
        let expected =
            crate::words::generate_word_slug(&mut crate::words::ScriptedRng::new(&[177, 108, 408]));
        assert_eq!(
            expected,
            format!(
                "{}-{}-{}",
                crate::words::ADJECTIVES[177],
                crate::words::VERBS[108],
                crate::words::NOUNS[408]
            )
        );
        assert!(
            expected.len() > "abundant-baking-aurora".len() || expected != "abundant-baking-aurora",
            "vocabulary beyond the truncated 16: {expected}"
        );
        // 177 % 16 == 1 and 108 % 16 == 12 and 408 % 16 == 8, so a 16-entry table
        // would have answered `ancient-dreaming-cloud` for these same three draws.
        assert_ne!(expected, "ancient-dreaming-cloud");
        assert_eq!(crate::words::ADJECTIVES.len(), 219);
        assert_eq!(crate::words::VERBS.len(), 109);
        assert_eq!(crate::words::NOUNS.len(), 409);
    }

    #[test]
    fn a_name_collision_generates_a_word_slug_instead_of_failing() {
        let (dir, store) = store();
        let first = create_team(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "core"}),
            "s1",
            &cwd(),
        )
        .unwrap();
        assert_eq!(first.team_name, "core");
        // A second leader (fresh context) asking for the same name gets a slug.
        let second = create_team(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "core"}),
            "s2",
            &cwd(),
        )
        .unwrap();
        assert_ne!(second.team_name, "core");
        assert_eq!(
            second.team_name.split('-').count(),
            3,
            "slug is adjective-verb-noun: {}",
            second.team_name
        );
        assert!(
            dir.path()
                .join("teams")
                .join(sanitize_name(&second.team_name))
                .join("config.json")
                .is_file()
        );
    }

    #[test]
    fn one_team_per_leader_and_blank_names_are_refused() {
        let (_dir, store) = store();
        let outcome = create_team(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "core"}),
            "s",
            &cwd(),
        )
        .unwrap();
        let error = create_team(
            &store,
            &outcome.context,
            &json!({"team_name": "other"}),
            "s",
            &cwd(),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "Already leading team \"core\". A leader can only manage one team at a time. Use TeamDelete to end the current team before creating a new one."
        );
        assert_eq!(
            create_team(
                &store,
                &TeamContext::default(),
                &json!({"team_name": "  "}),
                "s",
                &cwd()
            )
            .unwrap_err()
            .to_string(),
            "team_name is required for TeamCreate"
        );
        assert!(create_team(&store, &TeamContext::default(), &json!({}), "s", &cwd()).is_err());
        assert!(
            create_team(
                &store,
                &TeamContext::default(),
                &json!({"team_name": "x", "nope": 1}),
                "s",
                &cwd()
            )
            .is_err()
        );
    }

    #[test]
    fn task_list_id_resolution_follows_the_legacy_priority() {
        let context = TeamContext {
            team_name: Some("My Team".into()),
            team_file_path: None,
            lead_agent_id: None,
            leader_task_list_id: Some("my-team".into()),
        };
        assert_eq!(
            context.resolve_task_list_id(&TeamIdentity::default(), "session-9"),
            "my-team"
        );
        let teammate = TeamIdentity {
            agent_name: Some("researcher".into()),
            team_name: Some("shared-team".into()),
            ..Default::default()
        };
        assert_eq!(
            context.resolve_task_list_id(&teammate, "session-9"),
            "shared-team"
        );
        assert_eq!(
            TeamContext::default().resolve_task_list_id(&TeamIdentity::default(), "session-9"),
            "session-9"
        );
    }

    #[test]
    fn mailbox_appends_and_preserves_the_legacy_entry_shape() {
        let (dir, store) = store();
        store
            .write_to_mailbox(
                "researcher",
                &MailboxMessage {
                    from: "team-lead".into(),
                    text: "start task 1".into(),
                    timestamp: "2026-01-02T03:04:05.678Z".into(),
                    color: Some("red".into()),
                    summary: Some("assign".into()),
                },
                "core",
            )
            .unwrap();
        let path = dir
            .path()
            .join("teams")
            .join("core")
            .join("inboxes")
            .join("researcher.json");
        assert!(path.is_file(), "{}", path.display());
        // `handleMessage` builds {from, text, summary, timestamp, color} and
        // writeToMailbox appends `read`, so that is the on-disk order.
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[\n  {\n    \"from\": \"team-lead\",\n    \"text\": \"start task 1\",\n    \"summary\": \"assign\",\n    \"timestamp\": \"2026-01-02T03:04:05.678Z\",\n    \"color\": \"red\",\n    \"read\": false\n  }\n]"
        );
        store
            .write_to_mailbox(
                "researcher",
                &MailboxMessage {
                    from: "team-lead".into(),
                    text: "second".into(),
                    timestamp: "2026-01-02T03:04:05.679Z".into(),
                    color: None,
                    summary: None,
                },
                "core",
            )
            .unwrap();
        let messages = store.read_mailbox("researcher", "core");
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[1].get("text").and_then(Json::as_str),
            Some("second")
        );
        assert_eq!(messages[1].get("read").and_then(Json::as_bool), Some(false));
        // A message with no summary/color omits both keys entirely.
        assert_eq!(messages[1].get("summary"), None);
        assert_eq!(messages[1].get("color"), None);
        assert_eq!(
            messages[1].to_string_indent(0),
            r#"{"from":"team-lead","text":"second","timestamp":"2026-01-02T03:04:05.679Z","read":false}"#
        );
        // Unknown inboxes read empty rather than erroring, and the sidecar lock
        // is released after each write.
        assert!(store.read_mailbox("nobody", "core").is_empty());
        assert!(!lock_path(&path).exists());
    }

    fn team_context() -> TeamContext {
        TeamContext {
            team_name: Some("core".into()),
            ..Default::default()
        }
    }

    fn lead() -> TeamIdentity {
        TeamIdentity {
            agent_name: Some("team-lead".into()),
            team_name: Some("core".into()),
            color: Some("red".into()),
            ..Default::default()
        }
    }

    fn researcher() -> TeamIdentity {
        TeamIdentity {
            agent_name: Some("researcher".into()),
            team_name: Some("core".into()),
            ..Default::default()
        }
    }

    /// The last protocol message written to `agent`'s inbox.
    fn mailbox_json(store: &TeamStore, agent: &str) -> Value {
        let messages = store.read_mailbox(agent, "core");
        let entry = messages
            .last()
            .unwrap_or_else(|| panic!("{agent} inbox is empty"));
        let text = entry
            .get("text")
            .and_then(Json::as_str)
            .expect("mailbox text is a string");
        serde_json::from_str(text).expect("protocol message text is JSON")
    }

    /// `SendMessage`'s structured arm is advertised in the description as the
    /// way to answer a shutdown/plan-approval protocol message. The executor
    /// used to require `message` to be a string unconditionally, so every one
    /// of those calls failed with "tool requires string message". Each protocol
    /// shape now becomes the JSON `text` the recipient reads.
    #[test]
    fn structured_protocol_messages_are_written_to_the_recipient_inbox() {
        let (_dir, store) = store();

        // Lead -> teammate: a shutdown request carries the id the responder
        // echoes, and the sender for `is_shutdown_request`.
        let result = send_message(
            &store,
            &team_context(),
            &lead(),
            &json!({"to": "researcher", "message": {"type": "shutdown_request", "reason": "done"}}),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap()["success"],
            json!(true)
        );
        let request = mailbox_json(&store, "researcher");
        assert_eq!(request["type"], json!("shutdown_request"));
        assert_eq!(request["from"], json!("team-lead"));
        assert_eq!(request["reason"], json!("done"));
        let request_id = request["requestId"]
            .as_str()
            .expect("a shutdown request gets an id");
        assert!(request_id.starts_with("shutdown-"), "{request_id}");
        assert!(
            request_id.ends_with("@researcher@core"),
            "the id names the target agent: {request_id}"
        );
        // The entry itself is the shutdown-request shape (color, no summary).
        let entries = store.read_mailbox("researcher", "core");
        let entry = &entries[0];
        assert_eq!(entry.get("color").and_then(Json::as_str), Some("red"));
        assert_eq!(entry.get("summary"), None);

        // Teammate -> lead: the response echoes that id under the protocol's
        // camelCase spelling and names the responder.
        let result = send_message(
            &store,
            &team_context(),
            &researcher(),
            &json!({"to": "team-lead", "message": {
                "type": "shutdown_response",
                "request_id": request_id,
                "approve": true
            }}),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap()["success"],
            json!(true)
        );
        let response = mailbox_json(&store, "team-lead");
        assert_eq!(response["type"], json!("shutdown_response"));
        assert_eq!(response["requestId"], json!(request_id));
        assert_eq!(response["approve"], json!(true));
        assert_eq!(response["from"], json!("researcher"));

        // Lead -> teammate: a plan approval response is delivered the same way.
        send_message(
            &store,
            &team_context(),
            &lead(),
            &json!({"to": "researcher", "message": {
                "type": "plan_approval_response",
                "request_id": "plan-1@researcher@core",
                "approve": false,
                "feedback": "add error handling"
            }}),
        )
        .unwrap();
        let approval = mailbox_json(&store, "researcher");
        assert_eq!(approval["type"], json!("plan_approval_response"));
        assert_eq!(approval["requestId"], json!("plan-1@researcher@core"));
        assert_eq!(approval["approve"], json!(false));
        assert_eq!(approval["feedback"], json!("add error handling"));
        assert_eq!(approval["from"], json!("team-lead"));
    }

    /// An object that is not one of the three protocol messages is a type
    /// error naming the accepted shapes, not a silently accepted no-op.
    #[test]
    fn unknown_structured_message_types_are_rejected() {
        let (_dir, store) = store();
        let error = send_message(
            &store,
            &team_context(),
            &lead(),
            &json!({"to": "researcher", "message": {"type": "idle_notification"}}),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("message must be a string or one of shutdown_request"),
            "{error}"
        );
        assert!(store.read_mailbox("researcher", "core").is_empty());
    }

    /// The advertised response schemas mark `request_id`/`approve` required; the
    /// validator now rejects their absence instead of delivering a reply the
    /// receiver cannot correlate.
    #[test]
    fn structured_responses_require_their_schema_fields() {
        let (_dir, store) = store();
        let error = send_message(
            &store,
            &team_context(),
            &researcher(),
            &json!({"to": "team-lead", "message": {
                "type": "shutdown_response",
                "approve": true
            }}),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("request_id is required for shutdown_response"),
            "{error}"
        );
        let error = send_message(
            &store,
            &team_context(),
            &lead(),
            &json!({"to": "researcher", "message": {
                "type": "plan_approval_response",
                "request_id": "plan-1@researcher@core"
            }}),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("approve is required for plan_approval_response"),
            "{error}"
        );
        assert!(store.read_mailbox("team-lead", "core").is_empty());
        assert!(store.read_mailbox("researcher", "core").is_empty());
    }

    #[test]
    fn inbox_paths_keep_case_while_team_paths_do_not() {
        let (_dir, store) = store();
        assert_eq!(
            store.inbox_path("Researcher", "My Team").to_string_lossy(),
            store
                .home()
                .join("teams")
                .join("My-Team")
                .join("inboxes")
                .join("Researcher.json")
                .to_string_lossy()
        );
        assert_eq!(
            store.team_file("My Team").to_string_lossy(),
            store
                .home()
                .join("teams")
                .join("my-team")
                .join("config.json")
                .to_string_lossy()
        );
    }

    #[test]
    fn delete_refuses_while_members_are_active() {
        let (_dir, store) = store();
        let outcome = create_team(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "core"}),
            "s",
            &cwd(),
        )
        .unwrap();
        let member = |name: &str, idle: bool| {
            let object = Object::new()
                .set("agentId", format!("r@core"))
                .set("name", name)
                .set("joinedAt", 1u64)
                .set("tmuxPaneId", "x")
                .set("cwd", "/w")
                .set("subscriptions", Json::Array(Vec::new()));
            if idle {
                object.set("isActive", false).finish()
            } else {
                object.finish()
            }
        };
        let write_members = |store: &TeamStore, members: Vec<Json>| {
            let mut team_file = store.read_team_file_json("core").unwrap();
            *team_file
                .as_object_mut()
                .unwrap()
                .iter_mut()
                .find(|(key, _)| key == "members")
                .unwrap() = ("members".to_owned(), array(members));
            store.write_team_file("core", &team_file).unwrap();
        };
        write_members(
            &store,
            vec![member(TEAM_LEAD_NAME, false), member("researcher", false)],
        );
        let refused = delete_team(&store, &outcome.context).unwrap();
        assert!(!refused.success && !refused.cleared);
        assert_eq!(
            refused.message,
            "Cannot cleanup team with 1 active member(s): researcher. Use requestShutdown to gracefully terminate teammates first."
        );
        assert_eq!(refused.team_name.as_deref(), Some("core"));
        assert!(store.team_exists("core"), "a refusal must not delete");
        // An idle member (isActive === false) no longer blocks cleanup.
        write_members(
            &store,
            vec![member(TEAM_LEAD_NAME, false), member("researcher", true)],
        );
        let cleaned = delete_team(&store, &outcome.context).unwrap();
        assert!(cleaned.success && cleaned.cleared);
        assert_eq!(
            cleaned.message,
            "Cleaned up directories and worktrees for team \"core\""
        );
        assert!(!store.team_exists("core"));
        assert_eq!(
            delete_team_output(&cleaned),
            json!({
                "success": true,
                "message": "Cleaned up directories and worktrees for team \"core\"",
                "team_name": "core"
            })
        );
    }

    #[test]
    fn delete_without_a_team_is_a_no_op_success() {
        let (_dir, store) = store();
        let outcome = delete_team(&store, &TeamContext::default()).unwrap();
        assert!(outcome.success);
        assert!(!outcome.cleared);
        assert_eq!(outcome.message, "No team name found, nothing to clean up");
        assert_eq!(outcome.team_name, None);
        assert_eq!(
            delete_team_output(&outcome),
            json!({"success": true, "message": "No team name found, nothing to clean up"})
        );
    }

    #[test]
    fn cleanup_removes_the_team_and_task_directories() {
        let (dir, store) = store();
        create_team(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "My Team"}),
            "s",
            &cwd(),
        )
        .unwrap();
        let tasks = dir.path().join("tasks").join("my-team");
        fs::create_dir_all(&tasks).unwrap();
        fs::write(tasks.join("1.json"), "{}").unwrap();
        store.cleanup_team_directories("My Team").unwrap();
        assert!(!tasks.exists());
        assert!(!dir.path().join("teams").join("my-team").exists());
        // Cleaning a team that is already gone is not an error.
        store.cleanup_team_directories("My Team").unwrap();
    }

    /// Two processes can call `TeamDelete` on the same team. Legacy's
    /// directory cleanup is `rm -rf` inside try/catch, so every loser reports
    /// success; the Rust store must not turn the rained-on removal into a
    /// tool error.
    #[test]
    fn concurrent_team_removals_all_report_success() {
        let (dir, store) = store();
        let outcome = create_team(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "race-team"}),
            "s",
            &cwd(),
        )
        .unwrap();
        // Re-add the tree between rounds so more than one thread can pass the
        // old `exists()` check at the same time.
        for _ in 0..4 {
            store
                .write_team_file(
                    "race-team",
                    &Json::parse(r#"{"name":"race-team","members":[]}"#).unwrap(),
                )
                .unwrap();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(5));
            let mut handles = Vec::new();
            for _ in 0..4 {
                let store = store.clone();
                let context = outcome.context.clone();
                let barrier = barrier.clone();
                handles.push(std::thread::spawn(move || {
                    barrier.wait();
                    delete_team(&store, &context).expect("delete_team")
                }));
            }
            barrier.wait();
            for handle in handles {
                let deleted = handle.join().expect("delete thread");
                assert!(deleted.success, "{}", deleted.message);
                assert!(deleted.cleared);
            }
            assert!(!dir.path().join("teams").join("race-team").exists());
            assert!(!dir.path().join("tasks").join("race-team").exists());
        }
    }

    /// `SendMessage` appends to an inbox while another process removes the
    /// team. Legacy swallows lock/append failures after `ensureInboxDir`, so
    /// every send still reports success and any inbox that survives is a
    /// complete JSON array — never a truncated file.
    #[test]
    fn mailbox_appends_survive_concurrent_team_removal() {
        let (dir, store) = store();
        create_team(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "race-team"}),
            "s",
            &cwd(),
        )
        .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(5));
        let mut writers = Vec::new();
        for writer in 0..4 {
            let store = store.clone();
            let barrier = barrier.clone();
            writers.push(std::thread::spawn(move || {
                barrier.wait();
                for index in 0..25 {
                    let message = MailboxMessage::new("team-lead", format!("m-{writer}-{index}"));
                    match store.write_to_mailbox("researcher", &message, "race-team") {
                        Ok(()) => {}
                        // `ensureInboxDir` is outside legacy's try block, so a
                        // mkdir that loses the race with removal is the one
                        // failure legacy also propagates.
                        Err(error) => assert!(
                            error
                                .to_string()
                                .contains("could not create inbox directory"),
                            "{error}"
                        ),
                    }
                }
            }));
        }
        let deleter = {
            let store = store.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..50 {
                    store
                        .cleanup_team_directories("race-team")
                        .expect("cleanup must be idempotent");
                }
            })
        };
        for writer in writers {
            writer.join().expect("writer");
        }
        deleter.join().expect("deleter");
        // Whatever survived is either absent or a parseable array.
        let inbox = dir
            .path()
            .join("teams")
            .join("race-team")
            .join("inboxes")
            .join("researcher.json");
        if let Ok(text) = fs::read_to_string(&inbox) {
            let parsed = Json::parse(&text).expect("inbox must stay parseable");
            let messages = parsed.as_array().expect("inbox must be an array");
            for message in messages {
                assert_eq!(
                    message.get("from").and_then(Json::as_str),
                    Some("team-lead")
                );
                assert_eq!(message.get("read"), Some(&Json::Bool(false)));
            }
        }
        // With the deleter stopped, the same store must append normally again.
        store
            .write_to_mailbox(
                "researcher",
                &MailboxMessage::new("team-lead", "after-the-race"),
                "race-team",
            )
            .expect("quiescent append");
        let messages = store.read_mailbox("researcher", "race-team");
        assert_eq!(
            messages
                .last()
                .and_then(|m| m.get("text"))
                .and_then(Json::as_str),
            Some("after-the-race")
        );
    }

    /// Legacy's `writeToMailbox` only propagates the inbox-directory mkdir; the
    /// append itself is caught and logged. A directory where the inbox file
    /// should be makes the write fail deterministically — the call must still
    /// report success and leave the store readable.
    #[test]
    fn mailbox_write_failures_after_the_directory_are_not_fatal() {
        let (dir, store) = store();
        let inbox_dir = dir
            .path()
            .join("teams")
            .join("core")
            .join("inboxes")
            .join("researcher.json");
        fs::create_dir_all(&inbox_dir).unwrap();
        store
            .write_to_mailbox(
                "researcher",
                &MailboxMessage::new("team-lead", "lost"),
                "core",
            )
            .expect("legacy logs and returns after the directory exists");
        assert!(store.read_mailbox("researcher", "core").is_empty());
        assert!(!lock_path(&inbox_dir).exists(), "the lock must be released");
    }

    /// A team file being rewritten while the tree is removed must stay
    /// parseable whenever a reader can see it. `writeTeamFileAsync`'s
    /// `mkdir -p` + write pair has a window where the directory disappears
    /// between the two, and legacy rejects that write; the invariant this test
    /// pins is that no *partial* file is ever left behind.
    #[test]
    fn team_file_updates_during_removal_never_leave_an_unparseable_file() {
        let (_dir, store) = store();
        create_team(
            &store,
            &TeamContext::default(),
            &json!({"team_name": "race-team"}),
            "s",
            &cwd(),
        )
        .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let writer = {
            let store = store.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                for index in 0..50 {
                    let file = Object::new()
                        .set("name", "race-team")
                        .set("revision", index as u64)
                        .set("members", Json::Array(Vec::new()))
                        .finish();
                    match store.write_team_file("race-team", &file) {
                        Ok(()) => {}
                        // Legacy's `writeTeamFileAsync` rejects in this window:
                        // either the mkdir or the write lands on a directory a
                        // concurrent removal just took away.
                        Err(error) => {
                            let text = error.to_string();
                            assert!(
                                text.contains("could not write team file")
                                    || text.contains("could not create team directory"),
                                "{error}"
                            );
                        }
                    }
                }
            })
        };
        let deleter = {
            let store = store.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..50 {
                    store.cleanup_team_directories("race-team").unwrap();
                }
            })
        };
        barrier.wait();
        writer.join().expect("writer");
        deleter.join().expect("deleter");
        if let Some(team_file) = store.read_team_file_json("race-team") {
            assert_eq!(
                team_file.get("name").and_then(Json::as_str),
                Some("race-team")
            );
        }
        // A quiescent write after the race is complete and readable.
        let file = Object::new()
            .set("name", "race-team")
            .set("revision", 999u64)
            .set("members", Json::Array(Vec::new()))
            .finish();
        store.write_team_file("race-team", &file).unwrap();
        assert_eq!(
            store
                .read_team_file_json("race-team")
                .and_then(|file| file.get("revision").and_then(Json::as_u64)),
            Some(999)
        );
        store.cleanup_team_directories("race-team").unwrap();
        assert!(!store.team_exists("race-team"));
    }

    #[test]
    fn sender_name_follows_the_legacy_identity_rules() {
        assert_eq!(TeamIdentity::default().sender_name(), "team-lead");
        assert!(!TeamIdentity::default().is_teammate());
        assert_eq!(
            TeamIdentity {
                agent_name: Some("researcher".into()),
                ..Default::default()
            }
            .sender_name(),
            "researcher"
        );
        assert_eq!(
            TeamIdentity {
                agent_id: Some("a1".into()),
                ..Default::default()
            }
            .sender_name(),
            "teammate"
        );
        assert!(
            TeamIdentity {
                agent_id: Some("a1".into()),
                ..Default::default()
            }
            .is_teammate()
        );
    }

    // ─── team-memory secret guard ───
    //
    // Fake, structurally-valid credentials only (a known prefix plus filler of
    // the right length and alphabet). Nothing here is, or could be, a live key.

    fn fake_github_pat() -> String {
        format!("ghp_{}", "a".repeat(36))
    }

    fn fake_aws_token() -> String {
        // AKIA + 16 chars of [A-Z2-7].
        "AKIA".to_owned() + &"A".repeat(16)
    }

    /// A host-absolute path under the process cwd, so containment tests exercise
    /// the same anchor semantics on Windows (`C:\…`) and POSIX (`/…`).
    ///
    /// POSIX literals like `/home/dev/…` are NOT portable here: on Windows
    /// `Path::is_absolute` requires a drive, so `/tmp/a` is a *relative* path and
    /// `lexical_resolve` correctly cwd-joins it — exactly as Node's `resolve`
    /// does. Asserting against the raw `/tmp/a` string would have been a test
    /// that only passes on one platform, so the anchor is built instead of
    /// written out.
    fn abs(rel: &str) -> PathBuf {
        lexical_resolve(Path::new(&std::env::current_dir().unwrap().join(rel)))
    }

    /// The refusal is a *block*, not a redact-or-warn: legacy returns
    /// `{result: false}` from `validateInput`, which aborts the write. Pinned
    /// here as a byte-for-byte string comparison against the text the real
    /// TypeScript produces (`.tmp-vim-probe/secretguard-oracle.ts`).
    #[test]
    fn team_mem_guard_refuses_with_the_exact_legacy_text() {
        let root = abs("membase/team");
        let hit = root.join("notes.md");
        let error = check_team_mem_secrets(
            &hit,
            &format!("token: {}\n", fake_github_pat()),
            Some(&root),
        )
        .expect("a secret in team memory must be refused");
        assert_eq!(
            error,
            "Content contains potential secrets (GitHub PAT) and cannot be written to team memory. Team memory is shared with all repository collaborators. Remove the sensitive content and try again."
        );
        // Multi-match ordering comes from the rule table, not the text order,
        // and the labels are the special-cased capitalizations: aws-access-token
        // precedes npm-access-token in SECRET_RULES.
        let multi = format!("{}\nnpm_{}\n", fake_aws_token(), "b".repeat(36));
        let error = check_team_mem_secrets(&hit, &multi, Some(&root)).expect("two secrets");
        assert!(
            error.starts_with(
                "Content contains potential secrets (AWS Access Token, NPM Access Token)"
            ),
            "{error}"
        );
        // Byte-exact end of the string too — the sentence order and both
        // full stops are load-bearing, and this repo has had them corrupted.
        assert!(
            error.ends_with("collaborators. Remove the sensitive content and try again."),
            "{error}"
        );
        assert_eq!(error.matches("team memory").count(), 1);
        assert_eq!(error.matches(". ").count(), 2);
    }

    /// What the guard does NOT do, each half proved: content outside the team
    /// directory is never scanned (so an ordinary file with a token in it stays
    /// writable), and clean team content passes.
    #[test]
    fn team_mem_guard_is_conditional_on_the_path_and_on_content() {
        let root = abs("membase/team");
        let secret = format!("{}\n", fake_github_pat());
        // Off-team path + secret ⇒ no refusal.
        assert_eq!(
            check_team_mem_secrets(&abs("work/src/config.ts"), &secret, Some(&root)),
            None
        );
        // Team path + clean content ⇒ no refusal.
        assert_eq!(
            check_team_mem_secrets(
                &root.join("deploy.md"),
                "deploys go through #deploy-queue on Mondays\n",
                Some(&root)
            ),
            None
        );
        // Team path + secret ⇒ refusal, including in a nested subdirectory.
        assert!(
            check_team_mem_secrets(&root.join("nested/deep/c.md"), &secret, Some(&root)).is_some(),
            "a nested team-memory file must be guarded too"
        );
    }

    /// The gate itself. `None` root models `feature('TEAMMEM')` compiling false,
    /// which is the measured state of this checkout, and the probe shows the
    /// legacy guard returning null even on a team path there. An unset
    /// environment must therefore be inert, and an empty/blank value must read
    /// as unset rather than as "the whole filesystem is team memory".
    #[test]
    fn team_mem_guard_stays_inert_when_the_gate_is_closed() {
        let secret = format!("{}\n", fake_github_pat());
        let path = abs("membase/team/x.md");
        // Same path that IS guarded with a root, and must not be without one.
        assert!(check_team_mem_secrets(&path, &secret, Some(&abs("membase/team"))).is_some());
        assert_eq!(check_team_mem_secrets(&path, &secret, None), None);
        for blank in [None, Some(String::new()), Some("   ".to_owned())] {
            assert_eq!(
                team_mem_root_from_raw(blank.clone()),
                None,
                "{blank:?} must read as unset"
            );
        }
        let trimmed = team_mem_root_from_raw(Some("  membase/team  ".to_owned()));
        assert_eq!(trimmed, Some(PathBuf::from("membase/team")));
        // The constant is the documented spelling of the opt-in.
        assert_eq!(TEAM_MEMORY_DIR_ENV, "CODENESS_TEAM_MEMORY_DIR");
    }

    /// `isTeamMemPath`'s containment, row-for-row against the real legacy
    /// function measured on this machine by
    /// `.tmp-vim-probe/secretguard-isteammem-oracle.ts`. Every expectation below
    /// is an oracle row, not a guess; the one place this port diverges is path
    /// *case*, documented on the `containment_case_rules_are_platform_correct`
    /// test below.
    #[test]
    fn is_team_mem_path_boundaries() {
        let root = abs("membase/team");
        let inside = |rel: &str| is_team_mem_path(&abs(rel), &root);
        // oracle: child=true, nested=true
        assert!(inside("membase/team/x.md"));
        assert!(inside("membase/team/nested/deep/c.md"));
        // oracle: "team-evil sibling"=false, "shared-prefix sibling"=false
        assert!(!inside("membase/team-evil/x.md"), "prefix attack");
        assert!(!inside("membase/teamx/x.md"), "shared-prefix name");
        // oracle: unrelated=false
        assert!(!inside("membase/other/x.md"));
        // oracle: "the dir itself"=false and "dir with trailing sep"=false.
        // Legacy's `startsWith(teamDir)` cannot match either, because
        // `getTeamMemPath()` carries a trailing separator (`TEAM_DIR` printed
        // `…\team\`) that `resolve()` strips from the candidate.
        assert!(
            !is_team_mem_path(&root, &root),
            "the team directory path itself is not inside it (legacy startsWith)"
        );
        // oracle: "traversal out"=false, "traversal back in"=true
        assert!(!inside("membase/team/../../outside/passwd"));
        assert!(inside("membase/team/a/../x.md"));
        // oracle: relative=false (resolves against the real cwd, which is not
        // under the team root).
        assert!(!is_team_mem_path(Path::new("relative/x.md"), &root));
    }

    #[test]
    fn team_memory_ops_match_the_legacy_search_and_write_paths() {
        let root = abs("membase/team");
        let root = Some(root.as_path());
        let inside = abs("membase/team/x.md");
        let inside = inside.to_string_lossy();
        let outside = abs("membase/other/x.md");
        let outside = outside.to_string_lossy();
        assert!(is_team_memory_search_payload(
            &json!({"path": inside.as_ref()}),
            root
        ));
        assert!(!is_team_memory_search_payload(
            &json!({"path": outside.as_ref()}),
            root
        ));
        assert!(!is_team_memory_search_payload(
            &json!({"pattern": "x"}),
            root
        ));
        assert!(!is_team_memory_search_payload(
            &json!({"path": inside.as_ref()}),
            None
        ));
        assert!(is_team_memory_write_or_edit(
            crate::agents::FILE_WRITE_TOOL_NAME,
            &json!({"file_path": inside.as_ref()}),
            root
        ));
        assert!(is_team_memory_write_or_edit(
            crate::agents::FILE_EDIT_TOOL_NAME,
            &json!({"path": inside.as_ref()}),
            root
        ));
        assert!(!is_team_memory_write_or_edit(
            "Read",
            &json!({"file_path": inside.as_ref()}),
            root
        ));
        assert!(!is_team_memory_write_or_edit(
            crate::agents::FILE_WRITE_TOOL_NAME,
            &json!({"file_path": outside.as_ref()}),
            root
        ));
        assert!(!is_team_memory_write_or_edit(
            crate::agents::FILE_WRITE_TOOL_NAME,
            &json!({"file_path": inside.as_ref()}),
            None
        ));
    }

    #[test]
    fn team_memory_summary_parts_follow_the_legacy_verbs() {
        let mut parts = Vec::new();
        append_team_memory_summary_parts(
            &mut parts,
            TeamMemoryCounts {
                read: 1,
                search: 2,
                write: 2,
            },
            false,
        );
        assert_eq!(
            parts,
            [
                "Recalled 1 team memory",
                "searched team memories",
                "wrote 2 team memories"
            ]
        );
        let mut parts = vec!["Found 2 files".to_owned()];
        append_team_memory_summary_parts(
            &mut parts,
            TeamMemoryCounts {
                read: 0,
                search: 1,
                write: 1,
            },
            true,
        );
        assert_eq!(
            parts,
            [
                "Found 2 files",
                "searching team memories",
                "writing 1 team memory"
            ]
        );
        let mut empty = Vec::new();
        append_team_memory_summary_parts(&mut empty, TeamMemoryCounts::default(), true);
        assert!(empty.is_empty());
    }

    #[test]
    fn lexical_resolve_normalizes_without_touching_the_filesystem() {
        // Expectations come from the Node oracle, not from intuition:
        // `resolve(base, "a/./b/../c.md")` = `<base>/a/c.md` (one pop), and
        // `"a/./b/../../c.md"` = `<base>/c.md` (two pops) — printed by
        // .tmp-vim-probe/secretguard-resolve-oracle.ts.
        let anchor = abs("membase");
        assert_eq!(
            lexical_resolve(&anchor.join("a/./b/../c.md")),
            anchor.join("a").join("c.md")
        );
        assert_eq!(
            lexical_resolve(&anchor.join("a/./b/../../c.md")),
            anchor.join("c.md")
        );
        assert_eq!(
            lexical_resolve(&anchor.join("./deploy.md")),
            anchor.join("deploy.md")
        );
        // A `..` that would climb past the filesystem root is clamped, and the
        // anchor survives: this is the drive-prefix bug (`PathBuf::pop` on
        // `C:\` yields the bare `C:`, which no longer shares an anchor with
        // anything). Node clamps too: `win32.resolve("C:\\","..")` = `C:\`, and
        // `posix.resolve("/","..","..","etc")` = `/etc`.
        let fs_root = anchor.ancestors().last().unwrap();
        assert!(
            fs_root.is_absolute(),
            "expected an absolute filesystem root, got {fs_root:?}"
        );
        let climbed = lexical_resolve(&fs_root.join("../.."));
        assert!(
            climbed.is_absolute(),
            "climbing above the root must not drop the anchor: {climbed:?}"
        );
        assert_eq!(climbed, lexical_resolve(fs_root));
        // A relative input becomes absolute.
        let made = lexical_resolve(Path::new("relative/file.md"));
        assert!(made.is_absolute());
        assert!(made.ends_with("relative/file.md"));
        // A verbatim Windows form resolves to the same place as the plain one
        // (only meaningful where `\\?\` is a real prefix).
        if cfg!(windows) {
            let plain = lexical_resolve(&anchor.join("x.md"));
            let verbatim = lexical_resolve(Path::new(&format!(r"\\?\{}", plain.display())));
            assert_eq!(verbatim, plain);
        }
    }

    /// A `Write` and an `Edit` scan different texts by design: FileEditTool
    /// passes `new_string`, not the merged document. So leaving an
    /// already-stored secret untouched is not a refusal, and introducing one is.
    /// Proved here because the *call site* chooses the argument, and that choice
    /// is the part that would silently regress.
    #[test]
    fn edit_semantics_scan_the_incoming_string_not_the_merged_file() {
        let root = abs("membase/team");
        let file = root.join("notes.md");
        // An Edit whose new_string is clean is allowed even though the file on
        // disk already contains a secret.
        assert_eq!(
            check_team_mem_secrets(&file, "deploy notes updated", Some(&root)),
            None
        );
        // The same guard, handed the secret as new_string, refuses.
        assert!(
            check_team_mem_secrets(&file, &fake_github_pat(), Some(&root)).is_some(),
            "introducing a secret must be refused"
        );
    }

    /// Windows path comparison is case-insensitive, but legacy's
    /// `resolvedPath.startsWith(teamDir)` is a case-SENSITIVE string compare. The
    /// real `isTeamMemPath` was measured on this machine
    /// (`.tmp-vim-probe/secretguard-isteammem-oracle.ts`): the all-uppercase
    /// spelling of the team root returns **false**, i.e. legacy considers it
    /// off-team and does not guard it, while an uppercase *filename* under a
    /// root-cased directory returns **true**.
    ///
    /// This port deliberately diverges on the first row: on Windows it compares
    /// case-insensitively, so `C:\TEAM\X.MD` is guarded where legacy would let it
    /// through. The direction is the only one worth breaking parity in — a
    /// case-only rename of the config home is a plausible accident on this
    /// filesystem, and missing it would silently disable the guard over the whole
    /// tree. Over-refusing a write is recoverable; leaking a key to collaborators
    /// is not. The second row is the property that must NOT regress: a
    /// shared-prefix sibling stays unguarded, so case-insensitivity is not quietly
    /// becoming substring matching.
    #[test]
    fn containment_case_rules_are_platform_correct() {
        let lower = abs("membase/team");
        let target = lower.join("x.md");
        assert!(
            is_team_mem_path(&target, &lower),
            "identical spelling must contain"
        );
        // Oracle row "shared-prefix sibling" = false, and it must stay false even
        // when the case is flipped, i.e. the boundary is still per-component.
        assert!(!is_team_mem_path(&abs("membase/team-evil/x.md"), &lower));
        assert!(!is_team_mem_path(&abs("membase/teamx/x.md"), &lower));
        // Oracle row "uppercase file only" = true.
        assert!(is_team_mem_path(&lower.join("X.MD"), &lower));

        let flipped =
            lexical_resolve(Path::new(&lower.to_string_lossy().to_uppercase())).join("X.MD");
        let matched = is_team_mem_path(&flipped, &lower);
        if cfg!(windows) {
            // Deliberate divergence from legacy's measured `false` here; see the
            // doc comment. If this ever returns false, the guard is case-disabled
            // on Windows again and the comment above is stale — either way this
            // test is the place that decision gets noticed.
            assert!(
                matched,
                "Windows: case must not disable the guard ({flipped:?} vs {lower:?})"
            );
        } else {
            // POSIX: the oracle's `isTeamMem` is genuinely case-sensitive here,
            // so the uppercase spelling really is another directory and must not
            // match. This branch keeps the widening from leaking onto POSIX.
            assert!(
                !matched,
                "POSIX: an uppercase spelling is a different directory and must not match"
            );
        }
    }
}
