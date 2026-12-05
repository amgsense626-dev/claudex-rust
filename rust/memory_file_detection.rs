//! Port of `src/utils/memoryFileDetection.ts` (289 L) plus
//! `src/tools/BashTool/commentLabel.ts` (13 L).
//!
//! Every external fact is INJECTED: the config home, the memory base, the
//! auto-memory directory, cwd, whether auto memory is enabled, whether the
//! TEAMMEM feature compiled in, and the platform. No predicate reads an
//! environment variable, touches `std::fs`, or consults a global, so each is a
//! pure function of its arguments. The path *discovery* that produces those
//! facts already exists in `prompt_memory.rs` (`resolve_memory_directories`,
//! `is_auto_memory_enabled`); wiring is documented at the bottom of this file.
//!
//! ## Windows spelling
//!
//! This repo has already been burned by a deny rule that silently matched
//! nothing because subject and root used different Windows spellings
//! (8.3-short vs canonical vs `\\?\`). This module is all string containment
//! over paths, so the spellings it accepts are pinned here:
//!
//! * [`to_comparable`] — separator-flipped and, on Windows only, lowercased.
//!   Used for the session-file, memory-directory and shell-mention checks.
//! * **raw `startsWith`** — case-SENSITIVE, no folding. Used for `isAutoMemPath`
//!   and all three `isAgentMemoryPath` scopes, exactly as legacy writes them.
//!   A drive-letter case difference therefore defeats those checks and nothing
//!   else; the tests pin that asymmetry rather than "fixing" it.
//!
//! A `\\?\`-prefixed path and an 8.3-short path get no special handling anywhere
//! in legacy: `normalize()` keeps `\\?\C:\...` intact, `toComparable` folds it to
//! `//?/c:/...`, which does not match a `C:\Users\...` root. Both spellings
//! therefore compare false, and the vectors record that as observed behaviour,
//! not intent.

use crate::sandbox::{host_join, host_normalize, posix_path_to_windows_path};
use serde_json::Value;

/// `IS_WINDOWS` (`memoryFileDetection.ts:22`) as a value, so a test can drive
/// either platform through the same code path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Windows(pub bool);

/// Normalize path separators to posix (`/`). Does NOT translate drive encoding.
/// `memoryFileDetection.ts:25-27`.
pub fn to_posix(path: &str) -> String {
    path.replace('\\', "/")
}

/// A stable string-comparable form: forward-slash separated and, on Windows,
/// lowercased because Windows filesystems are case-insensitive.
/// `memoryFileDetection.ts:31-34`.
///
/// Legacy uses JS `String.prototype.toLowerCase()`, which is UTF-16 and
/// full-Unicode; Rust's `str::to_lowercase` is the Unicode default full
/// mapping. They agree for every path these predicates see in practice
/// (including Turkish dotted `İ`, which both fold away from `I`); the residual
/// risk is a path whose case-folding depends on a locale, which neither
/// implementation models. Documented rather than emulated.
pub fn to_comparable(path: &str, windows: Windows) -> String {
    let posix_form = to_posix(path);
    if windows.0 {
        posix_form.to_lowercase()
    } else {
        posix_form
    }
}

/// `p.replace(/[/\\]+$/, '')` — drop any trailing separators.
/// `memoryFileDetection.ts:179`, `:219`.
fn strip_trailing_separators(path: &str) -> &str {
    let bytes = path.as_bytes();
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b'/' || bytes[end - 1] == b'\\') {
        end -= 1;
    }
    &path[..end]
}

/// `windowsPathToPosixPath` (`src/utils/windowsPaths.ts:128-145`), memoized in
/// legacy and pure here.
///
/// This is the one direction the crate did not already have: `sandbox.rs` owns
/// `posix_path_to_windows_path` (`:867`, reused below) but has no Windows→posix
/// helper, so it lives here. The reverse direction is NOT reimplemented.
fn windows_path_to_posix_path(path: &str) -> String {
    if path.starts_with(r"\\") {
        return path.replace('\\', "/");
    }
    let bytes = path.as_bytes();
    let drive_letter = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if drive_letter {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        return format!("/{}{}", drive, path[2..].replace('\\', "/"));
    }
    path.replace('\\', "/")
}

/// The `\s` character class of a JS non-`v`-mode regex.
fn is_js_space(ch: char) -> bool {
    ch == ' '
        || matches!(ch, '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r')
        || matches!(
            ch,
            '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
}

/// The tokens of `command.match(/(?:[A-Za-z]:[/\\]|\/)[^\s'"]+/g)` —
/// `memoryFileDetection.ts:249`.
///
/// Scanned rather than regexed because the semantics that matter are exactly
/// "leftmost, non-overlapping, at least one character after the prefix", and a
/// scanner states that without a regex engine that could disagree with the JS
/// one on the `\s` class.
pub fn absolute_path_tokens(command: &str) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let len = chars.len();
    // Byte offset of char `n`, so tokens can be sliced out of the original.
    let byte_at = |n: usize| -> usize { chars[..n].iter().map(|c| c.len_utf8()).sum() };
    while i < len {
        let prefix_len = if chars[i] == '/' {
            Some(1)
        } else if i + 2 < len
            && chars[i].is_ascii_alphabetic()
            && chars[i + 1] == ':'
            && (chars[i + 2] == '\\' || chars[i + 2] == '/')
        {
            Some(3)
        } else {
            None
        };
        let Some(prefix_len) = prefix_len else {
            i += 1;
            continue;
        };
        let mut end = i + prefix_len;
        while end < len && !is_js_space(chars[end]) && chars[end] != '\'' && chars[end] != '"' {
            end += 1;
        }
        if end == i + prefix_len {
            // `[^\s'"]+` needs a tail: a lone `/` or a trailing `C:/`-less
            // prefix matches nothing, and the engine retries one char later.
            i += 1;
            continue;
        }
        out.push(command[byte_at(i)..byte_at(end)].to_string());
        i = end;
    }
    out
}

/// `match.replace(/[,;|&>]+$/, '')` (`memoryFileDetection.ts:256`). Without `/g`
/// this removes one run anchored at the end, which is a repeated trim since a
/// maximal run leaves nothing of the class behind it.
fn strip_shell_metacharacters(token: &str) -> &str {
    let bytes = token.as_bytes();
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b',' | b';' | b'|' | b'&' | b'>') {
        end -= 1;
    }
    &token[..end]
}

// ---------------------------------------------------------------------------
// Injection surface
// ---------------------------------------------------------------------------

/// The `feature('TEAMMEM') ? require('teamMemPaths.js') : null` branch of
/// `memoryFileDetection.ts:17-19`. `None` is what the shipped TypeScript build
/// evaluates to today: `TEAMMEM` is absent from `KNOWN_ON_FEATURES`
/// (`src/utils/functionUtils.ts:68`), so `feature()` reports it off.
///
/// When a later lane turns team memory on it must supply the answers legacy
/// reads from `src/memdir/teamMemPaths.ts`, which is NOT this seam's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamMemory {
    /// `teamMemPaths.isTeamMemoryEnabled()`.
    pub enabled: bool,
    /// `teamMemPaths.getTeamMemPath()` — documented by the source as
    /// `<autoMemPath>/team`.
    pub root: String,
}

impl TeamMemory {
    /// Containment under the team root, in the same spelling the rest of this
    /// module uses.
    ///
    /// UNVERIFIED against the legacy implementation: `rust/tools/team.rs:1043`
    /// already carries a per-component `is_team_mem_path` belonging to another
    /// seam, and this lane does not own it either. It exists so the two
    /// `feature('TEAMMEM')` branches of the ported predicates have somewhere to
    /// go; a wiring lane should route them at `tools::team` instead.
    fn contains(&self, comparable: &str, windows: Windows) -> bool {
        let root = to_comparable(&self.root, windows);
        let root = root.trim_end_matches('/');
        !root.is_empty() && (comparable == root || comparable.starts_with(&format!("{root}/")))
    }
}

/// Everything the predicates borrow from the outside world. Built once by the
/// caller from `prompt_memory::resolve_memory_directories` and
/// `config::SettingsPaths`; read-only thereafter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryDetectionEnv {
    /// The platform being matched on — never `cfg!(windows)` inside a
    /// predicate, so a test can drive both.
    pub windows: Windows,
    /// `isAutoMemoryEnabled()` (`src/memdir/paths.ts:30`).
    pub auto_memory_enabled: bool,
    /// `getClaudeConfigHomeDir()` (`src/utils/envUtils.ts:7`): `CLAUDE_CONFIG_DIR`
    /// or `~/.doge`.
    pub config_dir: String,
    /// `getMemoryBaseDir()` (`src/memdir/paths.ts:85`):
    /// `CLAUDE_CODE_REMOTE_MEMORY_DIR` when set, else the config dir.
    pub memory_base: String,
    /// `getAutoMemPath()` (`src/memdir/paths.ts:223`), trailing separator
    /// included. `None` when auto memory is disabled — the source only ever
    /// reaches it behind that gate.
    pub auto_mem_path: Option<String>,
    /// `getCwd()`, which `isAgentMemoryPath` needs for its project and local
    /// scopes (`src/tools/AgentTool/agentMemory.ts:68-103`).
    pub cwd: String,
    /// `CLAUDE_CODE_REMOTE_MEMORY_DIR`, injected rather than read. Empty means
    /// unset. Legacy only consults it in `isAgentMemoryPath`'s local branch
    /// (`agentMemory.ts:86`), where its presence *replaces* the cwd-based form.
    pub remote_memory_dir: String,
    /// The directory name `isAgentMemoryPath` hardcodes for the cwd-based
    /// scopes. Legacy literally writes `.claude` at `agentMemory.ts:80` and
    /// `:97` even though the config home of this fork is `.doge` — a
    /// restored-tree artifact. Field rather than constant so the quirk is
    /// visible and testable, not hidden.
    pub agent_memory_dir_name: String,
    /// `feature('TEAMMEM') && teamMemPaths`.
    pub team: Option<TeamMemory>,
}

impl Default for MemoryDetectionEnv {
    fn default() -> Self {
        Self {
            windows: Windows(false),
            auto_memory_enabled: true,
            config_dir: String::new(),
            memory_base: String::new(),
            auto_mem_path: None,
            cwd: String::new(),
            remote_memory_dir: String::new(),
            agent_memory_dir_name: ".claude".to_string(),
            team: None,
        }
    }
}

impl MemoryDetectionEnv {
    /// `path.normalize` on this host's separator.
    fn normalize(&self, path: &str) -> String {
        host_normalize(path, self.windows.0)
    }

    /// The platform's path separator.
    fn sep(&self) -> char {
        if self.windows.0 { '\\' } else { '/' }
    }

    /// `isAutoMemPath()` (`src/memdir/paths.ts:274-278`): normalize, then a raw
    /// — case-SENSITIVE — prefix test against the auto-memory directory.
    fn is_auto_mem_path(&self, path: &str) -> bool {
        let Some(root) = self.auto_mem_path.as_deref() else {
            return false;
        };
        self.normalize(path).starts_with(root)
    }

    /// `isAgentMemoryPath()` (`src/tools/AgentTool/agentMemory.ts:68-103`).
    /// Every scope is a raw `startsWith` on `normalize(path)` against a
    /// `join(...)+sep` root, so none of them case-fold.
    fn is_agent_memory_path(&self, path: &str) -> bool {
        let sep = self.sep();
        let normalized = self.normalize(path);
        let under = |root: String| normalized.starts_with(&format!("{root}{sep}"));
        // User scope: the memory base, which may be a custom dir or the config
        // home. Checked first, exactly as the source orders it.
        if under(host_join(
            &[&self.memory_base, "agent-memory"],
            self.windows.0,
        )) {
            return true;
        }
        // Project scope: always cwd-based, never redirected.
        if under(host_join(
            &[&self.cwd, &self.agent_memory_dir_name, "agent-memory"],
            self.windows.0,
        )) {
            return true;
        }
        // Local scope: `if (CLAUDE_CODE_REMOTE_MEMORY_DIR) { … } else { … }` in
        // the source — an exclusive branch, so with a remote dir configured the
        // cwd-based form is NOT tried. The remote dir is injected rather than
        // env-read; note `memory_base` already equals it whenever it is set
        // (`getMemoryBaseDir` returns the env var first), so the user scope
        // above usually carries this load.
        if !self.remote_memory_dir.is_empty() {
            let needle = format!("{sep}agent-memory-local{sep}");
            let root = host_join(
                &[self.remote_memory_dir.as_str(), "projects"],
                self.windows.0,
            );
            return normalized.contains(&needle) && normalized.starts_with(&format!("{root}{sep}"));
        }
        under(host_join(
            &[&self.cwd, &self.agent_memory_dir_name, "agent-memory-local"],
            self.windows.0,
        ))
    }
}

