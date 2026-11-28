#![allow(dead_code)]

//! Skill: load a skill (or slash command) from disk and expand its prompt.
//!
//! Ported from `src/tools/SkillTool/SkillTool.ts`,
//! `src/skills/loadSkillsDir.ts` and `src/utils/argumentSubstitution.ts`. Skills
//! live at `<dir>/<name>/SKILL.md` with YAML frontmatter; the expanded prompt is
//! returned to the caller, which is responsible for injecting it into the
//! conversation (the legacy tool relies on the main loop for that).
//!
//! Forked skills (`context: fork`) run in a sub-agent: legacy's
//! `executeForkedSkill` (`SkillTool.ts:122`) delegates to
//! `prepareForkedCommandContext` (`forkedAgent.ts:191`, agent type from
//! `command.agent ?? 'general-purpose'` with fallback to `'general-purpose'`
//! then the first roster entry, error if the roster is empty) + `runAgent` with
//! the skill's `allowedTools` granted to the child. Rust mirrors that through
//! the `crate::agents` request path: [`resolve_forked_agent`] picks the
//! definition, [`crate::agents::run_forked_subagent`] builds and runs the
//! request, and [`execute_with_fork`] renders the legacy forked text.
//!
//! The dispatcher honours legacy's `validateInput` gates that this module can
//! see: blank names are `Invalid skill format` (errorCode 1), unknown names
//! are `Unknown skill` (errorCode 2), `disable-model-invocation` skills are
//! refused through the Skill tool (errorCode 4), and non-prompt commands are
//! not reachable here (errorCode 5 — every discovered SKILL.md is prompt-type).
//! The ant-only remote-skill (`_canonical_*`, EXPLAINED in `validateInput`'s
//! legacy comment) and `checkPermissions` deny/allow/safe-property branches
//! live outside the tool layer, so they are deliberately not ported here.
use super::workspace::Workspace;
use crate::agents::{
    AgentDefinition, SubagentRunOptions, SubagentRunner, active_agents, run_forked_subagent,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

pub const SKILL_TOOL_NAME: &str = "Skill";
/// Legacy's `SkillTool.prompt()` output, verbatim, rendered by `getPrompt()`
/// (`src/tools/SkillTool/prompt.ts:173-196`) and put on the wire by `toolToAPISchema` ->
/// `await tool.prompt({...})` (`src/utils/api.ts:169-178`) — the field Rust's
/// `providers.rs` `schema()` forwards as `&tool.description`.
///
/// Measured, not transcribed: `tests/golden/tool_descriptions_legacy.txt` row `Skill`,
/// **1272 bytes**, captured off the wire under bun from a clean `src/` at `e9d4c49`
/// (`git log e9d4c49..HEAD -- src/` is empty at this base, so the row is still current).
/// Pure ASCII; ends with a newline, as legacy sends it.
///
/// The 668-byte text this replaces was a true PREFIX of legacy's (verified: common prefix =
/// 668 bytes = the whole old string), i.e. the Rust port had dropped the trailing six-bullet
/// "Important:" block — an append-only gap. The block is not decoration:
///
///   * its second bullet is the BLOCKING-REQUIREMENT sentence ("invoke the relevant Skill
///     tool BEFORE generating any other response about the task");
///   * its last bullet is the `<command-name>` rule, which is what stops the duplicate Skill
///     invocation this repo documents elsewhere.
///
/// Note this constant ends WITHOUT the trailing blank line the old escape-quoted literal had
/// implicitly, and WITH legacy's final newline; `prompt()` returns it verbatim, so the
/// advertised bytes are the golden bytes. Pinned byte-equal by
/// `tests/tool_description_fixture.rs::advertised_descriptions_equal_the_legacy_capture`.
pub const SKILL_DESCRIPTION: &str = r#"Execute a skill within the main conversation

When users ask you to perform tasks, check if any of the available skills match. Skills provide specialized capabilities and domain knowledge.

When users reference a "slash command" or "/<something>" (e.g., "/commit", "/review-pr"), they are referring to a skill. Use this tool to invoke it.

How to invoke:
- Use this tool with the skill name and optional arguments
- Examples:
  - `skill: "pdf"` - invoke the pdf skill
  - `skill: "commit", args: "-m 'Fix bug'"` - invoke with arguments
  - `skill: "review-pr", args: "123"` - invoke with arguments
  - `skill: "ms-office-suite:pdf"` - invoke using fully qualified name

Important:
- Available skills are listed in system-reminder messages in the conversation
- When a skill matches the user's request, this is a BLOCKING REQUIREMENT: invoke the relevant Skill tool BEFORE generating any other response about the task
- NEVER mention a skill without actually calling this tool
- Do not invoke a skill that is already running
- Do not use this tool for built-in CLI commands (like /help, /clear, etc.)
- If you see a <command-name> tag in the current conversation turn, the skill has ALREADY been loaded - follow the instructions directly instead of calling this tool again
"#;

/// Where a skill's prompt is expanded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillContext {
    Inline,
    Fork,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillDefinition {
    pub name: String,
    pub display_name: Option<String>,
    pub description: String,
    pub allowed_tools: Vec<String>,
    /// The skill's `shell:` frontmatter: which tool the `!` blocks use.
    pub shell: Option<crate::hooks::HookShell>,
    pub argument_names: Vec<String>,
    pub model: Option<String>,
    pub when_to_use: Option<String>,
    pub disable_model_invocation: bool,
    pub user_invocable: bool,
    pub context: SkillContext,
    pub agent: Option<String>,
    pub base_dir: PathBuf,
    /// The Markdown body with the frontmatter removed.
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillStatus {
    Inline,
    Forked,
}

/// The expanded skill invocation handed back to the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillInvocation {
    pub command_name: String,
    pub prompt: String,
    pub allowed_tools: Vec<String>,
    pub model: Option<String>,
    pub status: SkillStatus,
    pub base_dir: PathBuf,
    /// `Forked` only: the sub-agent that ran the skill (legacy's `agentId`).
    pub agent_id: Option<String>,
    /// `Forked` only: the sub-agent's report (legacy's `result`).
    pub result: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillOutcome {
    pub invocation: SkillInvocation,
    /// The `tool_result` text.
    pub message: String,
}

impl SkillOutcome {
    /// The tool output the caller reports, matching legacy's two schemas.
    ///
    /// The forked arm is exactly `forkedOutputSchema`'s five members
    /// (`SkillTool.ts:315-323`) and the data `executeForkedSkill` returns
    /// (`:276-284`) — no `allowedTools`/`model`, which belong to the inline
    /// arm (`:768-773`). The inline arm is unchanged.
    pub fn to_json(&self) -> Value {
        if self.invocation.status == SkillStatus::Forked {
            return json!({
                "success": true,
                "commandName": self.invocation.command_name,
                "status": "forked",
                "agentId": self.invocation.agent_id.as_deref().unwrap_or_default(),
                "result": self.invocation.result.as_deref().unwrap_or_default(),
            });
        }
        json!({
            "success": true,
            "commandName": self.invocation.command_name,
            "allowedTools": self.invocation.allowed_tools,
            "model": self.invocation.model,
            "status": "inline",
        })
    }
}

/// The session facts a forked skill needs to run its child agent.
///
/// Legacy reads them off `ToolUseContext`: `executeForkedSkill` passes the
/// whole context to `prepareForkedCommandContext` and `runAgent`
/// (`SkillTool.ts:205-236`), which draw the agent roster, parent tool pool,
/// cwd and permission mode from it (`forkedAgent.ts:191-232`).
pub struct SkillForkContext<'a> {
    /// The injected model-call boundary. `None` keeps the honest refusal
    /// instead of reporting a run that never happened.
    pub runner: Option<&'a dyn SubagentRunner>,
    /// `context.options.agentDefinitions.activeAgents`. `None` resolves the
    /// default roster on first fork, so an inline `Skill` call never loads
    /// settings.
    pub definitions: Option<&'a [AgentDefinition]>,
    /// `context.options.tools`, the pool an agent's `tools:` resolves against.
    pub available_tools: &'a [String],
    pub cwd: PathBuf,
    pub parent_session_id: String,
    pub parent_transcript_path: String,
    /// The session's permission mode, which the child inherits.
    pub permission_mode: Option<String>,
    /// The parent's effective model, threaded to `getAgentModel`'s Bedrock
    /// region inheritance (`src/utils/model/agent.ts:51-68`) via
    /// [`SubagentRunOptions::parent_model`]. `None` keeps the spec as-is.
    pub parent_model: Option<String>,
    pub hooks: Option<&'a crate::hooks::ProcessHooks>,
}

impl SkillForkContext<'_> {
    /// The context a caller with no subagent infrastructure can supply.
    fn unavailable() -> Self {
        SkillForkContext {
            runner: None,
            definitions: None,
            available_tools: &[],
            cwd: PathBuf::new(),
            parent_session_id: String::new(),
            parent_transcript_path: String::new(),
            permission_mode: None,
            parent_model: None,
            hooks: None,
        }
    }
}

