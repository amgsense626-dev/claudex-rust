//! Default external auto-memory from `src/memdir/{paths,memdir,memoryTypes}.ts`,
//! plus the private+team combined prompt from `src/memdir/teamMemPrompts.ts`.
//! Native defaults are writable; legacy home remains a read-only compatibility
//! source. NFC conversion, Bun's long-path hash, and lone UTF-16 surrogates are
//! not silently approximated as full source parity.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    agents,
    config::{self, PolicySources, SettingSource, SettingsPaths},
    sandbox::{host_is_absolute, host_join, host_normalize, host_resolve},
    session::sanitize_path,
};

pub const ENTRYPOINT_NAME: &str = "MEMORY.md";
pub const MAX_ENTRYPOINT_LINES: usize = 200;
/// The source calls this "bytes" but measures JavaScript UTF-16 code units.
pub const MAX_ENTRYPOINT_BYTES: usize = 25_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryIndex {
    pub path: PathBuf,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptMemory {
    pub prompt: String,
    pub index: Option<MemoryIndex>,
    /// Caller may print this on stderr; never insert it into protocol stdout.
    pub migration_warning: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct MemoryEnvironment {
    pub disable_auto_memory: Option<String>,
    pub simple: Option<String>,
    pub remote: Option<String>,
    pub remote_memory_dir: Option<String>,
    pub path_override: Option<String>,
    pub extra_guidelines: Option<String>,
}

impl MemoryEnvironment {
    fn capture() -> Self {
        let read = |name| std::env::var(name).ok();
        Self {
            disable_auto_memory: read("CLAUDE_CODE_DISABLE_AUTO_MEMORY"),
            simple: read("CLAUDE_CODE_SIMPLE"),
            remote: read("CLAUDE_CODE_REMOTE"),
            remote_memory_dir: read("CLAUDE_CODE_REMOTE_MEMORY_DIR"),
            path_override: read("CLAUDE_COWORK_MEMORY_PATH_OVERRIDE"),
            extra_guidelines: read("CLAUDE_COWORK_MEMORY_EXTRA_GUIDELINES"),
        }
    }
}

pub fn is_auto_memory_enabled(environment: &MemoryEnvironment, merged: &Value) -> bool {
    if env_truthy(environment.disable_auto_memory.as_deref()) {
        return false;
    }
    if environment
        .disable_auto_memory
        .as_deref()
        .is_some_and(|value| {
            matches!(
                js_trim(value).to_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        })
    {
        return true;
    }
    if env_truthy(environment.simple.as_deref())
        || (env_truthy(environment.remote.as_deref())
            && environment
                .remote_memory_dir
                .as_deref()
                .is_none_or(str::is_empty))
    {
        return false;
    }
    merged["autoMemoryEnabled"].as_bool().unwrap_or(true)
}

/// The two auto-memory directories one session resolves, and why they differ.
///
/// Split out of [`load_with`] so [`team_mem_directory`] can reach the same
/// resolution the memory prompt uses — a second copy of that math is the
/// duplicate-with-drift failure this repo has already caught twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryDirectories {
    /// The directory `getAutoMemPath()` names: an env/settings override, or
    /// `<memoryBase>/projects/<sanitized-git-root>/memory`.
    pub source: PathBuf,
    /// Where this build actually writes memory. Equal to [`Self::source`]
    /// unless the source lands in the read-only legacy home, in which case
    /// writes are redirected to the native `~/.codeness` tree.
    pub write: PathBuf,
    /// True when [`Self::source`] sits inside the read-only legacy home, so the
    /// caller should warn that reads and writes use different trees.
    pub legacy_override: bool,
}

/// The directory math of `getAutoMemPath()`, without the enabled-gate.
///
/// Deliberately does NOT consult [`is_auto_memory_enabled`]: legacy's
/// `getTeamMemPath()` (`src/memdir/teamMemPaths.ts:84-86`) resolves the path
/// unconditionally, and the secret guard's own condition is `isTeamMemPath`
/// alone (`src/services/teamMemorySync/teamMemSecretGuard.ts:27`) — never
/// `isTeamMemoryEnabled`. Folding the enabled-gate in here would make the guard
/// skip a directory the writer is still writing to, which is the leak direction.
pub fn resolve_memory_directories(
    paths: &SettingsPaths,
    environment: &MemoryEnvironment,
    home: Option<&Path>,
    policy: &PolicySources,
) -> MemoryDirectories {
    let root = canonical_git_root(&paths.cwd);
    let slug = sanitize_path(&root.to_string_lossy());
    let native = paths
        .codeness_home
        .join("projects")
        .join(&slug)
        .join("memory");
    let setting = [
        SettingSource::Policy,
        SettingSource::Flag,
        SettingSource::Local,
        SettingSource::User,
    ]
    .into_iter()
    .find_map(|source| {
        config::settings_for_source(paths, source, policy)
            .and_then(|settings| settings.get("autoMemoryDirectory").cloned())
            .filter(|value| !value.is_null())
    });
    // Validate after selecting the first defined setting, not each candidate:
    // an invalid policy value does not expose a lower-priority directory.
    let explicit = validate_memory_path(
        environment.path_override.as_deref(),
        false,
        home,
        cfg!(windows),
    )
    .or_else(|| {
        validate_memory_path(
            setting.as_ref().and_then(Value::as_str),
            true,
            home,
            cfg!(windows),
        )
    });
    let source = explicit.as_ref().map(PathBuf::from).unwrap_or_else(|| {
        let base = environment
            .remote_memory_dir
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.legacy_home.clone());
        base.join("projects").join(&slug).join("memory")
    });
    let legacy_override = explicit.is_some() && directory_within(&source, &paths.legacy_home);
    let write = if explicit.is_some() && !legacy_override {
        source.clone()
    } else {
        native
    };
    MemoryDirectories {
        source,
        write,
        legacy_override,
    }
}

/// `getTeamMemPath()` (`src/memdir/teamMemPaths.ts:84-86`):
/// `join(getAutoMemPath(), 'team')`.
///
/// Two faithful differences, both of which point the same way. Legacy appends
/// `sep` to the result, which its `startsWith` containment relies on to reject
/// a `…/team-evil` sibling; [`crate::tools::team::is_team_mem_path`] is
/// per-component and strict instead, so the separator is not needed and a
/// trailing one would only add a normalization question. Legacy joins onto the
/// *source* directory; this joins onto [`MemoryDirectories::write`], the tree
/// this build actually writes, because a guard aimed at a directory the writer
/// never touches protects nothing.
pub fn team_mem_directory(directories: &MemoryDirectories) -> PathBuf {
    directories.write.join("team")
}

/// The team-memory root the secret guard compares against, from the same
/// precedence [`resolve_memory_directories`] uses, or `None` when the guard
/// stays inert.
///
/// `CODENESS_TEAM_MEMORY_DIR` (`tools/team.rs`'s `TEAM_MEMORY_DIR_ENV`) is the
/// opt-in, standing in for the bundle-time `feature('TEAMMEM')` that compiles
/// false in this restore. Three branches, all tested:
///
/// * unset or blank ⇒ `None`. Byte-identical to today for every user.
/// * a valid absolute directory ⇒ that directory, honouring the operator's
///   literal path.
/// * a bare truthy marker (`1|true|yes|on`, the spelling
///   `CODENESS_CRON_ENABLED` uses) ⇒ the ported `getTeamMemPath()`, i.e. the
///   project-scoped `<home>/projects/<slug>/memory/team`. That is safe as a
///   default exactly because it always ends in `projects/<slug>/memory/team` —
///   it can never widen to `$HOME` or a drive root, which is the over-broad
///   match this function must not invent.
///
/// A *non-empty but invalid* path (relative, `/`, `C:\`, UNC) is NOT a marker:
/// it reads as a directory the operator meant, and [`validate_memory_path`]
/// rejects it, so the result is `None` — inert rather than relocated. This
/// mirrors the rule the settings chain already follows
/// (`selected_invalid_policy_does_not_fall_back_to_user_setting`): an unusable
/// explicit value never silently falls back to something broader.
pub fn team_mem_root_for_opt_in(
    raw: Option<&str>,
    home: Option<&Path>,
) -> Option<OptedInTeamMemRoot> {
    let value = raw.map(str::trim).filter(|value| !value.is_empty())?;
    if is_env_marker(value) {
        return Some(OptedInTeamMemRoot::Resolve);
    }
    validate_memory_path(Some(value), true, home, cfg!(windows))
        .map(|path| OptedInTeamMemRoot::Directory(PathBuf::from(path)))
}

/// Whether the opt-in value is a switch rather than a path: the
/// `isEnvTruthy` allowlist (`src/utils/envUtils.ts`), case- and space-insensitive.
fn is_env_marker(value: &str) -> bool {
    matches!(
        js_trim(value).to_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OptedInTeamMemRoot {
    /// An explicit directory, already validated absolute/non-root/non-UNC.
    Directory(PathBuf),
    /// A bare truthy marker: resolve the directory the way `getTeamMemPath()`
    /// does, from the session's own settings and project root.
    Resolve,
}

/// The ported `getTeamMemPath()` for one session's settings — the marker branch
/// of the opt-in, with nothing read from the process beyond `paths`.
///
/// Every input is a parameter (not an ambient read) so a test can pin the whole
/// resolution to a tempdir: on Windows `local_policy_sources` queries the
/// registry, and `MemoryEnvironment::capture` reads the Cowork variables, so a
/// signature that hid them would make any assertion here machine-dependent.
pub fn team_mem_root_from(
    paths: &SettingsPaths,
    environment: &MemoryEnvironment,
    home: Option<&Path>,
    policy: &PolicySources,
    raw: Option<&str>,
) -> Option<PathBuf> {
    match team_mem_root_for_opt_in(raw, home)? {
        OptedInTeamMemRoot::Directory(directory) => Some(directory),
        OptedInTeamMemRoot::Resolve => Some(team_mem_directory(&resolve_memory_directories(
            paths,
            environment,
            home,
            policy,
        ))),
    }
}

/// The accessor the file tools call: the opt-in value against the session's own
/// settings tree, re-keyed onto the project root the write is happening in.
///
/// `project_root` is legacy's `getProjectRoot()`, the memoize key of
/// `getAutoMemPath()` (`src/memdir/paths.ts:234`). Passing it explicitly rather
/// than reading `env::current_dir()` keeps the resolution tied to the directory
/// the tool is working in, which survives `EnterWorktree`/`ExitWorktree` and a
/// subagent's cwd change.
///
/// Cost follows correctness: an unset opt-in and the literal-directory branch
/// both return without touching settings, disk or the registry, so the default
/// (inert) path adds no filesystem probing to a write. Only the marker branch
/// resolves, and only to read.
pub fn team_mem_root_for_session(project_root: &Path, raw: Option<&str>) -> Option<PathBuf> {
    let home = crate::config::home_dir();
    let opted_in = team_mem_root_for_opt_in(raw, home.as_deref())?;
    if let OptedInTeamMemRoot::Directory(directory) = opted_in {
        // The literal branch is the whole answer: no settings I/O, no registry.
        return Some(directory);
    }
    // An unresolvable settings tree (no home directory) cannot name a team
    // directory, so the guard stays inert rather than guessing one.
    let mut paths = SettingsPaths::resolve().ok()?;
    paths.cwd = project_root.to_path_buf();
    team_mem_root_from(
        &paths,
        &MemoryEnvironment::capture(),
        home.as_deref(),
        &config::local_policy_sources(&paths),
        raw,
    )
}

pub fn load(
    paths: &SettingsPaths,
    _enabled: &[SettingSource],
    merged: &Value,
) -> Result<Option<PromptMemory>> {
    let environment = MemoryEnvironment::capture();
    if !is_auto_memory_enabled(&environment, merged) {
        return Ok(None);
    }
    // Source getAutoMemPathSetting calls getSettingsForSource directly, even
    // when a source is excluded from the effective-settings merge.
    let policy = config::local_policy_sources(paths);
    load_with(
        paths,
        merged,
        &environment,
        crate::config::home_dir().as_deref(),
        &policy,
    )
}

fn load_with(
    paths: &SettingsPaths,
    merged: &Value,
    environment: &MemoryEnvironment,
    home: Option<&Path>,
    policy: &PolicySources,
) -> Result<Option<PromptMemory>> {
    if !is_auto_memory_enabled(environment, merged) {
        return Ok(None);
    }
    let directories = resolve_memory_directories(paths, environment, home, policy);
    let source_directory = directories.source;
    let write_directory = directories.write;
    let legacy_override = directories.legacy_override;
    // Legacy's ensureMemoryDirExists (`memdir.ts:129-148`) is best-effort:
    // a mkdir failure is logged and prompt building continues — the model's
    // Write surfaces the real error. Rust propagates instead, returning
    // None (auto memory silently off, no prompt, no index) on e.g. a
    // read-only filesystem. Swallowing the error to continue with the
    // prompt/index read attempt keeps legacy's never-block-prompt contract:
    // ensure_memory_directory already refuses unsafe paths (bails before
    // mkdir), so only genuine fs failures reach the catch.
    if let Err(error) = ensure_memory_directory(&write_directory, &paths.legacy_home) {
        if error.to_string().contains("unsafe auto-memory directory")
            || error
                .to_string()
                .contains("resolves inside the read-only legacy home")
        {
            return Err(error);
        }
        // Best-effort: continue; the index read below will surface a
        // still-missing directory as no index rather than blocking.
    }
    let mut index = None;
    for directory in [&source_directory, &write_directory] {
        let path = absolute_path(&directory.join(ENTRYPOINT_NAME));
        // Do not probe a Windows network share from config-home compatibility.
        let text = path.to_string_lossy();
        if text.starts_with("\\\\") || text.starts_with("//") {
            continue;
        }
        if let Ok(raw) = fs::read(&path) {
            let raw = String::from_utf8_lossy(&raw);
            let (_, body) = agents::parse_memory_frontmatter(&raw);
            let (body, _) = agents::strip_html_comments(&body);
            index = Some(MemoryIndex {
                path,
                content: truncate_entrypoint_content(&body)?.content,
            });
            break;
        }
    }
    let extra = environment
        .extra_guidelines
        .as_deref()
        .filter(|text| !js_trim(text).is_empty())
        .map(|text| vec![text.to_owned()])
        .unwrap_or_default();
    let display_directory = trailing_separator(&write_directory);
    let prompt = if index
        .as_ref()
        .is_some_and(|entry| !entry.content.is_empty())
    {
        build_memory_lines("auto memory", &display_directory, &extra, false).join("\n")
    } else {
        let mut prompt = format!(
            "# auto memory\nA persistent project memory directory is available at `{display_directory}`. \
             Read relevant notes for earlier work or on request. Honor requests to ignore memory or forget a note. Verify recalled details that may have changed.\n\n\
             Save durable user preferences, feedback, project decisions and references, including when the user asks you to remember them. Keep temporary task state in the conversation. \
             Omit secrets, Git history, code details and instructions already available in project files. \
             Update an existing note when possible. Each note is a Markdown file with YAML frontmatter containing `name`, `description` and `type` \
             (`user`, `feedback`, `project` or `reference`). For feedback and project notes, include the reason and when it applies. \
             Add a short link to each note in `MEMORY.md`, keeping the index within {MAX_ENTRYPOINT_LINES} lines."
        );
        for guideline in &extra {
            prompt.push('\n');
            prompt.push_str(guideline);
        }
        prompt
    };
    Ok(Some(PromptMemory {
        prompt,
        index,
        migration_warning: legacy_override.then(|| {
            format!(
                "Auto-memory override {} is in the read-only legacy home; existing memory is read there, and new memory is written to {}.",
                source_directory.display(),
                write_directory.display()
            )
        }),
    }))
}

#[derive(Deserialize)]
struct MemorySections {
    default_lines: Vec<String>,
    skip_index_how_to_save: Vec<String>,
}

const EXTRA_GUIDELINES_MARKER: &str = "__CODENESS_MEMORY_EXTRA_GUIDELINES__";

pub fn build_memory_lines(
    display_name: &str,
    memory_directory: &str,
    extra_guidelines: &[String],
    skip_index: bool,
) -> Vec<String> {
    static SECTIONS: LazyLock<MemorySections> = LazyLock::new(|| {
        serde_json::from_str(include_str!("prompts/memory_sections.json"))
            .expect("source-extracted memory sections are valid")
    });
    let mut lines = SECTIONS.default_lines.clone();
    if skip_index {
        let start = lines
            .iter()
            .position(|line| line == "## How to save memories")
            .unwrap();
        let end = lines
            .iter()
            .position(|line| line == "## When to access memories")
            .unwrap();
        lines.splice(start..end, SECTIONS.skip_index_how_to_save.clone());
    }
    lines
        .into_iter()
        .flat_map(|line| {
            if line == EXTRA_GUIDELINES_MARKER {
                extra_guidelines.to_vec()
            } else {
                vec![
                    line.replace("__CODENESS_MEMORY_DISPLAY_NAME__", display_name)
                        .replace("__CODENESS_MEMORY_DIRECTORY__", memory_directory),
                ]
            }
        })
        .collect()
}

#[derive(Deserialize)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
struct CombinedMemorySections {
    default_lines: Vec<String>,
    skip_index_how_to_save: Vec<String>,
}

/// Directory placeholders in `prompts/team_memory_sections.json`.
///
/// NUL-delimited deliberately: a Windows path cannot contain U+0000, so the
/// substituted value can never look like a placeholder and be rewritten a
/// second time. The marker-directory golden fixture pins that.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const AUTO_DIRECTORY_PLACEHOLDER: &str = "\u{0}__CODENESS_MEMORY_AUTO_DIRECTORY__\u{0}";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const TEAM_DIRECTORY_PLACEHOLDER: &str = "\u{0}__CODENESS_MEMORY_TEAM_DIRECTORY__\u{0}";

/// Source `buildCombinedMemoryPrompt` (`src/memdir/teamMemPrompts.ts:22-100`):
/// the closed four-type taxonomy with per-type `<scope>` guidance, emitted for
/// the private + team pair of memory directories.
///
/// The template is the legacy function's own line list, extracted byte for
/// byte by `.tmp-vim-probe/team-mem-probe.mjs` (which imports the TS source and
/// prints the prompt under a pinned `CLAUDE_COWORK_MEMORY_PATH_OVERRIDE`).
/// `prompts/team_memory_prompt_*.txt` are that probe's exact bytes.
///
/// `auto_dir` / `team_dir` are substituted verbatim. Callers pass the legacy
/// display form — `getAutoMemPath()` and `getTeamMemPath()` each end with a
/// separator — because the prompt's backticked paths carry it.
///
/// Legacy appends `buildSearchingPastContextSection(autoDir)`
/// (`src/memdir/memdir.ts:375-407`), but that section is gated on the
/// GrowthBook flag `tengu_coral_fern`, and no GrowthBook client exists in this
/// tree (the offline default documented throughout `api.rs`). The probe run
/// renders the gate-off branch — the same branch the existing
/// [`build_memory_lines`] port composes — so this function has no searching
/// tail and ends with the blank line before it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_combined_memory_prompt(
    auto_dir: &str,
    team_dir: &str,
    extra_guidelines: &[String],
    skip_index: bool,
) -> String {
    static SECTIONS: LazyLock<CombinedMemorySections> = LazyLock::new(|| {
        serde_json::from_str(include_str!("prompts/team_memory_sections.json"))
            .expect("source-extracted combined memory sections are valid")
    });
    let mut lines = SECTIONS.default_lines.clone();
    if skip_index {
        let start = lines
            .iter()
            .position(|line| line == "## How to save memories")
            .unwrap();
        let end = lines
            .iter()
            .position(|line| line == "## When to access memories")
            .unwrap();
        lines.splice(start..end, SECTIONS.skip_index_how_to_save.clone());
    }
    lines
        .into_iter()
        .flat_map(|line| {
            if line == EXTRA_GUIDELINES_MARKER {
                extra_guidelines.to_vec()
            } else {
                vec![substitute_memory_directories(&line, auto_dir, team_dir)]
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Replace both directory placeholders in one left-to-right pass.
///
/// One pass matters: the value inserted for `auto_dir` is never rescanned for
/// the team placeholder, so a directory whose name spells the other token is
/// reproduced verbatim instead of being substituted twice.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn substitute_memory_directories(line: &str, auto_dir: &str, team_dir: &str) -> String {
    let mut result = String::with_capacity(line.len());
    let mut rest = line;
    loop {
        let next = [
            rest.find(AUTO_DIRECTORY_PLACEHOLDER)
                .map(|position| (position, AUTO_DIRECTORY_PLACEHOLDER, auto_dir)),
            rest.find(TEAM_DIRECTORY_PLACEHOLDER)
                .map(|position| (position, TEAM_DIRECTORY_PLACEHOLDER, team_dir)),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|(position, _, _)| *position);
        let Some((position, placeholder, value)) = next else {
            result.push_str(rest);
            return result;
        };
        result.push_str(&rest[..position]);
        result.push_str(value);
        rest = &rest[position + placeholder.len()..];
    }
}

pub fn validate_memory_path(
    raw: Option<&str>,
    expand_tilde: bool,
    home: Option<&Path>,
    windows: bool,
) -> Option<String> {
    let mut candidate = raw.filter(|value| !value.is_empty())?.to_owned();
    if expand_tilde && (candidate.starts_with("~/") || candidate.starts_with("~\\")) {
        let rest = &candidate[2..];
        let normalized = host_normalize(if rest.is_empty() { "." } else { rest }, windows);
        if normalized == "." || normalized == ".." {
            return None;
        }
        candidate = host_join(&[&home?.to_string_lossy(), rest], windows);
    }
    let normalized = host_normalize(&candidate, windows);
    let normalized = normalized.trim_end_matches(['/', '\\']);
    let drive_root = normalized.len() == 2
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':';
    if !host_is_absolute(normalized, windows)
        || normalized.encode_utf16().count() < 3
        || drive_root
        || normalized.starts_with("\\\\")
        || normalized.starts_with("//")
        || normalized.contains('\0')
    {
        return None;
    }
    Some(format!("{normalized}{}", if windows { '\\' } else { '/' }))
}

/// `findCanonicalGitRoot` (`src/utils/git.ts:195-210`), falling back to the
/// input root when there is no repository — legacy callers write
/// `findCanonicalGitRoot(x) ?? x` (`src/memdir/paths.ts:204`,
/// `src/tools/AgentTool/agentMemory.ts:31`). The worktree resolution and its
/// structural validation live in [`crate::git_state::find_canonical_git_root`].
pub fn canonical_git_root(project_root: &Path) -> PathBuf {
    crate::git_state::find_canonical_git_root(project_root)
        .unwrap_or_else(|| project_root.to_owned())
}

fn resolve_from(root: &Path, value: &str) -> PathBuf {
    PathBuf::from(host_resolve(
        &[&root.to_string_lossy(), value],
        &root.to_string_lossy(),
        cfg!(windows),
    ))
}

fn absolute_path(path: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    resolve_from(&cwd, &display_path(path.to_owned()).to_string_lossy())
}

fn display_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn path_key(path: &Path) -> String {
    let path = absolute_path(path);
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text.into_owned()
    }
}

fn directory_within(directory: &Path, root: &Path) -> bool {
    let directory = path_key(directory);
    let root = path_key(root);
    directory == root
        || directory
            .strip_prefix(&root)
            .is_some_and(|tail| tail.starts_with(std::path::MAIN_SEPARATOR))
}

fn ensure_memory_directory(directory: &Path, legacy_home: &Path) -> Result<()> {
    let directory = absolute_path(directory);
    if validate_memory_path(
        Some(&directory.to_string_lossy()),
        false,
        None,
        cfg!(windows),
    )
    .is_none()
    {
        bail!("unsafe auto-memory directory");
    }
    let legacy_real = fs::canonicalize(legacy_home).ok().map(display_path);
    // Check each existing ancestor before mkdir, so a symlink into the
    // read-only legacy store cannot redirect a directory-creation operation.
    for ancestor in directory.ancestors() {
        if directory_within(ancestor, legacy_home)
            || legacy_real.as_ref().is_some_and(|legacy| {
                fs::canonicalize(ancestor)
                    .ok()
                    .map(display_path)
                    .is_some_and(|actual| directory_within(&actual, legacy))
            })
        {
            bail!("auto-memory directory resolves inside the read-only legacy home");
        }
    }
    fs::create_dir_all(&directory).with_context(|| {
        format!(
            "could not create auto-memory directory {}",
            directory.display()
        )
    })?;
    if !directory.is_dir() {
        bail!("auto-memory directory does not exist after creation");
    }
    Ok(())
}

fn trailing_separator(path: &Path) -> String {
    let text = path.to_string_lossy();
    format!(
        "{}{}",
        text.trim_end_matches(['/', '\\']),
        std::path::MAIN_SEPARATOR
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntrypointTruncation {
    pub content: String,
    pub line_count: usize,
    pub byte_count: usize,
    pub was_line_truncated: bool,
    pub was_byte_truncated: bool,
}

pub fn truncate_entrypoint_content(raw: &str) -> Result<EntrypointTruncation> {
    let trimmed = js_trim(raw);
    let lines: Vec<&str> = trimmed.split('\n').collect();
    let line_count = lines.len();
    let byte_count = trimmed.encode_utf16().count();
    let was_line_truncated = line_count > MAX_ENTRYPOINT_LINES;
    let was_byte_truncated = byte_count > MAX_ENTRYPOINT_BYTES;
    let mut content = if was_line_truncated {
        lines[..MAX_ENTRYPOINT_LINES].join("\n")
    } else {
        trimmed.to_owned()
    };
    if content.encode_utf16().count() > MAX_ENTRYPOINT_BYTES {
        let units: Vec<u16> = content.encode_utf16().collect();
        let last_newline = units
            .get(..=MAX_ENTRYPOINT_BYTES)
            .unwrap_or(&units)
            .iter()
            .rposition(|unit| *unit == u16::from(b'\n'));
        let mut cut = last_newline
            .filter(|position| *position > 0)
            .unwrap_or(MAX_ENTRYPOINT_BYTES);
        // `String::from_utf16` rejects a cut between a surrogate pair. Back the
        // cut up to the next complete scalar instead of failing the whole
        // auto-memory load on malformed or non-BMP content.
        while cut > 0 && (0xD800..=0xDBFF).contains(&units[cut - 1]) {
            cut -= 1;
        }
        content = String::from_utf16_lossy(&units[..cut]);
    }
    if was_line_truncated || was_byte_truncated {
        let size = crate::attachments::format_file_size(byte_count as f64);
        let reason = match (was_line_truncated, was_byte_truncated) {
            (false, true) => format!(
                "{size} (limit: {}) \u{2014} index entries are too long",
                crate::attachments::format_file_size(MAX_ENTRYPOINT_BYTES as f64)
            ),
            (true, false) => format!("{line_count} lines (limit: {MAX_ENTRYPOINT_LINES})"),
            _ => format!("{line_count} lines and {size}"),
        };
        content.push_str(&format!(
            "\n\n> WARNING: {ENTRYPOINT_NAME} is {reason}. Only part of it was loaded. Keep index entries to one line under ~200 chars; move detail into topic files."
        ));
    }
    Ok(EntrypointTruncation {
        content,
        line_count,
        byte_count,
        was_line_truncated,
        was_byte_truncated,
    })
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|character| {
        matches!(
            character,
            '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}'
                | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
                | '\u{205f}' | '\u{3000}' | '\u{feff}'
        )
    })
}

fn env_truthy(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            js_trim(value).to_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn paths(root: &Path) -> SettingsPaths {
        SettingsPaths::from_parts(
            root.join("native"),
            root.join("legacy"),
            root.join("project"),
            root.join("managed"),
        )
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn enable_priority_matches_env_explicit_on_before_simple_remote_and_settings() {
        let disabled = json!({"autoMemoryEnabled":false});
        assert!(is_auto_memory_enabled(
            &MemoryEnvironment::default(),
            &json!({})
        ));
        assert!(!is_auto_memory_enabled(
            &MemoryEnvironment::default(),
            &disabled
        ));
        for value in ["1", " TRUE ", "yes", "on"] {
            let env = MemoryEnvironment {
                disable_auto_memory: Some(value.into()),
                ..Default::default()
            };
            assert!(!is_auto_memory_enabled(
                &env,
                &json!({"autoMemoryEnabled":true})
            ));
        }
        for value in ["0", " FALSE ", "no", "off"] {
            let env = MemoryEnvironment {
                disable_auto_memory: Some(value.into()),
                simple: Some("1".into()),
                remote: Some("1".into()),
                ..Default::default()
            };
            assert!(is_auto_memory_enabled(&env, &disabled));
        }
        let remote = MemoryEnvironment {
            remote: Some("1".into()),
            ..Default::default()
        };
        assert!(!is_auto_memory_enabled(&remote, &json!({})));
        assert!(is_auto_memory_enabled(
            &MemoryEnvironment {
                remote_memory_dir: Some("/persistent".into()),
                ..remote
            },
            &json!({})
        ));
    }

    #[test]
    fn source_path_validation_rejects_roots_relative_unc_null_and_trivial_tilde() {
        for windows in [false, true] {
            let home = if windows {
                Path::new(r"C:\Users\fixture")
            } else {
                Path::new("/home/fixture")
            };
            for raw in [
                "",
                ".",
                "..",
                "../memory",
                "~",
                "~/",
                "~/..",
                "~/foo/..",
                "~/foo/../..",
                "memory",
                r"\\server\share",
                "/memory\0",
            ] {
                assert_eq!(
                    validate_memory_path(Some(raw), true, Some(home), windows),
                    None,
                    "{raw}"
                );
            }
            let roots = if windows {
                vec![r"C:\", "C:", r"\", "//server/share"]
            } else {
                vec!["/", "/a"]
            };
            for root in roots {
                assert_eq!(
                    validate_memory_path(Some(root), false, Some(home), windows),
                    None
                );
            }
            assert_eq!(
                validate_memory_path(Some("~/notes"), false, Some(home), windows),
                None
            );
            assert_eq!(
                validate_memory_path(Some("~/notes"), true, Some(home), windows).as_deref(),
                Some(if windows {
                    "C:\\Users\\fixture\\notes\\"
                } else {
                    "/home/fixture/notes/"
                })
            );
        }
        assert_eq!(
            validate_memory_path(Some("//server/share"), false, None, false).as_deref(),
            Some("/server/share/")
        );
    }

    #[test]
    fn full_source_memory_prompt_preserves_types_sections_extra_and_trailing_blank() {
        let lines = build_memory_lines(
            "auto memory",
            "/fixture/memory/",
            &["first\nsecond".into()],
            false,
        );
        assert_eq!(lines[0], "# auto memory");
        assert!(lines[2].contains("This directory already exists \u{2014} write to it directly"));
        assert!(lines.iter().any(|line| line.starts_with("**Step 2**")));
        assert!(
            lines
                .iter()
                .any(|line| line.contains("type: {{user, feedback, project, reference}}"))
        );
        assert_eq!(lines[lines.len() - 2], "first\nsecond");
        assert_eq!(lines.last().map(String::as_str), Some(""));
        let without_index = build_memory_lines("auto memory", "/fixture/memory/", &[], true);
        assert!(
            !without_index
                .iter()
                .any(|line| line.starts_with("**Step 2**"))
        );
        assert!(
            without_index
                .iter()
                .any(|line| line == "## Before recommending from memory")
        );
        assert!(
            without_index
                .iter()
                .any(|line| line == "## Memory and other forms of persistence")
        );
    }

    #[test]
    fn defaults_create_native_directory_and_read_legacy_index_without_writing_it() {
        let root = crate::test_support::tempdir();
        let paths = paths(root.path());
        let slug = sanitize_path(&paths.cwd.to_string_lossy());
        let legacy = paths
            .legacy_home
            .join("projects")
            .join(&slug)
            .join("memory");
        let native = paths
            .codeness_home
            .join("projects")
            .join(&slug)
            .join("memory");
        write(
            &legacy.join(ENTRYPOINT_NAME),
            "- [Legacy](topic.md) \u{2014} source",
        );
        let before = fs::read(legacy.join(ENTRYPOINT_NAME)).unwrap();
        let loaded = load_with(
            &paths,
            &json!({}),
            &MemoryEnvironment::default(),
            Some(root.path()),
            &PolicySources::default(),
        )
        .unwrap()
        .unwrap();
        assert!(native.is_dir());
        assert!(
            loaded
                .prompt
                .contains(&format!("at `{}`", trailing_separator(&native)))
        );
        assert_eq!(
            loaded.index.unwrap().path,
            absolute_path(&legacy.join(ENTRYPOINT_NAME))
        );
        assert_eq!(fs::read(legacy.join(ENTRYPOINT_NAME)).unwrap(), before);
        assert!(loaded.migration_warning.is_none());
    }

    #[test]
    fn empty_memory_keeps_setup_and_operator_guidance_until_the_index_has_notes() {
        let root = crate::test_support::tempdir();
        let paths = paths(root.path());
        let memory = root.path().join("memory");
        let environment = MemoryEnvironment {
            path_override: Some(memory.to_string_lossy().into_owned()),
            extra_guidelines: Some("first operator rule\nsecond operator rule".into()),
            ..Default::default()
        };
        let load = || {
            load_with(
                &paths,
                &json!({}),
                &environment,
                None,
                &PolicySources::default(),
            )
            .unwrap()
            .unwrap()
        };
        let fresh = load();
        assert!(fresh.index.is_none());
        assert!(fresh.prompt.contains(&trailing_separator(&memory)));
        assert!(fresh.prompt.contains("`MEMORY.md`"));
        assert!(
            fresh
                .prompt
                .ends_with("first operator rule\nsecond operator rule")
        );
        assert!(!fresh.prompt.contains("<examples>"));

        write(&memory.join(ENTRYPOINT_NAME), "<!-- no entries -->\n");
        let empty = load();
        assert_eq!(empty.prompt, fresh.prompt);
        assert!(empty.index.unwrap().content.trim().is_empty());

        write(&memory.join(ENTRYPOINT_NAME), "- [User role](user.md)");
        let populated = load();
        assert!(populated.prompt.contains("## Types of memory"));
        assert!(
            populated
                .prompt
                .contains("first operator rule\nsecond operator rule")
        );
        assert_eq!(populated.index.unwrap().content, "- [User role](user.md)");
    }

    #[test]
    fn disabled_memory_neither_creates_directories_nor_reads_index() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        assert!(
            load_with(
                &paths,
                &json!({"autoMemoryEnabled":false}),
                &MemoryEnvironment::default(),
                None,
                &PolicySources::default()
            )
            .unwrap()
            .is_none()
        );
        assert!(!paths.codeness_home.exists());
        assert!(!paths.legacy_home.exists());
    }

    #[test]
    fn user_override_is_directly_read_even_when_not_in_enabled_merge() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let override_path = root.path().join("custom-memory");
        write(
            &paths.user_settings_file(),
            &json!({"autoMemoryDirectory":override_path}).to_string(),
        );
        let loaded = load_with(
            &paths,
            &json!({}),
            &MemoryEnvironment::default(),
            None,
            &PolicySources::default(),
        )
        .unwrap()
        .unwrap();
        assert!(override_path.is_dir());
        assert!(loaded.prompt.contains(&trailing_separator(&override_path)));
        assert!(loaded.migration_warning.is_none());
    }

    #[test]
    fn project_directory_override_is_excluded_but_project_enable_opt_out_is_respected() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let bad = root.path().join("project-owned-memory");
        write(
            &paths.project_settings_file(SettingSource::Project).unwrap(),
            &json!({"autoMemoryDirectory":bad}).to_string(),
        );
        let loaded = load_with(
            &paths,
            &json!({}),
            &MemoryEnvironment::default(),
            None,
            &PolicySources::default(),
        )
        .unwrap()
        .unwrap();
        assert!(!bad.exists());
        assert!(!loaded.prompt.contains(&trailing_separator(&bad)));
        assert!(
            load_with(
                &paths,
                &json!({"autoMemoryEnabled":false}),
                &MemoryEnvironment::default(),
                None,
                &PolicySources::default()
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn selected_invalid_policy_does_not_fall_back_to_user_setting() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let user = root.path().join("user-memory");
        write(
            &paths.user_settings_file(),
            &json!({"autoMemoryDirectory":user}).to_string(),
        );
        let policy = PolicySources {
            remote: Some(json!({"autoMemoryDirectory":"../bad"})),
            ..Default::default()
        };
        let loaded = load_with(
            &paths,
            &json!({}),
            &MemoryEnvironment::default(),
            None,
            &policy,
        )
        .unwrap()
        .unwrap();
        assert!(!user.exists());
        assert!(!loaded.prompt.contains(&trailing_separator(&user)));
    }

    #[test]
    fn env_override_beats_policy_and_settings_override_can_expand_tilde() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let env_path = root.path().join("env-memory");
        let policy = PolicySources {
            remote: Some(json!({"autoMemoryDirectory":"~/notes"})),
            ..Default::default()
        };
        let env = MemoryEnvironment {
            path_override: Some(env_path.to_string_lossy().into()),
            ..Default::default()
        };
        let loaded = load_with(&paths, &json!({}), &env, Some(root.path()), &policy)
            .unwrap()
            .unwrap();
        assert!(loaded.prompt.contains(&trailing_separator(&env_path)));
        assert!(!root.path().join("notes").exists());
        let loaded = load_with(
            &paths,
            &json!({}),
            &MemoryEnvironment::default(),
            Some(root.path()),
            &policy,
        )
        .unwrap()
        .unwrap();
        assert!(
            loaded
                .prompt
                .contains(&trailing_separator(&root.path().join("notes")))
        );
    }

    #[test]
    fn legacy_override_redirects_writes_but_keeps_index_path_and_warning() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let legacy = paths.legacy_home.join("custom");
        write(&legacy.join(ENTRYPOINT_NAME), "legacy");
        let env = MemoryEnvironment {
            path_override: Some(legacy.to_string_lossy().into()),
            ..Default::default()
        };
        let loaded = load_with(&paths, &json!({}), &env, None, &PolicySources::default())
            .unwrap()
            .unwrap();
        assert!(
            loaded
                .prompt
                .contains(&paths.codeness_home.to_string_lossy().to_string())
        );
        assert_eq!(
            loaded.index.unwrap().path,
            absolute_path(&legacy.join(ENTRYPOINT_NAME))
        );
        assert!(
            loaded
                .migration_warning
                .unwrap()
                .contains("read-only legacy home")
        );
    }

    /// Legacy swallows the mkdir error and builds the prompt anyway
    /// (`memdir.ts:129-148`); Rust now matches that. The prompt still
    /// advertises the (uncreated) directory — the model's Write will
    /// surface the real error, exactly as legacy's comment says.
    #[test]
    fn mkdir_failure_does_not_return_already_exists_prompt() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let file = root.path().join("not-a-directory");
        fs::write(&file, "file").unwrap();
        let env = MemoryEnvironment {
            path_override: Some(file.to_string_lossy().into()),
            ..Default::default()
        };
        let loaded = load_with(&paths, &json!({}), &env, None, &PolicySources::default())
            .unwrap()
            .unwrap();
        assert!(
            loaded.prompt.contains(&trailing_separator(&file)),
            "prompt still advertises the directory despite mkdir failure"
        );
    }

    #[test]
    fn legitimate_common_root_and_backlink_share_memory_but_malicious_common_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let worktree = root.path().join("worktree");
        let git_dir = repo.join(".git/worktrees/one");
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(&worktree).unwrap();
        write(
            &worktree.join(".git"),
            &format!("gitdir: {}", git_dir.display()),
        );
        write(&git_dir.join("commondir"), "../..");
        write(
            &git_dir.join("gitdir"),
            &worktree.join(".git").to_string_lossy(),
        );
        assert_eq!(canonical_git_root(&worktree), repo);
        write(
            &git_dir.join("gitdir"),
            &root.path().join("wrong/.git").to_string_lossy(),
        );
        assert_eq!(canonical_git_root(&worktree), worktree);
    }

    #[test]
    fn bare_common_root_is_shared_and_submodule_without_common_falls_back() {
        let root = tempfile::tempdir().unwrap();
        let bare = root.path().join("bare.git");
        let worktree = root.path().join("worktree");
        let git_dir = bare.join("worktrees/one");
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(&worktree).unwrap();
        write(
            &worktree.join(".git"),
            &format!("gitdir: {}", git_dir.display()),
        );
        write(&git_dir.join("commondir"), "../..");
        write(
            &git_dir.join("gitdir"),
            &worktree.join(".git").to_string_lossy(),
        );
        assert_eq!(canonical_git_root(&worktree), bare);
        fs::remove_file(git_dir.join("commondir")).unwrap();
        assert_eq!(canonical_git_root(&worktree), worktree);
    }

    #[test]
    fn index_frontmatter_and_comments_are_removed_before_utf16_caps() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let directory = root.path().join("memory");
        let raw = format!(
            "---\nname: index\n---\n<!-- {} -->\n- visible\n```md\n<!-- kept -->\n```",
            "x".repeat(26_000)
        );
        write(&directory.join(ENTRYPOINT_NAME), &raw);
        let env = MemoryEnvironment {
            path_override: Some(directory.to_string_lossy().into()),
            ..Default::default()
        };
        let index = load_with(&paths, &json!({}), &env, None, &PolicySources::default())
            .unwrap()
            .unwrap()
            .index
            .unwrap();
        assert_eq!(index.content, "- visible\n```md\n<!-- kept -->\n```");
    }

    // ─── ported `getTeamMemPath()` (src/memdir/teamMemPaths.ts:84-86) ───
    //
    // Every case resolves against a tempdir `SettingsPaths` and an injected
    // `MemoryEnvironment`/`PolicySources`/home, so the operator's real
    // `~/.codeness`, `~/.doge` and `~/.claude` are never consulted.

    #[test]
    fn team_memory_dir_is_the_write_directory_plus_team() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let directories = resolve_memory_directories(
            &paths,
            &MemoryEnvironment::default(),
            Some(root.path()),
            &PolicySources::default(),
        );
        assert_eq!(
            team_mem_directory(&directories),
            directories.write.join("team"),
            "`join(getAutoMemPath(), 'team')`"
        );
        // The legacy shape is preserved: <home>/projects/<slug>/memory/team,
        // i.e. the team dir sits INSIDE the auto-memory directory, beside
        // MEMORY.md — not beside the config home. Asserted as a whole path
        // rather than by walking parents, so an off-by-one in the component
        // order cannot pass (it did once, in this very test).
        let slug = sanitize_path(
            &canonical_git_root(&paths.cwd)
                .to_string_lossy()
                .into_owned(),
        );
        assert_eq!(
            team_mem_directory(&directories),
            paths
                .codeness_home
                .join("projects")
                .join(&slug)
                .join("memory")
                .join("team"),
        );
        assert!(directories.write.ends_with(PathBuf::from("memory")));
        assert_eq!(
            directories
                .write
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.file_name())
                .as_deref(),
            Some(std::ffi::OsStr::new("projects")),
            "{:?}",
            directories.write
        );
    }

    /// The opt-in's three branches, each proved, including the one that must
    /// NEVER happen: a value that cannot name a directory relocating the guard
    /// onto something broader than the user asked for.
    #[test]
    fn team_mem_opt_in_branches_are_exhaustive_and_never_widen() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let policy = PolicySources::default();
        let resolve = |raw: Option<&str>| {
            team_mem_root_from(
                &paths,
                &MemoryEnvironment::default(),
                Some(root.path()),
                &policy,
                raw,
            )
        };
        // 1. Unset / blank ⇒ inert. This is the shipping default.
        for blank in [None, Some(""), Some("   ")] {
            assert_eq!(resolve(blank), None, "{blank:?} must be inert");
        }
        // 2. A literal directory ⇒ honoured exactly, carrying the trailing
        //    separator `validate_memory_path` adds (the same contract
        //    `getAutoMemPath()` has, which is what makes a `team-evil` sibling
        //    impossible to match).
        let explicit = root.path().join("shared-team-memory");
        let chosen = resolve(Some(&explicit.to_string_lossy())).expect("a real path resolves");
        let text = chosen.to_string_lossy().into_owned();
        assert!(
            text.starts_with(&root.path().to_string_lossy().into_owned()),
            "the chosen root stays inside the fixture home: {text}"
        );
        assert!(
            text.ends_with(&format!(
                "shared-team-memory{}",
                std::path::MAIN_SEPARATOR_STR
            )),
            "{text}"
        );
        // 3. A bare marker ⇒ the ported getTeamMemPath(), which is always
        //    project-scoped and can never be $HOME, the drive root, or the
        //    workspace.
        for marker in ["1", "true", " YES ", "on"] {
            let resolved = resolve(Some(marker)).expect("a marker opts in");
            assert!(
                resolved.ends_with(PathBuf::from("memory").join("team")),
                "the marker must resolve to the project team dir, not {resolved:?}"
            );
            assert_ne!(resolved, root.path(), "a marker never means $HOME");
            assert!(
                resolved.starts_with(&paths.codeness_home),
                "the marker root stays inside the fixture's native home, so the \
                 guard cannot widen onto the workspace or the drive: {resolved:?}"
            );
        }
        // A falsey marker is not an opt-in, and is not a valid directory either,
        // so it reads as inert rather than as "resolve it anyway".
        assert_eq!(resolve(Some("0")), None, "0 is falsey, not a switch");
        // 4. A non-empty but UNUSABLE path ⇒ inert, not relocated. If this ever
        //    returns Some, an operator typo has silently pointed the guard at
        //    the whole memory tree.
        for junk in [
            "relative/dir",
            ".",
            "..",
            "~",
            "~/",
            if cfg!(windows) { "C:\\" } else { "/" },
            if cfg!(windows) {
                "\\\\server\\share"
            } else {
                "//server/share"
            },
        ] {
            assert_eq!(resolve(Some(junk)), None, "{junk} must read as inert");
        }
    }

    /// The marker branch must agree with the prompt's own directory, byte for
    /// byte — otherwise the guard and the writer disagree about where team
    /// memory is, which is the duplicate-with-drift shape this repo keeps
    /// catching.
    #[test]
    fn the_resolved_team_root_agrees_with_the_prompt_write_directory() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let environment = MemoryEnvironment::default();
        let policy = PolicySources::default();
        let expected = team_mem_directory(&resolve_memory_directories(
            &paths,
            &environment,
            Some(root.path()),
            &policy,
        ));
        assert_eq!(
            team_mem_root_from(&paths, &environment, Some(root.path()), &policy, Some("on")),
            Some(expected)
        );
        // And a Cowork override moves BOTH, since it moves getAutoMemPath().
        let overridden = MemoryEnvironment {
            path_override: Some(root.path().join("cowork-mem").to_string_lossy().into()),
            ..Default::default()
        };
        let moved = team_mem_root_from(&paths, &overridden, Some(root.path()), &policy, Some("on"))
            .expect("the marker still resolves under an override");
        assert!(
            moved.starts_with(&root.path().join("cowork-mem"))
                || moved.starts_with(&paths.codeness_home),
            "the team root follows the auto-memory root: {moved:?}"
        );
    }

    /// `resolve_memory_directories` is now the single source of the directory
    /// math; `load_with` must agree with it or the prompt and the guard diverge.
    #[test]
    fn load_with_and_the_resolver_agree_on_both_directories() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let environment = MemoryEnvironment::default();
        let policy = PolicySources::default();
        let resolved = resolve_memory_directories(&paths, &environment, Some(root.path()), &policy);
        let loaded = load_with(&paths, &json!({}), &environment, Some(root.path()), &policy)
            .unwrap()
            .unwrap();
        // The prompt advertises the write directory with a trailing separator.
        assert!(
            loaded.prompt.contains(&trailing_separator(&resolved.write)),
            "the prompt must name the directory the resolver picked"
        );
    }

    /// Legacy never lets a mkdir failure block the memory prompt
    /// (`ensureMemoryDirExists` swallows the error, `memdir.ts:129-148`).
    /// A directory under a read-only parent must still yield a prompt.
    #[test]
    fn mkdir_failure_does_not_block_the_memory_prompt() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        // Plant a file where the memory directory chain would be created:
        // create_dir_all then fails with "already exists, not a directory".
        let blocker = paths
            .codeness_home
            .join("projects")
            .join(crate::session::sanitize_path(
                &canonical_git_root(&paths.cwd).to_string_lossy(),
            ));
        fs::create_dir_all(paths.codeness_home.join("projects")).unwrap();
        fs::write(&blocker, "not a dir").unwrap();
        let environment = MemoryEnvironment::default();
        let policy = PolicySources::default();
        // load_with must not propagate the create_dir_all failure.
        let loaded =
            load_with(&paths, &json!({}), &environment, Some(root.path()), &policy).unwrap();
        assert!(loaded.is_some(), "mkdir failure must not yield None");
        assert!(
            loaded.unwrap().prompt.contains("auto memory"),
            "prompt still returned"
        );
    }

    #[test]
    fn truncation_preserves_source_empty_trim_crlf_and_bom_rules() {
        for (raw, expected) in [
            ("", ""),
            (" \n first \n ", "first"),
            ("\u{feff}topic\u{feff}", "topic"),
            ("a\r\nb", "a\r\nb"),
        ] {
            let t = truncate_entrypoint_content(raw).unwrap();
            assert_eq!(t.content, expected);
            assert_eq!(t.line_count, expected.split('\n').count());
            assert_eq!(t.byte_count, expected.encode_utf16().count());
        }
    }

    #[test]
    fn truncation_line_limit_and_warning_use_original_counts() {
        let raw = (0..201)
            .map(|index| format!("line{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let t = truncate_entrypoint_content(&raw).unwrap();
        assert_eq!(t.line_count, 201);
        assert!(t.was_line_truncated);
        assert!(!t.was_byte_truncated);
        assert!(
            t.content
                .contains("line199\n\n> WARNING: MEMORY.md is 201 lines (limit: 200).")
        );
        assert!(!t.content.contains("line200"));
        let t = truncate_entrypoint_content(&vec!["x".repeat(150); 201].join("\n")).unwrap();
        assert!(t.was_line_truncated && t.was_byte_truncated);
        assert!(t.content.contains("MEMORY.md is 201 lines and 29.6KB."));
    }

    #[test]
    fn byte_cap_is_utf16_units_and_uses_last_newline_before_cap() {
        let emoji = "\u{1f642}".repeat(12_500);
        let t = truncate_entrypoint_content(&emoji).unwrap();
        assert_eq!(t.byte_count, 25_000);
        assert!(!t.was_byte_truncated);
        let t = truncate_entrypoint_content(&format!("short\n{}", "x".repeat(25_000))).unwrap();
        assert!(t.content.starts_with("short\n\n> WARNING:"));
        let t = truncate_entrypoint_content(&"x".repeat(25_001)).unwrap();
        assert!(t.content.ends_with("MEMORY.md is 24.4KB (limit: 24.4KB) \u{2014} index entries are too long. Only part of it was loaded. Keep index entries to one line under ~200 chars; move detail into topic files."));
        let t = truncate_entrypoint_content(&"\u{1f642}".repeat(12_501)).unwrap();
        assert_eq!(
            t.content
                .split("\n\n> WARNING")
                .next()
                .unwrap()
                .encode_utf16()
                .count(),
            25_000
        );
    }

    #[test]
    fn a_cut_inside_a_surrogate_pair_backs_up_to_a_scalar_boundary() {
        let raw = format!("{}\u{1f642}", "x".repeat(24_999));
        let truncated = truncate_entrypoint_content(&raw).unwrap();
        assert!(truncated.was_byte_truncated);
        assert!(truncated.content.starts_with(&"x".repeat(24_999)));
        assert!(!truncated.content.contains('\u{fffd}'));
        assert!(
            truncated
                .content
                .split("\n\n> WARNING")
                .next()
                .unwrap()
                .encode_utf16()
                .count()
                <= MAX_ENTRYPOINT_BYTES
        );
    }

    // ─── ported `buildCombinedMemoryPrompt` (src/memdir/teamMemPrompts.ts) ───
    //
    // Golden bytes come from `.tmp-vim-probe/team-mem-probe.mjs`, which imports
    // the real legacy TS source and prints the prompt for a pinned
    // CLAUDE_COWORK_MEMORY_PATH_OVERRIDE (feature gates left at their
    // defaults). The `include_str!` fixtures are that probe's exact output.

    const PROBE_AUTO_DIR: &str = r"E:\agent\tmp\r153-laneE\probe-auto\";
    const PROBE_TEAM_DIR: &str = r"E:\agent\tmp\r153-laneE\probe-auto\team\";

    #[test]
    fn combined_prompt_default_matches_legacy_probe_bytes() {
        let prompt = build_combined_memory_prompt(PROBE_AUTO_DIR, PROBE_TEAM_DIR, &[], false);
        assert_eq!(
            prompt,
            include_str!("prompts/team_memory_prompt_default.txt")
        );
        assert!(!prompt.contains('\0'), "no placeholder may leak");
        assert!(prompt.contains(&format!("private directory at `{PROBE_AUTO_DIR}`")));
        assert!(prompt.contains(&format!("team directory at `{PROBE_TEAM_DIR}`")));
    }

    #[test]
    fn combined_prompt_skip_index_matches_legacy_probe_bytes() {
        let prompt = build_combined_memory_prompt(PROBE_AUTO_DIR, PROBE_TEAM_DIR, &[], true);
        assert_eq!(
            prompt,
            include_str!("prompts/team_memory_prompt_skip_index.txt")
        );
        assert!(!prompt.contains("**Step 2**"));
        assert!(!prompt.contains("Both `MEMORY.md` indexes"));
    }

    #[test]
    fn combined_prompt_extra_guidelines_are_appended_in_order() {
        let guidelines = [
            "Extra guideline one: always cite the file you edited.".to_owned(),
            "Extra guideline two: when unsure, ask.".to_owned(),
        ];
        let prompt =
            build_combined_memory_prompt(PROBE_AUTO_DIR, PROBE_TEAM_DIR, &guidelines, false);
        assert_eq!(
            prompt,
            include_str!("prompts/team_memory_prompt_extra_guidelines.txt")
        );
        let first = prompt.find(guidelines[0].as_str()).unwrap();
        let second = prompt.find(guidelines[1].as_str()).unwrap();
        assert!(first < second, "guidelines keep their input order");
        assert!(
            prompt.ends_with(&format!("{}\n", guidelines[1])),
            "the last guideline sits on the final line, followed by the gap \
             buildSearchingPastContextSection leaves when its gate is off"
        );
    }

    #[test]
    fn combined_prompt_substitutes_unusual_directories_verbatim() {
        let auto_dir = "E:\\agent\\tmp\\r153-laneE\\probe weird dir (v2) \u{2014} m\u{e9}moire \u{8bb0}\u{5fc6}\\";
        let team_dir = "E:\\agent\\tmp\\r153-laneE\\probe weird dir (v2) \u{2014} m\u{e9}moire \u{8bb0}\u{5fc6}\\team\\";
        assert_eq!(
            build_combined_memory_prompt(auto_dir, team_dir, &[], false),
            include_str!("prompts/team_memory_prompt_unusual_directories.txt")
        );
    }

    #[test]
    fn combined_prompt_does_not_resubstitute_marker_text_inside_directories() {
        let auto_dir = r"E:\agent\tmp\r153-laneE\__CODENESS_MEMORY_TEAM_DIRECTORY__\";
        let team_dir = r"E:\agent\tmp\r153-laneE\__CODENESS_MEMORY_TEAM_DIRECTORY__\team\";
        let prompt = build_combined_memory_prompt(auto_dir, team_dir, &[], false);
        assert_eq!(
            prompt,
            include_str!("prompts/team_memory_prompt_marker_directory.txt")
        );
        assert_eq!(
            prompt.matches("__CODENESS_MEMORY_TEAM_DIRECTORY__").count(),
            4,
            "two auto occurrences plus two team occurrences, all verbatim input text"
        );
        assert!(!prompt.contains('\0'));
    }
}