// ---------------------------------------------------------------------------
// The predicates
// ---------------------------------------------------------------------------

/// Which session store a file or pattern belongs to, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionFileType {
    Memory,
    Transcript,
}

/// `detectSessionFileType` (`memoryFileDetection.ts:40-59`).
///
/// Forward-slash form, case-folded on Windows only. The caller converts MinGW
/// `/c/...` to native before reaching here, so nothing below it has to.
pub fn detect_session_file_type(env: &MemoryDetectionEnv, path: &str) -> Option<SessionFileType> {
    let normalized = to_comparable(path, env.windows);
    let config_dir_cmp = to_comparable(&env.config_dir, env.windows);
    if !normalized.starts_with(&config_dir_cmp) {
        return None;
    }
    if normalized.contains("/session-memory/") && normalized.ends_with(".md") {
        return Some(SessionFileType::Memory);
    }
    if normalized.contains("/projects/") && normalized.ends_with(".jsonl") {
        return Some(SessionFileType::Transcript);
    }
    None
}

/// `detectSessionPatternType` (`memoryFileDetection.ts:65-82`).
///
/// Separators flip but the string is NOT case-folded, and no directory fact is
/// consulted — a pattern is matched by shape alone.
pub fn detect_session_pattern_type(pattern: &str) -> Option<SessionFileType> {
    let normalized = to_posix(pattern);
    if normalized.contains("session-memory")
        && (normalized.contains(".md") || normalized.ends_with('*'))
    {
        return Some(SessionFileType::Memory);
    }
    if normalized.contains(".jsonl")
        || (normalized.contains("projects") && normalized.contains("*.jsonl"))
    {
        return Some(SessionFileType::Transcript);
    }
    None
}

/// `isAutoMemFile` (`memoryFileDetection.ts:87-92`).
pub fn is_auto_mem_file(env: &MemoryDetectionEnv, path: &str) -> bool {
    env.auto_memory_enabled && env.is_auto_mem_path(path)
}

/// `memoryScopeForPath` (`memoryFileDetection.ts:106-114`). The team directory
/// is a subdirectory of memdir, so team must be checked first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum MemoryScope {
    Personal,
    Team,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn memory_scope_for_path(env: &MemoryDetectionEnv, path: &str) -> Option<MemoryScope> {
    if let Some(team) = &env.team {
        if team.contains(&to_comparable(path, env.windows), env.windows) {
            return Some(MemoryScope::Team);
        }
    }
    if is_auto_mem_file(env, path) {
        return Some(MemoryScope::Personal);
    }
    None
}

/// `isAutoManagedMemoryFile` (`memoryFileDetection.ts:133-147`) — the trait's
/// `is_auto_managed_memory_file`.
///
/// Claude-managed stores only: auto-memory, team memory, session
/// memory/transcripts, agent memory. Excludes the user-managed instruction
/// files (CLAUDE.md, CLAUDE.local.md, `.doge/rules/*.md`).
pub fn is_auto_managed_memory_file(env: &MemoryDetectionEnv, path: &str) -> bool {
    if is_auto_mem_file(env, path) {
        return true;
    }
    if let Some(team) = &env.team {
        if team.contains(&to_comparable(path, env.windows), env.windows) {
            return true;
        }
    }
    if detect_session_file_type(env, path).is_some() {
        return true;
    }
    env.auto_memory_enabled && env.is_agent_memory_path(path)
}

/// `isMemoryDirectory` (`memoryFileDetection.ts:152-207`) — the trait's
/// `is_memory_directory`.
///
/// For Grep/Glob, which take a directory `path` rather than a file. Checks both
/// the config dir and the memory base so a custom memory location still matches.
pub fn is_memory_directory(env: &MemoryDetectionEnv, dir_path: &str) -> bool {
    // SECURITY: normalize defeats `..` traversal bypasses before any compare.
    let normalized_path = env.normalize(dir_path);
    let normalized_cmp = to_comparable(&normalized_path, env.windows);

    // Agent memory directories can live under cwd, configDir, or memoryBaseDir.
    if env.auto_memory_enabled
        && (normalized_cmp.contains("/agent-memory/")
            || normalized_cmp.contains("/agent-memory-local/"))
    {
        return true;
    }
    if let Some(team) = &env.team {
        if team.enabled && team.contains(&normalized_cmp, env.windows) {
            return true;
        }
    }
    // The auto-memory path override (CLAUDE_COWORK_MEMORY_PATH_OVERRIDE).
    if env.auto_memory_enabled {
        if let Some(auto_mem_path) = env.auto_mem_path.as_deref() {
            let dir_cmp = to_comparable(strip_trailing_separators(auto_mem_path), env.windows);
            let path_cmp = to_comparable(auto_mem_path, env.windows);
            if normalized_cmp == dir_cmp || normalized_cmp.starts_with(&path_cmp) {
                return true;
            }
        }
    }

    let config_dir_cmp = to_comparable(&env.config_dir, env.windows);
    let memory_base_cmp = to_comparable(&env.memory_base, env.windows);
    let under_config = normalized_cmp.starts_with(&config_dir_cmp);
    let under_memory_base = normalized_cmp.starts_with(&memory_base_cmp);
    if !under_config && !under_memory_base {
        return false;
    }
    if normalized_cmp.contains("/session-memory/") {
        return true;
    }
    if under_config && normalized_cmp.contains("/projects/") {
        return true;
    }
    env.auto_memory_enabled && normalized_cmp.contains("/memory/")
}

/// `isShellCommandTargetingMemory` (`memoryFileDetection.ts:215-271`) — the
/// trait's `shell_command_targets_memory`.
pub fn shell_command_targets_memory(env: &MemoryDetectionEnv, command: &str) -> bool {
    let auto_mem_dir = if env.auto_memory_enabled {
        env.auto_mem_path
            .as_deref()
            .map(|p| strip_trailing_separators(p).to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };

    // Quick mention check in forward-slash form: PowerShell on Windows may use
    // either separator while the config dir uses the platform-native one. On
    // Windows the MinGW spelling is checked as well because BashTool runs under
    // Git Bash. On other platforms `windowsPathToPosixPath` is deliberately NOT
    // called, so a Linux path like `/m/foo` is not misread as MinGW.
    let command_cmp = to_comparable(command, env.windows);
    let mentions_any_dir = [
        env.config_dir.as_str(),
        env.memory_base.as_str(),
        &auto_mem_dir,
    ]
    .into_iter()
    .filter(|dir| !dir.is_empty())
    .any(|dir| {
        if command_cmp.contains(&to_comparable(dir, env.windows)) {
            return true;
        }
        env.windows.0 && command_cmp.contains(&windows_path_to_posix_path(dir).to_lowercase())
    });
    if !mentions_any_dir {
        return false;
    }

    for matched in absolute_path_tokens(command) {
        // Trailing shell metacharacters may sit adjacent to a path.
        let clean_path = strip_shell_metacharacters(&matched);
        // The single point where MinGW `/c/...` becomes native `C:\...`, so the
        // downstream predicates see one spelling only.
        let native_path = if env.windows.0 {
            posix_path_to_windows_path(clean_path)
        } else {
            clean_path.to_string()
        };
        if is_auto_managed_memory_file(env, &native_path) || is_memory_directory(env, &native_path)
        {
            return true;
        }
    }
    false
}

/// `isAutoManagedMemoryPattern` (`memoryFileDetection.ts:277-289`) — the
/// trait's `is_auto_managed_memory_pattern`.
///
/// Pattern form only, and deliberately user-manage-free so those diffs render
/// in full.
pub fn is_auto_managed_memory_pattern(env: &MemoryDetectionEnv, pattern: &str) -> bool {
    if detect_session_pattern_type(pattern).is_some() {
        return true;
    }
    let slashed = pattern.replace('\\', "/");
    env.auto_memory_enabled
        && (slashed.contains("agent-memory/") || slashed.contains("agent-memory-local/"))
}

/// `extractBashCommentLabel` (`src/tools/BashTool/commentLabel.ts:8-13`) — the
/// trait's `bash_comment_label`.
///
/// If the first line of a bash command is a `# comment` (not a `#!` shebang),
/// return it with the leading `#`s and one greedy whitespace run removed.
/// Under fullscreen this is both the non-verbose tool-use label and the
/// collapse-group ⎿ hint.
///
/// Ported here rather than in a file of its own because it is a 6-line pure
/// function whose only consumer is the same `CollapseEnv` seam
/// (`collapse_read_search.rs:110`); a separate module would cost a second
/// `mod` line in a file another lane is editing, for no encapsulation.
pub fn extract_bash_comment_label(command: &str) -> Option<&str> {
    let first_line = match command.find('\n') {
        Some(index) => &command[..index],
        None => command,
    };
    // JS `String.prototype.trim` — same class as the regex `\s`.
    let first_line = first_line.trim_matches(is_js_space);
    if !first_line.starts_with('#') || first_line.starts_with("#!") {
        return None;
    }
    let stripped = first_line.trim_start_matches('#');
    let label = stripped.trim_start_matches(is_js_space);
    (!label.is_empty()).then_some(label)
}

// ---------------------------------------------------------------------------
// The `isMemoryFileAccess` composition (`sessionFileAccessHooks.ts:123`)
// ---------------------------------------------------------------------------

/// The five tool names whose inputs this predicate reads. Names are exact and
/// case-sensitive: legacy switches on the `FILE_*_TOOL_NAME` constants, whose
/// values are these strings (`FileReadTool/prompt.ts:5`, `GrepTool/prompt.ts:4`,
/// `GlobTool/prompt.ts:1`, `FileEditTool/constants.ts:2`,
/// `FileWriteTool/prompt.ts:3`). A tool outside this set answers `false` for
/// every input, including one addressed at a memory file — pinned by the
/// `Bash`/`TodoWrite`/`read` rows of the oracle corpus below.
///
/// This is its own literal because legacy's is: `attribution.ts:214-220` builds
/// `MEMORY_ACCESS_TOOL_NAMES` independently of the switch in
/// `sessionFileAccessHooks.ts`. `memory_access_tool_names_agree_with_the_enum`
/// pins the two Rust spellings against each other so the duplication cannot
/// drift silently.
pub const MEMORY_ACCESS_TOOL_NAMES: [&str; 5] = ["Read", "Grep", "Glob", "Edit", "Write"];

/// `src/utils/semanticBoolean.ts:22-29` — a `z.preprocess` that maps exactly
/// the two strings `"true"`/`"false"` to booleans and passes everything else
/// through to the inner `z.boolean()`. So `"yes"` is rejected, and the two
/// accepted strings are case-sensitive.
fn semantic_boolean_value(value: &Value) -> Value {
    match value {
        Value::String(s) if s == "true" => Value::Bool(true),
        Value::String(s) if s == "false" => Value::Bool(false),
        other => other.clone(),
    }
}

/// `src/utils/semanticNumber.ts:31-39` — a `z.preprocess` that maps a STRING
/// matching `/^-?\d+(\.\d+)?$/` to `Number(s)` and passes everything else
/// through unchanged.
///
/// The `typeof v === 'string'` guard is the whole function: a JSON number never
/// reaches the regex, so `offset: 2.5` stays the number 2.5 and is rejected by
/// the inner `.int()` rather than by the coercion. `"30"` -> 30 (accepted),
/// `"abc"` -> itself (rejected as a non-number), `"2.5"` -> 2.5 (a number, so
/// accepted by `z.number()` but rejected by `.int()` — probed).
fn semantic_number_value(value: &Value) -> Value {
    let Value::String(text) = value else {
        return value.clone();
    };
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (int_part, frac_part) = match digits.find('.') {
        Some(dot) => (&digits[..dot], &digits[dot + 1..]),
        None => (digits, ""),
    };
    let shape_ok = !int_part.is_empty()
        && int_part.bytes().all(|b| b.is_ascii_digit())
        && (frac_part.is_empty() || frac_part.bytes().all(|b| b.is_ascii_digit()));
    if shape_ok {
        // JS `Number(text)` then `Number.isFinite(n)` — the source's own guard.
        if let Ok(n) = text.parse::<f64>() {
            if n.is_finite() {
                return Value::from(n);
            }
        }
    }
    value.clone()
}

/// `z.string()`. Absent satisfies `.optional()` and yields `None`; an explicit
/// JSON `null` is a type error. Probed as a pair — `Read{file_path: MEM,
/// offset: null}` -> false while the same input with `offset` ABSENT -> true —
/// because collapsing the two (the `Value::is_null()` test the first draft
/// used) accepts nulls legacy rejects.
fn opt_string(value: Option<&Value>) -> anyhow::Result<Option<String>> {
    match value {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => anyhow::bail!("expected string, received {}", json_type(other)),
    }
}

fn req_string(value: Option<&Value>) -> anyhow::Result<String> {
    // `strict_object` already rejected a missing required key.
    match opt_string(value)? {
        Some(s) => Ok(s),
        None => anyhow::bail!("expected string, received undefined"),
    }
}

fn opt_boolean(value: Option<&Value>) -> anyhow::Result<Option<bool>> {
    match value {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(other) => anyhow::bail!("expected boolean, received {}", json_type(other)),
    }
}

/// A `z.number()` field: any JSON number, plus whatever `semanticNumber`
/// coerces into one. NaN/Infinity have no JSON form, so no value reaching here
/// needs the finiteness check the JS does.
fn opt_number(value: Option<&Value>) -> anyhow::Result<Option<f64>> {
    let Some(value) = value else {
        return Ok(None);
    };
    match semantic_number_value(value) {
        Value::Number(n) => n
            .as_f64()
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("number out of range")),
        other => anyhow::bail!("expected number, received {}", json_type(&other)),
    }
}