/// Discovered skills plus the directories they were loaded from.
#[derive(Clone, Debug, Default)]
pub struct SkillSources {
    dirs: Vec<PathBuf>,
    session_id: Option<String>,
    loaded: Option<Vec<SkillDefinition>>,
    /// The `clearSkillCaches()` half of legacy's skill reload. Legacy watches
    /// the skill directories with chokidar and clears its memoized list when a
    /// file settles (`skillChangeDetector.ts:255-278`); this cache polls the
    /// same roots on [`SkillSources::discover`] and drops itself when a
    /// signature moved. The detector is per-source because the roots are: a
    /// session plugin directory only invalidates the registry that includes it.
    detector: crate::skills::SkillChangeDetector,
}

impl SkillSources {
    pub fn new(dirs: Vec<PathBuf>) -> Self {
        Self {
            detector: crate::skills::SkillChangeDetector::new(dirs.clone()),
            dirs,
            session_id: None,
            loaded: None,
        }
    }

    /// Default discovery roots — delegated to
    /// [`crate::skills::skill_roots`] so the `Skill` tool, `/` dispatch and the
    /// command catalog cannot disagree about which directory a skill lives in.
    /// Order matters: [`SkillSources::discover`] keeps the first match per name,
    /// which is legacy's first-wins over
    /// `[managed, user, ...project, ...additional]`
    /// (`src/skills/loadSkillsDir.ts:717-723`, `src/commands.ts:700`).
    pub fn default_for(root: &Path) -> Self {
        Self::new(crate::skills::skill_roots(root))
    }

    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    pub fn add_dir(&mut self, dir: PathBuf) {
        if !self.dirs.contains(&dir) {
            self.detector.add_root(dir.clone());
            self.dirs.push(dir);
            self.loaded = None;
        }
    }

    pub fn set_session_id(&mut self, session_id: Option<String>) {
        self.session_id = session_id;
    }

    pub fn invalidate(&mut self) {
        self.loaded = None;
    }

    /// Scan the configured directories. Directories that do not exist are
    /// skipped; a malformed `SKILL.md` is skipped rather than aborting the scan.
    ///
    /// Before serving the memoized list, poll the skill-change detector and
    /// take a settled reload batch. A change on disk drops the cache, so a
    /// skill created or removed during a session is visible on the next call
    /// without a restart — legacy's subscriber chain (`main.tsx:424` ->
    /// `clearSkillCaches`) has the same observable effect.
    ///
    /// The `ConfigChange` hook veto is passed as "not blocked": this tree has
    /// no `executeConfigChangeHooks` executor, so there is no verdict to ask
    /// for. The parameter exists at the detector seam for the caller that
    /// ports it.
    pub fn discover(&mut self) -> Result<&[SkillDefinition]> {
        self.discover_at(Instant::now())
    }

    /// [`Self::discover`] with the detector clock supplied. Production always
    /// passes `Instant::now()`; a test uses it to prove the poll throttle, the
    /// 300 ms debounce and the invalidation without a sleep.
    pub fn discover_at(&mut self, now: Instant) -> Result<&[SkillDefinition]> {
        if self.detector.take_reload(now, |_| false).is_some() {
            self.loaded = None;
        }
        if self.loaded.is_none() {
            let mut found: Vec<SkillDefinition> = Vec::new();
            for dir in &self.dirs {
                if !dir.is_dir() {
                    continue;
                }
                let entries = fs::read_dir(dir).with_context(|| {
                    format!("could not read skills directory {}", dir.display())
                })?;
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_dir() {
                        continue;
                    }
                    let manifest = path.join("SKILL.md");
                    if !manifest.is_file() {
                        continue;
                    }
                    let Ok(content) = fs::read_to_string(&manifest) else {
                        continue;
                    };
                    let Ok(definition) = parse_skill(&manifest, &content) else {
                        continue;
                    };
                    if !found
                        .iter()
                        .any(|existing| existing.name == definition.name)
                    {
                        found.push(definition);
                    }
                }
            }
            found.sort_by(|left, right| left.name.cmp(&right.name));
            self.loaded = Some(found);
        }
        Ok(self.loaded.as_deref().unwrap_or_default())
    }

    pub fn list(&mut self) -> Result<Vec<SkillDefinition>> {
        Ok(self.discover()?.to_vec())
    }

    /// Look up a skill by name. A `plugin:skill` name resolves on the part after
    /// the colon, and a leading `/` is accepted for slash-command compatibility.
    pub fn resolve(&mut self, name: &str) -> Result<Option<SkillDefinition>> {
        let wanted = name.trim().trim_start_matches('/');
        let wanted = wanted.rsplit(':').next().unwrap_or(wanted);
        Ok(self
            .discover()?
            .iter()
            .find(|skill| skill.name == wanted)
            .cloned())
    }

    /// `getPromptForCommand`: base-directory header, argument substitution and
    /// placeholder replacement.
    pub fn expand(&self, skill: &SkillDefinition, args: Option<&str>) -> String {
        let mut content = format!(
            "Base directory for this skill: {}\n\n{}",
            skill.base_dir.display(),
            skill.content
        );
        content = substitute_arguments(&content, args, true, &skill.argument_names);
        let skill_dir = if cfg!(windows) {
            skill.base_dir.to_string_lossy().replace('\\', "/")
        } else {
            skill.base_dir.to_string_lossy().into_owned()
        };
        content = content.replace("${CLAUDE_SKILL_DIR}", &skill_dir);
        if let Some(session_id) = &self.session_id {
            content = content.replace("${CLAUDE_SESSION_ID}", session_id);
        }
        content
    }
}