/// `z.number().int()` — the JS predicate is `Number.isInteger`, so `2.0` counts
/// as an integer though `2.5` does not.
fn opt_int(value: Option<&Value>) -> anyhow::Result<Option<i64>> {
    let Some(n) = opt_number(value)? else {
        return Ok(None);
    };
    if n.fract() != 0.0 {
        anyhow::bail!("expected int");
    }
    Ok(Some(n as i64))
}

/// `z.number().int().nonnegative()`
fn opt_nonneg_int(value: Option<&Value>) -> anyhow::Result<Option<i64>> {
    let Some(n) = opt_int(value)? else {
        return Ok(None);
    };
    if n < 0 {
        anyhow::bail!("expected nonnegative");
    }
    Ok(Some(n))
}

/// `z.number().int().positive()`
fn opt_pos_int(value: Option<&Value>) -> anyhow::Result<Option<i64>> {
    let Some(n) = opt_int(value)? else {
        return Ok(None);
    };
    if n <= 0 {
        anyhow::bail!("expected positive");
    }
    Ok(Some(n))
}

/// A validated-but-unused field: run the check, discard the value.
fn discard<T>(value: anyhow::Result<T>) -> anyhow::Result<()> {
    value.map(|_| ())
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// What the two legacy helpers read out of a validated tool input.
#[derive(Debug, Default)]
struct ParsedToolInput {
    /// `parsed.data.file_path` — only Read, Edit and Write carry one
    /// (`getFilePathFromInput`, `sessionFileAccessHooks.ts:49-69`).
    file_path: Option<String>,
    /// `parsed.data.path`, the value `detectSessionFileType` is aimed at for
    /// Grep/Glob (and, for Read, the same role `file_path` plays).
    path: Option<String>,
    /// The value `detectSessionPatternType` is aimed at: Grep reads
    /// `parsed.data.glob` ONLY — never its regex `pattern` — while Glob reads
    /// `parsed.data.pattern`. Probed: `Grep{pattern:"**/session-memory/*.md"}`
    /// is FALSE while the identical string in `glob` is TRUE.
    pattern: Option<String>,
}

/// Which of the five members' strict schemas this input satisfies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryAccessTool {
    Read,
    Grep,
    Glob,
    Edit,
    Write,
}

impl MemoryAccessTool {
    /// The five members, in `MEMORY_ACCESS_TOOL_NAMES` order.
    pub const ALL: [Self; 5] = [Self::Read, Self::Grep, Self::Glob, Self::Edit, Self::Write];

    /// The `FILE_*_TOOL_NAME` each variant stands for.
    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Grep => "Grep",
            Self::Glob => "Glob",
            Self::Edit => "Edit",
            Self::Write => "Write",
        }
    }

    /// Case-sensitive, exactly like legacy's `switch (toolName)`. An unknown
    /// name is not a memory access whatever its input; `attribution.ts:237`
    /// filters those out before calling, and both helpers' `default: return
    /// null` arms make that redundant rather than merely equivalent.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    /// Validate `input` the way this member's `z.strictObject` would, and
    /// return the three fields the two helpers read. A shape zod REJECTS
    /// returns `Err`, which every caller below turns into "no detection" —
    /// matching the `if (!parsed.success) return null` lines rather than
    /// treating a rejected input as merely missing the field in question.
    fn parse(self, input: &Value) -> anyhow::Result<ParsedToolInput> {
        match self {
            Self::Read => {
                // `FileReadTool.ts:227-243`.
                let map = strict_object(input, &["file_path"], &["offset", "limit", "pages"])?;
                let file_path = req_string(map.get("file_path"))?;
                discard(opt_nonneg_int(map.get("offset")))?;
                discard(opt_pos_int(map.get("limit")))?;
                discard(opt_string(map.get("pages")))?;
                Ok(ParsedToolInput {
                    file_path: Some(file_path),
                    ..Default::default()
                })
            }
            Self::Grep => {
                // `GrepTool.ts:33-91`.
                let map = strict_object(
                    input,
                    &["pattern"],
                    &[
                        "path",
                        "glob",
                        "output_mode",
                        "-B",
                        "-A",
                        "-C",
                        "context",
                        "-n",
                        "-i",
                        "type",
                        "head_limit",
                        "offset",
                        "multiline",
                    ],
                )?;
                discard(req_string(map.get("pattern")))?;
                let path = opt_string(map.get("path"))?;
                let glob = opt_string(map.get("glob"))?;
                if let Some(mode) = map.get("output_mode") {
                    let mode = req_string(Some(mode))?;
                    if !["content", "files_with_matches", "count"].contains(&mode.as_str()) {
                        anyhow::bail!("output_mode invalid_value");
                    }
                }
                for name in ["-B", "-A", "-C", "context", "head_limit", "offset"] {
                    discard(opt_number(map.get(name)))?;
                }
                for name in ["-n", "-i", "multiline"] {
                    let coerced = map.get(name).map(semantic_boolean_value);
                    discard(opt_boolean(coerced.as_ref()))?;
                }
                discard(opt_string(map.get("type")))?;
                Ok(ParsedToolInput {
                    path,
                    // `glob` ONLY. Legacy reads `parsed.data.glob` at
                    // sessionFileAccessHooks.ts:94 and never the regex
                    // `pattern` — probed, and mutation-proven by
                    // `the_corpus_still_describes_what_legacy_answers`.
                    pattern: glob,
                    ..Default::default()
                })
            }
            Self::Glob => {
                // `GlobTool.ts:26-36` — `pattern` is REQUIRED here, which is why
                // `Glob{path}` (no pattern) parses to nothing.
                let map = strict_object(input, &["pattern"], &["path"])?;
                let pattern = req_string(map.get("pattern"))?;
                let path = opt_string(map.get("path"))?;
                Ok(ParsedToolInput {
                    path,
                    pattern: Some(pattern),
                    ..Default::default()
                })
            }
            Self::Edit => {
                // `FileEditTool/types.ts:6-24`.
                let map = strict_object(
                    input,
                    &["file_path", "old_string", "new_string"],
                    &["replace_all"],
                )?;
                let file_path = req_string(map.get("file_path"))?;
                discard(req_string(map.get("old_string")))?;
                discard(req_string(map.get("new_string")))?;
                let coerced = map.get("replace_all").map(semantic_boolean_value);
                discard(opt_boolean(coerced.as_ref()))?;
                Ok(ParsedToolInput {
                    file_path: Some(file_path),
                    ..Default::default()
                })
            }
            Self::Write => {
                // `FileWriteTool.ts:56-65`.
                let map = strict_object(input, &["file_path", "content"], &[])?;
                let file_path = req_string(map.get("file_path"))?;
                discard(req_string(map.get("content")))?;
                Ok(ParsedToolInput {
                    file_path: Some(file_path),
                    ..Default::default()
                })
            }
        }
    }
}

/// `z.strictObject`'s two rules: no key outside required ∪ optional, and every
/// required key present. zod reports unrecognized keys before missing ones when
/// both hold, which changes only the message, never the accept/reject answer.
fn strict_object<'a>(
    input: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> anyhow::Result<&'a serde_json::Map<String, Value>> {
    let Value::Object(map) = input else {
        anyhow::bail!("expected object, received {}", json_type(input));
    };
    let unknown: Vec<&String> = map
        .keys()
        .filter(|k| !required.contains(&k.as_str()) && !optional.contains(&k.as_str()))
        .collect();
    if !unknown.is_empty() {
        anyhow::bail!("unrecognized_keys: {}", unknown.len());
    }
    for name in required {
        if !map.contains_key(*name) {
            anyhow::bail!("missing required {name}");
        }
    }
    Ok(map)
}
/// `getSessionFileTypeFromInput` (`sessionFileAccessHooks.ts:75-116`) — the
/// session-store half. `Some(Memory)` is what the caller's first test checks;
/// `Some(Transcript)` and `None` both mean "not a memory access" there, so this
/// keeps the distinction legacy's analytics event drew without consuming it.
pub fn session_file_type_for_input(
    env: &MemoryDetectionEnv,
    tool_name: &str,
    input: &Value,
) -> Option<SessionFileType> {
    let tool = MemoryAccessTool::from_name(tool_name)?;
    let parsed = tool.parse(input).ok()?;
    match tool {
        // Read is the one arm legacy feeds `detectSessionFileType` a raw
        // `file_path` (that schema has no `path` field), and it does NOT
        // consult a pattern — the switch arms are not shared.
        MemoryAccessTool::Read => parsed
            .file_path
            .as_deref()
            .and_then(|p| detect_session_file_type(env, p)),
        MemoryAccessTool::Edit | MemoryAccessTool::Write => None,
        MemoryAccessTool::Grep | MemoryAccessTool::Glob => {
            // The precedence is load-bearing and was measured, not assumed: a
            // truthy `path` that detects as `session_transcript` SHADOWS a
            // memory-shaped glob/pattern, because legacy returns the
            // transcript's `Some(_)` and never falls through to the pattern
            // check. An EMPTY-string `path` is falsy in JS, so the pattern IS
            // consulted. Both outcomes are oracle rows.
            if let Some(kind) = parsed
                .path
                .filter(|p| !p.is_empty())
                .as_deref()
                .and_then(|p| detect_session_file_type(env, p))
            {
                return Some(kind);
            }
            parsed
                .pattern
                .as_deref()
                .and_then(|p| detect_session_pattern_type(p))
        }
    }
}

/// `getFilePathFromInput` (`sessionFileAccessHooks.ts:49-69`) — only Read, Edit
/// and Write carry one, so `Grep`/`Glob` answered at a memdir path are NOT
/// memory accesses. Probed, not inferred.
pub fn file_path_from_input(tool_name: &str, input: &Value) -> Option<String> {
    let tool = MemoryAccessTool::from_name(tool_name)?;
    tool.parse(input).ok()?.file_path
}