/// Split a frontmatter block from a Markdown document.
///
/// Returns `(frontmatter, body)`; without a leading `---` fence the whole
/// document is the body and the frontmatter is empty.
pub fn split_frontmatter(document: &str) -> (&str, &str) {
    let trimmed = document.strip_prefix('\u{feff}').unwrap_or(document);
    let rest = match trimmed.strip_prefix("---\n") {
        Some(rest) => rest,
        None => match trimmed.strip_prefix("---\r\n") {
            Some(rest) => rest,
            None => return ("", document),
        },
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']).trim_end() == "---" {
            let frontmatter = &rest[..offset];
            let body = &rest[offset + line.len()..];
            return (frontmatter, body);
        }
        offset += line.len();
    }
    ("", document)
}

/// Parse a minimal YAML subset: `key: value`, inline `[a, b]` lists and block
/// `- item` lists. Unknown structures are ignored.
pub fn parse_frontmatter(frontmatter: &str) -> Vec<(String, Value)> {
    let mut entries: Vec<(String, Value)> = Vec::new();
    let mut pending_list: Option<String> = None;
    for raw_line in frontmatter.lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        let trimmed = line.trim_start();
        if let Some(item) = trimmed.strip_prefix("- ") {
            if let Some(key) = &pending_list {
                if let Some((_, Value::Array(items))) =
                    entries.iter_mut().find(|(name, _)| name == key)
                {
                    items.push(Value::String(unquote(item.trim())));
                }
                continue;
            }
        }
        if indented {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim().to_owned();
        let value = value.trim();
        if value.is_empty() {
            pending_list = Some(key.clone());
            entries.push((key, Value::Array(Vec::new())));
            continue;
        }
        pending_list = None;
        if value.starts_with('[') && value.ends_with(']') {
            let items = value[1..value.len() - 1]
                .split(',')
                .map(|item| Value::String(unquote(item.trim())))
                .filter(|item| item.as_str().is_some_and(|text| !text.is_empty()))
                .collect();
            entries.push((key, Value::Array(items)));
            continue;
        }
        if let Some((_, existing)) = entries.iter_mut().find(|(name, _)| *name == key) {
            *existing = Value::String(unquote(value));
        } else {
            entries.push((key, Value::String(unquote(value))));
        }
    }
    entries
}

fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        return value[1..value.len() - 1].to_owned();
    }
    value.to_owned()
}

fn frontmatter_str(entries: &[(String, Value)], key: &str) -> Option<String> {
    entries
        .iter()
        .find(|(name, _)| name == key)
        .and_then(|(_, value)| value.as_str())
        .map(str::to_owned)
}

fn frontmatter_bool(entries: &[(String, Value)], key: &str) -> Option<bool> {
    match frontmatter_str(entries, key)?.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// `parseSlashCommandToolsFromFrontmatter`.
pub fn parse_allowed_tools(value: Option<&Value>) -> Vec<String> {
    match value {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .flat_map(|item| item.split(','))
            .map(|item| item.trim().to_owned())
            .filter(|item| !item.is_empty())
            .collect(),
        Some(Value::String(text)) => text
            .split([',', ' '])
            .map(|item| item.trim().to_owned())
            .filter(|item| !item.is_empty())
            .collect(),
        Some(_) => Vec::new(),
    }
}

/// `parseArgumentNames`.
pub fn parse_argument_names(value: Option<&Value>) -> Vec<String> {
    let valid = |name: &str| !name.trim().is_empty() && !name.chars().all(|ch| ch.is_ascii_digit());
    match value {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| valid(name))
            .map(str::to_owned)
            .collect(),
        Some(Value::String(text)) => text
            .split_whitespace()
            .filter(|name| valid(name))
            .map(str::to_owned)
            .collect(),
        Some(_) => Vec::new(),
    }
}

/// Parse a `SKILL.md` file into a skill definition.
pub fn parse_skill(manifest: &Path, document: &str) -> Result<SkillDefinition> {
    let base_dir = manifest
        .parent()
        .context("SKILL.md must have a parent directory")?
        .to_path_buf();
    let directory_name = base_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();
    let (frontmatter, body) = split_frontmatter(document);
    let entries = parse_frontmatter(frontmatter);
    // Identity is the directory, matching `src/skills/loadSkillsDir.ts:452` ->
    // `Command.name` at :319. Frontmatter `name:` is `displayName` only
    // (:238-239) and is never a lookup or permission key; the model-facing
    // listing prints `cmd.name` (`src/tools/SkillTool/prompt.ts:65`). This site
    // used to prefer the frontmatter label, which made it a second, divergent
    // implementation of the same rule -- `Skill(skill: "foo")` could resolve to a
    // different skill than the `Skill(foo)` permission rule matched.
    let name = directory_name;
    if name.is_empty() {
        bail!("skill has no name");
    }
    let description = frontmatter_str(&entries, "description").unwrap_or_else(|| {
        body.lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .unwrap_or_default()
            .to_owned()
    });
    let context = match frontmatter_str(&entries, "context").as_deref() {
        Some("fork") => SkillContext::Fork,
        _ => SkillContext::Inline,
    };
    Ok(SkillDefinition {
        display_name: frontmatter_str(&entries, "name"),
        name,
        description,
        allowed_tools: parse_allowed_tools(
            entries
                .iter()
                .find(|(key, _)| key == "allowed-tools")
                .map(|(_, value)| value),
        ),
        argument_names: parse_argument_names(
            entries
                .iter()
                .find(|(key, _)| key == "arguments")
                .map(|(_, value)| value),
        ),
        shell: frontmatter_str(&entries, "shell")
            .as_deref()
            .and_then(crate::skills::parse_shell_frontmatter),
        model: frontmatter_str(&entries, "model"),
        when_to_use: frontmatter_str(&entries, "when_to_use"),
        disable_model_invocation: frontmatter_bool(&entries, "disable-model-invocation")
            .unwrap_or(false),
        user_invocable: frontmatter_bool(&entries, "user-invocable").unwrap_or(true),
        context,
        agent: frontmatter_str(&entries, "agent"),
        base_dir,
        content: body.trim_start_matches(['\r', '\n']).to_owned(),
    })
}