/// `isMemoryFileAccess` (`sessionFileAccessHooks.ts:123-141`) — does this tool
/// use constitute a memory file access?
///
/// Composition, line for line:
/// * `:127` `getSessionFileTypeFromInput(...) == 'session_memory'`, which in
///   this port is `== Some(Memory)` — the transcript arm is NOT folded in, so
///   reading a transcript is not a memory access;
/// * `:131-138` `isAutoMemFile(filePath)`, ORed with the
///   `feature('TEAMMEM') && teamMemPaths!.isTeamMemFile(filePath)` arm. That
///   flag is OFF in the shipped build (`TEAMMEM` is absent from
///   `KNOWN_ON_FEATURES`, `functionUtils.ts:68`), which is exactly the
///   `env.team == None` state [`MemoryDetectionEnv`] documents, so the arm
///   contributes nothing unless a caller turns it on.
///
/// # Fidelity: the zod gate is part of the predicate
///
/// Every legacy branch runs behind `inputSchema.safeParse`, and all five schemas
/// are `z.strictObject`. A block that FAILS its schema yields `null` from both
/// helpers, so a memory-file path inside a rejected block counts as nothing.
/// The oracle rows pin the cases this actually separates: `Read` of a real
/// session-memory file is `true`, and the same path with one extra key
/// (`bogus`), or with `offset: 2.5`, or `limit: 0`, is `false`. A shortcut that
/// read `input["file_path"]` directly — the shape `collapse_read_search.rs:490`
/// uses for its own display label — would answer `true` on all of those and
/// over-count.
///
/// # Status
///
/// IMPLEMENTED, not reachable. Legacy has exactly two consumers
/// (`sessionFileAccessHooks.ts:123` itself, which is the inert telemetry hook,
/// and `attribution.ts:239`), and the Rust ports of BOTH are unwired: the
/// PostToolUse path is analytics-only, and analytics is settled INERT BY PARITY
/// (`analytics.rs:27`, pinned by its fork test). Wiring this therefore has one
/// honest destination — the PR-attribution "N memories recalled" suffix — which
/// is a blocked slice, not a free one: it needs `prompt_count` from the same
/// `getTranscriptStats()` scan, and legacy's formatter (`attribution.ts:364`)
/// suppresses the whole suffix when `claude_percent == 0 && prompt_count == 0`.
/// Filling only `memory_access_count` would therefore change no output at all,
/// and the legacy gate is not reachable from Rust until `hasAttributionData`
/// (`claude_percent > 0`) is. See `.lane/next-site.md`.
pub fn is_memory_file_access(env: &MemoryDetectionEnv, tool_name: &str, input: &Value) -> bool {
    if session_file_type_for_input(env, tool_name, input) == Some(SessionFileType::Memory) {
        return true;
    }
    let Some(file_path) = file_path_from_input(tool_name, input) else {
        return false;
    };
    if is_auto_mem_file(env, &file_path) {
        return true;
    }
    // `feature('TEAMMEM') && teamMemPaths!.isTeamMemFile(filePath)`. The
    // `isTeamMemFile` contract is UNVERIFIED in this repo (`teamMemPaths.ts` is
    // not this module's file, and `TeamMemory::contains` at `:196` already
    // disclaims being that contract), so this arm is gated on the same flag
    // legacy gates it on and stays dormant while `env.team` is `None` — the
    // shipped state. It is written to be filled in by a team-memory lane, not
    // to pass itself off as settled.
    //
    // The path goes in as `to_comparable`, matching both other `contains`
    // callers (`memory_scope_for_path`, `is_auto_managed_memory_file`), because
    // that helper folds the ROOT before comparing. Passing the raw form made the
    // arm unconditionally false on Windows — a fold-vs-raw mismatch, the exact
    // failure the header's spelling section warns about.
    if let Some(team) = &env.team {
        if team.contains(&to_comparable(&file_path, env.windows), env.windows) {
            return true;
        }
    }
    false
}