/// `parseArguments`: split an argument string into shell-style tokens.
pub fn parse_arguments(args: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut chars = args.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' | '\n' | '\r' if !has_token => {}
            ' ' | '\t' | '\n' | '\r' => {
                tokens.push(std::mem::take(&mut current));
                has_token = false;
            }
            '\'' | '"' => {
                has_token = true;
                let quote = ch;
                for inner in chars.by_ref() {
                    if inner == quote {
                        break;
                    }
                    current.push(inner);
                }
            }
            '\\' => {
                has_token = true;
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            _ => {
                has_token = true;
                current.push(ch);
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

/// `substituteArguments`.
///
/// The legacy implementation uses four sequential regular-expression passes
/// with negative lookahead. Rust's `regex` crate has no look-around, so the
/// same four passes are implemented with explicit scanning; the substitution
/// order and the "not followed by a word character" rules are unchanged.
pub fn substitute_arguments(
    content: &str,
    args: Option<&str>,
    append_if_no_placeholder: bool,
    argument_names: &[String],
) -> String {
    let Some(args) = args else {
        return content.to_owned();
    };
    let parsed = parse_arguments(args);
    let original = content.to_owned();
    let mut content = replace_named(content, argument_names, &parsed);
    content = replace_arguments_index(&content, &parsed);
    content = replace_shorthand_index(&content, &parsed);
    content = content.replace("$ARGUMENTS", args);
    if content == original && append_if_no_placeholder && !args.is_empty() {
        content = format!("{content}\n\nARGUMENTS: {args}");
    }
    content
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Replace `$name` for each declared argument name.
fn replace_named(content: &str, names: &[String], parsed: &[String]) -> String {
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let mut matched = None;
        for (index, name) in names.iter().enumerate() {
            if name.is_empty() || !after.starts_with(name.as_str()) {
                continue;
            }
            let following = after[name.len()..].chars().next();
            let blocked = following == Some('[') || following.is_some_and(is_word_char);
            if !blocked {
                matched = Some((index, name.len()));
                break;
            }
        }
        match matched {
            Some((index, length)) => {
                out.push_str(parsed.get(index).map(String::as_str).unwrap_or(""));
                rest = &after[length..];
            }
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Replace `$ARGUMENTS[n]`.
fn replace_arguments_index(content: &str, parsed: &[String]) -> String {
    const PREFIX: &str = "$ARGUMENTS[";
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(at) = rest.find(PREFIX) {
        out.push_str(&rest[..at]);
        let after = &rest[at + PREFIX.len()..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        let tail = &after[digits.len()..];
        match (digits.is_empty(), tail.strip_prefix(']')) {
            (false, Some(tail)) => {
                let index: usize = digits.parse().unwrap_or(usize::MAX);
                out.push_str(parsed.get(index).map(String::as_str).unwrap_or(""));
                rest = tail;
            }
            _ => {
                out.push_str(PREFIX);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Replace `$0`, `$1`, ... when not followed by a word character.
fn replace_shorthand_index(content: &str, parsed: &[String]) -> String {
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        let tail = &after[digits.len()..];
        let blocked = tail.chars().next().is_some_and(is_word_char);
        if digits.is_empty() || blocked {
            out.push('$');
            rest = after;
            continue;
        }
        let index: usize = digits.parse().unwrap_or(usize::MAX);
        out.push_str(parsed.get(index).map(String::as_str).unwrap_or(""));
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Execute a `Skill` call.
///
/// Legacy `validateInput` order (`SkillTool.ts:356-431`): blank trimmed name
/// is `Invalid skill format` (errorCode 1), an unknown name is `Unknown skill`
/// (errorCode 2), a `disableModelInvocation` skill is refused through the
/// Skill tool (errorCode 4). Non-prompt commands (errorCode 5) cannot occur
/// here: every discovered SKILL.md is prompt-type. The ant-only
/// `_canonical_*` remote-skill arm and `checkPermissions` live outside this
/// layer and are not ported.
pub fn execute(sources: &mut SkillSources, input: &Value) -> Result<SkillOutcome> {
    execute_with_fork(sources, input, &SkillForkContext::unavailable())
}

/// Execute a `Skill` call with the session facts a `context: fork` skill needs.
///
/// The gates and the inline arm are identical to [`execute`]. The forked arm is
/// `executeForkedSkill` (`SkillTool.ts:122-289`): expand the skill with
/// [`SkillSources::expand`] (legacy `getPromptForCommand`), resolve the child
/// agent (`command.agent ?? 'general-purpose'`, then the roster's
/// `general-purpose`, then its first entry — `forkedAgent.ts:211-221`), run it
/// synchronously through [`run_forked_subagent`], and report
/// `{status: "forked", agentId, result}` with the legacy tool_result text
/// (`SkillTool.ts:843-862`).
pub fn execute_with_fork(
    sources: &mut SkillSources,
    input: &Value,
    fork: &SkillForkContext<'_>,
) -> Result<SkillOutcome> {
    Workspace::validate_input(input, &["skill"], &["args"])?;
    let requested = Workspace::input_str(input, "skill")?;
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        bail!("Invalid skill format: {requested}");
    }
    let args = input.get("args").and_then(Value::as_str);
    let Some(skill) = sources.resolve(trimmed)? else {
        bail!("Unknown skill: {trimmed}");
    };
    if skill.disable_model_invocation {
        bail!(
            "Skill {} cannot be used with {} tool due to disable-model-invocation",
            skill.name,
            SKILL_TOOL_NAME
        );
    }
    let prompt = sources.expand(&skill, args);
    let shell = match skill.shell {
        Some(crate::hooks::HookShell::PowerShell) => crate::prompt_shell::PromptShell::PowerShell,
        _ => crate::prompt_shell::PromptShell::Bash,
    };
    let prompt = crate::prompt_shell::expand_shell_blocks_with(
        &prompt,
        &skill.allowed_tools,
        &fork.cwd,
        shell,
        crate::tools::powershell_tool_enabled_from_process(),
    )
    .map_err(|error| anyhow::anyhow!(error.message))?;
    if skill.context == SkillContext::Fork {
        let Some(runner) = fork.runner else {
            bail!(
                "Skill \"{}\" requires forked execution, which is not available in this session.",
                skill.name
            );
        };
        let default_roster;
        let definitions = match fork.definitions {
            Some(definitions) => definitions,
            None => {
                default_roster = super::agent_tool::default_roster();
                &default_roster
            }
        };
        let definition = resolve_forked_agent(definitions, &skill)?;
        let options = SubagentRunOptions {
            parent_tool_use_id: None,
            available_tools: fork.available_tools.to_vec(),
            model_override: None,
            parent_model: fork.parent_model.clone(),
            cwd: fork.cwd.clone(),
            parent_session_id: fork.parent_session_id.clone(),
            parent_transcript_path: fork.parent_transcript_path.clone(),
            permission_mode: fork.permission_mode.clone(),
            // `executeForkedSkill` always passes `isAsync: false`
            // (`SkillTool.ts:231`).
            background: false,
        };
        let forked = run_forked_subagent(
            &definition,
            &format!("Execute skill: {}", skill.name),
            &prompt,
            skill.model.clone(),
            &skill.allowed_tools,
            &options,
            runner,
            fork.hooks,
        )?;
        let message = format!(
            "Skill \"{}\" completed (forked execution).\n\nResult:\n{}",
            skill.name, forked.result
        );
        let invocation = SkillInvocation {
            command_name: skill.name.clone(),
            prompt,
            allowed_tools: skill.allowed_tools.clone(),
            model: skill.model.clone(),
            status: SkillStatus::Forked,
            base_dir: skill.base_dir.clone(),
            agent_id: Some(forked.agent_id),
            result: Some(forked.result),
        };
        return Ok(SkillOutcome {
            invocation,
            message,
        });
    }
    let invocation = SkillInvocation {
        command_name: skill.name.clone(),
        prompt,
        allowed_tools: skill.allowed_tools.clone(),
        model: skill.model.clone(),
        status: SkillStatus::Inline,
        base_dir: skill.base_dir.clone(),
        agent_id: None,
        result: None,
    };
    let message = format!("Launching skill: {}", invocation.command_name);
    Ok(SkillOutcome {
        invocation,
        message,
    })
}

/// `prepareForkedCommandContext`'s agent lookup (`forkedAgent.ts:211-221`).
///
/// The requested agent wins; a missing one falls back to `general-purpose`,
/// then to the roster's first entry. An empty roster is legacy's
/// `throw new Error('No agent available for forked execution')`.
fn resolve_forked_agent(
    definitions: &[AgentDefinition],
    skill: &SkillDefinition,
) -> Result<AgentDefinition> {
    let agents = active_agents(definitions);
    let wanted = skill.agent.as_deref().unwrap_or("general-purpose");
    agents
        .iter()
        .find(|agent| agent.agent_type == wanted)
        .or_else(|| {
            agents
                .iter()
                .find(|agent| agent.agent_type == "general-purpose")
        })
        .or_else(|| agents.first())
        .cloned()
        .context("No agent available for forked execution")
}

/// The prompt shown for the Skill tool.
pub fn prompt() -> String {
    SKILL_DESCRIPTION.to_owned()
}

pub(crate) fn definition() -> super::ToolDefinition {
    super::ToolDefinition::new(
        SKILL_TOOL_NAME,
        prompt(),
        json!({
            "type": "object",
            "properties": {
                "skill": {"type": "string", "description": "The skill name. E.g., \"commit\", \"review-pr\", or \"pdf\""},
                "args": {"type": "string", "description": "Optional arguments for the skill"}
            },
            "required": ["skill"],
            "additionalProperties": false
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn write_skill(root: &Path, name: &str, document: &str) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join("SKILL.md");
        fs::write(&manifest, document).unwrap();
        manifest
    }

    #[test]
    fn parses_frontmatter_and_body() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = write_skill(
            dir.path(),
            "commit",
            "---\nname: commit\ndescription: Create a commit\nallowed-tools: Bash, Read\narguments: message\neffort: high\n---\n\nCommit the changes with $ARGUMENTS\n",
        );
        let document = fs::read_to_string(&manifest).unwrap();
        let skill = parse_skill(&manifest, &document).unwrap();
        assert_eq!(skill.name, "commit");
        assert_eq!(skill.description, "Create a commit");
        assert_eq!(skill.allowed_tools, vec!["Bash", "Read"]);
        assert_eq!(skill.argument_names, vec!["message"]);
        assert_eq!(skill.context, SkillContext::Inline);
        assert!(skill.user_invocable);
        assert_eq!(skill.content.trim(), "Commit the changes with $ARGUMENTS");
    }

    #[test]
    fn inline_and_block_lists_parse() {
        let entries = parse_frontmatter(
            "allowed-tools: [Bash, Read]\narguments:\n  - one\n  - two\nmodel: sonnet\n",
        );
        assert_eq!(
            entries
                .iter()
                .find(|(key, _)| key == "allowed-tools")
                .unwrap()
                .1,
            json!(["Bash", "Read"])
        );
        assert_eq!(
            entries
                .iter()
                .find(|(key, _)| key == "arguments")
                .unwrap()
                .1,
            json!(["one", "two"])
        );
        assert_eq!(
            entries.iter().find(|(key, _)| key == "model").unwrap().1,
            json!("sonnet")
        );
    }

    #[test]
    fn substitution_matches_the_legacy_rules() {
        assert_eq!(
            substitute_arguments("a $ARGUMENTS b", Some("x y"), true, &[]),
            "a x y b"
        );
        assert_eq!(
            substitute_arguments("$0-$1", Some("one two"), true, &[]),
            "one-two"
        );
        assert_eq!(
            substitute_arguments("$ARGUMENTS[1]", Some("one two"), true, &[]),
            "two"
        );
        // Named arguments map to positional arguments, matching the legacy
        // `argumentNames[i] -> parsedArgs[i]` rule; `$ARGUMENTS` carries the
        // whole string.
        assert_eq!(
            substitute_arguments(
                "$message",
                Some("hello world"),
                true,
                &["message".to_string()]
            ),
            "hello"
        );
        assert_eq!(
            substitute_arguments(
                "$message|$ARGUMENTS",
                Some("hello world"),
                true,
                &["message".to_string()]
            ),
            "hello|hello world"
        );
        // No placeholder: args are appended.
        assert_eq!(
            substitute_arguments("body", Some("tail"), true, &[]),
            "body\n\nARGUMENTS: tail"
        );
        // Empty args still clear placeholders, and do not append.
        assert_eq!(
            substitute_arguments("[$ARGUMENTS]", Some(""), true, &[]),
            "[]"
        );
        assert_eq!(substitute_arguments("body", Some(""), true, &[]), "body");
        // No args at all leaves the content untouched.
        assert_eq!(
            substitute_arguments("$ARGUMENTS", None, true, &[]),
            "$ARGUMENTS"
        );
        // A placeholder followed by a word character (or `[`) is not a match.
        assert_eq!(
            substitute_arguments("$messageX", Some("a b"), true, &["message".to_string()]),
            "$messageX\n\nARGUMENTS: a b"
        );
        assert_eq!(
            substitute_arguments("$1a", Some("one"), true, &[]),
            "$1a\n\nARGUMENTS: one"
        );
        // A malformed index is left to the plain `$ARGUMENTS` pass, exactly as
        // the legacy `replaceAll('$ARGUMENTS', args)` would treat it.
        assert_eq!(
            substitute_arguments("$ARGUMENTS[x]", Some("one"), true, &[]),
            "one[x]"
        );
        // An unset index expands to nothing.
        assert_eq!(substitute_arguments("[$5]", Some("one"), true, &[]), "[]");
    }

    #[test]
    fn argument_parsing_handles_quotes_and_falls_back() {
        assert_eq!(parse_arguments("a b c"), vec!["a", "b", "c"]);
        assert_eq!(
            parse_arguments("a \"hello world\" c"),
            vec!["a", "hello world", "c"]
        );
        assert_eq!(parse_arguments("a 'x y'"), vec!["a", "x y"]);
        assert!(parse_arguments("   ").is_empty());
    }

    #[test]
    fn discovery_expands_skills_and_reports_launch_message() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(
            dir.path(),
            "commit",
            "---\ndescription: Create a commit\n---\nCommit $ARGUMENTS now\n",
        );
        write_skill(dir.path(), "empty", "---\ndescription: Nothing\n---\n");
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        let outcome =
            execute(&mut sources, &json!({"skill": "commit", "args": "the fix"})).unwrap();
        assert_eq!(outcome.message, "Launching skill: commit");
        assert!(outcome.invocation.prompt.contains("Commit the fix now"));
        assert!(
            outcome
                .invocation
                .prompt
                .starts_with("Base directory for this skill: ")
        );
        assert!(
            outcome
                .invocation
                .prompt
                .contains(&dir.path().join("commit").display().to_string())
        );
        assert_eq!(outcome.to_json()["status"], "inline");
        assert_eq!(outcome.to_json()["commandName"], "commit");

        // A leading slash and a plugin-qualified name both resolve.
        assert!(sources.resolve("/commit").unwrap().is_some());
        assert!(sources.resolve("plug:commit").unwrap().is_some());
        let error = execute(&mut sources, &json!({"skill": "nope"})).unwrap_err();
        assert!(error.to_string().contains("Unknown skill: nope"), "{error}");
    }

    #[test]
    fn skill_dir_and_session_placeholders_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(
            dir.path(),
            "paths",
            "---\ndescription: d\n---\nRun ${CLAUDE_SKILL_DIR}/run.sh for ${CLAUDE_SESSION_ID}\n",
        );
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        let without = execute(&mut sources, &json!({"skill": "paths"})).unwrap();
        assert!(without.invocation.prompt.contains("${CLAUDE_SESSION_ID}"));
        sources.set_session_id(Some("session-1".into()));
        let with = execute(&mut sources, &json!({"skill": "paths"})).unwrap();
        assert!(with.invocation.prompt.contains("for session-1"));
        assert!(!with.invocation.prompt.contains("${CLAUDE_SKILL_DIR}"));
    }

    #[test]
    fn forked_skills_are_reported_as_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(
            dir.path(),
            "forked",
            "---\ndescription: d\ncontext: fork\n---\nbody\n",
        );
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        let error = execute(&mut sources, &json!({"skill": "forked"})).unwrap_err();
        assert!(
            error.to_string().contains("requires forked execution"),
            "{error}"
        );
    }

    #[derive(Default)]
    struct RecordingForkRunner {
        seen: std::cell::RefCell<Vec<(crate::agents::SubagentRequest, Vec<String>)>>,
        reply: std::cell::RefCell<Option<String>>,
    }

    impl RecordingForkRunner {
        fn replying(text: Option<&str>) -> Self {
            Self {
                reply: std::cell::RefCell::new(text.map(str::to_owned)),
                ..Self::default()
            }
        }

        fn requests(&self) -> Vec<(crate::agents::SubagentRequest, Vec<String>)> {
            self.seen.borrow().clone()
        }
    }

    impl crate::agents::SubagentRunner for RecordingForkRunner {
        fn run(
            &self,
            _request: &crate::agents::SubagentRequest,
        ) -> Result<crate::agents::SubagentOutcome> {
            panic!("a forked skill must dispatch through run_with_grants");
        }

        fn run_with_grants(
            &self,
            request: &crate::agents::SubagentRequest,
            granted_tools: &[String],
        ) -> Result<crate::agents::SubagentOutcome> {
            self.seen
                .borrow_mut()
                .push((request.clone(), granted_tools.to_vec()));
            Ok(crate::agents::SubagentOutcome {
                last_assistant_message: self.reply.borrow().clone(),
                ..Default::default()
            })
        }
    }

    fn fork_context<'a>(
        runner: &'a dyn crate::agents::SubagentRunner,
        definitions: &'a [AgentDefinition],
        available_tools: &'a [String],
    ) -> SkillForkContext<'a> {
        SkillForkContext {
            runner: Some(runner),
            definitions: Some(definitions),
            available_tools,
            cwd: PathBuf::from("C:/work"),
            parent_session_id: "session-fork".into(),
            parent_transcript_path: "parent.jsonl".into(),
            permission_mode: Some("acceptEdits".into()),
            parent_model: None,
            hooks: None,
        }
    }

    #[test]
    fn forked_skill_dispatches_the_legacy_prompt_and_settings_to_the_runner() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(
            dir.path(),
            "forked",
            "---\ndescription: d\ncontext: fork\nagent: missing\nallowed-tools: [Bash, Read]\nmodel: haiku\n---\nDo $ARGUMENTS\n",
        );
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        let runner = RecordingForkRunner::replying(Some("the child report"));
        // A definition-level `background` must not promote the run: legacy's
        // forked skill calls `runAgent` with `isAsync: false`.
        let mut definitions = crate::agents::built_in_agents();
        definitions
            .iter_mut()
            .find(|agent| agent.agent_type == "general-purpose")
            .unwrap()
            .background = true;
        let available = vec!["Read".to_owned(), "Write".to_owned(), "Bash".to_owned()];
        let context = fork_context(&runner, &definitions, &available);

        let outcome = execute_with_fork(
            &mut sources,
            &json!({"skill": "forked", "args": "the thing"}),
            &context,
        )
        .unwrap();

        let seen = runner.requests();
        assert_eq!(seen.len(), 1, "exactly one child run");
        let (request, grants) = &seen[0];
        // `getPromptForCommand` -> base-directory header + argument
        // substitution, the exact text `runAgent` receives as its user message.
        assert_eq!(
            request.prompt,
            format!(
                "Base directory for this skill: {}\n\nDo the thing\n",
                dir.path().join("forked").display()
            )
        );
        // `command.agent` names nothing here, so legacy's first fallback wins.
        assert_eq!(request.agent_type, "general-purpose");
        // `getAgentModel` prioritises the skill's model over the definition's.
        assert_eq!(request.model.as_deref(), Some("haiku"));
        assert_eq!(request.tools, available, "a wildcard agent gets the pool");
        assert!(!request.is_async && !request.background);
        assert_eq!(grants, &vec!["Bash".to_owned(), "Read".to_owned()]);
        assert_eq!(request.cwd, PathBuf::from("C:/work"));
        assert_eq!(request.permission_mode.as_deref(), Some("acceptEdits"));
        assert_eq!(
            request.parent_advertised_tools.as_deref(),
            Some(available.as_slice())
        );

        assert_eq!(outcome.invocation.status, SkillStatus::Forked);
        assert_eq!(
            outcome.invocation.agent_id.as_deref(),
            Some(request.agent_id.as_str())
        );
        assert_eq!(
            outcome.invocation.result.as_deref(),
            Some("the child report")
        );
        assert_eq!(
            outcome.message,
            "Skill \"forked\" completed (forked execution).\n\nResult:\nthe child report"
        );
        assert_eq!(
            outcome.invocation.prompt, request.prompt,
            "the invocation carries the prompt the child ran"
        );

        // `forkedOutputSchema` has exactly these five members.
        let value = outcome.to_json();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["agentId", "commandName", "result", "status", "success"]
        );
        assert_eq!(value["success"], true);
        assert_eq!(value["commandName"], "forked");
        assert_eq!(value["status"], "forked");
        assert_eq!(value["agentId"], request.agent_id);
        assert_eq!(value["result"], "the child report");
    }

    /// `getAgentModel`'s Bedrock region inheritance on the forked-skill path
    /// (agent.ts:51-95): the skill's alias model inherits the parent's eu
    /// prefix; with no parent model the alias passes through unchanged.
    #[test]
    fn forked_skill_inherits_the_parents_bedrock_region_prefix() {
        static REGION_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = REGION_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let old = std::env::var_os("CLAUDE_CODE_USE_BEDROCK");
        // SAFETY: REGION_ENV_LOCK serialises this module's env-touching tests
        // and the lane wrapper runs the suite with --test-threads=1; the prior
        // value is restored below before the guard drops.
        unsafe { std::env::set_var("CLAUDE_CODE_USE_BEDROCK", "1") };
        let dir = tempfile::tempdir().unwrap();
        write_skill(
            dir.path(),
            "forked",
            "---\ndescription: d\ncontext: fork\nmodel: haiku\n---\nbody\n",
        );
        let definitions = crate::agents::built_in_agents();
        let available = vec!["Read".to_owned()];

        let runner = RecordingForkRunner::replying(Some("ok"));
        let mut context = fork_context(&runner, &definitions, &available);
        context.parent_model = Some("eu.anthropic.claude-opus-4-6-v1".to_owned());
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        execute_with_fork(&mut sources, &json!({"skill": "forked"}), &context).unwrap();
        assert_eq!(
            runner.requests()[0].0.model.as_deref(),
            Some("eu.anthropic.claude-haiku-4-5-20251001-v1:0")
        );

        // Absent parent model: no prefix to inherit, the alias stays raw.
        let runner = RecordingForkRunner::replying(Some("ok"));
        let context = fork_context(&runner, &definitions, &available);
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        execute_with_fork(&mut sources, &json!({"skill": "forked"}), &context).unwrap();
        assert_eq!(runner.requests()[0].0.model.as_deref(), Some("haiku"));

        // SAFETY: same lock; restore the pre-test environment.
        unsafe {
            match old {
                Some(value) => std::env::set_var("CLAUDE_CODE_USE_BEDROCK", value),
                None => std::env::remove_var("CLAUDE_CODE_USE_BEDROCK"),
            }
        };
    }

    #[test]
    fn forked_skill_agent_resolution_matches_the_legacy_fallbacks() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(
            dir.path(),
            "forked",
            "---\ndescription: d\ncontext: fork\nagent: missing\n---\nbody\n",
        );
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        let available: Vec<String> = Vec::new();
        let runner = RecordingForkRunner::replying(Some("ok"));

        // No `general-purpose` in the roster: `agents[0]` wins. `active_agents`
        // sorts by type, so the Plan-only roster resolves to Plan.
        let plan_only: Vec<AgentDefinition> = crate::agents::built_in_agents()
            .into_iter()
            .filter(|agent| agent.agent_type == "Plan")
            .collect();
        execute_with_fork(
            &mut sources,
            &json!({"skill": "forked"}),
            &fork_context(&runner, &plan_only, &available),
        )
        .unwrap();
        assert_eq!(runner.requests()[0].0.agent_type, "Plan");

        // An empty roster is legacy's explicit throw.
        let error = execute_with_fork(
            &mut sources,
            &json!({"skill": "forked"}),
            &fork_context(&runner, &[], &available),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "No agent available for forked execution");
    }

    #[test]
    fn forked_skill_result_falls_back_to_the_legacy_default_text() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(
            dir.path(),
            "forked",
            "---\ndescription: d\ncontext: fork\n---\nbody\n",
        );
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        let runner = RecordingForkRunner::replying(None);
        let available = Vec::new();
        let outcome = execute_with_fork(
            &mut sources,
            &json!({"skill": "forked"}),
            &fork_context(&runner, &crate::agents::built_in_agents(), &available),
        )
        .unwrap();
        assert_eq!(
            outcome.invocation.result.as_deref(),
            Some("Skill execution completed")
        );
        assert_eq!(
            outcome.message,
            "Skill \"forked\" completed (forked execution).\n\nResult:\nSkill execution completed"
        );
    }

    #[test]
    fn inline_skills_do_not_dispatch_a_forked_run() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(dir.path(), "inline", "---\ndescription: d\n---\nbody\n");
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        let runner = RecordingForkRunner::replying(Some("must not run"));
        let available = vec!["Read".to_owned()];
        let outcome = execute_with_fork(
            &mut sources,
            &json!({"skill": "inline"}),
            &fork_context(&runner, &crate::agents::built_in_agents(), &available),
        )
        .unwrap();
        assert!(runner.requests().is_empty());
        assert_eq!(outcome.invocation.status, SkillStatus::Inline);
        assert_eq!(outcome.message, "Launching skill: inline");
        assert_eq!(outcome.to_json()["status"], "inline");
    }

    #[test]
    fn validate_input_gates_match_legacy() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(
            dir.path(),
            "useronly",
            "---\ndescription: d\ndisable-model-invocation: true\n---\nbody\n",
        );
        write_skill(dir.path(), "ok", "---\ndescription: d\n---\nbody\n");
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        // Blank name: legacy errorCode 1.
        let blank = execute(&mut sources, &json!({"skill": "  "})).unwrap_err();
        assert!(
            blank.to_string().contains("Invalid skill format"),
            "{blank}"
        );
        // Unknown name: legacy errorCode 2.
        let unknown = execute(&mut sources, &json!({"skill": "nope"})).unwrap_err();
        assert!(
            unknown.to_string().contains("Unknown skill: nope"),
            "{unknown}"
        );
        // disable-model-invocation: legacy errorCode 4.
        let blocked = execute(&mut sources, &json!({"skill": "useronly"})).unwrap_err();
        assert!(
            blocked
                .to_string()
                .contains("cannot be used with Skill tool due to disable-model-invocation"),
            "{blocked}"
        );
        // A normal skill still launches.
        assert!(execute(&mut sources, &json!({"skill": "ok"})).is_ok());
    }

    #[test]
    fn discovery_keeps_frontmatterless_skills_and_skips_missing_manifests() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(dir.path(), "good", "---\ndescription: ok\n---\nbody\n");
        let bad = dir.path().join("bad");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join("SKILL.md"), "no frontmatter at all").unwrap();
        // A directory without a SKILL.md is not a skill.
        fs::create_dir_all(dir.path().join("not-a-skill")).unwrap();
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        let skills = sources.list().unwrap();
        let names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
        assert!(names.contains(&"good"));
        assert!(names.contains(&"bad"));
        assert!(!names.contains(&"not-a-skill"));
    }

    /// The cache is legacy's `clearSkillCaches()` and the detector is its
    /// watcher. A skill created after the list was read must be visible on the
    /// next allowed poll, and a removed one must disappear — without restarting
    /// the process. The clock is explicit so the throttle is proven, not slept.
    #[test]
    fn a_disk_change_invalidates_the_discovered_skill_cache() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(dir.path(), "alpha", "---\ndescription: a\n---\nA\n");
        let mut sources = SkillSources::new(vec![dir.path().to_path_buf()]);
        let start = Instant::now();
        let names = |sources: &mut SkillSources, now: Instant| -> Vec<String> {
            sources
                .discover_at(now)
                .unwrap()
                .iter()
                .map(|skill| skill.name.clone())
                .collect()
        };

        assert_eq!(names(&mut sources, start), ["alpha"]);

        write_skill(dir.path(), "beta", "---\ndescription: b\n---\nB\n");
        // Inside the 2s polling interval the memoized list is still served.
        assert_eq!(
            names(&mut sources, start + Duration::from_millis(1_999)),
            ["alpha"],
            "the detector must not stat on every call"
        );
        // At the interval the tree is compared and the add is seen, but the
        // 300 ms reload debounce has not elapsed; the batch is not settled yet.
        let poll = start + crate::skills::SKILL_POLLING_INTERVAL;
        assert_eq!(names(&mut sources, poll), ["alpha"]);
        // At the debounce boundary the batch is taken and the cache is dropped
        // before the list is rebuilt.
        assert_eq!(
            names(&mut sources, poll + crate::skills::RELOAD_DEBOUNCE),
            ["alpha", "beta"]
        );

        fs::remove_dir_all(dir.path().join("alpha")).unwrap();
        let next = poll + crate::skills::SKILL_POLLING_INTERVAL;
        // The removal is observed at this poll; the batch still needs its
        // 300 ms to settle, so the cached list is served once more.
        assert_eq!(names(&mut sources, next), ["alpha", "beta"]);
        assert_eq!(
            names(&mut sources, next + crate::skills::RELOAD_DEBOUNCE),
            ["beta"]
        );
    }

    #[test]
    fn definition_matches_the_legacy_schema_shape() {
        let definition = definition();
        assert_eq!(definition.name, "Skill");
        assert_eq!(definition.input_schema["required"][0], "skill");
        assert_eq!(definition.input_schema["additionalProperties"], false);
        assert_eq!(
            definition.input_schema["properties"]["args"]["type"],
            "string"
        );
    }

    /// The tool must not keep its own copy of the root list. Before this was
    /// unified, `default_for` hardcoded `.claudex|.claude|.doge/skills` plus two
    /// home roots while `/` saw only two — so a skill the model could name was
    /// invisible to `slash.rs`, and the two lists drifted independently.
    #[test]
    fn default_roots_come_from_the_shared_resolver() {
        let dir = tempfile::tempdir().unwrap();
        let sources = SkillSources::default_for(dir.path());
        assert_eq!(
            sources.dirs(),
            crate::skills::skill_roots(dir.path()).as_slice(),
            "`default_for` must derive from `skills::skill_roots`, not a second list"
        );
        // Both project generations are present, `.claudex` first, and nothing
        // else is read out of the project tree — which also proves the
        // project-level `.doge` generation stayed out. Legacy reads project
        // skills only from `<ancestor>/.claude/skills`
        // (`markdownConfigLoader.ts:253`, called at `loadSkillsDir.ts:642`);
        // `getSkillsPath('projectSettings')`'s literal `.doge/skills`
        // (`loadSkillsDir.ts:88`) feeds just the `/skills` menu label and the
        // file watcher, never a loader.
        let project_roots: Vec<&std::path::PathBuf> = sources
            .dirs()
            .iter()
            .filter(|root| root.starts_with(dir.path()))
            .collect();
        assert_eq!(
            project_roots,
            vec![
                &dir.path().join(".claudex").join("skills"),
                &dir.path().join(".claude").join("skills"),
            ]
        );
    }
}