// Consumer trace — why the blanket allow stayed off and nothing is wired
//
// The note this one replaces listed `collapse_read_search.rs` as "the wiring
// this module is waiting for". Measured at `732b68c`, that seam is itself
// unreachable, so delegating into it would chain one dead module to another:
//
// * `collapse_read_search_groups` (`collapse_read_search.rs:987`) has **0
//   callers** — `grep -rn "collapse_read_search_groups" rust --include=*.rs`
//   returns its definition, one `#[cfg(test)]` call, and its own header's
//   admission: "`tty.rs` is not this lane's file, so nothing in the Rust
//   renderer calls [`collapse_read_search_groups`] yet".
// * `CollapseEnv` has exactly **one impl**, `OracleEnv` at
//   `collapse_read_search.rs:1445`, inside the `#[cfg(test)]` block opened at
//   `:1323`. There is no production implementor to delegate from.
//
// Legacy's complete importer set is four files
// (`grep -rln "memoryFileDetection" src --include=*.ts --include=*.tsx`), and
// each maps to a port that does not exist here:
//
// | legacy consumer | what it calls | Rust state |
// |---|---|---|
// | `utils/collapseReadSearch.ts:27-31` | the 4 predicates + comment label | module ported, **dead** (above) |
// | `utils/sessionFileAccessHooks.ts:24-29` | `detectSessionFileType`, `detectSessionPatternType`, `isAutoMemFile`, `memoryScopeForPath` | **not ported**: `session_file_access` → 0 hits in `rust/`; the three events it logs (`tengu_session_memory_accessed`, `tengu_transcript_accessed`, `tengu_memdir_accessed`) → 0 hits; `hooks.rs` has no internal-callback registration at all |
// | `tools/FileReadTool/FileReadTool.ts:1056` | `isAutoMemFile`, to seed a `WeakMap` of mtimes that `memoryFileFreshnessPrefix` turns into a `<system-reminder>` | the side-channel is **not ported**: `memory_file_mtimes` → 0 hits in `rust/`. `attachments.rs::memory_freshness_note` exists but has no caller outside its own module |
// | `components/FeedbackSurvey/useMemorySurvey.tsx:40` | `isAutoManagedMemoryFile` | the survey is **not ported**; `analytics.rs` has only `is_feedback_survey_disabled` |
//
// `commentLabel.ts` likewise has two importers (`BashTool/UI.tsx:107`,
// `collapseReadSearch.ts:823`) and the live one is absent here: `tty.rs` has no
// `fullscreen` or `MAX_COMMAND_DISPLAY` path at all, and the function that IS
// ported — `tty.rs:3565 tool_use_summary`, legacy `BashTool.tsx:504`
// `getToolUseSummary` — provably does not use the label (its body is
// `description ?? truncate(command)`).
//
// The brief's proposed seam is contradicted by legacy directly: neither
// `src/utils/context.ts` nor `src/utils/claudemd.ts` imports this module (both
// grepped, zero hits). Legacy's instruction-discovery path deals in
// *user-managed* files — CLAUDE.md, CLAUDE.local.md, `.claude/rules/*.md` —
// which [`is_auto_managed_memory_file`] is written to **exclude** (its own
// doc mirrors `memoryFileDetection.ts:129`). The port already models that
// other concept, as `agents.rs:2744 is_memory_file_path`. Routing this module
// into `context.rs` would therefore be a call site invented to look like
// parity, on a predicate whose contract is the complement of what that path
// asks.
//
// ### The one live gap this trace found
//
// Legacy `attribution.ts:239` calls `isMemoryFileAccess` — a wrapper over
// [`detect_session_file_type`] and [`is_auto_mem_file`] — from
// `countMemoryFileAccessFromEntries` ← `getTranscriptStats()`
// (`:251-282`) ← `getEnhancedPRAttribution`, to render the
// `"N memories recalled"` suffix. In Rust the field exists
// (`attribution.rs:474 memory_access_count`) and the formatter for its output
// exists (`attribution.rs:547-553`), but the only live call site pins it to
// `0` — `commands.rs:9734`, inside `enhanced_pr_attribution` (`:9724`), reached
// from `pub fn commit_push_pr_prompt` (`:9935`) at its `:9945`. Its sibling
// `prompt_count` is pinned to `0` on the line above it, and the ported
// `attribution.rs:414 count_user_prompts_in_messages` — legacy's partner in
// that same `getTranscriptStats()` scan — has **no non-test caller**.
//
// (An earlier revision of this note cited `commands.rs:9417`/`:9618`. Those are
// stale by ~300 lines and a lane following them would have edited the wrong
// function; re-measured at `deced44`. The full handoff, with the exact hunks and
// the reason they cannot be applied piecemeal, is `.lane/next-site.md`.)
//
// So Rust can never emit the stats suffix on a PR-attribution line, even in a
// session that read memory files. The predicate half is now DONE —
// [`is_memory_file_access`] ports `sessionFileAccessHooks.ts:123-141` and is
// pinned by 91 rows measured against the real legacy function. Three things
// still stand between it and a caller, and this lane can supply none of them:
//
// * the post-`compact_boundary` slice. `session_jsonl::read_transcript` exists
//   and `session.rs:1574` uses it, but neither it nor
//   `TranscriptEntry::is_compact_boundary` (`session_jsonl.rs:294`) is composed
//   into the `getTranscriptStats` scan — which is the only reason
//   `count_user_prompts_in_messages` sits uncalled. `session.rs` is
//   r56-isolate's file this wave.
// * the `commands.rs` edit itself, r56-perms' file this wave.
// * and the gate that makes ordering mandatory rather than cosmetic: legacy
//   `attribution.ts:364` returns the default text only when
//   `claudePercent === 0 && promptCount === 0 && memoryAccessCount === 0`, while
//   `:374` interpolates all three. Filling `memory_access_count` alone therefore
//   emits `(0% 0-shotted by …, 2 memories recalled)` — a string legacy cannot
//   produce, because a session with a memory-file tool_use block necessarily has
//   a user turn. Partial wiring is a divergence, not a partial feature. Rust
//   reproduces both lines faithfully (`attribution.rs:542`, `:558`), and
//   `attribution.rs:924 enhanced_pr_summary_bytes_are_exact` pins the shape.
//
// Two corrections to claims this note used to make.
//
// First, the stale line numbers above were wrong by ~300 lines; re-measured at
// `deced44`. Second, this note previously implied `commit_attribution` was
// wholly unwired, and that is too strong in one direction and too weak in the
// other. Measured, with the compiler as the referee rather than my own reading:
//
// * The RECORDING half is live. `tools/file_tools.rs:698-713` calls
//   `strip_verbatim`, `get_file_mtime`, `record_file_modification` and
//   `record_file_creation`, and none of those four appears among the 28
//   never-used items `cargo check --bin codeness` reports for
//   `commit_attribution.rs` (run WITHOUT `--tests`, so anything reachable only
//   from tests would be flagged). Attribution state therefore already accrues
//   during a real session.
// * The AGGREGATOR is not ported at all, and it is the only producer of the
//   number. `calculateCommitAttribution` (`commitAttribution.ts:548-743`,
//   `claudePercent` at `:716-717`) has no Rust equivalent: grepping
//   `calculate_commit` across `rust/` yields two comments and no definition, and
//   `commit_attribution.rs:975` says so itself. So leg 3 above is the hard
//   blocker, and it is a port, not a wiring job.
//
// What unblocks wiring, in the order that buys the most:
//
// 1. Wire `collapse_read_search_groups` into the renderer (the other lane's
//    declared-but-undone work). That single change makes both this module and
//    `git_operation.rs` reachable and retires 5 of these 40 warnings. The
//    `CollapseEnv` impl should delegate rather than re-implement:
//
//        fn is_auto_managed_memory_file(&self, path: &str) -> bool {
//            memory_file_detection::is_auto_managed_memory_file(&self.memory_env, path)
//        }
//        fn is_memory_directory(&self, path: &str) -> bool {
//            memory_file_detection::is_memory_directory(&self.memory_env, path)
//        }
//        fn is_auto_managed_memory_pattern(&self, pattern: &str) -> bool {
//            memory_file_detection::is_auto_managed_memory_pattern(&self.memory_env, pattern)
//        }
//        fn shell_command_targets_memory(&self, command: &str) -> bool {
//            memory_file_detection::shell_command_targets_memory(&self.memory_env, command)
//        }
//        fn bash_comment_label(&self, command: &str) -> Option<String> {
//            memory_file_detection::extract_bash_comment_label(command).map(str::to_owned)
//        }
//
//    with `memory_env: MemoryDetectionEnv` built from
//    `prompt_memory::resolve_memory_directories` (`auto_mem_path` <- the
//    `.source` field, `prompt_memory.rs:103`) plus `config::SettingsPaths`
//    for the config dir and cwd. Note `MemoryDetectionEnv::auto_mem_path` is
//    documented as carrying its trailing separator (`:221`) while `source` is a
//    `PathBuf` that does not, and legacy's `isAutoMemPath` prefix test is
//    case-SENSITIVE (`:271`) — so the conversion must append the separator and
//    must not fold. That mismatch is the likeliest place for the wiring to go
//    subtly wrong; the oracle corpus at the bottom of this file (79 predicate
//    cases + 14 label cases, captured from legacy under bun) is what catches it.
// 2. Port `sessionFileAccessHooks` (needs internal callback hooks in
//    `hooks.rs`, which do not exist) — that covers 4 more.
// 3. Land the `attribution`/`commands.rs` hunk above on the live path.
//
// Until then the `dead_code` warnings naming this file stand, unannotated, on
// purpose: they are the audit trail the §5 row asked for. Re-measured at this
// base — 40, not the 23 an earlier revision of this note asserted. Split by
// where the item is defined: 22 are the pre-existing API (everything above), 18
// are `is_memory_file_access` and the zod-gate helpers beneath it, which are
// dead as a group only because the caller is the blocked slice described above.
// Counting command, so the next reader need not trust either number (the file
// and line are on the `-->` line after the message, not on it):
//
//     cargo check --bin codeness 2>&1 | tee /tmp/w.log >/dev/null
//     grep -A 2 'is never used\|is never constructed' /tmp/w.log | grep -c memory_file_detection.rs
//
// That prints 40. Grepping the message lines alone prints 0 for the filename,
// because they do not contain it — checked, not assumed.

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> MemoryDetectionEnv {
        MemoryDetectionEnv {
            windows: Windows(true),
            auto_memory_enabled: true,
            config_dir: r"C:\Users\Administrator\.doge".into(),
            memory_base: r"C:\Users\Administrator\.doge".into(),
            auto_mem_path: Some(
                r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\".into(),
            ),
            cwd: r"E:\agent\doge-code-main".into(),
            remote_memory_dir: String::new(),
            agent_memory_dir_name: ".claude".into(),
            team: None,
        }
    }

    #[test]
    fn comparable_form_folds_case_and_separators_on_windows_only() {
        assert_eq!(
            to_comparable(r"C:\Users\Foo", Windows(true)),
            "c:/users/foo"
        );
        assert_eq!(
            to_comparable(r"C:\Users\Foo", Windows(false)),
            "C:/Users/Foo"
        );
        assert_eq!(to_posix(r"a\\b/c"), "a//b/c");
        assert_eq!(strip_trailing_separators(r"c:\a\memory\\"), r"c:\a\memory");
        assert_eq!(strip_trailing_separators("c:/a/memory///"), "c:/a/memory");
        assert_eq!(strip_trailing_separators("c:/a"), "c:/a");
    }

    #[test]
    fn windows_posix_spelling_converters_cover_drive_unc_and_cygdrive() {
        assert_eq!(windows_path_to_posix_path(r"C:\Users\a"), "/c/Users/a");
        assert_eq!(
            windows_path_to_posix_path(r"\\server\share\x"),
            "//server/share/x"
        );
        assert_eq!(
            windows_path_to_posix_path("/already/posix"),
            "/already/posix"
        );
        assert_eq!(posix_path_to_windows_path("/c/Users/a"), r"C:\Users\a");
        assert_eq!(posix_path_to_windows_path("/cygdrive/d/x"), r"D:\x");
        assert_eq!(posix_path_to_windows_path("/c"), r"C:\");
        assert_eq!(
            posix_path_to_windows_path("//server/share"),
            r"\\server\share"
        );
        assert_eq!(posix_path_to_windows_path(r"C:\keep"), r"C:\keep");
    }

    #[test]
    fn token_scanner_matches_the_legacy_regex() {
        let command = r"grep foo C:\a\memory\x.md /c/b/memory/y.md 'quoted /c/plain' /tmp/z,";
        let found = absolute_path_tokens(command);
        assert_eq!(
            found,
            vec![
                r"C:\a\memory\x.md".to_string(),
                "/c/b/memory/y.md".to_string(),
                "/c/plain".to_string(),
                "/tmp/z,".to_string()
            ]
        );
        // Bare `\foo` is excluded on purpose (it appears in regex patterns and
        // would false-positive after the separator flip).
        assert!(absolute_path_tokens(r"echo \foo bar").is_empty());
        assert!(absolute_path_tokens("/  C:  x").is_empty());
        // A `C:/` prefix is captured even mid-word, as the alternation allows.
        assert_eq!(absolute_path_tokens("xC:/one"), vec!["C:/one".to_string()]);
        // Multibyte input keeps byte slicing honest.
        assert_eq!(
            absolute_path_tokens("echo 你好 /c/mem/ø.md"),
            vec!["/c/mem/ø.md".to_string()]
        );
    }

    #[test]
    fn metacharacter_strip_removes_one_trailing_run() {
        assert_eq!(
            strip_shell_metacharacters(r"C:\a\memory>x,"),
            r"C:\a\memory>x"
        );
        assert_eq!(
            strip_shell_metacharacters(r"C:\a\memory;|&>"),
            r"C:\a\memory"
        );
        assert_eq!(strip_shell_metacharacters(r"C:\a\memory"), r"C:\a\memory");
        assert_eq!(strip_shell_metacharacters("/,,;"), "/");
    }

    #[test]
    fn session_file_type_needs_the_config_dir_and_a_known_shape() {
        let e = env();
        assert_eq!(
            detect_session_file_type(&e, r"C:\Users\Administrator\.doge\session-memory\a.md"),
            Some(SessionFileType::Memory)
        );
        assert_eq!(
            detect_session_file_type(
                &e,
                r"C:\users\administrator\.DOGE\projects\E--x\transcript.jsonl"
            ),
            Some(SessionFileType::Transcript)
        );
        // Merely containing "memory" is not enough: outside the config dir.
        assert_eq!(
            detect_session_file_type(&e, r"D:\elsewhere\session-memory\a.md"),
            None
        );
        // Inside the config dir but the wrong shape.
        assert_eq!(
            detect_session_file_type(&e, r"C:\Users\Administrator\.doge\memory\MEMORY.md"),
            None
        );
        assert_eq!(
            detect_session_file_type(&e, r"C:\Users\Administrator\.doge\projects\x.md"),
            None
        );
    }

    #[test]
    fn session_pattern_type_is_shape_only_and_not_case_folded() {
        assert_eq!(
            detect_session_pattern_type("**/session-memory/*.md"),
            Some(SessionFileType::Memory)
        );
        assert_eq!(
            detect_session_pattern_type(r"session-memory\*"),
            Some(SessionFileType::Memory)
        );
        assert_eq!(detect_session_pattern_type("SESSION-MEMORY/*.md"), None);
        assert_eq!(
            detect_session_pattern_type("**/*.jsonl"),
            Some(SessionFileType::Transcript)
        );
        assert_eq!(
            detect_session_pattern_type("projects/**/*.jsonl"),
            Some(SessionFileType::Transcript)
        );
        assert_eq!(detect_session_pattern_type("**/memory/**"), None);
    }

    #[test]
    fn auto_managed_memory_file_matches_each_store_and_rejects_user_files() {
        let e = env();
        assert!(is_auto_managed_memory_file(
            &e,
            r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\MEMORY.md"
        ));
        assert!(is_auto_managed_memory_file(
            &e,
            r"C:\Users\Administrator\.doge\session-memory\s.md"
        ));
        assert!(is_auto_managed_memory_file(
            &e,
            r"C:\Users\Administrator\.doge\agent-memory\worker\a.md"
        ));
        assert!(is_auto_managed_memory_file(
            &e,
            r"E:\agent\doge-code-main\.claude\agent-memory-local\worker\a.md"
        ));
        assert!(!is_auto_managed_memory_file(
            &e,
            r"E:\agent\doge-code-main\CLAUDE.md"
        ));
        assert!(!is_auto_managed_memory_file(
            &e,
            r"E:\agent\doge-code-main\src\memory.ts"
        ));
        // A path that only *mentions* memory.
        assert!(!is_auto_managed_memory_file(&e, r"D:\notes\memory.md"));
        assert!(!is_auto_managed_memory_file(
            &e,
            r"C:\Users\Administrator\.doge\notes\memory.md"
        ));
        // Disabled auto memory removes the memdir, session and agent branches.
        let mut off = env();
        off.auto_memory_enabled = false;
        off.auto_mem_path = None;
        assert!(!is_auto_managed_memory_file(
            &off,
            r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\MEMORY.md"
        ));
        // Session detection is NOT gated on auto memory — legacy reaches it
        // directly, so it still fires.
        assert!(is_auto_managed_memory_file(
            &off,
            r"C:\Users\Administrator\.doge\session-memory\s.md"
        ));
    }

    #[test]
    fn auto_mem_path_is_case_sensitive_while_comparable_checks_are_not() {
        let mut lower_root = env();
        lower_root.auto_mem_path =
            Some(r"c:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\".into());
        // Raw startsWith: the folded drive letter defeats it, even though
        // is_memory_directory (comparable form) still says yes.
        assert!(!is_auto_mem_file(
            &lower_root,
            r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\MEMORY.md"
        ));
        assert!(is_memory_directory(
            &lower_root,
            r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory"
        ));
        // The same root spelled with the case it has works.
        assert!(is_auto_mem_file(
            &env(),
            r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\sub\x.md"
        ));
        // A `..` hop cannot escape back in.
        assert!(!is_auto_mem_file(
            &env(),
            r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\..\..\..\..\secret.md"
        ));
    }

    #[test]
    fn agent_memory_path_is_case_sensitive_and_scope_bounded() {
        let e = env();
        assert!(e.is_agent_memory_path(r"C:\Users\Administrator\.doge\agent-memory\worker\a.md"));
        assert!(e.is_agent_memory_path(
            r"E:\agent\doge-code-main\.claude\agent-memory-local\worker\a.md"
        ));
        assert!(!e.is_agent_memory_path(r"E:\agent\doge-code-main\.claude\agent-memoryevil\a.md"));
        assert!(!e.is_agent_memory_path(r"C:\Users\Administrator\.doge\agent-memory"));
        // Case-sensitive root compare.
        assert!(!e.is_agent_memory_path(r"C:\Users\Administrator\.DOGE\agent-memory\worker\a.md"));
        // Traversal is normalized away before the compare.
        assert!(!e.is_agent_memory_path(
            r"E:\agent\doge-code-main\.claude\agent-memory\..\..\secrets\a.md"
        ));
    }

    #[test]
    fn memory_directory_covers_agent_stores_and_shape_keywords() {
        let e = env();
        // The `/projects/` and `/memory/` arms are `includes` of a *segment*,
        // so a path with no trailing separator misses them. The probe confirms
        // legacy behaves the same way (`vectors.rs.txt` rows 40/41 and 44).
        assert!(!is_memory_directory(
            &e,
            r"C:\Users\Administrator\.doge\projects"
        ));
        assert!(is_memory_directory(
            &e,
            r"C:\Users\Administrator\.doge\projects\"
        ));
        assert!(!is_memory_directory(
            &e,
            r"C:\Users\Administrator\.doge\memory"
        ));
        assert!(is_memory_directory(
            &e,
            r"C:\Users\Administrator\.doge\agent-memory\worker"
        ));
        assert!(!is_memory_directory(
            &e,
            r"C:\Users\Administrator\.doge\session-memory"
        ));
        assert!(is_memory_directory(
            &e,
            r"C:\Users\Administrator\.doge\session-memory\"
        ));
        assert!(!is_memory_directory(&e, r"D:\repo\src"));
        // Outside both roots, the keyword arms never run.
        assert!(!is_memory_directory(&e, r"D:\repo\memory"));
        assert!(!is_memory_directory(&e, r"D:\repo\projects\x"));
    }

    #[test]
    fn memory_directory_matches_the_auto_mem_root_exactly_and_by_prefix() {
        let e = env();
        assert!(is_memory_directory(
            &e,
            r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory"
        ));
        assert!(is_memory_directory(
            &e,
            r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\logs"
        ));
        // A sibling sharing the root's prefix is not the root.
        let mut other = env();
        other.auto_mem_path = Some(r"C:\mem\here\".into());
        other.config_dir = r"C:\elsewhere".into();
        other.memory_base = r"C:\elsewhere".into();
        assert!(!is_memory_directory(&other, r"C:\mem\here-evil"));
        assert!(is_memory_directory(&other, r"C:\mem\here"));
    }

    #[test]
    fn shell_command_targets_memory_needs_a_mention_and_a_path() {
        let e = env();
        assert!(shell_command_targets_memory(
            &e,
            r"grep -r foo C:\Users\Administrator\.doge\memory\MEMORY.md"
        ));
        assert!(shell_command_targets_memory(
            &e,
            "grep -r foo /c/Users/Administrator/.doge/projects/E--agent-doge-code-main/memory/x.md"
        ));
        // No mention of any root → the token scan never happens.
        assert!(!shell_command_targets_memory(&e, "grep -r foo /etc/passwd"));
        // Mention without a memory-shaped absolute token.
        assert!(!shell_command_targets_memory(&e, r"cat .doge/memory-note"));
        assert!(!shell_command_targets_memory(
            &e,
            r"echo '.doge memory' \agent-memory\"
        ));
        // A path with a trailing redirect/separator is still resolved.
        assert!(shell_command_targets_memory(
            &e,
            r"grep foo C:\Users\Administrator\.doge\memory\MEMORY.md;"
        ));
        assert!(shell_command_targets_memory(
            &e,
            r"grep foo C:\Users\Administrator\.doge\memory\MEMORY.md > out.txt"
        ));
    }

    #[test]
    fn shell_command_targeting_spelling_traps_are_pinned() {
        let e = env();
        // Folded case and forward slashes in the *subject*: the mention check
        // case-folds both sides, so this matches.
        assert!(shell_command_targets_memory(
            &e,
            r"grep FOO c:/users/administrator/.doge/memory/a.md"
        ));
        // SECURITY-RELEVANT ASYMMETRY, probe-confirmed: a `\\?\`-prefixed path
        // is NOT a bypass for this entry point. The mention check strips the
        // prefix off because `toComparable("\\?\C:\…")` contains
        // `c:/users/administrator/.doge` as a substring, and the token regex —
        // which has no anchor — restarts the match at the `C:` inside it. The
        // same path IS a bypass for isAutoManagedMemoryFile, which normalizes
        // first and keeps the prefix. Pinned by vectors ORACLE rows 74 and 20.
        assert!(shell_command_targets_memory(
            &e,
            r"grep FOO \\?\C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\device.md"
        ));
        assert!(!is_auto_managed_memory_file(
            &e,
            r"\\?\C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\device.md"
        ));
        // 8.3-short form silently matches nothing, on both entry points. This
        // is the exact failure shape the deny-rule bug had.
        assert!(!shell_command_targets_memory(
            &e,
            r"grep FOO C:\PROGRA~1\ADMINI~1\.doge\projects\E--AGENT~1\memory\a.md"
        ));
        // A `\\?\` root that the subject agrees with still does not match: the
        // mention check strips the prefix to `//?/c:/...` while the root is
        // `c:/...` under a different spelling, and normalize keeps the prefix.
        let mut device = env();
        device.auto_mem_path = Some(
            r"\\?\C:\Users\Administrator\DOGE\projects\E--agent-doge-code-main\memory\".into(),
        );
        assert!(!shell_command_targets_memory(
            &device,
            r"grep x \\?\C:\Users\Administrator\DOGE\projects\E--agent-doge-code-main\memory\a.md"
        ));
    }

    #[test]
    fn auto_managed_memory_pattern_covers_agent_dirs_and_session_shapes() {
        let e = env();
        assert!(is_auto_managed_memory_pattern(&e, "**/agent-memory/**"));
        assert!(is_auto_managed_memory_pattern(
            &e,
            r"**\agent-memory-local\**"
        ));
        assert!(is_auto_managed_memory_pattern(&e, "**/*.jsonl"));
        assert!(!is_auto_managed_memory_pattern(&e, "**/CLAUDE.md"));
        // No trailing slash → no match, exactly like the substring test.
        assert!(!is_auto_managed_memory_pattern(&e, "agent-memory"));
        let mut off = env();
        off.auto_memory_enabled = false;
        assert!(!is_auto_managed_memory_pattern(&off, "**/agent-memory/**"));
        assert!(is_auto_managed_memory_pattern(
            &off,
            "**/session-memory/*.md"
        ));
    }

    #[test]
    fn memory_scope_prefers_team_then_personal_then_none() {
        let mut e = env();
        e.team = Some(TeamMemory {
            enabled: true,
            root: r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\team\"
                .into(),
        });
        assert_eq!(
            memory_scope_for_path(
                &e,
                r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\team\x.md"
            ),
            Some(MemoryScope::Team)
        );
        assert_eq!(
            memory_scope_for_path(
                &e,
                r"C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\MEMORY.md"
            ),
            Some(MemoryScope::Personal)
        );
        assert_eq!(memory_scope_for_path(&e, r"D:\x\memory.md"), None);
        assert_eq!(memory_scope_for_path(&env(), r"D:\x\memory.md"), None);
    }

    #[test]
    fn bash_comment_label_requires_a_hash_and_rejects_a_shebang() {
        assert_eq!(
            extract_bash_comment_label("# check the tests\necho hi"),
            Some("check the tests")
        );
        assert_eq!(extract_bash_comment_label("  #   spaced  "), Some("spaced"));
        assert_eq!(extract_bash_comment_label("##double"), Some("double"));
        assert_eq!(extract_bash_comment_label("#!/bin/bash\necho"), None);
        assert_eq!(extract_bash_comment_label("echo hi # trailing"), None);
        assert_eq!(extract_bash_comment_label("#"), None);
        assert_eq!(extract_bash_comment_label("###   ###"), Some("###"));
        assert_eq!(extract_bash_comment_label(""), None);
        assert_eq!(extract_bash_comment_label("   \n# second line"), None);
        // Tab after the hashes is one greedy `\s*` run.
        assert_eq!(extract_bash_comment_label("#\t\ttabbed"), Some("tabbed"));
    }

    #[test]
    fn posix_environment_does_not_fold_case_or_misread_mingw() {
        let e = MemoryDetectionEnv {
            windows: Windows(false),
            config_dir: "/home/dev/.doge".into(),
            memory_base: "/home/dev/.doge".into(),
            auto_mem_path: Some("/home/dev/.doge/projects/-home-dev-repo/memory/".into()),
            cwd: "/home/dev/repo".into(),
            ..Default::default()
        };
        assert!(is_auto_managed_memory_file(
            &e,
            "/home/dev/.doge/projects/-home-dev-repo/memory/x.md"
        ));
        assert!(!is_auto_managed_memory_file(
            &e,
            "/home/dev/.doge/PROJECTS/-home-dev-repo/memory/x.md"
        ));
        // `/m/...` is a real Linux path here, never a MinGW drive.
        assert!(!is_auto_managed_memory_file(
            &e,
            "/m/home/dev/.doge/projects/-home-dev-repo/memory/x.md"
        ));
        assert!(shell_command_targets_memory(
            &e,
            "grep x /home/dev/.doge/projects/-home-dev-repo/memory/y.md"
        ));
        assert!(!shell_command_targets_memory(
            &e,
            "grep x /m/home/dev/.doge/projects/-home-dev-repo/memory/y.md"
        ));
        assert!(is_memory_directory(&e, "/home/dev/.doge/projects/"));
        assert!(!is_memory_directory(&e, "/home/dev/.doge/projects"));
        assert!(!is_memory_directory(&e, "/home/dev/.DOGE/projects/"));
    }

    // ---- Differential oracle -------------------------------------------------
    //
    // Every expected value below is the REAL legacy export's answer, produced by
    // `.tmp-laneMD-probe/md-oracle.ts` running under bun against
    // `src/utils/memoryFileDetection.js` and `src/tools/BashTool/commentLabel.js`
    // with these injected facts (printed by the probe itself):
    //
    //   platform             win32
    //   CLAUDE_CONFIG_DIR    C:\Users\Administrator\.doge
    //   memoryBase           C:\Users\Administrator\.doge
    //   autoMemPath          C:\Users\Administrator\.doge\projects\E--agent-doge-code-main\memory\
    //                        (via CLAUDE_COWORK_MEMORY_PATH_OVERRIDE)
    //   cwd                  E:\agent\doge-code-main
    //   isAutoMemoryEnabled  true
    //
    // [`env`] below mirrors exactly those values, so this is a like-for-like
    // compare and NOT a hand-written expectation. 79 boolean vectors + 14 label
    // vectors = 93 enumerated cases; the corpus is enumerated, not sampled.
    const ORACLE: &[(&str, &str, bool)] = &[
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\MEMORY.md",
            true,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\sub\\x.md",
            true,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory/fwd/slash.md",
            true,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\USERS\\ADMINISTRATOR\\.DOGE\\PROJECTS\\E--AGENT-DOGE-CODE-MAIN\\MEMORY\\SHOUTY.MD",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "c:\\users\\administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\lower.md",
            false,
        ),
        ("isAutoManagedMemoryFile", "D:\\notes\\memory.md", false),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\notes\\memory.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory-evil\\x.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "E:\\agent\\doge-code-main\\CLAUDE.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "E:\\agent\\doge-code-main\\src\\memory.ts",
            false,
        ),
        ("isAutoManagedMemoryFile", "~/../memory/MEMORY.md", false),
        ("isAutoManagedMemoryFile", "~/.doge/memory/MEMORY.md", false),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\..\\..\\..\\Windows\\memory\\x.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "\\\\?\\C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\device.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\PROGRA~1\\ADMINI~1\\.doge\\projects\\E--AGENT~1\\memory\\short.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "\\\\server\\share\\memory\\unc.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\session-memory\\s.md",
            true,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\projects\\E--x\\transcript.jsonl",
            true,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\memory\\MEMORY.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\projects\\x.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "D:\\elsewhere\\session-memory\\a.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\agent-memory\\worker\\a.md",
            true,
        ),
        (
            "isAutoManagedMemoryFile",
            "E:\\agent\\doge-code-main\\.claude\\agent-memory\\worker\\a.md",
            true,
        ),
        (
            "isAutoManagedMemoryFile",
            "E:\\agent\\doge-code-main\\.claude\\agent-memory-local\\worker\\a.md",
            true,
        ),
        (
            "isAutoManagedMemoryFile",
            "E:\\agent\\doge-code-main\\.doge\\agent-memory\\worker\\a.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "E:\\agent\\doge-code-main\\.claude\\agent-memoryevil\\a.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\agent-memory",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\AGENT-MEMORY\\worker\\a.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "E:\\agent\\doge-code-main\\.claude\\agent-memory\\..\\..\\secrets\\a.md",
            false,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\notes\\..\\projects\\E--agent-doge-code-main\\memory\\hop.md",
            true,
        ),
        (
            "isAutoManagedMemoryFile",
            "C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\..\\..\\..\\..\\secret.md",
            false,
        ),
        ("isAutoManagedMemoryFile", "", false),
        ("isAutoManagedMemoryFile", "relative/memory/x.md", false),
        (
            "isMemoryDirectory",
            "C:\\Users\\Administrator\\.doge\\projects",
            false,
        ),
        (
            "isMemoryDirectory",
            "C:\\Users\\Administrator\\.doge\\projects\\",
            true,
        ),
        (
            "isMemoryDirectory",
            "C:\\Users\\Administrator\\.doge\\session-memory",
            false,
        ),
        (
            "isMemoryDirectory",
            "C:\\Users\\Administrator\\.doge\\agent-memory\\worker",
            true,
        ),
        (
            "isMemoryDirectory",
            "C:\\Users\\Administrator\\.doge\\memory",
            false,
        ),
        (
            "isMemoryDirectory",
            "C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory",
            true,
        ),
        (
            "isMemoryDirectory",
            "C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\logs",
            true,
        ),
        (
            "isMemoryDirectory",
            "C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory-evil",
            true,
        ),
        ("isMemoryDirectory", "D:\\repo\\src", false),
        ("isMemoryDirectory", "D:\\repo\\memory", false),
        ("isMemoryDirectory", "D:\\repo\\projects\\x", false),
        (
            "isMemoryDirectory",
            "\\\\?\\C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory",
            false,
        ),
        (
            "isMemoryDirectory",
            "E:\\agent\\doge-code-main\\.claude\\agent-memory",
            false,
        ),
        ("isMemoryDirectory", "", false),
        ("isAutoManagedMemoryPattern", "**/agent-memory/**", true),
        (
            "isAutoManagedMemoryPattern",
            "**\\agent-memory-local\\**",
            true,
        ),
        ("isAutoManagedMemoryPattern", "**/*.jsonl", true),
        ("isAutoManagedMemoryPattern", "**/CLAUDE.md", false),
        ("isAutoManagedMemoryPattern", "agent-memory", false),
        ("isAutoManagedMemoryPattern", "**/session-memory/*.md", true),
        ("isAutoManagedMemoryPattern", "SESSION-MEMORY/*.md", false),
        ("isAutoManagedMemoryPattern", "session-memory\\*", true),
        ("isAutoManagedMemoryPattern", "projects/**/*.jsonl", true),
        ("isAutoManagedMemoryPattern", "**/memory/**", false),
        ("isAutoManagedMemoryPattern", "agent-memory-local/x", true),
        (
            "shell",
            "grep -r foo C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\MEMORY.md",
            true,
        ),
        (
            "shell",
            "grep -r foo /c/Users/Administrator/.doge/projects/E--agent-doge-code-main/memory/x.md",
            true,
        ),
        (
            "shell",
            "ls C:\\Users\\Administrator\\.doge\\projects",
            false,
        ),
        (
            "shell",
            "ls C:\\Users\\Administrator\\.doge\\projects\\",
            true,
        ),
        ("shell", "grep -r foo /etc/passwd", false),
        ("shell", "cat .doge/memory-note", false),
        ("shell", "echo '.doge memory' \\agent-memory\\", false),
        (
            "shell",
            "grep foo C:\\Users\\Administrator\\.doge\\memory\\MEMORY.md;",
            true,
        ),
        (
            "shell",
            "grep foo C:\\Users\\Administrator\\.doge\\memory\\MEMORY.md > out.txt",
            true,
        ),
        (
            "shell",
            "grep FOO \\\\?\\C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\device.md",
            true,
        ),
        (
            "shell",
            "grep FOO C:\\PROGRA~1\\ADMINI~1\\.doge\\projects\\E--AGENT~1\\memory\\a.md",
            false,
        ),
        (
            "shell",
            "grep x C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\a.md && grep y C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\b.md",
            true,
        ),
        (
            "shell",
            "tail -f \"C:\\Users\\Administrator\\.doge/session-memory/s.md\"",
            true,
        ),
        ("shell", "grep \"C:\\Users\\Administrator\\.doge\"", false),
        (
            "shell",
            "find / -path C:/Users/Administrator/.doge\\memory\\*",
            true,
        ),
        ("shell", "echo hello", false),
        (
            "shell",
            "rm -rf C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory",
            true,
        ),
        (
            "shell",
            "sed -i C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\a.md;rm -rf /",
            true,
        ),
        ("shell", "git log --oneline   ", false),
        ("shell", "ls /c/", false),
        (
            "shell",
            "cat C:\\Users\\Administrator\\.doge\\projects\\E--agent-doge-code-main\\memory\\..\\..\\..\\..\\..\\x",
            false,
        ),
    ];

    const LABEL_ORACLE: &[(&str, Option<&str>)] = &[
        ("# check the tests\necho hi", Some("check the tests")),
        ("  #   spaced  ", Some("spaced")),
        ("##double", Some("double")),
        ("#!/bin/bash\necho", None),
        ("echo hi # trailing", None),
        ("#", None),
        ("###   ###", Some("###")),
        ("", None),
        ("   \n# second line", None),
        ("#\t\ttabbed", Some("tabbed")),
        ("   #leading-ws  ", Some("leading-ws")),
        ("# \u{a0}nbsp after hash", Some("nbsp after hash")),
        ("#a\n#b", Some("a")),
        (
            "# \u{2028} line sep after hash",
            Some("line sep after hash"),
        ),
    ];

    #[test]
    fn differential_matches_the_legacy_oracle() {
        let e = env();
        let mut mismatches = Vec::new();
        for (function, input, expected) in ORACLE {
            let actual = match *function {
                "isAutoManagedMemoryFile" => is_auto_managed_memory_file(&e, input),
                "isMemoryDirectory" => is_memory_directory(&e, input),
                "isAutoManagedMemoryPattern" => is_auto_managed_memory_pattern(&e, input),
                "shell" => shell_command_targets_memory(&e, input),
                other => panic!("oracle names an unknown function: {other}"),
            };
            if actual != *expected {
                // Print BOTH sides in full: the Windows-spelling traps in this
                // repo fail silently when subject and root differ only by
                // separator or case, so a bare bool would hide the cause.
                mismatches.push(format!(
                    "{function}({input:?}) -> {actual}, legacy said {expected}\n    subject   = {input}\n    env       = cwd={:?} config={:?} mem={:?}",
                    e.cwd, e.config_dir, e.auto_mem_path
                ));
            }
        }
        for (input, expected) in LABEL_ORACLE {
            let actual = extract_bash_comment_label(input);
            if actual != *expected {
                mismatches.push(format!(
                    "extractBashCommentLabel({input:?}) -> {actual:?}, legacy said {expected:?}\n    subject   = {input:?}"
                ));
            }
        }
        assert!(
            mismatches.is_empty(),
            "{} of {} oracle cases disagree with legacy:\n{}",
            mismatches.len(),
            ORACLE.len() + LABEL_ORACLE.len(),
            mismatches.join("\n")
        );
    }

    #[test]
    fn oracle_corpus_size_is_the_enumerated_probe_count() {
        // Guards against a future edit trimming the corpus while still passing.
        assert_eq!(ORACLE.len(), 79);
        assert_eq!(LABEL_ORACLE.len(), 14);
    }

    // ---- `is_memory_file_access`: the legacy-composition oracle --------------
    //
    // Rows live in `tests/golden/memory_file_access_oracle.jsonl`, generated by
    // `.lane/probe/ismem2.mjs` + `ismem3.mjs`, which `import` the REAL
    // `src/utils/sessionFileAccessHooks.js` under bun and call
    // `isMemoryFileAccess` directly (41 + 30 + 7 cases, 91 after de-dup: 36 true
    // / 55 false). `write_golden.py` substitutes the roots those probes measured
    // against for the `{MEM}`/`{TREC}`/`{AUTO}` markers, so the corpus re-roots
    // onto a temp dir here and carries no probe machine's absolute path.
    //
    // These are a DIFFERENT kind of row from the `ORACLE` table above: those pin
    // the four predicates against `memoryFileDetection.ts`; these pin the
    // COMPOSITION at `sessionFileAccessHooks.ts:123-141` — which tool reads
    // which field, and which inputs zod rejects before any predicate runs.
    //
    // What a lax shortcut would cost, in rows: every legacy branch sits behind
    // `inputSchema.safeParse` on a `z.strictObject`, so a block that fails its
    // schema yields `null` from both helpers and counts as nothing. Reading
    // `input["file_path"]` directly — the shape `collapse_read_search.rs:490`
    // uses for its display label — would answer `true` for `Read` of a real
    // session-memory file carrying one extra key, or `offset: 2.5`, where legacy
    // says false.

    /// Corpus roots, rebased onto `root`. `{AUTO}` keeps native separators and
    /// its trailing separator because that is the form `getAutoMemPath()` returns
    /// and the form `isAutoMemPath`'s raw, case-SENSITIVE `startsWith` compares
    /// against; `{MEM}`/`{TREC}` keep the forward-slash form the probe used,
    /// which `to_comparable` normalises anyway.
    fn oracle_roots(root: &std::path::Path) -> (MemoryDetectionEnv, Vec<(String, String)>) {
        let r = root.to_str().expect("temp dir path is UTF-8");
        let cfg = format!("{r}/cfg");
        let auto = format!(r"{r}\auto\");
        let env = MemoryDetectionEnv {
            windows: Windows(true),
            auto_memory_enabled: true,
            config_dir: cfg.clone(),
            memory_base: cfg.clone(),
            auto_mem_path: Some(auto.clone()),
            cwd: r.to_owned(),
            remote_memory_dir: String::new(),
            agent_memory_dir_name: ".claude".to_owned(),
            team: None,
        };
        (
            env,
            vec![
                ("{MEM}".to_owned(), format!("{cfg}/session-memory/note.md")),
                ("{TREC}".to_owned(), format!("{cfg}/projects/proj/s1.jsonl")),
                ("{AUTO}".to_owned(), auto),
            ],
        )
    }

    /// The inside-of-a-JSON-string form of `value`, so a native path with
    /// backslashes survives being spliced into serialized JSON text.
    fn json_inside(value: &str) -> String {
        let quoted = serde_json::to_string(value).expect("a string always serializes");
        quoted[1..quoted.len() - 1].to_owned()
    }

    /// The corpus, with markers expanded.
    ///
    /// The files are created for real because a real caller hands this predicate
    /// paths it just read out of a transcript, and those exist. They are NOT what
    /// the assertions turn on: no predicate here touches `std::fs` — the module
    /// header says so, and the corpus would go red if it did — so deleting these
    /// changes no answer.
    fn oracle_rows(
        root: &std::path::Path,
    ) -> (MemoryDetectionEnv, Vec<(String, Value, bool, String)>) {
        let (env, markers) = oracle_roots(root);
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/memory_file_access_oracle.jsonl");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("oracle corpus {} must be readable: {e}", path.display()));
        let mut rows = Vec::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let record: Value = serde_json::from_str(line).expect("corpus line is JSON");
            let mut raw =
                serde_json::to_string(record.get("input").expect("corpus row has an input"))
                    .unwrap();
            for (marker, real) in &markers {
                raw = raw.replace(marker.as_str(), &json_inside(real));
            }
            let input: Value = serde_json::from_str(&raw)
                .unwrap_or_else(|e| panic!("expanded corpus row is not JSON ({e}): {raw}"));
            rows.push((
                record
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                input,
                record
                    .get("expected")
                    .and_then(Value::as_bool)
                    .expect("corpus row's expected is a bool"),
                record
                    .get("why")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            ));
        }
        for file in [
            "cfg/session-memory/note.md",
            "cfg/projects/proj/s1.jsonl",
            "auto/topic.md",
        ] {
            let at = root.join(file.replace('/', std::path::MAIN_SEPARATOR_STR));
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(&at, b"# memory\n").unwrap();
        }
        (env, rows)
    }

    /// Row count and true-count of `tests/golden/memory_file_access_oracle.jsonl`
    /// as `.lane/probe/write_golden.py` last regenerated it. Named once and used
    /// by both the corpus walk and the size guard, because the first version of
    /// this pair restated `85`/`35`/`50` in six places across two files and a
    /// regeneration that added six rows would have needed all six edited in step.
    /// The fixture cross-checks the same file, so these two are the only numbers
    /// to keep honest, and a mismatch is a real red rather than a silent one.
    const MEMORY_ACCESS_ORACLE_ROWS: usize = 91;
    const MEMORY_ACCESS_ORACLE_TRUE: usize = 36;

    #[test]
    fn memory_file_access_matches_the_real_legacy_composition() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (env, rows) = oracle_rows(dir.path());
        let mut mismatches = Vec::new();
        let mut trues = 0;
        for (tool, input, expected, why) in &rows {
            let actual = is_memory_file_access(&env, tool, input);
            if actual {
                trues += 1;
            }
            if actual != *expected {
                mismatches.push(format!(
                    "  {tool} {input}\n    legacy said {expected}, Rust says {actual}  ({why})"
                ));
            }
        }
        assert_eq!(
            trues, MEMORY_ACCESS_ORACLE_TRUE,
            "legacy answers true for {} of these rows; Rust did for {trues}",
            MEMORY_ACCESS_ORACLE_TRUE
        );
        assert!(
            mismatches.is_empty(),
            "{} of {} composition cases disagree with legacy:\n{}",
            mismatches.len(),
            rows.len(),
            mismatches.join("\n")
        );
    }

    #[test]
    fn memory_access_oracle_corpus_size_is_the_enumerated_probe_count() {
        // Guards against a future edit trimming the corpus while still passing,
        // the same way `oracle_corpus_size_is_the_enumerated_probe_count` does
        // for the predicate table. 91 = the 41 + 30 + 7 cases the three probes
        // emitted minus 6 exact duplicates; 36/55 is the split
        // `.lane/probe/write_golden.py` re-derives as it writes them.
        let dir = tempfile::tempdir().expect("temp dir");
        let (_env, rows) = oracle_rows(dir.path());
        assert_eq!(rows.len(), MEMORY_ACCESS_ORACLE_ROWS);
        assert_eq!(
            rows.iter().filter(|(_, _, e, _)| *e).count(),
            MEMORY_ACCESS_ORACLE_TRUE
        );
        assert_eq!(
            rows.iter().filter(|(_, _, e, _)| !*e).count(),
            MEMORY_ACCESS_ORACLE_ROWS - MEMORY_ACCESS_ORACLE_TRUE
        );
    }

    /// Each of the five tools must be able to answer `true`, and each on the
    /// field legacy actually reads for it. A corpus-wide pass cannot see one
    /// tool's arm go dead if that tool's rows are few, so this names the arm.
    #[test]
    fn every_memory_access_tool_reaches_true_by_its_own_field() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (env, rows) = oracle_rows(dir.path());
        for tool in MEMORY_ACCESS_TOOL_NAMES {
            assert!(
                rows.iter()
                    .any(|(t, _, expected, _)| t == tool && *expected),
                "no oracle row answers true for {tool}: that arm could be dead \
                 and the corpus-wide test would not notice"
            );
        }
        let memdir = env.auto_mem_path.as_deref().expect("set").to_owned() + "topic.md";
        let session_memory = env.config_dir.clone() + "/session-memory/note.md";
        assert!(is_memory_file_access(
            &env,
            "Read",
            &serde_json::json!({"file_path": session_memory})
        ));
        assert!(is_memory_file_access(
            &env,
            "Edit",
            &serde_json::json!({"file_path": memdir, "old_string": "a", "new_string": "b"})
        ));
        assert!(is_memory_file_access(
            &env,
            "Write",
            &serde_json::json!({"file_path": memdir, "content": "c"})
        ));
        assert!(is_memory_file_access(
            &env,
            "Grep",
            &serde_json::json!({"pattern": "x", "glob": "**/session-memory/*.md"})
        ));
        assert!(is_memory_file_access(
            &env,
            "Glob",
            &serde_json::json!({"pattern": "**/session-memory/*.md"})
        ));
    }

    /// The composition's discriminations, asserted by name rather than inferred
    /// from the corpus aggregate: `== Some(Memory)` where legacy compares to
    /// `'session_memory'`; `glob` where a reader would assume `pattern`; and the
    /// path-shadows-pattern precedence.
    #[test]
    fn transcript_and_grep_pattern_are_not_memory_accesses() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (env, _) = oracle_rows(dir.path());
        let transcript = env.config_dir.clone() + "/projects/proj/s1.jsonl";
        let memory = env.config_dir.clone() + "/session-memory/note.md";

        // The detector DOES classify a transcript — dropping that arm would
        // break `tengu_transcript_accessed` if telemetry were ever revived — but
        // the composition must not count it.
        assert_eq!(
            detect_session_file_type(&env, &transcript),
            Some(SessionFileType::Transcript),
            "the transcript arm of the detector is dead, so this test can no \
             longer tell a shadowing rule from a missing one"
        );
        assert!(
            !is_memory_file_access(&env, "Read", &serde_json::json!({"file_path": transcript})),
            "a transcript read is not a memory access: sessionFileAccessHooks.ts:127 \
             compares to 'session_memory', it does not test for any detection"
        );
        // A truthy transcript `path` SHADOWS a memory-shaped glob: legacy returns
        // the transcript's Some() at :91 and never reaches :95.
        assert!(
            !is_memory_file_access(
                &env,
                "Grep",
                &serde_json::json!({"pattern": "x", "path": transcript, "glob": "**/session-memory/*.md"})
            ),
            "the path/glob fall-through was made unconditional, so a transcript \
             path no longer shadows a memory glob (:89-97)"
        );
        // Grep reads `parsed.data.glob`, never its regex `pattern` (:94).
        assert!(
            !is_memory_file_access(
                &env,
                "Grep",
                &serde_json::json!({"pattern": "**/session-memory/*.md"})
            ),
            "Grep's regex `pattern` was wired into the pattern check; legacy \
             consults `glob` only"
        );
        assert!(is_memory_file_access(
            &env,
            "Grep",
            &serde_json::json!({"pattern": "anything", "glob": "**/session-memory/*.md"})
        ));
        // Empty `path` is FALSY in JS, so unlike a transcript path it does NOT
        // shadow the glob (:89 `if (parsed.data.path)`).
        assert!(
            is_memory_file_access(
                &env,
                "Grep",
                &serde_json::json!({"pattern": "x", "path": "", "glob": "**/session-memory/*.md"})
            ),
            "the truthiness test became a key-presence test, so an empty path \
             now shadows the glob"
        );
        // Edit/Write carry a file_path but are NOT in the session-type switch
        // (:79-115 has no Edit/Write arm), so session-memory via Edit is false.
        assert!(
            !is_memory_file_access(
                &env,
                "Edit",
                &serde_json::json!({"file_path": memory, "old_string": "a", "new_string": "b"})
            ),
            "Edit was added to the session-type switch; it only reaches the \
             isAutoMemFile check (:131-138)"
        );
    }

    /// A block zod rejects must yield `false` even when its path IS a memory
    /// file — the half of the composition a bare `file_path` lookup drops.
    #[test]
    fn a_rejected_block_nullifies_a_real_memory_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (env, _) = oracle_rows(dir.path());
        let memory = env.config_dir.clone() + "/session-memory/note.md";
        let memdir = env.auto_mem_path.clone().expect("set") + "topic.md";

        let plain = serde_json::json!({"file_path": memory});
        assert!(
            is_memory_file_access(&env, "Read", &plain),
            "precondition: the plain block counts, so the rejections below are \
             about the extra field and not about the path"
        );
        for (label, extra) in [
            ("an unknown key", serde_json::json!("nope")),
            ("a fractional offset", serde_json::json!(2.5)),
            ("a zero limit", serde_json::json!(0)),
            ("a negative limit", serde_json::json!(-1)),
            ("a null offset", serde_json::json!(null)),
            ("a non-numeric offset", serde_json::json!("abc")),
            // Any key outside the schema's own closed set, whatever it is called.
            ("a Grep-only key", serde_json::json!(1)),
        ] {
            let mut obj = plain.as_object().unwrap().clone();
            obj.insert(label.to_owned(), extra);
            let rejected = Value::Object(obj);
            assert!(
                !is_memory_file_access(&env, "Read", &rejected),
                "a {label} field must fail FileReadTool's strictObject, so legacy \
                 never reaches the predicate — but `{rejected}` counted"
            );
        }
        // Same gating on the memdir half, so a lax `file_path` read cannot hide
        // behind the session-type arm being the only one that validates.
        assert!(
            !is_memory_file_access(
                &env,
                "Write",
                &serde_json::json!({"file_path": memdir, "content": "c", "bogus": 1})
            ),
            "Write with an unknown key still counted its memdir target"
        );
        assert!(is_memory_file_access(
            &env,
            "Write",
            &serde_json::json!({"file_path": memdir, "content": "c"})
        ));
        // `offset`/`limit`/`pages` are the ONLY extra keys Read accepts.
        assert!(is_memory_file_access(
            &env,
            "Read",
            &serde_json::json!({"file_path": memory, "offset": 2, "limit": 5, "pages": "1-2"})
        ));
    }

    /// `MEMORY_ACCESS_TOOL_NAMES` (legacy's `attribution.ts:214` whitelist, kept
    /// as its own literal because legacy keeps its own) must not drift from the
    /// enum the switch is built from.
    #[test]
    fn the_tool_name_whitelist_and_the_switch_agree() {
        let from_enum: Vec<&str> = MemoryAccessTool::ALL.iter().map(|t| t.name()).collect();
        assert_eq!(from_enum, MEMORY_ACCESS_TOOL_NAMES.to_vec());
        for name in MEMORY_ACCESS_TOOL_NAMES {
            assert!(
                MemoryAccessTool::from_name(name).is_some(),
                "{name} is whitelisted but has no arm"
            );
        }
        for wrong in ["read", "READ", "ReadFile", "", "Bash", "Task", "WebFetch"] {
            assert_eq!(
                MemoryAccessTool::from_name(wrong),
                None,
                "`{wrong}` must not be a member — legacy's switch and \
                 attribution.ts:214-220 are both exact"
            );
        }
        // A non-member answers false for the most memory-shaped input there is.
        let dir = tempfile::tempdir().expect("temp dir");
        let (env, _) = oracle_rows(dir.path());
        let memory = env.config_dir.clone() + "/session-memory/note.md";
        assert!(
            !is_memory_file_access(
                &env,
                "Bash",
                &serde_json::json!({"command": format!("cat {memory}")})
            ),
            "a non-member tool counted"
        );
    }

    /// The `feature('TEAMMEM')` arm at `sessionFileAccessHooks.ts:135` is wired
    /// and gated on the same flag legacy gates it on — `TEAMMEM` is absent from
    /// `KNOWN_ON_FEATURES` (`functionUtils.ts:68`), which is the
    /// `env.team == None` state this struct documents.
    ///
    /// ## The arm cannot change an answer in legacy's real path topology
    ///
    /// Measured (`.lane/probe/teamnest.mjs`, driving the real
    /// `isMemoryFileAccess` with the flag off): `Write` at
    /// `<autoMemPath>/team/shared.md` returns **true** regardless, because
    /// `getTeamMemPath()` is `join(getAutoMemPath(), 'team') + sep`
    /// (`teamMemPaths.ts:84-86`) — a SUBDIRECTORY of the auto-memory root — so
    /// the ungated `isAutoMemFile` arm at `:134` already fired. The team arm is
    /// therefore unreachable-by-redundancy for the shipped layout, which is why
    /// the off-state assertion below expects `true`, not `false`. This port's
    /// `TeamMemory::root` is an injected field, so the second half exercises the
    /// gate with a NON-nested root — a shape legacy's own getter never produces.
    /// That half proves the arm is wired; nothing here vouches for
    /// `TeamMemory::contains`, which that struct's doc already disclaims as
    /// unverified against `teamMemPaths.ts`.
    #[test]
    fn the_team_memory_arm_is_gated_and_redundant_for_a_nested_root() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (env, _) = oracle_rows(dir.path());
        let auto_root = env.auto_mem_path.clone().expect("set");
        let nested = auto_root.clone() + "team\\shared.md";
        let block = |path: &str| serde_json::json!({"file_path": path, "content": "c"});

        // --- the nested case, which is the only one legacy can produce ---
        assert!(env.team.is_none(), "the shipped state is team: None");
        assert!(
            is_memory_file_access(&env, "Write", &block(&nested)),
            "a team-nested path stopped counting with the flag OFF. Legacy says \
             true here (probe: writeTeamInside), via isAutoMemFile — if this went \
             false the memdir arm, not the team arm, is what broke"
        );
        assert_eq!(
            memory_scope_for_path(&env, &nested),
            Some(MemoryScope::Personal),
            "with the flag off a nested team file is scoped PERSONAL, exactly \
             because the team arm is gated out (memory_scope_for_path checks \
             team first and finds nothing)"
        );

        // --- a non-nested root, injectable here and not in legacy ---
        let outside_root = format!("{}/elsewhere/team\\", env.config_dir);
        let outside_file = outside_root.clone() + "shared.md";
        assert!(
            !is_memory_file_access(&env, "Write", &block(&outside_file)),
            "an arbitrary path outside both roots counted with the flag OFF — \
             legacy's arm is `feature('TEAMMEM') && …`, so this would count an \
             access legacy never did"
        );
        let mut on = env.clone();
        on.team = Some(TeamMemory {
            enabled: true,
            root: outside_root,
        });
        assert!(
            is_memory_file_access(&on, "Write", &block(&outside_file)),
            "the team arm is not wired at all, so turning the feature on changes \
             nothing here"
        );
        assert_eq!(
            memory_scope_for_path(&on, &outside_file),
            Some(MemoryScope::Team),
            "the arm answers one predicate but not the scope it shares a root with"
        );
        assert!(
            !is_memory_file_access(
                &on,
                "Write",
                &block(&format!("{}/plain.md", env.config_dir))
            ),
            "the team arm matched a path outside the team root"
        );
    }

    /// Drift pin in the other direction: the composition must keep DELEGATING to
    /// the four ported predicates. Every other test here checks ANSWERS, so if
    /// someone reimplemented `is_memory_file_access` with an inline
    /// `path.contains("session-memory")` the corpus could stay green while the
    /// module's real predicates went orphaned again. Reads this file's own
    /// source, the way `analytics.rs` reads legacy's.
    #[test]
    fn the_composition_still_delegates_to_the_ported_predicates() {
        let source = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/rust/memory_file_detection.rs"
        ))
        .expect("this module's own source is readable");
        // The body of one `fn`, taken as the text from its signature line to the
        // first column-zero `}` (this file is CRLF, and every item here closes at
        // column 0).
        let body = |head: &str| -> String {
            let at = source
                .find(head)
                .unwrap_or_else(|| panic!("`{head}` is gone from this module"));
            let tail = &source[at..];
            let end = tail[1..]
                .find("\r\n}\r\n")
                .map(|o| o + 1)
                .unwrap_or(tail.len());
            tail[..end].to_owned()
        };
        let access = body("pub fn is_memory_file_access(");
        let session = body("fn session_file_type_for_input(");
        let file_path = body("fn file_path_from_input(");

        for (where_, what, why) in [
            (
                &access,
                "session_file_type_for_input(",
                "the session-store half is no longer consulted",
            ),
            (
                &access,
                "is_auto_mem_file(",
                "the memdir half is no longer the ported predicate",
            ),
            (
                &access,
                "file_path_from_input(",
                "no file path is extracted",
            ),
            (
                &session,
                "detect_session_file_type(",
                "path detection is inlined rather than ported",
            ),
            (
                &session,
                "detect_session_pattern_type(",
                "pattern detection is inlined rather than ported",
            ),
            (
                &session,
                ".parse(input)",
                "the zod gate was dropped from the session-store half",
            ),
            (
                &file_path,
                ".parse(input)",
                "the zod gate was dropped from the path extractor",
            ),
            (
                &access,
                "Some(SessionFileType::Memory)",
                "the test is no longer the equality legacy writes (it became \
                 `is_some()`, which would count transcripts too)",
            ),
            (
                &access,
                "env.team",
                "the feature('TEAMMEM') arm was dropped",
            ),
        ] {
            assert!(where_.contains(what), "{what}: {why}");
        }
        // And the helpers are still private seams, not re-derived at the call site.
        assert!(
            access.contains("file_path_from_input")
                && session.contains("MemoryAccessTool::from_name"),
            "one of the two legacy helpers stopped routing through the tool switch"
        );
    }
}
