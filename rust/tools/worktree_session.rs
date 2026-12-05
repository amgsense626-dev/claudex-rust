//! `EnterWorktree` / `ExitWorktree`: mid-session git worktree isolation.
//!
//! Ported from `src/tools/EnterWorktreeTool/EnterWorktreeTool.ts`,
//! `src/tools/ExitWorktreeTool/ExitWorktreeTool.ts` and the git branch of
//! `src/utils/worktree.ts`.
//!
//! Legacy layout, reproduced exactly:
//!
//! * directory `<repo root>/.claude/worktrees/<flattened slug>` (`/` -> `+`)
//! * branch `worktree-<flattened slug>`
//! * slug validated by `validateWorktreeSlug`: <= 64 chars, each `/`-separated
//!   segment non-empty, not `.`/`..`, and only `[a-zA-Z0-9._-]`
//!
//! The session keeps one [`WorktreeSession`] record and `ExitWorktree` refuses
//! to touch anything outside it — which is why `remove` needs `discard_changes`
//! when the worktree is dirty or ahead of the recorded baseline. Both tools move
//! the workspace root, so neither is parallel-batchable.
use super::workspace::Workspace;
use crate::hooks::{HookBaseInput, HookCommand, HookContext, HookEvent, ProcessHooks};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

pub const ENTER_WORKTREE_TOOL_NAME: &str = "EnterWorktree";
pub const EXIT_WORKTREE_TOOL_NAME: &str = "ExitWorktree";
/// Legacy's `EnterWorktreeTool.prompt()` output, verbatim, rendered by
/// `src/tools/EnterWorktreeTool/prompt.ts:1` (`getEnterWorktreeToolPrompt`) and put on the
/// wire by `toolToAPISchema` -> `await tool.prompt({...})` (`src/utils/api.ts:169-178`) —
/// the field Rust's `providers.rs` `schema()` forwards as `&tool.description`.
///
/// Measured, not transcribed: `tests/golden/tool_descriptions_legacy.txt` row
/// `EnterWorktree`, **1337 bytes**, captured off the wire under bun from a clean `src/` at
/// `e9d4c49` (`git log e9d4c49..HEAD -- src/` is empty at this base, so the row is still
/// current). Ends with a newline, as legacy sends it.
///
/// The 91-byte string this replaces ("Creates an isolated worktree (via git or configured
/// hooks) and switches the session into it") is legacy's `description()` getter
/// (`src/tools/EnterWorktreeTool/EnterWorktreeTool.ts:56-57`), not what reaches the model.
/// The prompt text IS the invocation gate — "Use this tool ONLY when the user explicitly
/// asks to work in a worktree", "Never use this tool unless the user explicitly mentions
/// `worktree`" — so advertising only the abbreviation let the Rust binary invite proactive
/// worktree use that legacy forbids. Pinned byte-equal by
/// `tests/tool_description_fixture.rs::advertised_descriptions_equal_the_legacy_capture`.
pub const ENTER_WORKTREE_DESCRIPTION: &str = r#"Use this tool ONLY when the user explicitly asks to work in a worktree. This tool creates an isolated git worktree and switches the current session into it.

## When to Use

- The user explicitly says "worktree" (e.g., "start a worktree", "work in a worktree", "create a worktree", "use a worktree")

## When NOT to Use

- The user asks to create a branch, switch branches, or work on a different branch — use git commands instead
- The user asks to fix a bug or work on a feature — use normal git workflow unless they specifically mention worktrees
- Never use this tool unless the user explicitly mentions "worktree"

## Requirements

- Must be in a git repository, OR have WorktreeCreate/WorktreeRemove hooks configured in settings.json
- Must not already be in a worktree

## Behavior

- In a git repository: creates a new git worktree inside `.doge/worktrees/` with a new branch based on HEAD
- Outside a git repository: delegates to WorktreeCreate/WorktreeRemove hooks for VCS-agnostic isolation
- Switches the session's working directory to the new worktree
- Use ExitWorktree to leave the worktree mid-session (keep or remove). On session exit, if still in the worktree, the user will be prompted to keep or remove it

## Parameters

- `name` (optional): A name for the worktree. If not provided, a random name is generated.
"#;
/// Legacy's `ExitWorktreeTool.prompt()` output, verbatim, rendered by
/// `src/tools/ExitWorktreeTool/prompt.ts:1` (`getExitWorktreeToolPrompt`) and put on the
/// wire by `toolToAPISchema` -> `await tool.prompt({...})` (`src/utils/api.ts:169-178`) —
/// the field Rust's `providers.rs` `schema()` forwards as `&tool.description`.
///
/// Measured, not transcribed: `tests/golden/tool_descriptions_legacy.txt` row
/// `ExitWorktree`, **1929 bytes**, captured off the wire under bun from a clean `src/` at
/// `e9d4c49` (`git log e9d4c49..HEAD -- src/` is empty at this base, so the row is still
/// current). Ends with a newline, as legacy sends it.
///
/// The 93-byte string this replaces ("Exits a worktree session created by EnterWorktree and
/// restores the original working directory") is legacy's `description()` getter
/// (`src/tools/ExitWorktreeTool/ExitWorktreeTool.ts:152-153`), not what reaches the model,
/// and it omitted the semantics the prompt carries: the `action: keep|remove` behaviour and
/// the `discard_changes` refusal rule.
///
/// This is why the hunk is not a one-line edit: `definitions_keep_the_legacy_schemas` in
/// this module asserted BOTH short strings by literal, so those assertions move with the
/// constants (retargeted to the golden rows the fixture reads, never deleted). Pinned
/// byte-equal by
/// `tests/tool_description_fixture.rs::advertised_descriptions_equal_the_legacy_capture`.
pub const EXIT_WORKTREE_DESCRIPTION: &str = r#"Exit a worktree session created by EnterWorktree and return the session to the original working directory.

## Scope

This tool ONLY operates on worktrees created by EnterWorktree in this session. It will NOT touch:
- Worktrees you created manually with `git worktree add`
- Worktrees from a previous session (even if created by EnterWorktree then)
- The directory you're in if EnterWorktree was never called

If called outside an EnterWorktree session, the tool is a **no-op**: it reports that no worktree session is active and takes no action. Filesystem state is unchanged.

## When to Use

- The user explicitly asks to "exit the worktree", "leave the worktree", "go back", or otherwise end the worktree session
- Do NOT call this proactively — only when the user asks

## Parameters

- `action` (required): `"keep"` or `"remove"`
  - `"keep"` — leave the worktree directory and branch intact on disk. Use this if the user wants to come back to the work later, or if there are changes to preserve.
  - `"remove"` — delete the worktree directory and its branch. Use this for a clean exit when the work is done or abandoned.
- `discard_changes` (optional, default false): only meaningful with `action: "remove"`. If the worktree has uncommitted files or commits not on the original branch, the tool will REFUSE to remove it unless this is set to `true`. If the tool returns an error listing changes, confirm with the user before re-invoking with `discard_changes: true`.

## Behavior

- Restores the session's working directory to where it was before EnterWorktree
- Clears CWD-dependent caches (system prompt sections, memory files, plans directory) so the session state reflects the original directory
- If a tmux session was attached to the worktree: killed on `remove`, left running on `keep` (its name is returned so the user can reattach)
- Once exited, EnterWorktree can be called again to create a fresh worktree
"#;

const MAX_WORKTREE_SLUG_LENGTH: usize = 64;

/// `validateWorktreeSlug`. Error strings are legacy's verbatim.
pub fn validate_worktree_slug(slug: &str) -> Result<()> {
    if slug.len() > MAX_WORKTREE_SLUG_LENGTH {
        bail!(
            "Invalid worktree name: must be {MAX_WORKTREE_SLUG_LENGTH} characters or fewer (got {})",
            slug.len()
        );
    }
    for segment in slug.split('/') {
        if segment == "." || segment == ".." {
            bail!(
                "Invalid worktree name \"{slug}\": must not contain \".\" or \"..\" path segments"
            );
        }
        let valid = !segment.is_empty()
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !valid {
            bail!(
                "Invalid worktree name \"{slug}\": each \"/\"-separated segment must be non-empty and contain only letters, digits, dots, underscores, and dashes"
            );
        }
    }
    Ok(())
}

/// `flattenSlug` — `/` becomes `+`, which is legal in a git ref but rejected by
/// the slug allowlist, so the mapping is injective.
pub fn flatten_slug(slug: &str) -> String {
    slug.replace('/', "+")
}

/// `worktreeBranchName`.
pub fn worktree_branch_name(slug: &str) -> String {
    format!("worktree-{}", flatten_slug(slug))
}

/// `worktreePathFor`.
pub fn worktree_path_for(repo_root: &Path, slug: &str) -> PathBuf {
    repo_root
        .join(".claude")
        .join("worktrees")
        .join(flatten_slug(slug))
}

/// `HEAD` values this tool hands back to git as a revision. `original_head_commit`
/// round-trips through the session transcript, so a tampered record must not be
/// able to turn `git rev-list` into an option parse.
fn is_valid_git_sha(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Allowlist for a branch we are willing to delete. This is stricter than git's
/// own `check-ref-format` in the places that matter for an argv position: no
/// leading dash, no parent traversal, no control/space characters.
fn is_safe_branch_name(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with(".lock")
        || name == "@"
        || name.contains("..")
        || name.contains("@{")
    {
        return false;
    }
    if name
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return false;
    }
    name.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'+' | b'-' | b'@')
    })
}

/// Collapse `.`/`..` and unify separators without touching the filesystem.
fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                // A `..` above a drive/UNC prefix stays at the root, like
                // `path.resolve` on Windows.
                let _ = out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn absolute_path(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    // Verbatim (`\\?\C:\…`) is the form `canonicalize` produces but not the form
    // records or git speak; normalize it away so both sides compare equal.
    normalize_path(&display_path(&joined))
}

/// Real identity when possible, lexical identity for a path that no longer
/// exists (the stale-worktree case this module must still clean up).
fn path_identity(path: &Path) -> PathBuf {
    fs::canonicalize(path)
        .map(|resolved| normalize_path(&display_path(&resolved)))
        .unwrap_or_else(|_| absolute_path(path))
}

/// A git-created worktree may only be removed when the record still names the
/// exact location this tool derives from the repository and slug. The record is
/// attacker-controlled session data; without this check a forged
/// `worktree_path` / `worktree_name` pair could direct `git worktree remove` at
/// another tree under the same repository.
///
/// Both `.claude` (this port) and `.doge` (the legacy brand the prompt text
/// mentions) are accepted as managed roots so a resumed legacy record is still
/// removable; anything else is refused.
fn ensure_contained_worktree(repository: &Path, name: &str, path: &Path) -> Result<()> {
    validate_worktree_slug(name)?;
    let leaf = flatten_slug(name);
    let repository = absolute_path(repository);
    let actual = absolute_path(path);
    let candidates: Vec<PathBuf> = [".claude", ".doge"]
        .iter()
        .map(|dir| repository.join(dir).join("worktrees").join(&leaf))
        .collect();

    if candidates.iter().any(|candidate| candidate == &actual) {
        return Ok(());
    }
    let actual_identity = path_identity(&actual);
    if candidates
        .iter()
        .any(|candidate| path_identity(candidate) == actual_identity)
    {
        return Ok(());
    }

    bail!(
        "Refusing to remove worktree outside the managed roots for {}: {} (record name {:?})",
        display_path(&repository).display(),
        path.display(),
        name
    )
}

/// What `EnterWorktree` records for the session (`WorktreeSession`,
/// `src/utils/worktree.ts:140-154`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeSession {
    pub original_cwd: String,
    pub worktree_path: String,
    pub worktree_name: String,
    pub worktree_branch: Option<String>,
    /// `originalBranch` — the branch the launch directory had checked out when
    /// the worktree was created (`getBranch()`, `src/utils/worktree.ts:739`).
    /// `None` when `HEAD` was detached or the probe failed, which is also
    /// legacy's answer: `getBranch()` returns the `"HEAD"` sentinel there and
    /// `computeBranch` (`src/utils/git/gitFilesystem.ts:500-510`) yields it for
    /// a detached `HEAD`, but the record field is `Option<String>` here, so the
    /// sentinel is not persisted as a branch name.
    ///
    /// Nothing on the Rust render path reads it yet (`StatusLine.tsx:123` is
    /// legacy's only consumer); it is captured because the transcript record
    /// `saveWorktreeState` writes carries it (`sessionStorage.ts:2947`), and a
    /// resumed session must round-trip what it recorded.
    pub original_branch: Option<String>,
    /// `originalHeadCommit` — the baseline `ExitWorktree` counts unmerged
    /// commits against. `None` (the hook-based-VCS case) makes a removal fail
    /// closed.
    pub original_head_commit: Option<String>,
    /// The repository the worktree was created in, needed for `git worktree remove`.
    pub repository: String,
    pub tmux_session_name: Option<String>,
    /// `hookBased` (`src/utils/worktree.ts:149`) — the worktree was created by
    /// a `WorktreeCreate` hook rather than by `git worktree add`, so its
    /// cleanup belongs to the `WorktreeRemove` hook and never to git
    /// (`cleanupWorktree` splits on exactly this flag,
    /// `src/utils/worktree.ts:825-855`).
    ///
    /// [`enter`] sets this from the arm it took: `true` when a
    /// `WorktreeCreate` hook produced the tree (`src/utils/worktree.ts:721-728`),
    /// `false` for the git arm. `true` also reaches this type through
    /// [`Self::from_persisted`], i.e. a session recorded by legacy, and it must
    /// survive the round trip or `remove` takes the git arm against a non-git
    /// tree.
    pub hook_based: bool,
    /// `sessionId` (`src/utils/worktree.ts:147`) — the id of the session that
    /// **created** the worktree, not of whichever session last wrote the
    /// record. Legacy sets it once, in `createWorktreeForSession`
    /// (`:725`, `:763`), from `getSessionId()`, and `saveWorktreeState` copies
    /// it verbatim (`src/utils/sessionStorage.ts:2949`), so a re-write can never
    /// restamp it.
    ///
    /// `None` means "unknown": a record restored from a transcript that carried
    /// no id (or an empty one), or a record a test built by hand. Only then does
    /// [`Self::to_persisted`] fall back to the id of the writer, which is what
    /// this port did unconditionally before the field existed — and what made a
    /// resumed session's re-write claim it had created someone else's worktree.
    pub session_id: Option<String>,
}

impl WorktreeSession {
    /// The fields `outputSchema` exposes plus what cleanup needs.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        json!({
            "worktreePath": self.worktree_path,
            "worktreeBranch": self.worktree_branch,
            "worktreeName": self.worktree_name,
            "originalCwd": self.original_cwd,
            "originalHeadCommit": self.original_head_commit,
            "repository": self.repository,
            "tmuxSessionName": self.tmux_session_name,
        })
    }

    /// The transcript record for this tool-level worktree session
    /// (`sessionStorage.ts:2937-2947`). `repository` is a tool-only field with
    /// no legacy counterpart on `PersistedWorktreeSession` and is dropped;
    /// every other field travels so the record a `--resume` reads back is the
    /// one the session actually recorded — including `originalBranch` and
    /// `hookBased`, both of which `saveWorktreeState` writes (`:2942`, `:2946`).
    ///
    /// `hook_based` is carried, not forced to `false`: `saveWorktreeState`
    /// copies `worktreeSession.hookBased` verbatim, so a record restored from a
    /// hook-based session and then re-persisted must still be hook-based —
    /// otherwise the flag is silently lost on the first re-write and the next
    /// `remove` takes the git arm against a tree git never created.
    /// `session_id` is the id of the session *writing* the record. Legacy never
    /// writes that value: `saveWorktreeState` copies `worktreeSession.sessionId`
    /// (`src/utils/sessionStorage.ts:2949`), which `createWorktreeForSession`
    /// stamped with the creating session's id (`src/utils/worktree.ts:725`,
    /// `:763`) and nothing ever overwrites. So the record's own id wins and the
    /// caller's is the fallback for a record that has none — see
    /// [`WorktreeSession::session_id`]. Using the writer unconditionally is what
    /// made a resumed session's re-write claim it had created a worktree it only
    /// re-entered.
    pub fn to_persisted(&self, session_id: &str) -> crate::session::PersistedWorktreeSession {
        crate::session::PersistedWorktreeSession {
            original_cwd: self.original_cwd.clone(),
            worktree_path: self.worktree_path.clone(),
            worktree_name: self.worktree_name.clone(),
            worktree_branch: self.worktree_branch.clone(),
            original_branch: self.original_branch.clone(),
            original_head_commit: self.original_head_commit.clone(),
            session_id: self
                .session_id
                .clone()
                .unwrap_or_else(|| session_id.to_owned()),
            tmux_session_name: self.tmux_session_name.clone(),
            hook_based: self.hook_based,
        }
    }

    /// Rebuild the tool-level record from the session's persisted one —
    /// legacy's `restoreWorktreeSession(worktreeSession)`
    /// (`src/utils/sessionRestore.ts:359`).
    ///
    /// A session placed inside a worktree before the first tool call (`--worktree`
    /// at startup, or `--resume` into a recorded one) owns this state at the
    /// session level already, but [`Self::to_persisted`]'s counterpart never
    /// ran, so without this the executor holds no record and `ExitWorktree`
    /// answers its "no active EnterWorktree session" refusal
    /// (`ExitWorktreeTool.ts:175-186`) for a session that is demonstrably
    /// inside one.
    ///
    /// `repository` is not on `PersistedWorktreeSession` (legacy's
    /// `restoreWorktreeSession` has no such field because it runs
    /// `git worktree remove` with `{ cwd: originalCwd }`,
    /// `src/utils/worktree.ts:845`). It is re-derived here: the discovered root
    /// of `original_cwd` when that directory is still inside a repository (git
    /// accepts any directory inside it as `cwd`), else `original_cwd` itself so
    /// the failure names the directory the session came from.
    ///
    /// `tmux_session_name` rides along because `ExitWorktree`'s `keep` message
    /// reports it. `hook_based` rides along for the same reason the field
    /// exists at all: it is what tells `exit` which removal arm to take
    /// (`cleanupWorktree`'s split, `src/utils/worktree.ts:825-855`). A record
    /// restored without it would send a hook-based worktree to
    /// `git worktree remove`, which is the divergence this field closes.
    pub fn from_persisted(record: &crate::session::PersistedWorktreeSession) -> Self {
        let original = Path::new(&record.original_cwd);
        let repository = find_git_root(original).unwrap_or_else(|| original.to_path_buf());
        Self {
            original_cwd: record.original_cwd.clone(),
            worktree_path: record.worktree_path.clone(),
            worktree_name: record.worktree_name.clone(),
            worktree_branch: record.worktree_branch.clone(),
            original_branch: record.original_branch.clone(),
            original_head_commit: record.original_head_commit.clone(),
            repository: repository.to_string_lossy().into_owned(),
            tmux_session_name: record.tmux_session_name.clone(),
            hook_based: record.hook_based,
            // `restoreWorktreeSession(worktreeSession)` stores the transcript's
            // record as-is (`src/utils/sessionRestore.ts:359`), so the creator's
            // id travels with it. An empty one is legacy's "no id" and stays
            // `None` rather than becoming an empty-string id that a later
            // `to_persisted` would persist as the creator.
            session_id: (!record.session_id.is_empty()).then(|| record.session_id.clone()),
        }
    }
}

/// What a tool call did to the session's persisted worktree record. Legacy
/// writes that record inside the tool (`EnterWorktreeTool.ts:97`,
/// `ExitWorktreeTool.ts:142`); `LocalTools` owns only the tool-level record, so
/// the change leaves with the result and the host applies it to the `Session`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeStateChange {
    /// `EnterWorktree` succeeded; the record to write.
    Entered(WorktreeSession),
    /// `ExitWorktree` succeeded and the session left worktree `original_cwd`.
    Exited {
        /// The directory the session returned to (`ExitWorktree`'s
        /// `record.original_cwd`), so the host can stamp `metadata.cwd`
        /// without reading process state.
        original_cwd: String,
    },
}

/// Turn a Windows verbatim path (`\\?\C:\…`, which `Path::canonicalize` produces)
/// back into the form git and people understand. Everything legacy passes to git
/// comes from `process.cwd()`, never from a realpath call, so the verbatim prefix
/// must not reach `git worktree add` — git tries to create a directory literally
/// named `\\?\…` and fails with "could not create leading directories".
///
/// Also used for the paths embedded in tool result text, so the model sees the
/// same string it would see from the legacy tool.
pub fn display_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    PathBuf::from(text.as_ref())
}

/// `findGitRoot`: walk up from `start` for a `.git` entry (a directory in a
/// normal checkout, a file inside a worktree).
pub fn find_git_root(start: &Path) -> Option<PathBuf> {
    let absolute = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(start)
    };
    let mut current: Option<&Path> = Some(absolute.as_path());
    while let Some(dir) = current {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    None
}

fn git(args: &[&str], cwd: &Path) -> Result<std::process::Output> {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        // Every command here either is read-only or takes its own required
        // lock; never let a read opportunistically rewrite the index and collide
        // with a concurrent worktree operation.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .with_context(|| format!("could not run git {}", args.join(" ")))
}

/// A lock wait is transient: another git process holds `index.lock` or a
/// worktree admin lock for a moment. Retry those; never unlink the lock file
/// ourselves, because the holder may still be writing to it.
fn is_transient_git_lock(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("index.lock")
        || lower.contains("another git process")
        || lower.contains("could not lock")
        || (lower.contains("unable to create") && lower.contains(".lock"))
}

fn git_with_lock_retry(args: &[&str], cwd: &Path) -> Result<std::process::Output> {
    let mut last = None;
    for attempt in 0..4u32 {
        let output = git(args, cwd)?;
        if output.status.success() {
            return Ok(output);
        }
        if !is_transient_git_lock(&String::from_utf8_lossy(&output.stderr)) {
            return Ok(output);
        }
        last = Some(output);
        std::thread::sleep(std::time::Duration::from_millis(50 * (1u64 << attempt)));
    }
    Ok(last.expect("at least one attempt ran"))
}

fn rev_parse_head(cwd: &Path) -> Option<String> {
    let output = git(&["rev-parse", "HEAD"], cwd).ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// `getOrCreateWorktree`'s git branch: add a worktree at HEAD on a fresh branch,
/// or resume the existing one. Returns `(path, branch, head, existed)`.
pub fn create_worktree(
    repo_root: &Path,
    slug: &str,
) -> Result<(PathBuf, String, Option<String>, bool)> {
    validate_worktree_slug(slug)?;
    // Both the directory we hand git and the paths we report are de-verbatim-ed:
    // the workspace root arrives canonicalized (`\\?\C:\…` on Windows) and git
    // cannot create a path it takes literally.
    let repo_root = display_path(repo_root);
    let repo_absolute = absolute_path(&repo_root);
    let path = display_path(&worktree_path_for(&repo_root, slug));
    let branch = worktree_branch_name(slug);
    if path.join(".git").exists() {
        // Resume path: legacy reads HEAD without re-adding. A `.git` marker git
        // cannot resolve is a damaged/stale tree, not a resumable worktree; do
        // not hand it back with an unknown baseline.
        match rev_parse_head(&path) {
            Some(head) => return Ok((path, branch, Some(head), true)),
            None => bail!(
                "Worktree path {} exists but is not a usable git worktree (git cannot resolve HEAD); refusing to reuse it",
                path.display()
            ),
        }
    }
    if path.exists() {
        // `git worktree add` refuses a non-empty destination. An empty leftover
        // directory is safe to reclaim; anything else may hold user data and is
        // never deleted here.
        let empty = fs::read_dir(&path)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
        if !empty {
            bail!(
                "Worktree path {} already exists and is not a git worktree; refusing to overwrite it",
                path.display()
            );
        }
        fs::remove_dir(&path)
            .with_context(|| format!("could not remove empty worktree path {}", path.display()))?;
    }
    let parent = path.parent().context("worktree path has no parent")?;
    fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    // SECURITY: `.claude` is repository content and may be a junction/symlink in
    // a downloaded repository. Refuse to create the worktree if the resolved
    // parent escaped the repository root.
    let parent_real = fs::canonicalize(parent)
        .with_context(|| format!("could not resolve {}", parent.display()))?;
    let repo_real = fs::canonicalize(&repo_absolute)
        .with_context(|| format!("could not resolve {}", repo_absolute.display()))?;
    if !parent_real.starts_with(&repo_real) {
        bail!(
            "Refusing to create a worktree outside {}: {} resolves to {}",
            display_path(&repo_real).display(),
            parent.display(),
            parent_real.display()
        );
    }
    // Drop admin entries whose working directories vanished; otherwise a stale
    // registration can make `worktree add` fail for a name that is otherwise free.
    let _ = git(&["worktree", "prune"], &repo_root);
    // `-B` resets the branch if it survived an earlier directory removal, which
    // is what legacy relies on when reusing a named worktree.
    let path_text = path.to_string_lossy().into_owned();
    let output = git_with_lock_retry(
        &["worktree", "add", "-B", &branch, "--", &path_text, "HEAD"],
        &repo_root,
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        // No orphaned directory on a partial `add`: remove only empty
        // directories this call could have created, never anything with content.
        remove_empty_dirs(&path, &repo_absolute);
        let _ = git(&["worktree", "prune"], &repo_root);
        bail!("git worktree add failed: {stderr}");
    }
    let head = rev_parse_head(&path);
    Ok((path, branch, head, false))
}

/// Remove `start` and its ancestors while they are empty and still inside
/// `stop`. `remove_dir` is the only primitive used: a directory with any content
/// stops the walk, so no user file is ever deleted.
fn remove_empty_dirs(start: &Path, stop: &Path) {
    let stop = absolute_path(stop);
    let mut current = Some(absolute_path(start));
    while let Some(directory) = current {
        if directory == stop || !directory.starts_with(&stop) {
            break;
        }
        if fs::remove_dir(&directory).is_err() {
            break;
        }
        current = directory.parent().map(Path::to_path_buf);
    }
}

/// `countWorktreeChanges`: `(uncommitted files, commits since the baseline)`.
/// `None` means state cannot be trusted — legacy treats that as "unknown, assume
/// unsafe" and refuses a removal that lacks `discard_changes`.
pub fn count_worktree_changes(
    worktree_path: &Path,
    original_head_commit: Option<&str>,
) -> Result<Option<(usize, usize)>> {
    // A worktree directory that vanished makes `git` fail to spawn (the cwd no
    // longer exists). That is exactly the "state cannot be trusted" answer, not
    // an error the caller must abort on: `exit` still needs to prune the stale
    // registration when the user supplied `discard_changes`.
    let status = match git(
        &["--no-optional-locks", "status", "--porcelain"],
        worktree_path,
    ) {
        Ok(output) => output,
        Err(_) => return Ok(None),
    };
    if !status.status.success() {
        return Ok(None);
    }
    let changed_files = String::from_utf8_lossy(&status.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    let Some(baseline) = original_head_commit else {
        // git status succeeded, so this is a git tree, but without a baseline
        // the commit count is unknowable. Fail closed rather than claim 0.
        return Ok(None);
    };
    if !is_valid_git_sha(baseline) {
        // A tampered transcript must not turn the rev-list argument into an
        // option (e.g. `--all..HEAD`).
        return Ok(None);
    }
    let range = format!("{baseline}..HEAD");
    let rev_list = match git(&["rev-list", "--count", range.as_str()], worktree_path) {
        Ok(output) => output,
        Err(_) => return Ok(None),
    };
    if !rev_list.status.success() {
        return Ok(None);
    }
    let commits = String::from_utf8_lossy(&rev_list.stdout)
        .trim()
        .parse::<usize>()
        .unwrap_or(0);
    Ok(Some((changed_files, commits)))
}

/// `git worktree remove`, with `--force` when work is being discarded.
fn remove_worktree(repository: &Path, path: &Path, force: bool) -> Result<()> {
    let mut args: Vec<&str> = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    // End option parsing: the recorded path must never be read as a flag.
    args.push("--");
    let path_text = path.to_string_lossy().into_owned();
    args.push(&path_text);
    let output = git_with_lock_retry(&args, repository)?;
    if !output.status.success() {
        bail!(
            "git worktree remove failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Paths `git worktree list` reports for this repository, normalized so Windows
/// forward-slash output compares equal to the native recorded form.
fn registered_worktree_paths(repository: &Path) -> Result<Vec<PathBuf>> {
    let output = git(&["worktree", "list", "--porcelain"], repository)?;
    if !output.status.success() {
        bail!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim_end_matches('\r').strip_prefix("worktree "))
        .map(|path| absolute_path(display_path(Path::new(path.trim())).as_path()))
        .collect())
}

fn is_registered_worktree(repository: &Path, path: &Path) -> Result<bool> {
    let target = path_identity(path);
    Ok(registered_worktree_paths(repository)?
        .iter()
        .any(|candidate| path_identity(candidate) == target))
}

/// Delete only the branch this tool derives for the recorded slug. A forged
/// `worktree_branch` ("main", "release", …) is ignored instead of deleting a
/// user branch.
fn delete_worktree_branch(record: &WorktreeSession, repository: &Path) {
    let Some(branch) = record.worktree_branch.as_deref() else {
        return;
    };
    let expected = match validate_worktree_slug(&record.worktree_name) {
        Ok(()) => worktree_branch_name(&record.worktree_name),
        Err(error) => {
            crate::diagnostics::log_for_debugging(
                &format!(
                    "Could not delete worktree branch {branch}: invalid worktree name {:?}: {error}",
                    record.worktree_name
                ),
                crate::diagnostics::DebugLogLevel::Error,
            );
            return;
        }
    };
    if branch != expected || !is_safe_branch_name(branch) {
        crate::diagnostics::log_for_debugging(
            &format!(
                "Refusing to delete unexpected worktree branch {branch} for worktree {:?}",
                record.worktree_name
            ),
            crate::diagnostics::DebugLogLevel::Error,
        );
        return;
    }
    match git(&["branch", "-D", "--", branch], repository) {
        Ok(output) if output.status.success() => {}
        Ok(output) => crate::diagnostics::log_for_debugging(
            &format!(
                "Could not delete worktree branch {branch}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            crate::diagnostics::DebugLogLevel::Error,
        ),
        Err(error) => crate::diagnostics::log_for_debugging(
            &format!("Could not delete worktree branch {branch}: {error}"),
            crate::diagnostics::DebugLogLevel::Error,
        ),
    }
}

/// `executeWorktreeRemoveHook` (`src/utils/hooks.ts:4960-5003`): run every
/// configured `WorktreeRemove` hook and report whether any was configured.
///
/// The return value is not "did the directory disappear" — legacy never checks
/// that. `false` means *no hook is configured* (`:4974-4976`, `:4989-4991`),
/// which is the case `cleanupWorktree` logs as
/// `No WorktreeRemove hook configured, hook-based worktree left at: …` and
/// then leaves the tree in place (`src/utils/worktree.ts:830-835`). A
/// configured hook that fails is still `true`: legacy logs
/// `WorktreeRemove hook failed […]` at error level and returns `true` (`:4993-5002`).
///
/// Hooks run in legacy's tier order (`getHooksConfig`, `:1509-1545`): the
/// settings/plugin command hooks, then the registered callback, then the
/// session-store command hooks. The split comes from
/// [`ProcessHooks::commands_before_registered`], which marks where
/// [`crate::hooks::SessionHooks::apply_to`] appended the last tier.
///
/// `hooks` is the runner the host already assembled (settings chain, plugins,
/// skills, session registrations, and the registered-callback slots).
/// Passing `None` means "this build has no configured hook source here" and is
/// the `false` arm.
fn run_worktree_remove_hook(
    hooks: Option<&ProcessHooks>,
    worktree_path: &Path,
    cwd: &Path,
    project_cwd: &Path,
) -> bool {
    let Some(hooks) = hooks else {
        return false;
    };
    let configured = hooks.commands_for(HookEvent::WorktreeRemove);
    // Legacy's `hasSnapshotHooks || hasRegisteredHooks` (`:4972-4976`). The
    // registered half is the host's callback, which `getRegisteredHooks()`
    // supplies for `hook.type === 'callback'` (`src/utils/hooks.ts:4971`).
    let callback = hooks.worktree_remove_callback();
    if configured.is_empty() && callback.is_none() {
        return false;
    }
    let cancelled = AtomicBool::new(false);
    let context = HookContext {
        cancelled: &cancelled,
        // `executeHooksOutsideREPL` runs under `TOOL_HOOK_EXECUTION_TIMEOUT_MS`
        // (`src/utils/hooks.ts:4984-4987`), which is `TOOL_HOOK_EXECUTION_TIMEOUT`.
        // `Duration::ZERO` is the "no caller cap" spelling here: `effective_timeout`
        // then uses each hook's own configured timeout, whose default IS that
        // same 600 s constant (`HookCommand::new`), so a hook that declares a
        // shorter budget keeps it and one that declares none gets legacy's.
        timeout: std::time::Duration::ZERO,
    };
    // Legacy builds the document with `createBaseHookInput(undefined)` plus
    // `hook_event_name` and `worktree_path` (`:4978-4982`). `cwd` is the
    // session's working directory — which `cleanupWorktree` has NOT moved yet
    // (`getCwd()` is state, not `process.chdir`, `src/utils/worktree.ts:822-825`)
    // — and `project_cwd` is the launch directory the transcript still lives
    // under. See [`worktree_hook_base`].
    let base = worktree_hook_base(hooks, cwd, project_cwd);
    let payload = crate::hooks::hook_input(
        HookEvent::WorktreeRemove,
        &base,
        json!({ "worktree_path": worktree_path.to_string_lossy() }),
    );
    // Tier 1: settings/plugin command hooks.
    let before_registered = hooks.commands_before_registered(HookEvent::WorktreeRemove);
    let (settings, session) = configured.split_at(before_registered.min(configured.len()));
    if !settings.is_empty() {
        run_worktree_remove_commands(hooks, settings, &payload, &context, worktree_path);
    }
    // Tier 2: the registered callback. It runs after the settings tier and
    // before the session store — legacy's `getHooksConfig` order
    // (`src/utils/hooks.ts:1519-1545`). Legacy logs a failed hook and still
    // answers `true` (`:4993-5002`); the callback's output never participates in
    // the answer.
    if let Some(callback) = callback
        && let Err(error) = (callback)(&payload)
    {
        log_worktree_remove_hook_failure(worktree_path, &error);
    }
    // Tier 3: session-store command hooks.
    if !session.is_empty() {
        run_worktree_remove_commands(hooks, session, &payload, &context, worktree_path);
    }
    true
}

/// Run one tier of `WorktreeRemove` command hooks as one batch.
///
/// The tier is the configured set narrowed to its own commands, so the batch
/// keeps the session id, HTTP policy and spawn directory the host assembled.
/// The return value ignores the outcome, matching legacy: a failing hook is
/// logged and still counts as "hooks ran". `run_result` returns `Err` only when
/// the hook could not be executed at all (cancelled, spawn failure), which
/// legacy's `executeHooksOutsideREPL` also swallows into an `error` log per hook
/// without turning the boolean false — the batch ran.
fn run_worktree_remove_commands(
    hooks: &ProcessHooks,
    commands: &[HookCommand],
    payload: &Value,
    context: &HookContext<'_>,
    worktree_path: &Path,
) {
    let mut tier = hooks.clone();
    tier.set_commands(HookEvent::WorktreeRemove, commands.to_vec());
    if let Err(error) = tier.run_result(HookEvent::WorktreeRemove, payload, context) {
        log_worktree_remove_hook_failure(worktree_path, &error);
    }
}

/// `logForDebugging('WorktreeRemove hook failed [<command>]: <output>',
/// { level: 'error' })` (`src/utils/hooks.ts:4995-4999`).
fn log_worktree_remove_hook_failure(worktree_path: &Path, error: &anyhow::Error) {
    crate::diagnostics::log_for_debugging(
        &format!(
            "WorktreeRemove hook failed for {}: {error}",
            worktree_path.display()
        ),
        crate::diagnostics::DebugLogLevel::Error,
    );
}

/// The two removal arms `cleanupWorktree` splits on
/// (`src/utils/worktree.ts:825-855`), reproduced as one decision so `exit` and
/// its tests cannot disagree about which one a record takes.
enum RemovalOutcome {
    /// A `WorktreeRemove` hook was configured and ran. Legacy does not verify
    /// the directory afterwards, so neither does this.
    HookRan,
    /// Hook-based record with no `WorktreeRemove` hook configured: legacy warns
    /// and leaves the worktree in place (`:830-835`), and the tool still
    /// reports a completed exit.
    HookMissing,
    /// Git-based record: `git worktree remove` succeeded.
    GitRemoved,
}

/// `cleanupWorktree`'s job for one record: take the arm the record's
/// `hook_based` flag selects.
fn remove_recorded_worktree(
    record: &WorktreeSession,
    worktree_path: &Path,
    repository: &Path,
    force: bool,
    hooks: Option<&ProcessHooks>,
    cwd: &Path,
) -> Result<RemovalOutcome> {
    if record.hook_based {
        return Ok(
            if run_worktree_remove_hook(hooks, worktree_path, cwd, Path::new(&record.original_cwd))
            {
                RemovalOutcome::HookRan
            } else {
                RemovalOutcome::HookMissing
            },
        );
    }
    // The git arm is the only arm that deletes anything, so it is the only one
    // that must prove the record still names a tree this tool owns.
    ensure_contained_worktree(repository, &record.worktree_name, worktree_path)?;
    if !worktree_path.exists() {
        // The directory is already gone. Prune the admin entry (when one exists)
        // so the next `worktree add` for this slug is not blocked by a dangling
        // registration, and drop the branch only when that registration proves
        // this tool created it.
        let registered = is_registered_worktree(repository, worktree_path)?;
        if registered {
            crate::diagnostics::log_for_debugging(
                &format!(
                    "Worktree directory {} is already gone; pruning its registration",
                    worktree_path.display()
                ),
                crate::diagnostics::DebugLogLevel::Warn,
            );
            let _ = git(&["worktree", "prune"], repository);
            delete_worktree_branch(record, repository);
        } else {
            crate::diagnostics::log_for_debugging(
                &format!(
                    "Worktree directory {} and its registration are already gone; leaving branch {:?} untouched",
                    worktree_path.display(),
                    record.worktree_branch
                ),
                crate::diagnostics::DebugLogLevel::Warn,
            );
            let _ = git(&["worktree", "prune"], repository);
        }
        return Ok(RemovalOutcome::GitRemoved);
    }
    if !is_registered_worktree(repository, worktree_path)? {
        // A directory under the managed root that git does not list is not ours:
        // it may be leftover user data. Never `--force` it away.
        bail!(
            "Refusing to remove {}: it is not a registered worktree of {}",
            worktree_path.display(),
            repository.display()
        );
    }
    remove_worktree(repository, worktree_path, force)?;
    // `cleanupWorktree` deletes the temporary worktree branch after a
    // successful `git worktree remove` (`src/utils/worktree.ts:869-884`); a
    // failure is logged, never raised, so the exit still reports success.
    delete_worktree_branch(record, repository);
    Ok(RemovalOutcome::GitRemoved)
}

/// `EnterWorktree.call`. `session` must be `None`, or legacy throws
/// `Already in a worktree session`. `name_fallback` is what `getPlanSlug()`
/// would generate when no `name` is supplied.
///
/// Resolves the configured `WorktreeCreate` hooks itself;
/// [`enter_with_hooks`] is the same call with the runner supplied by a host that
/// already holds it.
pub fn enter(
    workspace: &mut Workspace,
    session: &mut Option<WorktreeSession>,
    input: &Value,
    name_fallback: &str,
) -> Result<String> {
    // The session root the hook child must spawn in: `getCwd()` at call time,
    // which is still the launch directory because the create hook runs before
    // `createWorktreeForSession` chdirs (`src/utils/worktree.ts:715-728`).
    let hooks = configured_worktree_create_hooks(workspace.root());
    enter_with_hooks(workspace, session, input, name_fallback, Some(&hooks))
}

/// [`enter`] with the `WorktreeCreate` runner supplied.
///
/// The runner is used as a source of configured commands only: its session cwd
/// is replaced with this workspace's root, because the hook's child directory is
/// the session's own (`src/utils/hooks.ts:929-932`), not the host's guess.
///
/// The arm is chosen by `hasWorktreeCreateHook()` (`src/utils/hooks.ts:4910`),
/// not by whether a repository exists: `createWorktreeForSession` tries the hook
/// **first** and only falls back to git when no hook is configured
/// (`src/utils/worktree.ts:715-737`), which is why the hook can substitute the
/// whole VCS on a machine with no git at all.
pub fn enter_with_hooks(
    workspace: &mut Workspace,
    session: &mut Option<WorktreeSession>,
    input: &Value,
    name_fallback: &str,
    hooks: Option<&ProcessHooks>,
) -> Result<String> {
    let map = Workspace::validate_input(input, &[], &["name"])?;
    if session.is_some() {
        bail!("Already in a worktree session");
    }
    let requested = match map.get("name") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_str().context("name must be a string")?.to_owned()),
    };
    if let Some(name) = &requested {
        validate_worktree_slug(name)?;
    }
    let cwd = workspace.root().to_path_buf();
    // The runner this call actually spawns with. Whoever assembled `hooks` (this
    // module's `enter`, a test, an embedding host), the child directory is the
    // session's: legacy resolves `safeCwd` from `getCwd()` at spawn time
    // (`src/utils/hooks.ts:929-932`), not from whatever directory the process
    // was started in, so the launch root is installed here rather than trusted
    // from the caller.
    let hooks = hooks.map(|runner| hooks_spawned_in(runner, &cwd));
    let slug = requested.unwrap_or_else(|| name_fallback.to_owned());
    let original_cwd = display_path(&cwd);
    // `WorktreeCreate` first (`src/utils/worktree.ts:715-728`). The hook arm
    // records NO branch, NO launch branch and NO baseline: legacy's hook branch
    // builds `{originalCwd, worktreePath, worktreeName, sessionId,
    // tmuxSessionName, hookBased}` and nothing else (`:721-728`). That is also
    // why `originalHeadCommit` stays `None`, which is what makes a later
    // `remove` fail closed until the user confirms (`ExitWorktreeTool.ts:94-98`).
    if has_worktree_create_hook(hooks.as_ref()) {
        let hooks = hooks
            .as_ref()
            .expect("has_worktree_create_hook implies a runner");
        let path = run_worktree_create_hook(hooks, &slug, &cwd)?;
        // Legacy's `EnterWorktreeTool.call` does the chdir after the record is
        // created (`EnterWorktreeTool.ts:94-95`); the Rust equivalent moves the
        // workspace root so every file tool follows it. A path the hook printed
        // but did not create fails here, exactly as legacy's `process.chdir`
        // throws in that case.
        workspace.switch_root(&path)?;
        let repository = find_git_root(&cwd).unwrap_or_else(|| cwd.clone());
        let worktree_path = path.to_string_lossy().into_owned();
        *session = Some(WorktreeSession {
            original_cwd: original_cwd.to_string_lossy().into_owned(),
            worktree_path: worktree_path.clone(),
            worktree_name: slug,
            worktree_branch: None,
            original_branch: None,
            original_head_commit: None,
            repository: display_path(&repository).to_string_lossy().into_owned(),
            tmux_session_name: None,
            // `createWorktreeForSession` sets `hookBased: true` on exactly this
            // arm (`src/utils/worktree.ts:727`).
            hook_based: true,
            // `getSessionId()` is not this function's to read; the id is stamped
            // by whoever first persists the record, and at creation time that
            // writer IS the creating session. See
            // [`WorktreeSession::session_id`].
            session_id: None,
        });
        // Legacy's `branchInfo` is '' with no branch (`:108-116`), so the hook
        // arm's message carries no " on branch …" suffix.
        return Ok(format!(
            "Created worktree at {worktree_path}. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted."
        ));
    }
    let repository = find_git_root(&cwd).with_context(|| {
        "Cannot create a worktree: not in a git repository and no WorktreeCreate hooks are configured. Configure WorktreeCreate/WorktreeRemove hooks in settings.json to use worktree isolation with other VCS systems."
    })?;
    // `createWorktreeForSession` reads `getBranch()` from the launch checkout
    // before it creates anything (`src/utils/worktree.ts:739`), so the value is
    // provably pre-worktree. `EnterWorktreeTool.call` is the mid-session entry
    // to that same function (`EnterWorktreeTool.ts:92`), so it records the same
    // field. The probe runs against the repository the worktree is branched
    // from — the directory `git worktree add` actually runs in — and the path is
    // de-verbatim'd first, because `git -C \\?\C:\…` is not a path git accepts.
    let original_branch = crate::session::current_git_branch(&display_path(&repository));
    let (path, branch, head, _) = create_worktree(&repository, &slug)?;
    // Legacy does `process.chdir` + `setCwd`; the Rust equivalent moves the
    // workspace root so every file tool follows it.
    workspace.switch_root(&path)?;
    // Report and remember plain paths: the workspace root is canonicalized, and
    // a `\\?\` prefix in a tool result is both noisy and unusable by the model.
    let repository = display_path(&repository);
    let worktree_path = path.to_string_lossy().into_owned();
    *session = Some(WorktreeSession {
        original_cwd: original_cwd.to_string_lossy().into_owned(),
        worktree_path: worktree_path.clone(),
        worktree_name: slug,
        worktree_branch: Some(branch.clone()),
        original_branch,
        original_head_commit: head,
        repository: repository.to_string_lossy().into_owned(),
        tmux_session_name: None,
        // The git arm leaves `hookBased` unset (`src/utils/worktree.ts:756-768`).
        hook_based: false,
        session_id: None,
    });
    Ok(format!(
        "Created worktree at {worktree_path} on branch {branch}. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted."
    ))
}

/// `WorktreeCreate`'s job for one slug (`executeWorktreeCreateHook`,
/// `src/utils/hooks.ts:4928-4958`): run every configured hook and take the
/// **first successful** result whose trimmed output is non-empty as the
/// worktree path.
///
/// The batch runs in legacy's tier order (`getHooksConfig`, `:1509-1545`): the
/// settings/plugin command hooks, then the registered callback, then the
/// session-store command hooks. Because "first" is decided in that order, a
/// callback that returns a path wins over a later session command, exactly as a
/// settings command wins over the callback. The split comes from
/// [`ProcessHooks::commands_before_registered`].
///
/// The fold short-circuits on the first successful non-empty output
/// (`:4943-4945`): a settings command that returns a path ends the whole call,
/// so neither the callback nor any session command runs; a callback with a path
/// likewise keeps every session command from running. Only a tier that supplies
/// no path lets the next one run.
///
/// The failure text is legacy's verbatim: `WorktreeCreate hook failed: ` followed
/// by `command: output` for each hook that did NOT succeed, or the literal
/// `no successful output` when every hook exited 0 but printed nothing (or only
/// whitespace) — `:4947-4954`. Getting that wrong matters: the message is
/// model-visible and, on the hook arm, is the only thing that explains why
/// entering failed.
///
/// Unlike `WorktreeRemove`, a failing hook is NOT success here: the whole point
/// of the hook is that it tells the caller which directory to use, so no path
/// means no worktree.
fn run_worktree_create_hook(hooks: &ProcessHooks, name: &str, cwd: &Path) -> Result<PathBuf> {
    let cancelled = AtomicBool::new(false);
    let context = HookContext {
        cancelled: &cancelled,
        // `executeHooksOutsideREPL({ timeoutMs: TOOL_HOOK_EXECUTION_TIMEOUT_MS })`
        // (`src/utils/hooks.ts:4937-4940`). `Duration::ZERO` is the "no caller
        // cap" spelling, so each hook keeps its own configured timeout, whose
        // default IS that same constant (`HookCommand::new`).
        timeout: std::time::Duration::ZERO,
    };
    // `createBaseHookInput(undefined)` + `hook_event_name` + `name`
    // (`src/utils/hooks.ts:4931-4935`). The `name` key is the SLUG, not a path:
    // legacy passes `slug` (`src/utils/worktree.ts:716`). `cwd` is the session's
    // launch directory — the hook runs before `switch_root`, which is the
    // Rust `process.chdir` in `createWorktreeForSession` — and the transcript
    // still lives under that same project directory.
    let base = worktree_hook_base(hooks, cwd, cwd);
    let payload =
        crate::hooks::hook_input(HookEvent::WorktreeCreate, &base, json!({ "name": name }));
    let commands = hooks.commands_for(HookEvent::WorktreeCreate).to_vec();
    let before_registered = hooks.commands_before_registered(HookEvent::WorktreeCreate);
    let (settings, session) = commands.split_at(before_registered.min(commands.len()));
    // Failures accumulate in the order the hooks ran, which is the configuration
    // order legacy's `results` array keeps, so the message lists them the same
    // way (`:4948-4950`).
    let mut failures = Vec::new();
    // Tier 1: settings/plugin command hooks.
    if let Some(path) =
        first_worktree_path_from_commands(hooks, settings, &payload, &context, &mut failures)
    {
        return Ok(path);
    }
    // Tier 2: the registered callback (`getRegisteredHooks()`, `:4913-4919`;
    // `executeHooksOutsideREPL` runs it for `hook.type === 'callback'`,
    // `:3086-3150`).
    if let Some(path) = first_worktree_path_from_callback(hooks, &payload, &mut failures) {
        return Ok(path);
    }
    // Tier 3: session-store command hooks.
    if let Some(path) =
        first_worktree_path_from_commands(hooks, session, &payload, &context, &mut failures)
    {
        return Ok(path);
    }
    // `:4951-4953`. `failedOutputs.join('; ') || 'no successful output'` — JS
    // `||` means an EMPTY join falls through to the literal, which is exactly the
    // "every hook exited 0 but printed nothing" case.
    let detail = if failures.is_empty() {
        "no successful output".to_owned()
    } else {
        failures.join("; ")
    };
    bail!("WorktreeCreate hook failed: {detail}")
}

/// Run one tier of `WorktreeCreate` command hooks in configuration order and
/// return the first successful non-empty output.
///
/// Legacy runs the batch in parallel and then walks the results IN ORDER,
/// taking the first `succeeded && output.trim()` (`src/utils/hooks.ts:4937-4956`).
/// Running one hook at a time is observably identical for that rule and is the
/// only way to see each hook's own `output`/`failure`, which the error text
/// needs (`${r.command}: ${r.output.trim() || 'no output'}`).
///
/// Every hook that does NOT supply the path contributes its legacy failure text
/// to `failures`; a hook that exited 0 and printed nothing contributes none,
/// exactly as legacy's `failedOutputs` filter skips it (`:4948-4950`).
fn first_worktree_path_from_commands(
    hooks: &ProcessHooks,
    commands: &[HookCommand],
    payload: &Value,
    context: &HookContext<'_>,
    failures: &mut Vec<String>,
) -> Option<PathBuf> {
    for command in commands {
        let command_text = command.command_text();
        // Each hook is run through a CLONE of the configured set with the
        // `WorktreeCreate` slot narrowed to this one command, so the batch keeps
        // the session id and HTTP policy the host assembled (`hooks.rs`'s `Clone`
        // shares the async registry by design) and only the selection changes.
        let mut single = hooks.clone();
        single.set_command(HookEvent::WorktreeCreate, command.clone());
        // `executeHooksOutsideREPL` never lets one hook's failure abort the
        // batch: it catches per hook and reports `succeeded: false`
        // (`src/utils/hooks.ts:3359-3375`). `run_result` returns `Err` only when
        // the batch could not run at all (cancelled, spawn failure), so that arm
        // becomes a failure entry rather than an early return — otherwise a
        // single unspawnable hook would replace legacy's full failure list.
        let result = match single.run_result(HookEvent::WorktreeCreate, payload, context) {
            Ok(result) => result,
            Err(error) => {
                failures.push(format!("{command_text}: {error}"));
                continue;
            }
        };
        // Legacy's `succeeded` for a command hook is `result.status === 0`
        // (`src/utils/hooks.ts:3353`). In this port a hook that exited 0 but
        // parsed as a decision document reports `Success` with `exit_code`
        // `Some(0)`; one that exited non-zero reports Blocking (`2`) or
        // NonBlockingError (anything else) and carries the code.
        let succeeded = result.outcome != crate::hooks::HookRunOutcome::Blocking
            && result.outcome != crate::hooks::HookRunOutcome::NonBlockingError
            && result.exit_code.is_none_or(|code| code == 0);
        let output = result
            .output
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        if succeeded && !output.is_empty() {
            return Some(PathBuf::from(output));
        }
        if !succeeded {
            // `${r.command}: ${r.output.trim() || 'no output'}` (`:4950`). A
            // failed command hook's `output` is its stderr (`:3337-3338`), which
            // is what this port carries in `stderr` for a non-decision run and in
            // `system_messages` for a schema rejection.
            let text = result
                .stderr
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    result
                        .system_messages
                        .iter()
                        .find(|message| !message.trim().is_empty())
                        .cloned()
                })
                .unwrap_or_else(|| "no output".to_owned());
            failures.push(format!("{command_text}: {text}"));
        }
    }
    None
}

/// Run the registered `WorktreeCreate` callback and return its path, if any.
///
/// Legacy's registered-callback source is `getRegisteredHooks()`, the half of
/// `hasWorktreeCreateHook()` the settings chain cannot supply
/// (`src/utils/hooks.ts:4913-4919`), and `executeHooksOutsideREPL` runs it for
/// `hook.type === 'callback'` (`:3086-3150`). `executeWorktreeCreateHook` reads
/// the callback's `output` with the same "first succeeded, non-empty" rule it
/// applies to a command hook's stdout (`:4942-4956`), so the document is
/// reduced exactly as the runner does it (`:3117-3122`).
///
/// A thrown callback is `succeeded: false` carrying the thrown message
/// (`:3143-3148`), which `executeWorktreeCreateHook` renders as
/// `${r.command}: ${r.output.trim() || 'no output'}` (`:4950`) — the `callback`
/// label is legacy's own `command` for that arm (`:3130`).
fn first_worktree_path_from_callback(
    hooks: &ProcessHooks,
    payload: &Value,
    failures: &mut Vec<String>,
) -> Option<PathBuf> {
    let callback = hooks.worktree_create_callback()?;
    match (callback)(payload) {
        Ok(document) => {
            let output = worktree_create_callback_output(&document);
            let output = output.trim();
            if output.is_empty() {
                None
            } else {
                Some(PathBuf::from(output))
            }
        }
        Err(error) => {
            failures.push(format!("callback: {error}"));
            None
        }
    }
}

/// `executeHooksOutsideREPL`'s `output` for a `WorktreeCreate` callback
/// (`src/utils/hooks.ts:3105-3122`).
///
/// An async document contributes an empty output (`isAsyncHookJSONOutput`,
/// `src/types/hooks.ts:189-193`, short-circuits at `:3105-3115`). Otherwise the
/// path is `hookSpecificOutput.worktreePath` when the specific output names
/// `WorktreeCreate`, and `systemMessage || ''` in every other case. The value is
/// NOT trimmed here: `executeWorktreeCreateHook` trims when it decides
/// (`:4946`) and again when it returns the path (`:4956`), and the failure text
/// trims per hook too, so trimming earlier would only hide the difference.
fn worktree_create_callback_output(document: &Value) -> String {
    if document.get("async").and_then(Value::as_bool) == Some(true) {
        return String::new();
    }
    let specific = document.get("hookSpecificOutput");
    if specific
        .and_then(|specific| specific.get("hookEventName"))
        .and_then(Value::as_str)
        == Some("WorktreeCreate")
    {
        return specific
            .and_then(|specific| specific.get("worktreePath"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
    }
    document
        .get("systemMessage")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// The `WorktreeCreate` hooks this process has configured. Legacy's
/// `hasWorktreeCreateHook()` (`src/utils/hooks.ts:4910-4920`) is the gate, and
/// it reads the same two sources `executeWorktreeRemoveHook` does: the settings
/// snapshot, then the registry. The runner this resolves holds the settings
/// snapshot and the session store (the frontmatter/skill container, skipped
/// wholesale under `allowManagedHooksOnly`); the registry half —
/// `getRegisteredHooks()` — is the runner's callback slot, installed by the
/// host that owns it, not resolved here.
/// [`configured_worktree_remove_hooks`] explains the resolution and the
/// `disableAllHooks` gate; this shares its body so the two arms cannot disagree
/// about what "configured" means. [`has_worktree_create_hook`] reads whichever
/// sources the runner carries.
///
/// `session_cwd` is where the hook's child process runs, as the session root at
/// the time `EnterWorktree` was called: the launch directory, because legacy
/// runs the create hook before `createWorktreeForSession` chdirs
/// (`src/utils/worktree.ts:715-728`).
fn configured_worktree_create_hooks(session_cwd: &Path) -> ProcessHooks {
    configured_worktree_hooks(session_cwd)
}

/// The `WorktreeRemove` hooks this process has configured, resolved the same
/// way every other runtime hook call site resolves them: the merged settings
/// chain, with plugins' contributions and the session's registered hooks folded
/// in (`settings::settings_hooks` is the loader, `SessionHooks::apply_to` the
/// registration bridge).
///
/// `ExitWorktree` needs this only for a hook-based record, and legacy reads the
/// same source: `executeWorktreeRemoveHook` consults the settings snapshot
/// first and the registered set second (`src/utils/hooks.ts:4970-4976`).
///
/// A settings load failure is not fatal here. Legacy's cleanup is wrapped in
/// `try/catch` that logs and continues (`src/utils/worktree.ts:889-893`), and a
/// broken settings file must not turn "exit the worktree" into an error the
/// model cannot act on — the `false` answer routes to the no-hook arm, which
/// reports the worktree as left in place.
///
/// `session_cwd` is where the hook's child process runs. Legacy spawns it with
/// `cwd: safeCwd` from `getCwd()` (`src/utils/hooks.ts:929-932`), and
/// `cleanupWorktree`'s `process.chdir(originalCwd)` (`src/utils/worktree.ts:823`)
/// does NOT move that session state — so inside a session the remove hook runs
/// in the worktree, and only a worktree that no longer exists falls back to the
/// process directory, which the exit arm has already chdir'd to `original_cwd`
/// (see [`crate::hooks::ProcessHooks::hook_working_dir`]).
fn configured_worktree_remove_hooks(session_cwd: &Path) -> ProcessHooks {
    configured_worktree_hooks(session_cwd)
}

/// The base document legacy builds for a worktree hook: `createBaseHookInput`
/// (`src/utils/hooks.ts:300-325`).
///
/// Three fields cannot come from [`HookBaseInput::current`]:
///
/// * `session_id` — legacy's `sessionId ?? getSessionId()`. The runner built by
///   [`configured_worktree_hooks`] always carries the process session id, so the
///   production arm sends a real id where `current("")` used to send `""`; a
///   hand-built runner (tests, an embedding host) falls back to
///   [`crate::api::process_session_id`], which is this port's `getSessionId()`.
/// * `cwd` — `getCwd()`, the SESSION's cwd, not the process directory.
///   `process.chdir` does not update it (`src/utils/cwd.ts:19-32`), which is
///   exactly why `cleanupWorktree` chdirs before the remove hook and the hook
///   still sees the worktree (`src/utils/worktree.ts:822-825`). `cwd` here is
///   the analogue: `Workspace::root()` before the switch.
/// * `transcript_path` — `getTranscriptPathForSession(session_id)`
///   (`src/utils/sessionStorage.ts:202-225`): the project directory the
///   transcript was opened under, joined with the session id. `project_cwd` is
///   that directory — the launch directory even while the session stands inside
///   a worktree, because a worktree never moves the transcript. The layout and
///   its one known divergence (`--settings <file>`) are documented on
///   [`crate::git_operation::session_transcript_path`]; an unresolvable data
///   home leaves the field empty instead of guessing a path.
fn worktree_hook_base(hooks: &ProcessHooks, cwd: &Path, project_cwd: &Path) -> HookBaseInput {
    let session_id = hooks
        .session_id()
        .map(str::to_owned)
        .unwrap_or_else(crate::api::process_session_id);
    let mut base = HookBaseInput::current(session_id);
    base.cwd = display_path(cwd).to_string_lossy().into_owned();
    if let Ok(paths) = crate::bootstrap::LifecyclePaths::resolve() {
        let transcript = crate::git_operation::session_transcript_path(
            &paths.data_dir,
            &display_path(project_cwd),
            &base.session_id,
        );
        base.transcript_path = transcript.to_string_lossy().into_owned();
    }
    base
}

/// The one settings resolution both worktree hook arms use. A `WorktreeCreate`
/// and a `WorktreeRemove` configured in the same file must be seen by the same
/// loader, or `enter` could take the git arm for a record whose cleanup expects
/// a hook.
///
/// This is the production entry: it resolves the session id the same way
/// `createBaseHookInput` does and hands the settings half and the session store
/// to [`configured_worktree_hooks_for`], together with the session root the hook
/// children must spawn in. The registry half is not resolved here — the host
/// that owns the callbacks installs them on the runner it passes to
/// [`enter_with_hooks`] / [`exit_with_hooks`].
fn configured_worktree_hooks(session_cwd: &Path) -> ProcessHooks {
    configured_worktree_hooks_for(&crate::api::process_session_id(), session_cwd)
}

/// [`configured_worktree_hooks`] for one session id. The runner carries the
/// settings-chain hooks and, appended after them, the hooks registered in that
/// session; [`ProcessHooks::commands_before_registered`] records where the
/// append began, so the worktree arms can run the registered callback between
/// the two tiers.
///
/// Legacy's `getHooksConfig` builds each event's list in three tiers — the
/// settings snapshot (`:1513`), the registered matchers (`:1519-1529`) and the
/// per-session store (`:1541-1545`) — and `executeWorktreeCreateHook` takes the
/// first successful non-empty output (`:4944-4946`). `apply_to` APPENDS the
/// session tier, so a settings hook keeps legacy's precedence over both later
/// tiers.
///
/// The session store is skipped under `allowManagedHooksOnly`, matching
/// `getHooksConfig`'s "Skip session hooks entirely when allowManagedHooksOnly
/// is set — this prevents frontmatter hooks from agents/skills from bypassing
/// the policy" (`:1530-1534`).
///
/// Legacy's second registered source — `registerHookCallbacks`, the SDK
/// callbacks `hasWorktreeCreateHook()` counts (`:4913-4919`) and
/// `executeHooksOutsideREPL` runs for `hook.type === 'callback'`
/// (`:3086-3150`) — is NOT part of that store and is not gated here. It reaches
/// the worktree arms as [`ProcessHooks::worktree_create_callback`] /
/// [`ProcessHooks::worktree_remove_callback`], installed by the host on the
/// runner it passes in; `getHooksConfig` skips only plugin matchers under
/// managed-only (`:1524`), so a raw callback stays eligible. A session-store
/// [`crate::hooks::SessionHook::Function`] entry is deliberately NOT bridged:
/// it carries a callback the store cannot hold (its record is plain data), and
/// even legacy refuses `type: 'function'` outside the REPL
/// (`src/utils/hooks.ts:3172-3186`), so it can never be a worktree path there
/// either.
///
/// The registered callback is the second tier. `settings_worktree_hooks` builds
/// the settings/plugin commands, `apply_to` appends the session store, and the
/// boundary between them is where [`run_worktree_create_hook`] and
/// [`run_worktree_remove_hook`] invoke the callback. A callback that returns a
/// path therefore wins over a later session command, exactly as legacy's
/// first-successful rule does with `getHooksConfig`'s order (`:1519-1529`, then
/// `:1541-1563`).
///
/// A settings load failure is not fatal: the registered half still runs, and
/// `ExitWorktree`'s no-hook arm reports the worktree left in place exactly as
/// legacy's logged-and-continued cleanup does (`src/utils/worktree.ts:889-893`).
///
/// `session_cwd` is installed on the runner, not read from the process: legacy's
/// `execCommandHook` spawns every hook with `cwd: safeCwd` resolved from
/// `getCwd()` (`src/utils/hooks.ts:929-932`), which is session state and never
/// the directory the CLI happens to have been started in. Without it the
/// worktree hooks would inherit the process cwd instead of the session root.
/// The value is de-verbatim'd ([`display_path`]) because it also becomes
/// `CLAUDE_PROJECT_DIR`, and legacy's `getCwd()` never hands a hook a `\\?\`
/// path.
fn configured_worktree_hooks_for(session_id: &str, session_cwd: &Path) -> ProcessHooks {
    let (mut runner, managed_only) = settings_worktree_hooks(session_cwd);
    // The runner's own id feeds `CLAUDE_ENV_FILE` paths inside a command hook
    // (`execCommandHook`'s `getSessionId()`), so the same id the base input
    // carries is installed here rather than at each call site.
    runner.set_session_id(session_id);
    // Same argument for the child directory and `CLAUDE_PROJECT_DIR`, which
    // `execCommandHook` derives from the same `safeCwd`.
    runner.set_session_cwd(display_path(session_cwd));
    if !managed_only {
        apply_registered_worktree_hooks(&mut runner, session_id);
    }
    // The SDK-registered callbacks are not session-store entries and stay
    // eligible under managed-only (`hooks.ts:1524` skips plugin matchers only).
    crate::hooks::apply_registered_worktree_callbacks(&mut runner);
    runner
}

/// The settings half of [`configured_worktree_hooks_for`], plus the one gate
/// that also decides whether the session store participates.
///
/// `managed_only` is true when only managed hooks may run: `allowManagedHooksOnly`,
/// or a `disableAllHooks` (whose non-managed arm means "managed hooks only" in
/// legacy, `src/utils/hooks/hooksConfigSnapshot.ts:58-73`). What the flag adds
/// here is that the session store — the frontmatter/skill container
/// `getHooksConfig` skips under that policy (`src/utils/hooks.ts:1530-1534`) —
/// cannot bypass it. Whether the settings half still surfaces managed hooks
/// under non-managed `disableAllHooks` is unchanged from before this lane: the
/// runner there is empty, which is a pre-existing divergence recorded in the
/// lane report, not a new one.
fn settings_worktree_hooks(session_cwd: &Path) -> (ProcessHooks, bool) {
    let mut runner = ProcessHooks::new();
    let Ok(mut paths) = crate::config::SettingsPaths::resolve() else {
        return (runner, false);
    };
    // The hook's project/local settings belong to the session directory, not
    // to whatever `process.cwd()` happens to be on another thread.
    paths.cwd = session_cwd.to_path_buf();
    let enabled = crate::config::enabled_setting_sources();
    let policy = crate::config::local_policy_sources(&paths);
    let merged = crate::config::load_settings_with_errors(
        &paths,
        &enabled,
        &policy,
        crate::plugins::plugin_settings_base().as_ref(),
    )
    .settings;
    // `disableAllHooks` and `allowManagedHooksOnly` are the two gates the
    // session snapshot honours (`main.rs` `session_settings_hooks`); a worktree
    // hook must answer the same question the rest of the session answered.
    if merged["disableAllHooks"].as_bool() == Some(true) {
        return (runner, true);
    }
    let managed_only = merged["allowManagedHooksOnly"].as_bool() == Some(true);
    let selected = if managed_only {
        crate::config::settings_for_source(&paths, crate::config::SettingSource::Policy, &policy)
            .unwrap_or_else(|| json!({}))
    } else {
        merged.clone()
    };
    if let Ok(loaded) = crate::hooks::settings_hooks(&selected, &merged) {
        runner.extend(&loaded);
    }
    (runner, managed_only)
}

/// Push the session's registered command hooks into the worktree runner and
/// report how many were added.
///
/// This is `getHooksConfig`'s `getSessionHooks` merge
/// (`src/utils/hooks.ts:1536-1545`) — the per-session store, not the SDK
/// registry the `getRegisteredHooks()` checks at `:4913` / `:4971` name. That
/// registry half reaches the worktree arms as the runner's callback slot (see
/// [`configured_worktree_hooks_for`]). The store is read from the live
/// [`crate::hooks::with_session_hooks`] container under the runner's own session
/// id, and is created on demand, so a process that never registered anything
/// pays one lock and adds nothing.
fn apply_registered_worktree_hooks(runner: &mut ProcessHooks, session_id: &str) -> usize {
    crate::hooks::with_session_hooks(|store| store.apply_to(session_id, runner))
}

/// The runner a worktree hook arm actually spawns with: `runner` with
/// `session_cwd` installed as the child directory and `CLAUDE_PROJECT_DIR`.
///
/// Legacy derives both inside `execCommandHook` from session state at spawn time
/// — `safeCwd = pathExists(getCwd()) ? getCwd() : getOriginalCwd()`
/// (`src/utils/hooks.ts:929-932`) — so which runner the host assembled never
/// decides where the hook runs. The clone is the cheap `ProcessHooks::Clone`
/// that shares the async registry and notification queue by `Arc`, so this only
/// rewrites the one field. [`display_path`] is applied for the same reason
/// [`configured_worktree_hooks_for`] applies it: `CLAUDE_PROJECT_DIR` is the
/// same value and must not carry a `\\?\` prefix.
fn hooks_spawned_in(runner: &ProcessHooks, session_cwd: &Path) -> ProcessHooks {
    let mut runner = runner.clone();
    runner.set_session_cwd(display_path(session_cwd));
    runner
}

/// Whether a `WorktreeCreate` hook is configured — legacy's
/// `hasWorktreeCreateHook()` (`src/utils/hooks.ts:4910-4920`).
///
/// The runner holds both sources legacy reads: the settings/session command
/// hooks (see [`configured_worktree_hooks_for`]) and the registered callback
/// (`:4913-4919` — `getRegisteredHooks()`). Asking it is the whole test: keying
/// on the event alone is legacy's own rule (`:4911` — no matcher).
fn has_worktree_create_hook(hooks: Option<&ProcessHooks>) -> bool {
    let Some(hooks) = hooks else {
        return false;
    };
    !hooks.commands_for(HookEvent::WorktreeCreate).is_empty()
        || hooks.worktree_create_callback().is_some()
}

/// `ExitWorktree`'s `validateInput` + `call`, with explicit session state.
///
/// Resolves the configured `WorktreeRemove` hooks itself; [`exit_with_hooks`]
/// is the same call with the runner supplied by a host that already holds it.
pub fn exit(
    workspace: &mut Workspace,
    session: &mut Option<WorktreeSession>,
    input: &Value,
) -> Result<String> {
    let hooks = session
        .as_ref()
        .filter(|record| record.hook_based)
        // The remove hook's child runs in the session cwd, which is the worktree
        // at this point: `getCwd()` is session state and `cleanupWorktree`'s
        // `process.chdir` does not move it (`src/utils/worktree.ts:822-825`).
        .map(|_| configured_worktree_remove_hooks(workspace.root()));
    exit_with_hooks(workspace, session, input, hooks.as_ref())
}

/// [`exit`] with the `WorktreeRemove` runner supplied.
///
/// `hooks` is only consulted for a `hook_based` record
/// (`src/utils/worktree.ts:825-855`); a git-based record ignores it entirely.
/// Like [`enter_with_hooks`], the supplied runner's session cwd is replaced with
/// the session's own before the hook can spawn in it.
pub fn exit_with_hooks(
    workspace: &mut Workspace,
    session: &mut Option<WorktreeSession>,
    input: &Value,
    hooks: Option<&ProcessHooks>,
) -> Result<String> {
    let map = Workspace::validate_input(input, &["action"], &["discard_changes"])?;
    let Some(record) = session.clone() else {
        // `validateInput` errorCode 1: a refusal that reports the no-op, not a
        // silent success.
        bail!(
            "No-op: there is no active EnterWorktree session to exit. This tool only operates on worktrees created by EnterWorktree in the current session — it will not touch worktrees created manually or in a previous session. No filesystem changes were made."
        );
    };
    let action = map
        .get("action")
        .and_then(Value::as_str)
        .context("tool requires string action")?;
    if !matches!(action, "keep" | "remove") {
        bail!("action must be keep or remove");
    }
    let discard = match map.get("discard_changes") {
        None | Some(Value::Null) => false,
        Some(value) => value
            .as_bool()
            .context("discard_changes must be a boolean")?,
    };
    let worktree_path = PathBuf::from(&record.worktree_path);
    let repository = PathBuf::from(&record.repository);
    let counted = count_worktree_changes(&worktree_path, record.original_head_commit.as_deref())?;

    if action == "remove" && !discard {
        match counted {
            None => bail!(
                "Could not verify worktree state at {}. Refusing to remove without explicit confirmation. Re-invoke with discard_changes: true to proceed — or use action: \"keep\" to preserve the worktree.",
                record.worktree_path
            ),
            Some((changed_files, commits)) if changed_files > 0 || commits > 0 => {
                let mut parts = Vec::new();
                if changed_files > 0 {
                    parts.push(format!(
                        "{changed_files} uncommitted {}",
                        if changed_files == 1 { "file" } else { "files" }
                    ));
                }
                if commits > 0 {
                    parts.push(format!(
                        "{commits} {} on {}",
                        if commits == 1 { "commit" } else { "commits" },
                        record
                            .worktree_branch
                            .clone()
                            .unwrap_or_else(|| "the worktree branch".to_owned())
                    ));
                }
                bail!(
                    "Worktree has {}. Removing will discard this work permanently. Confirm with the user, then re-invoke with discard_changes: true — or use action: \"keep\" to preserve the worktree.",
                    parts.join(" and ")
                );
            }
            Some(_) => {}
        }
    }

    // Recount at execution time for the message, like legacy: the safety gate
    // above already ran, and a git failure here falls back to 0/0.
    let (changed_files, commits) = counted.unwrap_or((0, 0));

    if action == "keep" {
        // `cleanupWorktree` chdirs to `originalCwd` before either arm
        // (`src/utils/worktree.ts:823`); the tool root alone is not enough
        // because hooks and children read the process cwd.
        let _ = std::env::set_current_dir(&record.original_cwd);
        workspace.switch_root(Path::new(&record.original_cwd))?;
        *session = None;
        let tmux_note = record
            .tmux_session_name
            .as_deref()
            .map(|name| {
                format!(
                    " Tmux session {name} is still running; reattach with: tmux attach -t {name}"
                )
            })
            .unwrap_or_default();
        let branch_note = record
            .worktree_branch
            .as_deref()
            .map(|branch| format!(" on branch {branch}"))
            .unwrap_or_default();
        return Ok(format!(
            "Exited worktree. Your work is preserved at {}{branch_note}. Session is now back in {}.{tmux_note}",
            record.worktree_path, record.original_cwd
        ));
    }

    // Same chdir-first order as the keep arm (`src/utils/worktree.ts:823`):
    // the removal runs `git worktree remove` with `originalCwd` as its cwd, and
    // Windows refuses to delete a directory that is still the process cwd.
    let _ = std::env::set_current_dir(&record.original_cwd);
    // The hook child's directory: the session cwd, which the worktree still is
    // here (`src/utils/cwd.ts:19-32`). It is also the fallback's anchor — a
    // worktree that has already been deleted makes `hook_working_dir` use the
    // process directory, which is `original_cwd` because of the chdir above.
    let hooks = hooks.map(|runner| hooks_spawned_in(runner, workspace.root()));
    let outcome = remove_recorded_worktree(
        &record,
        &worktree_path,
        &repository,
        discard,
        hooks.as_ref(),
        // The session cwd at hook time: `switch_root` back to `original_cwd`
        // runs after cleanup, so this is still the worktree — the same value
        // legacy's `getCwd()` reports there (`src/utils/cwd.ts:19-32`).
        workspace.root(),
    )?;
    workspace.switch_root(Path::new(&record.original_cwd))?;
    *session = None;
    if matches!(outcome, RemovalOutcome::HookMissing) {
        // Legacy's exact path for this arm (`src/utils/worktree.ts:830-835`):
        // warn, do NOT run `git worktree remove`, and leave the directory where
        // the hook put it. The tool result is deliberately unchanged — legacy's
        // `ExitWorktreeTool.call` composes its message after `cleanupWorktree`
        // returns (`ExitWorktreeTool.ts:308-319`) and never learns which arm
        // ran, so it reports the ordinary removal text even though nothing was
        // deleted. Diverging here would make the port's message more accurate
        // than legacy's while changing what the model is told, which this
        // migration does not do without a measurement to justify it: the
        // warning above is the only signal legacy emits.
        crate::diagnostics::log_for_debugging(
            &format!(
                "No WorktreeRemove hook configured, hook-based worktree left at: {}",
                record.worktree_path
            ),
            crate::diagnostics::DebugLogLevel::Warn,
        );
    }
    let mut discard_parts = Vec::new();
    if commits > 0 {
        discard_parts.push(format!(
            "{commits} {}",
            if commits == 1 { "commit" } else { "commits" }
        ));
    }
    if changed_files > 0 {
        discard_parts.push(format!(
            "{changed_files} uncommitted {}",
            if changed_files == 1 { "file" } else { "files" }
        ));
    }
    let discard_note = if discard_parts.is_empty() {
        String::new()
    } else {
        format!(" Discarded {}.", discard_parts.join(" and "))
    };
    Ok(format!(
        "Exited and removed worktree at {}.{discard_note} Session is now back in {}.",
        record.worktree_path, record.original_cwd
    ))
}

pub fn definitions() -> Vec<super::ToolDefinition> {
    use super::ToolDefinition;
    vec![
        ToolDefinition::new(
            ENTER_WORKTREE_TOOL_NAME,
            ENTER_WORKTREE_DESCRIPTION,
            json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Optional name for the worktree. Each \"/\"-separated segment may contain only letters, digits, dots, underscores, and dashes; max 64 chars total. A random name is generated if not provided."}
                },
                // No `required` key at all: every property is optional, and
                // `zodToJsonSchema` omits `required` rather than writing `[]`
                // (measured — `.tmp-r89-wire.json`, `EnterWorktree.required`
                // is absent on the wire).
                "additionalProperties": false
            }),
        ),
        ToolDefinition::new(
            EXIT_WORKTREE_TOOL_NAME,
            EXIT_WORKTREE_DESCRIPTION,
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["keep", "remove"], "description": "\"keep\" leaves the worktree and branch on disk; \"remove\" deletes both."},
                    "discard_changes": {"type": "boolean", "description": "Required true when action is \"remove\" and the worktree has uncommitted files or unmerged commits. The tool will refuse and list them otherwise."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::canonical_fixture_dir;
    use crate::tools::{LocalTools, ToolCall};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// An SDK `initialize` that registered a `WorktreeCreate` callback makes
    /// the configured runner report a hook (`hasWorktreeCreateHook`'s
    /// `getRegisteredHooks()` leg, `hooks.ts:4913-4919`) and carry the callback.
    #[test]
    fn a_registered_sdk_callback_reaches_the_configured_worktree_runner() {
        let _guard = crate::hooks::lock_session_hooks_store();
        crate::hooks::clear_registered_worktree_callbacks();
        let dir = tempfile::tempdir().unwrap();
        assert!(
            configured_worktree_hooks_for("s", dir.path())
                .worktree_create_callback()
                .is_none()
        );
        crate::hooks::register_worktree_hook_callbacks(
            Some(Arc::new(|_input: &Value| -> Result<Value> {
                Ok(json!({"hookSpecificOutput": {
                    "hookEventName": "WorktreeCreate",
                    "worktreePath": "/w/sdk"
                }}))
            })),
            Some(Arc::new(|_input: &Value| -> Result<()> { Ok(()) })),
        );
        let runner = configured_worktree_hooks_for("s", dir.path());
        crate::hooks::clear_registered_worktree_callbacks();
        assert!(has_worktree_create_hook(Some(&runner)));
        assert!(runner.worktree_remove_callback().is_some());
        let mut failures = Vec::new();
        assert_eq!(
            first_worktree_path_from_callback(&runner, &json!({}), &mut failures),
            Some(PathBuf::from("/w/sdk"))
        );
        assert!(failures.is_empty());
    }

    /// Legacy's captured wire text for one tool, read out of
    /// `tests/golden/tool_descriptions_legacy.txt` at *test* time.
    ///
    /// This exists so the description assertions below can be retargeted to the
    /// capture instead of to the constants they would otherwise repeat. Asserting
    /// `definition.description == ENTER_WORKTREE_DESCRIPTION` proves nothing about
    /// legacy; asserting it equals the golden row keeps the golden as the spec. The
    /// row format is documented in that file's header:
    /// `NAME<TAB>utf8_bytes<TAB>JSON-quoted description`.
    fn legacy_wire_text(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/tool_descriptions_legacy.txt");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read the golden capture: {error}"));
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields = line.splitn(3, '\t');
            if fields.next() != Some(name) {
                continue;
            }
            let bytes: usize = fields
                .next()
                .unwrap_or_else(|| panic!("golden row {name} has no byte count"))
                .parse()
                .expect("golden byte count is not a number");
            let quoted = fields
                .next()
                .unwrap_or_else(|| panic!("golden row {name} has no description"));
            let description: String = serde_json::from_str(quoted)
                .unwrap_or_else(|error| panic!("golden row {name}: bad JSON ({error})"));
            assert_eq!(
                description.as_bytes().len(),
                bytes,
                "golden row {name} is truncated or re-encoded"
            );
            return description;
        }
        panic!("golden capture has no row for {name}");
    }

    /// Strip the Windows verbatim prefix for display without resolving filesystem aliases.
    fn plain(path: &Path) -> PathBuf {
        display_path(path)
    }

    /// The workspace's canonical root in display form.
    fn root_of(workspace: &Workspace) -> PathBuf {
        plain(workspace.root())
    }

    #[cfg(windows)]
    #[test]
    fn fixture_directory_identity_distinguishes_siblings_and_invalid_paths() {
        use std::os::windows::process::CommandExt;

        let scratch = crate::test_support::tempdir();
        let root = scratch.path();
        let name = "directory with spaces";
        let target = root.join(name);
        let sibling = root.join("other directory");
        let file = root.join("ordinary-file");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&sibling).unwrap();
        fs::write(&file, b"not a directory").unwrap();
        let link = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J", "junction", name])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(link.status.success(), "mklink /J: {link:?}");
        let short = Command::new("cmd.exe")
            .args(["/d", "/c"])
            .raw_arg(r#"for %I in ("directory with spaces") do @echo %~snxI"#)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(short.status.success(), "short name: {short:?}");
        // cmd returns the long leaf unchanged on volumes without 8.3 aliases.
        let leaf = std::str::from_utf8(&short.stdout).unwrap().trim();
        let expected = target.canonicalize().unwrap();
        assert_eq!(canonical_fixture_dir(&root.join(leaf)).unwrap(), expected);
        assert_eq!(
            canonical_fixture_dir(&root.join("junction")).unwrap(),
            expected
        );
        assert_ne!(canonical_fixture_dir(&sibling).unwrap(), expected);
        assert!(canonical_fixture_dir(&root.join("missing")).is_err());
        assert!(canonical_fixture_dir(&file).is_err());
    }

    /// `git init` a throwaway repository with one commit.
    ///
    /// The path is canonicalized once and stripped, because Windows
    /// `GetTempPath` hands tempfile an 8.3 short name (`ADMINI~1`) while
    /// `Path::canonicalize` hands back the long form — comparing the two would
    /// fail for reasons that have nothing to do with the worktree code. After
    /// this, `canonicalize` is idempotent and every path in the test agrees.
    fn repository() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = display_path(&dir.path().canonicalize().unwrap());
        let run = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(&path)
                .output()
                .expect("git must be on PATH (use the portable MinGit)");
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "t@example.invalid"]);
        run(&["config", "user.name", "Test"]);
        fs::write(path.join("tracked.txt"), "base\n").unwrap();
        run(&["add", "tracked.txt"]);
        run(&["commit", "-m", "initial"]);
        assert!(!path.to_string_lossy().starts_with(r"\\?\"), "{path:?}");
        (dir, path)
    }

    #[test]
    fn slug_validation_matches_the_legacy_regex_and_errors() {
        assert!(validate_worktree_slug("feature").is_ok());
        assert!(validate_worktree_slug("a.b_c-d").is_ok());
        assert!(validate_worktree_slug("asm/feature-1").is_ok());
        assert_eq!(
            validate_worktree_slug(&"x".repeat(65))
                .unwrap_err()
                .to_string(),
            "Invalid worktree name: must be 64 characters or fewer (got 65)"
        );
        assert_eq!(
            validate_worktree_slug("a/../b").unwrap_err().to_string(),
            "Invalid worktree name \"a/../b\": must not contain \".\" or \"..\" path segments"
        );
        assert_eq!(
            validate_worktree_slug("bad name").unwrap_err().to_string(),
            "Invalid worktree name \"bad name\": each \"/\"-separated segment must be non-empty and contain only letters, digits, dots, underscores, and dashes"
        );
        assert!(validate_worktree_slug("a//b").is_err(), "empty segment");
        assert!(validate_worktree_slug("/a").is_err(), "leading slash");
        assert!(validate_worktree_slug("a:evil").is_err(), "drive separator");
    }

    #[test]
    fn flattening_and_paths_follow_legacy() {
        assert_eq!(flatten_slug("asm/feature"), "asm+feature");
        assert_eq!(worktree_branch_name("asm/feature"), "worktree-asm+feature");
        assert_eq!(
            worktree_path_for(Path::new("/repo"), "a/b"),
            PathBuf::from("/repo/.claude/worktrees/a+b")
        );
    }

    #[test]
    fn create_worktree_adds_a_branch_at_head_and_resumes() {
        let (_dir, repo) = repository();
        let (path, branch, head, existed) = create_worktree(&repo, "feat").unwrap();
        assert!(!existed);
        assert_eq!(branch, "worktree-feat");
        assert_eq!(
            path,
            plain(&repo).join(".claude").join("worktrees").join("feat")
        );
        assert!(!path.to_string_lossy().starts_with(r"\\?\"), "{path:?}");
        assert!(path.join("tracked.txt").is_file());
        assert!(head.is_some(), "HEAD must be recorded for the clean check");
        let (path2, _, _, existed2) = create_worktree(&repo, "feat").unwrap();
        assert!(existed2, "a second call resumes the same worktree");
        assert_eq!(path2, path);
        assert!(create_worktree(&repo, "bad name").is_err());
    }

    #[test]
    fn create_worktree_reclaims_an_empty_leftover_but_never_foreign_content() {
        let (_dir, repo) = repository();
        let worktrees = plain(&repo).join(".claude").join("worktrees");
        let leftover = worktrees.join("leftover");
        fs::create_dir_all(&leftover).unwrap();
        let (path, _, head, existed) = create_worktree(&repo, "leftover").unwrap();
        assert!(!existed);
        assert!(head.is_some());
        assert_eq!(path, leftover);
        assert!(path.join(".git").exists());

        let foreign = worktrees.join("foreign");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join("keep.txt"), "user data\n").unwrap();
        let error = create_worktree(&repo, "foreign").unwrap_err().to_string();
        assert!(
            error.contains("already exists and is not a git worktree"),
            "{error}"
        );
        assert!(
            foreign.join("keep.txt").is_file(),
            "a non-empty directory must never be deleted"
        );
    }

    #[test]
    fn create_worktree_refuses_a_damaged_git_marker() {
        let (_dir, repo) = repository();
        let path = plain(&repo)
            .join(".claude")
            .join("worktrees")
            .join("damaged");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join(".git"), "gitdir: C:\\missing\\nowhere\n").unwrap();
        let error = create_worktree(&repo, "damaged").unwrap_err().to_string();
        assert!(error.contains("not a usable git worktree"), "{error}");
        assert!(
            path.join(".git").is_file(),
            "the damaged marker is left alone"
        );
    }

    #[test]
    fn a_slug_that_looks_like_an_option_is_still_a_plain_worktree() {
        let (_dir, repo) = repository();
        let (path, branch, _, existed) = create_worktree(&repo, "-rf").unwrap();
        assert!(!existed);
        assert_eq!(path.file_name().and_then(|name| name.to_str()), Some("-rf"));
        assert_eq!(branch, "worktree--rf");
        assert!(path.join(".git").exists());
        // `--` in add and remove keeps the value out of option parsing.
        remove_worktree(&plain(&repo), &path, true).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn count_worktree_changes_treats_a_non_sha_baseline_as_unknown() {
        let (_dir, repo) = repository();
        let (path, _, _, _) = create_worktree(&repo, "baseline").unwrap();
        assert_eq!(count_worktree_changes(&path, Some("--all")).unwrap(), None);
        assert_eq!(count_worktree_changes(&path, Some("abc")).unwrap(), None);
        let head = rev_parse_head(&path).expect("fresh worktree has HEAD");
        assert!(
            count_worktree_changes(&path, Some(&head))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn lock_contention_is_detected_but_real_failures_are_not_retried() {
        assert!(is_transient_git_lock(
            "fatal: Unable to create 'C:/repo/.git/index.lock': File exists."
        ));
        assert!(is_transient_git_lock(
            "fatal: Another git process seems to be running in this repository"
        ));
        assert!(is_transient_git_lock("error: could not lock config file"));
        assert!(!is_transient_git_lock(
            "fatal: 'C:/repo/x' is not a working tree"
        ));
    }

    #[test]
    fn concurrent_worktree_creation_in_one_repository_both_succeed() {
        let (_dir, repo) = repository();
        let first_repo = repo.clone();
        let second_repo = repo.clone();
        let first = std::thread::spawn(move || create_worktree(&first_repo, "concurrent-a"));
        let second = std::thread::spawn(move || create_worktree(&second_repo, "concurrent-b"));
        let first = first.join().unwrap().unwrap();
        let second = second.join().unwrap().unwrap();
        assert!(first.0.join(".git").exists(), "{:?}", first.0);
        assert!(second.0.join(".git").exists(), "{:?}", second.0);
        assert_ne!(first.1, second.1);
        remove_worktree(&plain(&repo), &first.0, true).unwrap();
        remove_worktree(&plain(&repo), &second.0, true).unwrap();
    }

    #[test]
    fn exit_remove_cleans_a_stale_registration_whose_directory_vanished() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter(&mut workspace, &mut session, &json!({"name": "stale"}), "x").unwrap();
        let worktree_path = PathBuf::from(session.clone().unwrap().worktree_path.clone());
        fs::remove_dir_all(&worktree_path).unwrap();
        assert!(!worktree_path.exists());

        let message = exit(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
        )
        .unwrap();
        assert!(message.contains("Exited and removed worktree"), "{message}");
        assert!(session.is_none());

        let listed = Command::new("git")
            .args(["branch", "--list"])
            .current_dir(plain(&repo))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&listed.stdout);
        assert!(
            !text.contains("worktree-stale"),
            "the stale branch registration must be pruned: {text}"
        );
    }

    #[test]
    fn exit_remove_refuses_a_forged_path_outside_the_managed_roots() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let outside = crate::test_support::tempdir();
        let victim = outside.path().join("victim");
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join("keep.txt"), "keep\n").unwrap();

        let mut session = Some(WorktreeSession {
            original_cwd: plain(&repo).to_string_lossy().into_owned(),
            worktree_path: victim.to_string_lossy().into_owned(),
            worktree_name: "forged".to_owned(),
            worktree_branch: Some("worktree-forged".to_owned()),
            original_branch: None,
            original_head_commit: None,
            repository: plain(&repo).to_string_lossy().into_owned(),
            tmux_session_name: None,
            hook_based: false,
            session_id: None,
        });
        let error = exit(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("Refusing to remove worktree outside"),
            "{error}"
        );
        assert!(victim.join("keep.txt").is_file());
        assert!(session.is_some(), "a refused removal keeps the session");
    }

    #[test]
    fn exit_remove_never_deletes_a_branch_it_did_not_derive() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter(
            &mut workspace,
            &mut session,
            &json!({"name": "branchguard"}),
            "x",
        )
        .unwrap();
        session.as_mut().unwrap().worktree_branch = Some("main".to_owned());
        let worktree_path = PathBuf::from(session.clone().unwrap().worktree_path.clone());

        exit(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
        )
        .unwrap();
        assert!(!worktree_path.exists());

        let listed = Command::new("git")
            .args(["branch", "--list"])
            .current_dir(plain(&repo))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&listed.stdout);
        assert!(
            text.contains("main"),
            "a forged record must not delete main: {text}"
        );
    }

    #[test]
    fn enter_switches_root_and_reports_the_legacy_message() {
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        let message = enter(
            &mut workspace,
            &mut session,
            &json!({"name": "mywork"}),
            "generated-slug",
        )
        .unwrap();
        let record = session.clone().expect("session recorded");
        assert_eq!(
            plain(workspace.root()),
            PathBuf::from(&record.worktree_path)
        );
        assert_eq!(
            message,
            format!(
                "Created worktree at {} on branch worktree-mywork. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
                record.worktree_path
            )
        );
        assert_eq!(record.original_cwd, plain(&repo).to_string_lossy());
        assert_eq!(record.worktree_name, "mywork");
        assert!(record.original_head_commit.is_some());
        assert_eq!(record.repository, plain(&repo).to_string_lossy());
        let error = enter(&mut workspace, &mut session, &json!({}), "x").unwrap_err();
        assert_eq!(error.to_string(), "Already in a worktree session");
    }

    #[test]
    fn enter_without_a_name_uses_the_fallback_slug() {
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter(
            &mut workspace,
            &mut session,
            &json!({}),
            "gleaming-brewing-comet",
        )
        .unwrap();
        assert_eq!(session.unwrap().worktree_name, "gleaming-brewing-comet");
    }

    #[test]
    fn enter_rejects_an_invalid_name_before_any_side_effect() {
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        let error = enter(
            &mut workspace,
            &mut session,
            &json!({"name": "a/../b"}),
            "x",
        )
        .unwrap_err();
        assert!(
            error.to_string().starts_with("Invalid worktree name "),
            "{error}"
        );
        assert!(session.is_none());
        assert!(
            !plain(&repo)
                .join(".claude")
                .join("worktrees")
                .join("a+..+b")
                .exists()
        );
        assert_eq!(plain(workspace.root()), plain(&repo));
    }

    #[test]
    fn enter_outside_a_repository_reports_the_legacy_error() {
        let dir = crate::test_support::tempdir();
        let inside = dir.path().join("not-a-repo");
        fs::create_dir_all(&inside).unwrap();
        // The fixture's whole premise is "outside every repository", so the root
        // must be chosen to guarantee it; a silent skip here would hide the day
        // the root drifts inside one (`test_support` fails loudly instead).
        assert!(
            find_git_root(&inside).is_none(),
            "the test root {} must be outside every repository for this fixture to mean anything",
            inside.display()
        );
        let mut workspace = Workspace::new(&inside, &[]).unwrap();
        let mut session = None;
        // The test-local `enter` passes `None` for the hook runner, i.e.
        // `hasWorktreeCreateHook() === false`, so this assertion describes the
        // port's git arm and not whatever this host has in
        // `~/.codeness/settings.json`.
        let error = enter(&mut workspace, &mut session, &json!({}), "x").unwrap_err();
        let text = error.to_string();
        assert_eq!(
            text,
            "Cannot create a worktree: not in a git repository and no WorktreeCreate hooks are configured. Configure WorktreeCreate/WorktreeRemove hooks in settings.json to use worktree isolation with other VCS systems."
        );
        assert!(session.is_none());
    }

    #[test]
    fn exit_without_a_session_is_a_refused_no_op() {
        // `ExitWorktree` chdirs on its success paths; hold the process cwd for
        // this test even when this arm refuses before the chdir.
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        let error = exit(&mut workspace, &mut session, &json!({"action": "keep"})).unwrap_err();
        let text = error.to_string();
        assert!(
            text.starts_with("No-op: there is no active EnterWorktree session to exit."),
            "{text}"
        );
        assert!(text.ends_with("No filesystem changes were made."));
        assert_eq!(plain(workspace.root()), plain(&repo));
    }

    #[test]
    fn exit_keep_leaves_the_worktree_and_restores_the_root() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter(&mut workspace, &mut session, &json!({"name": "kept"}), "x").unwrap();
        let worktree_path = session.clone().unwrap().worktree_path.clone();
        let message = exit(&mut workspace, &mut session, &json!({"action": "keep"})).unwrap();
        assert!(session.is_none(), "exiting clears the session");
        assert_eq!(root_of(&workspace), repo);
        assert!(Path::new(&worktree_path).is_dir(), "keep must not delete");
        assert_eq!(
            message,
            format!(
                "Exited worktree. Your work is preserved at {worktree_path} on branch worktree-kept. Session is now back in {}.",
                plain(&repo).to_string_lossy()
            )
        );
        // EnterWorktree can run again after an exit (legacy's documented behaviour).
        enter(&mut workspace, &mut session, &json!({"name": "kept"}), "x").unwrap();
        assert!(session.is_some());
    }

    #[test]
    fn exit_remove_of_a_clean_worktree_deletes_it() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter(&mut workspace, &mut session, &json!({"name": "clean"}), "x").unwrap();
        let worktree_path = PathBuf::from(session.clone().unwrap().worktree_path.clone());
        let original_cwd = session.clone().unwrap().original_cwd.clone();
        let message = exit(&mut workspace, &mut session, &json!({"action": "remove"})).unwrap();
        assert!(!worktree_path.exists(), "{worktree_path:?} still there");
        assert_eq!(plain(workspace.root()), plain(&repo));
        assert!(session.is_none());
        assert_eq!(
            message,
            format!(
                "Exited and removed worktree at {}. Session is now back in {original_cwd}.",
                worktree_path.to_string_lossy()
            )
        );
        // The branch it created is gone with the worktree registration.
        let listed = Command::new("git")
            .args(["worktree", "list", "--porcelain"])
            .current_dir(plain(&repo))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&listed.stdout).into_owned();
        assert!(
            !text.contains(&worktree_path.to_string_lossy().into_owned()),
            "{text}"
        );
    }

    #[test]
    fn exit_remove_refuses_dirty_work_without_discard() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter(&mut workspace, &mut session, &json!({"name": "dirty"}), "x").unwrap();
        let worktree_path = PathBuf::from(session.clone().unwrap().worktree_path.clone());
        fs::write(worktree_path.join("untracked.txt"), "work\n").unwrap();
        let error = exit(&mut workspace, &mut session, &json!({"action": "remove"}))
            .unwrap_err()
            .to_string();
        // Legacy appends "on <branch>" only to the commit count; uncommitted
        // files carry no branch suffix.
        assert_eq!(
            error,
            "Worktree has 1 uncommitted file. Removing will discard this work permanently. Confirm with the user, then re-invoke with discard_changes: true — or use action: \"keep\" to preserve the worktree."
        );
        assert!(session.is_some(), "a refusal must keep the session");
        assert_eq!(plain(workspace.root()), worktree_path.as_path());
        assert!(worktree_path.exists());
        let message = exit(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
        )
        .unwrap();
        assert!(
            message.contains("Discarded 1 uncommitted file."),
            "{message}"
        );
        assert!(!worktree_path.exists());
        assert_eq!(plain(workspace.root()), plain(&repo));
    }

    #[test]
    fn unmerged_commits_are_counted_and_pluralised() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter(&mut workspace, &mut session, &json!({"name": "ahead"}), "x").unwrap();
        let worktree_path = PathBuf::from(session.clone().unwrap().worktree_path.clone());
        let commit = |path: &Path, name: &str| {
            fs::write(path.join(name), format!("{name}\n")).unwrap();
            for args in [vec!["add", "-A"], vec!["commit", "-m", name]] {
                let output = Command::new("git")
                    .args(&args)
                    .current_dir(path)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{args:?}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        };
        commit(&worktree_path, "one.txt");
        commit(&worktree_path, "two.txt");
        let counted = count_worktree_changes(
            &worktree_path,
            session.clone().unwrap().original_head_commit.as_deref(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(counted, (0, 2));
        let error = exit(&mut workspace, &mut session, &json!({"action": "remove"}))
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("Worktree has 2 commits on worktree-ahead."),
            "{error}"
        );
        assert!(error.contains("Removing will discard this work permanently."));
        let message = exit(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
        )
        .unwrap();
        assert!(message.contains("Discarded 2 commits."), "{message}");
    }

    #[test]
    fn unknown_state_fails_closed_but_keep_still_works() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter(
            &mut workspace,
            &mut session,
            &json!({"name": "nobaseline"}),
            "x",
        )
        .unwrap();
        // The hook-based-VCS case: git is visible but there is no baseline.
        session.as_mut().unwrap().original_head_commit = None;
        let error = exit(&mut workspace, &mut session, &json!({"action": "remove"}))
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("Could not verify worktree state at "),
            "{error}"
        );
        assert!(error.contains("Refusing to remove without explicit confirmation."));
        let keep = exit(&mut workspace, &mut session, &json!({"action": "keep"})).unwrap();
        assert!(keep.starts_with("Exited worktree."), "{keep}");
        assert!(session.is_none());
    }

    #[test]
    fn input_validation_is_strict() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        let error = exit(
            &mut workspace,
            &mut session,
            &json!({"action": "keep", "extra": 1}),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("must contain only action, discard_changes"),
            "{error}"
        );
        assert!(
            exit(&mut workspace, &mut session, &json!({})).is_err(),
            "action required"
        );
        let error = enter(&mut workspace, &mut session, &json!({"nope": 1}), "x").unwrap_err();
        assert!(
            error.to_string().contains("must contain only name"),
            "{error}"
        );
        assert!(session.is_none());
    }

    #[test]
    fn definitions_keep_the_legacy_schemas() {
        let definitions = definitions();
        assert_eq!(definitions.len(), 2);
        assert_eq!(definitions[0].name, "EnterWorktree");
        assert_eq!(
            definitions[0].description,
            // Was the 91-byte `description()`-getter abbreviation. Retargeted to
            // legacy's captured `prompt()` text (1337 bytes) — read from the golden,
            // NOT from ENTER_WORKTREE_DESCRIPTION, so the capture stays the thing
            // under test instead of the constant restating itself.
            legacy_wire_text("EnterWorktree"),
            "EnterWorktree must advertise legacy's wire prompt byte-for-byte"
        );
        let enter = &definitions[0].input_schema;
        assert_eq!(enter["properties"]["name"]["type"], "string");
        assert_eq!(enter["additionalProperties"], false);
        assert!(
            enter.get("required").is_none(),
            "legacy omits `required` entirely when every property is optional              (`zodToJsonSchema`); writing `[]` changes the contract"
        );
        let exit = &definitions[1].input_schema;
        assert_eq!(definitions[1].name, "ExitWorktree");
        assert_eq!(
            definitions[1].description,
            // Was the 93-byte `description()`-getter abbreviation. Retargeted to
            // legacy's captured `prompt()` text (1929 bytes), which carries the
            // `action: keep|remove` semantics and the `discard_changes` refusal rule
            // the abbreviation omitted. Golden, not constant — same reason as above.
            legacy_wire_text("ExitWorktree"),
            "ExitWorktree must advertise legacy's wire prompt byte-for-byte"
        );
        assert_eq!(
            exit["properties"]["action"]["enum"],
            json!(["keep", "remove"])
        );
        assert_eq!(exit["properties"]["discard_changes"]["type"], "boolean");
        assert_eq!(exit["required"], json!(["action"]));
        assert_eq!(exit["additionalProperties"], false);
    }

    #[test]
    fn git_root_walk_finds_the_repository_from_any_depth() {
        let (_dir, repo) = repository();
        let nested = repo.join("a").join("b");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(find_git_root(&nested).unwrap(), repo);
        assert_eq!(find_git_root(&repo).unwrap(), repo);
        // Inside a created worktree `.git` is a file, so it still resolves.
        let (worktree, _, _, _) = create_worktree(&repo, "walk").unwrap();
        assert!(worktree.join(".git").exists());
        assert_eq!(find_git_root(&worktree).unwrap(), worktree);
    }

    #[test]
    fn session_json_exposes_the_legacy_output_fields() {
        let session = WorktreeSession {
            original_cwd: "C:\\repo".into(),
            worktree_path: "C:\\repo\\.claude\\worktrees\\feat".into(),
            worktree_name: "feat".into(),
            worktree_branch: Some("worktree-feat".into()),
            original_branch: Some("main".into()),
            original_head_commit: Some("abc".into()),
            repository: "C:\\repo".into(),
            tmux_session_name: None,
            hook_based: false,
            session_id: None,
        };
        let json = session.to_json();
        assert_eq!(json["worktreePath"], session.worktree_path.as_str());
        assert_eq!(json["worktreeBranch"], "worktree-feat");
        assert_eq!(json["tmuxSessionName"], Value::Null);
        assert!(
            serde_json::to_string(&json)
                .unwrap()
                .contains("worktree-feat")
        );
    }

    /// `enter` with the hook arm forced OFF — legacy's
    /// `hasWorktreeCreateHook() === false`.
    ///
    /// The production `enter` resolves the `WorktreeCreate` hooks from the
    /// process settings chain (`src/utils/worktree.ts:715`), so a test that
    /// means "take the git arm" must say so instead of inheriting whatever this
    /// host has in `~/.codeness/settings.json`. Passing `None` is the exact
    /// no-hook shape `createWorktreeForSession` branches on, so every assertion
    /// below still describes the production git arm.
    fn enter(
        workspace: &mut Workspace,
        session: &mut Option<WorktreeSession>,
        input: &Value,
        name_fallback: &str,
    ) -> Result<String> {
        enter_with_hooks(workspace, session, input, name_fallback, None)
    }

    /// An executor rooted at `root` whose file-backed session state lives under
    /// `config_home`, so no fixture can read or write the operator's home
    /// (lane brief rule 6). Every queue test drives a real tool call through
    /// [`LocalTools`], never `enter`/`exit` directly: the queue is what the host
    /// applies to the `Session`, so calling the free functions would leave the
    /// part under test untested.
    fn executor(root: &Path, config_home: &Path) -> LocalTools {
        LocalTools::new_with_config_home(root, &[], config_home).unwrap()
    }

    fn worktree_call(id: &str, name: &str, input: Value) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            input,
        }
    }

    #[test]
    fn enter_worktree_queues_the_session_record() {
        let (_dir, repo) = repository();
        let home = tempfile::tempdir().unwrap();
        let mut tools = executor(&repo, home.path());

        let result = tools.execute_with_cancel(
            &worktree_call("t1", ENTER_WORKTREE_TOOL_NAME, json!({"name": "feat"})),
            || false,
        );
        assert!(result.is_success(), "{}", result.content);

        let change = tools
            .take_worktree_change()
            .expect("a successful enter is queued for the host");
        let record = match change {
            WorktreeStateChange::Entered(record) => record,
            other => panic!("a successful enter must queue `Entered`: {other:?}"),
        };
        assert_eq!(record.worktree_name, "feat");
        assert_eq!(record.original_cwd, plain(&repo).to_string_lossy());
        assert_eq!(
            PathBuf::from(&record.worktree_path),
            plain(&repo).join(".claude").join("worktrees").join("feat")
        );
        assert!(record.original_head_commit.is_some());
        assert_eq!(record.worktree_branch.as_deref(), Some("worktree-feat"));
        // The record the host would persist is the one the executor holds.
        assert_eq!(tools.worktree_session(), Some(&record));
        // One-call lifetime: the drain empties the slot.
        assert_eq!(tools.take_worktree_change(), None);
    }

    #[test]
    fn exit_worktree_queues_the_exit_with_the_original_cwd() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let home = tempfile::tempdir().unwrap();
        let mut tools = executor(&repo, home.path());
        let result = tools.execute_with_cancel(
            &worktree_call("t1", ENTER_WORKTREE_TOOL_NAME, json!({"name": "gone"})),
            || false,
        );
        assert!(result.is_success(), "{}", result.content);
        // The host drains after every call; do the same so the exit's own
        // change cannot be confused with the enter's.
        let worktree_path = match tools.take_worktree_change() {
            Some(WorktreeStateChange::Entered(record)) => PathBuf::from(record.worktree_path),
            other => panic!("the enter must queue `Entered`: {other:?}"),
        };

        let result = tools.execute_with_cancel(
            &worktree_call("t2", EXIT_WORKTREE_TOOL_NAME, json!({"action": "keep"})),
            || false,
        );
        assert!(result.is_success(), "{}", result.content);

        // `saveWorktreeState(null)` (`ExitWorktreeTool.ts:142`) needs the
        // directory to return to, which the host writes to `metadata.cwd`.
        assert_eq!(
            tools.take_worktree_change(),
            Some(WorktreeStateChange::Exited {
                original_cwd: plain(&repo).to_string_lossy().into_owned(),
            })
        );
        assert!(tools.worktree_session().is_none());
        // `keep` leaves the directory on disk; only the session record went.
        assert!(worktree_path.is_dir(), "{worktree_path:?} was deleted");
    }

    #[test]
    fn a_failed_worktree_call_queues_nothing() {
        // The successful exit arm chdirs to `original_cwd`.
        let _process = crate::test_support::CwdGuard::hold();
        let home = tempfile::tempdir().unwrap();

        // Outside every repository `enter` bails, so nothing may be queued.
        let outside = crate::test_support::tempdir();
        let inside = outside.path().join("not-a-repo");
        fs::create_dir_all(&inside).unwrap();
        assert!(
            find_git_root(&inside).is_none(),
            "the fixture's premise is that {} is outside every repository",
            inside.display()
        );
        let mut tools = executor(&inside, home.path());
        let result = tools.execute_with_cancel(
            &worktree_call("t1", ENTER_WORKTREE_TOOL_NAME, json!({"name": "x"})),
            || false,
        );
        assert!(!result.is_success());
        assert_eq!(tools.take_worktree_change(), None);
        assert!(tools.worktree_session().is_none());

        let (_dir, repo) = repository();
        let mut tools = executor(&repo, home.path());

        // No active session: `exit` refuses the no-op.
        let result = tools.execute_with_cancel(
            &worktree_call("t2", EXIT_WORKTREE_TOOL_NAME, json!({"action": "keep"})),
            || false,
        );
        assert!(!result.is_success());
        assert_eq!(tools.take_worktree_change(), None);

        // A second enter while one is active is refused too, and the refusal
        // must not leave the *previous* call's change waiting to be applied.
        let result = tools.execute_with_cancel(
            &worktree_call("t3", ENTER_WORKTREE_TOOL_NAME, json!({"name": "dirty"})),
            || false,
        );
        assert!(result.is_success(), "{}", result.content);
        let entered = tools.take_worktree_change();
        assert!(matches!(entered, Some(WorktreeStateChange::Entered(_))));
        let result = tools.execute_with_cancel(
            &worktree_call("t4", ENTER_WORKTREE_TOOL_NAME, json!({"name": "again"})),
            || false,
        );
        assert!(!result.is_success());
        assert_eq!(
            tools.take_worktree_change(),
            None,
            "a refused call must not queue the earlier call's change"
        );

        // A refused `remove` (dirty worktree, no `discard_changes`) mutates
        // nothing, so it cannot claim the session left the worktree.
        let worktree_path = PathBuf::from(
            tools
                .worktree_session()
                .expect("a refusal must keep the session")
                .worktree_path
                .clone(),
        );
        fs::write(worktree_path.join("untracked.txt"), "work\n").unwrap();
        let result = tools.execute_with_cancel(
            &worktree_call("t5", EXIT_WORKTREE_TOOL_NAME, json!({"action": "remove"})),
            || false,
        );
        assert!(!result.is_success());
        assert_eq!(tools.take_worktree_change(), None);
        assert!(tools.worktree_session().is_some());
        assert!(worktree_path.is_dir());
    }

    /// The record a `--worktree` launch owns at startup, built the way the
    /// startup path builds it: `lifecycle::create_git_worktree_with_origin`
    /// creates the directory and branch *and* captures the launch state, and
    /// the session record carries the launch directory as `original_cwd`
    /// (`src/utils/worktree.ts:708-762`).
    ///
    /// The capture is taken from `lifecycle` rather than re-probed here on
    /// purpose: the point of these tests is that the record the startup path
    /// hands the tool layer carries the same baseline `ExitWorktree` counts
    /// against (`ExitWorktreeTool.ts:94-108`). A helper that probed git itself
    /// would keep passing even if the production capture regressed.
    ///
    /// `with_baseline: false` blanks the capture to reproduce the shape that
    /// still arrives from a legacy transcript or a hook-based worktree
    /// (`worktree.ts:525-532` never sets `originalHeadCommit`), so the
    /// fail-closed refusal stays covered.
    fn fresh_worktree_record(
        repo: &Path,
        name: &str,
        with_baseline: bool,
    ) -> (
        crate::lifecycle::GitWorktree,
        crate::session::PersistedWorktreeSession,
    ) {
        let (worktree, origin) =
            crate::lifecycle::create_git_worktree_with_origin(repo, name).unwrap();
        assert!(worktree.created, "{name} must be created, not resumed");
        assert!(
            origin.original_head_commit.is_some(),
            "the production capture must supply a baseline for a fresh worktree"
        );
        let record = crate::session::PersistedWorktreeSession {
            original_cwd: repo.to_string_lossy().into_owned(),
            worktree_path: worktree.path.to_string_lossy().into_owned(),
            worktree_name: name.to_owned(),
            worktree_branch: Some(worktree.branch.clone()),
            original_branch: origin.original_branch,
            original_head_commit: if with_baseline {
                origin.original_head_commit
            } else {
                None
            },
            session_id: "fresh-session".to_owned(),
            tmux_session_name: None,
            hook_based: false,
        };
        (worktree, record)
    }

    #[test]
    fn from_persisted_derives_the_repository_and_falls_back_to_the_original_cwd() {
        let (_dir, repo) = repository();
        // A repository root and a directory inside it both resolve to the root
        // git resolves from `cwd` (`src/utils/worktree.ts:845` uses
        // `originalCwd` unmodified).
        let nested = repo.join("a").join("b");
        fs::create_dir_all(&nested).unwrap();
        for (original, expected) in [(&repo, &repo), (&nested, &repo)] {
            let record = crate::session::PersistedWorktreeSession {
                original_cwd: original.to_string_lossy().into_owned(),
                worktree_path: repo
                    .join(".claude")
                    .join("worktrees")
                    .join("feat")
                    .to_string_lossy()
                    .into_owned(),
                worktree_name: "feat".to_owned(),
                worktree_branch: Some("worktree-feat".to_owned()),
                original_head_commit: Some("abc".to_owned()),
                tmux_session_name: None,
                ..Default::default()
            };
            let session = WorktreeSession::from_persisted(&record);
            assert_eq!(session.original_cwd, record.original_cwd);
            assert_eq!(session.worktree_path, record.worktree_path);
            assert_eq!(session.worktree_name, "feat");
            assert_eq!(session.worktree_branch.as_deref(), Some("worktree-feat"));
            assert_eq!(session.original_head_commit.as_deref(), Some("abc"));
            assert_eq!(session.tmux_session_name, None);
            assert_eq!(PathBuf::from(&session.repository), plain(expected));
        }

        // A launch directory outside every repository has nothing to derive
        // from: the recorded path stays the cwd the eventual `git worktree
        // remove` will try, so a failure names the directory the session came
        // from instead of some unrelated root.
        let outside_root = crate::test_support::tempdir();
        let gone = outside_root.path().join("launch-dir");
        fs::create_dir_all(&gone).unwrap();
        assert!(
            find_git_root(&gone).is_none(),
            "the fixture's premise is that {} is outside every repository",
            gone.display()
        );
        let record = crate::session::PersistedWorktreeSession {
            original_cwd: gone.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let session = WorktreeSession::from_persisted(&record);
        assert_eq!(PathBuf::from(&session.repository), gone);

        // `to_persisted` and `from_persisted` are inverses for the git arm: the
        // only fields one drops (`repository`) is re-derived, and the ones the
        // session never stored stay unset.
        let original = WorktreeSession {
            original_cwd: repo.to_string_lossy().into_owned(),
            worktree_path: repo
                .join(".claude")
                .join("worktrees")
                .join("round")
                .to_string_lossy()
                .into_owned(),
            worktree_name: "round".to_owned(),
            worktree_branch: Some("worktree-round".to_owned()),
            original_branch: Some("round-base".to_owned()),
            original_head_commit: Some("deadbeef".to_owned()),
            repository: repo.to_string_lossy().into_owned(),
            tmux_session_name: Some("repo_worktree-round".to_owned()),
            hook_based: true,
            // The creator's id, not the writer's: `to_persisted("session-1")`
            // below must keep THIS value (`sessionStorage.ts:2949`).
            session_id: Some("creator".to_owned()),
        };
        let persisted = original.to_persisted("session-1");
        // The flag travels both ways: `saveWorktreeState` copies
        // `worktreeSession.hookBased` verbatim (`sessionStorage.ts:2946`), so a
        // round trip through the transcript must not silently reset it to the
        // git arm.
        assert!(
            persisted.hook_based,
            "to_persisted dropped `hookBased`; a re-written hook-based record would \
             take the git removal arm"
        );
        let restored = WorktreeSession::from_persisted(&persisted);
        assert!(restored.hook_based, "from_persisted dropped `hook_based`");
        assert_eq!(restored, original);
        // The record's own id wins over the writer's: `saveWorktreeState` copies
        // `worktreeSession.sessionId` (`sessionStorage.ts:2949`), which
        // `createWorktreeForSession` stamped once (`worktree.ts:725`, `:763`).
        assert_eq!(
            persisted.session_id, "creator",
            "to_persisted restamped the record with the WRITING session's id"
        );
    }

    #[test]
    fn a_record_without_a_session_id_takes_the_writer_as_a_fallback() {
        // The only case the fallback exists for: a record whose creator id is
        // unknown (a legacy transcript with no `sessionId`, or a hand-built one).
        let record = WorktreeSession {
            original_cwd: "C:\\repo".into(),
            worktree_path: "C:\\repo\\.claude\\worktrees\\fallback".into(),
            worktree_name: "fallback".into(),
            worktree_branch: None,
            original_branch: None,
            original_head_commit: None,
            repository: "C:\\repo".into(),
            tmux_session_name: None,
            hook_based: false,
            session_id: None,
        };
        assert_eq!(record.to_persisted("writer").session_id, "writer");

        // An empty `sessionId` in a transcript is legacy's "no id", and it must
        // stay unknown rather than become an empty-string creator that the next
        // write would persist verbatim.
        let parsed =
            crate::session::PersistedWorktreeSession::from_transcript_value(Some(&json!({
                "originalCwd": "C:\\repo",
                "worktreePath": "C:\\repo\\wt",
                "worktreeName": "wt",
                "sessionId": ""
            })))
            .expect("a transcript row");
        assert_eq!(
            WorktreeSession::from_persisted(&parsed).session_id,
            None,
            "an empty sessionId must not become a creator id"
        );
        assert_eq!(
            WorktreeSession::from_persisted(&parsed)
                .to_persisted("writer")
                .session_id,
            "writer"
        );
    }

    #[test]
    fn a_fresh_worktree_seed_makes_exit_worktree_keep_work() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let home = tempfile::tempdir().unwrap();
        let (worktree, record) = fresh_worktree_record(&repo, "seedkeep", true);
        // The workspace root is the worktree, exactly what startup's
        // `switch_root(&cwd)` leaves after the launch chdir.
        let mut tools = executor(&worktree.path, home.path());

        // Premise: the root is inside a real worktree, and without a seed the
        // tool layer still refuses — the refusal is driven by the record, not
        // by where the process stands.
        let refused = tools.execute_with_cancel(
            &worktree_call("t0", EXIT_WORKTREE_TOOL_NAME, json!({"action": "keep"})),
            || false,
        );
        assert!(!refused.is_success(), "{}", refused.content);
        assert!(
            refused.content.starts_with(
                "<tool_use_error>No-op: there is no active EnterWorktree session to exit."
            ),
            "{}",
            refused.content
        );

        tools.set_worktree_session(WorktreeSession::from_persisted(&record));
        // Seeding writes the tool-level record only: the session already holds
        // the same value, so there is nothing for the host to apply.
        assert_eq!(
            tools.take_worktree_change(),
            None,
            "seeding must not queue a session write"
        );
        let seeded = tools
            .worktree_session()
            .expect("the seed is the tool-level record")
            .clone();
        assert_eq!(seeded.original_cwd, record.original_cwd);
        assert_eq!(seeded.worktree_path, record.worktree_path);
        assert_eq!(seeded.worktree_name, record.worktree_name);
        assert_eq!(seeded.worktree_branch, record.worktree_branch);
        assert_eq!(seeded.original_branch, record.original_branch);
        assert_eq!(seeded.original_head_commit, record.original_head_commit);
        assert_eq!(PathBuf::from(&seeded.repository), plain(&repo));

        let result = tools.execute_with_cancel(
            &worktree_call("t1", EXIT_WORKTREE_TOOL_NAME, json!({"action": "keep"})),
            || false,
        );
        assert!(result.is_success(), "{}", result.content);
        assert!(
            result
                .content
                .starts_with("Exited worktree. Your work is preserved at "),
            "{}",
            result.content
        );
        assert_eq!(
            tools.take_worktree_change(),
            Some(WorktreeStateChange::Exited {
                original_cwd: record.original_cwd.clone(),
            })
        );
        assert!(tools.worktree_session().is_none());
        assert_eq!(plain(tools.workspace().root()), repo);
        assert!(worktree.path.is_dir(), "keep must not delete the worktree");
    }

    /// DISCRIMINATES: an attached launch `HEAD` is recorded as a branch *name*
    /// plus the commit it pointed at, and the branch is the launch checkout's,
    /// not the `worktree-<slug>` branch the same record carries.
    ///
    /// Legacy fills both fields at creation: `originalBranch` from `getBranch()`
    /// read before anything is created (`src/utils/worktree.ts:739`) and
    /// `originalHeadCommit` from `getOrCreateWorktree`'s `headCommit`
    /// (`:742`, `:762`).
    #[test]
    fn enter_records_the_launch_branch_and_commit_of_an_attached_head() {
        let (_dir, repo) = repository();
        let launch_branch = crate::session::current_git_branch(&repo).expect("attached HEAD");
        let launch_head = rev_parse_head(&repo).expect("one commit exists");
        assert_eq!(launch_branch, "main", "the fixture inits on `main`");

        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter(
            &mut workspace,
            &mut session,
            &json!({"name": "attached"}),
            "x",
        )
        .unwrap();
        let record = session.expect("session recorded");

        assert_eq!(record.original_branch.as_deref(), Some("main"));
        assert_eq!(
            record.original_head_commit.as_deref(),
            Some(launch_head.as_str())
        );
        assert_eq!(record.worktree_branch.as_deref(), Some("worktree-attached"));
        assert_ne!(
            record.original_branch, record.worktree_branch,
            "the branch it branched from is not the branch it created"
        );
        // The captured commit really is the new worktree's baseline, which is
        // what `countWorktreeChanges` counts unmerged commits against
        // (`ExitWorktreeTool.ts:100-110`).
        assert_eq!(
            rev_parse_head(Path::new(&record.worktree_path)).as_deref(),
            Some(launch_head.as_str())
        );
        // And it survives the transcript round trip that `--resume` reads back.
        let persisted = record.to_persisted("session-1");
        assert_eq!(persisted.original_branch.as_deref(), Some("main"));
        assert_eq!(
            persisted.original_head_commit.as_deref(),
            Some(launch_head.as_str())
        );
    }

    /// A detached launch `HEAD` has no branch name.
    ///
    /// Legacy answers this with a sentinel, not with an absent field:
    /// `getBranch()` is `getCachedBranch()` (`src/utils/git.ts:261-263`) ->
    /// `computeBranch` (`src/utils/git/gitFilesystem.ts:500-510`), which returns
    /// `'HEAD'` for `head.type === 'detached'` and also for "not a repository"
    /// and "unreadable HEAD". That sentinel is a placeholder, not a branch this
    /// repository has, so it is not persisted: the record field is
    /// `Option<String>` and stays `None`. The commit is still captured, because
    /// `readGitHead` does resolve the detached SHA (`:179`) and
    /// `rev-parse HEAD` succeeds either way.
    #[test]
    fn a_detached_launch_head_records_no_branch_but_keeps_the_commit() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let detached = Command::new("git")
            .args(["checkout", "--detach"])
            .current_dir(&repo)
            .output()
            .expect("git must be on PATH (use the portable MinGit)");
        assert!(
            detached.status.success(),
            "{}",
            String::from_utf8_lossy(&detached.stderr)
        );
        // Premise: git itself reports the sentinel legacy would hand back.
        let symbolic = Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&symbolic.stdout).trim(), "HEAD");
        let head = rev_parse_head(&repo).expect("a detached HEAD still names a commit");

        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter(
            &mut workspace,
            &mut session,
            &json!({"name": "detached"}),
            "x",
        )
        .unwrap();
        let record = session.expect("session recorded");

        assert_eq!(record.original_branch, None);
        assert_eq!(record.original_head_commit.as_deref(), Some(head.as_str()));
        // `remove` still works: the baseline, not the branch name, is what the
        // safety gate needs. The executor is rooted inside the worktree, which
        // is where `enter` left the workspace.
        let worktree_path = PathBuf::from(&record.worktree_path);
        let home = tempfile::tempdir().unwrap();
        let mut tools = executor(&worktree_path, home.path());
        tools.set_worktree_session(record.clone());
        let removed = tools.execute_with_cancel(
            &worktree_call("t1", EXIT_WORKTREE_TOOL_NAME, json!({"action": "remove"})),
            || false,
        );
        assert!(removed.is_success(), "{}", removed.content);
    }

    /// A directory outside every repository cannot be probed at all. Legacy's
    /// `computeBranch` answers the `'HEAD'` sentinel there too
    /// (`gitFilesystem.ts:501-508`: `resolveGitDir` returns `null` -> `'HEAD'`),
    /// so the port must answer `None` rather than panic or invent a name; the
    /// commit probe is equally silent.
    ///
    /// This is the documented fallback the record type exists for
    /// (`WorktreeOrigin`, `rust/lifecycle.rs:1952-1955`): "Both are `None` when
    /// the probe failed. Nothing is guessed".
    #[test]
    fn a_non_repository_directory_yields_no_capture_and_does_not_panic() {
        let outside = crate::test_support::tempdir();
        let plain_dir = outside.path().join("not-a-repo");
        fs::create_dir_all(&plain_dir).unwrap();
        // The fixture's whole premise, asserted so a drifting temp root cannot
        // silently make this test meaningless.
        assert!(
            find_git_root(&plain_dir).is_none(),
            "{} must be outside every repository",
            plain_dir.display()
        );

        assert_eq!(crate::session::current_git_branch(&plain_dir), None);
        assert_eq!(rev_parse_head(&plain_dir), None);
        // A path that does not exist is the same silent answer, not an error.
        assert_eq!(rev_parse_head(&plain_dir.join("missing")), None);
        assert_eq!(
            crate::session::current_git_branch(&plain_dir.join("missing")),
            None
        );

        // An empty repository with no commit has no SHA to record. Both probes
        // are silent there, and the branch probe's answer is measured, not
        // assumed: `git rev-parse --abbrev-ref HEAD` exits 128 on an unborn
        // `HEAD` ("ambiguous argument 'HEAD'"), so `current_git_branch` returns
        // `None`. Legacy's `computeBranch` (`gitFilesystem.ts:500-510`) reads
        // `.git/HEAD` directly and *would* answer the pending branch name there
        // — a real divergence, recorded in the lane report rather than papered
        // over, and not reachable from `createWorktreeForSession` because
        // `git worktree add ... HEAD` needs a commit to branch from anyway.
        let unborn = crate::test_support::tempdir();
        let init = Command::new("git")
            .arg("init")
            .current_dir(unborn.path())
            .output()
            .unwrap();
        assert!(init.status.success());
        assert_eq!(rev_parse_head(unborn.path()), None);
        assert_eq!(
            crate::session::current_git_branch(unborn.path()),
            None,
            "`rev-parse --abbrev-ref HEAD` fails on an unborn HEAD"
        );

        // The record built from such a probe round-trips without inventing
        // anything, and `to_persisted` does not resurrect a sentinel.
        let record = WorktreeSession {
            original_cwd: plain_dir.to_string_lossy().into_owned(),
            worktree_path: plain_dir
                .join(".claude/worktrees/none")
                .to_string_lossy()
                .into_owned(),
            worktree_name: "none".to_owned(),
            worktree_branch: None,
            original_branch: None,
            original_head_commit: None,
            repository: plain_dir.to_string_lossy().into_owned(),
            tmux_session_name: None,
            hook_based: false,
            session_id: None,
        };
        let persisted = record.to_persisted("session-1");
        assert_eq!(persisted.original_branch, None);
        assert_eq!(persisted.original_head_commit, None);
        // The record had no creator id, so the writer supplies one and the
        // round trip then carries it (see `WorktreeSession::session_id`).
        // The equality below is against the *stamped* record, not `record`:
        // legacy can never persist a record without an id —
        // `saveWorktreeState` copies `worktreeSession.sessionId` verbatim
        // (`src/utils/sessionStorage.ts:2949`), and `createWorktreeForSession`
        // always fills it (`src/utils/worktree.ts:725` on the hook arm, `:763`
        // on the git arm) — so a record that reaches persistence with `None`
        // leaves with the writer's id. Every other field must survive the round
        // trip unchanged; demanding `session_id == None` back would require the
        // persistence step to invent an emptiness legacy does not have.
        assert_eq!(persisted.session_id, "session-1");
        let mut stamped = record.clone();
        stamped.session_id = Some("session-1".to_owned());
        assert_eq!(WorktreeSession::from_persisted(&persisted), stamped);
    }

    #[test]
    fn a_fresh_worktree_seed_makes_exit_worktree_remove_work() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let home = tempfile::tempdir().unwrap();
        let (worktree, record) = fresh_worktree_record(&repo, "seeddrop", true);
        let mut tools = executor(&worktree.path, home.path());
        tools.set_worktree_session(WorktreeSession::from_persisted(&record));

        // A pristine worktree with a real baseline passes the safety gate, so
        // `remove` deletes it without `discard_changes`.
        let result = tools.execute_with_cancel(
            &worktree_call("t1", EXIT_WORKTREE_TOOL_NAME, json!({"action": "remove"})),
            || false,
        );
        assert!(result.is_success(), "{}", result.content);
        assert!(
            result
                .content
                .starts_with("Exited and removed worktree at "),
            "{}",
            result.content
        );
        assert!(!worktree.path.exists(), "remove must delete the directory");
        assert_eq!(plain(tools.workspace().root()), repo);
        assert_eq!(
            tools.take_worktree_change(),
            Some(WorktreeStateChange::Exited {
                original_cwd: record.original_cwd.clone(),
            })
        );
    }

    #[test]
    fn a_seed_without_a_baseline_refuses_remove_and_still_keeps() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let home = tempfile::tempdir().unwrap();
        let (worktree, record) = fresh_worktree_record(&repo, "seednobase", false);
        // The blanked baseline is synthetic, not what the startup path writes:
        // `create_git_worktree_with_origin` captures `originalHeadCommit` for
        // every fresh worktree (`src/utils/worktree.ts:742-762`), and
        // `seeddrop` proves `remove` succeeds on that record. This test pins
        // the *other* half — a record that genuinely has no baseline, which
        // still arrives from a legacy transcript or a hook-based worktree
        // (`worktree.ts:525-532`) — so the two cases cannot be conflated.
        assert_eq!(
            record.original_head_commit, None,
            "the fixture blanks the baseline on purpose"
        );
        let mut tools = executor(&worktree.path, home.path());
        tools.set_worktree_session(WorktreeSession::from_persisted(&record));

        // `countWorktreeChanges` answers null without a baseline, and the
        // safety gate treats null as unsafe (`ExitWorktreeTool.ts:76-77,94-98`):
        // the record is now reachable, but a removal still cannot be proven
        // clean, so it refuses and changes nothing.
        let refused = tools.execute_with_cancel(
            &worktree_call("t1", EXIT_WORKTREE_TOOL_NAME, json!({"action": "remove"})),
            || false,
        );
        assert!(!refused.is_success());
        assert!(
            refused
                .content
                .starts_with("Could not verify worktree state at "),
            "{}",
            refused.content
        );
        assert_eq!(tools.take_worktree_change(), None);
        assert!(tools.worktree_session().is_some());
        assert!(worktree.path.is_dir());
        assert_eq!(plain(tools.workspace().root()), worktree.path);

        // `keep` needs no baseline, so the seeded record still ends the session.
        let kept = tools.execute_with_cancel(
            &worktree_call("t2", EXIT_WORKTREE_TOOL_NAME, json!({"action": "keep"})),
            || false,
        );
        assert!(kept.is_success(), "{}", kept.content);
        assert_eq!(
            tools.take_worktree_change(),
            Some(WorktreeStateChange::Exited {
                original_cwd: record.original_cwd.clone(),
            })
        );
        assert_eq!(plain(tools.workspace().root()), repo);
    }

    #[test]
    fn the_seeded_record_agrees_with_the_session_metadata() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let home = tempfile::tempdir().unwrap();
        let (worktree, record) = fresh_worktree_record(&repo, "agreed", true);
        // What startup leaves behind: `record_worktree_state` /
        // `restore_worktree_for_resume`'s `Fresh` arm write the same record the
        // tool layer is about to be seeded with.
        let mut session = crate::session::Session::new(Some("agreement".into()));
        session.record_worktree_state(Some(record.clone()));
        let persisted = crate::session::PersistedWorktreeSession::from_transcript_value(
            session.metadata.worktree_state.as_ref(),
        )
        .expect("the fresh record is on the session");
        assert_eq!(persisted, record);

        let mut tools = executor(&worktree.path, home.path());
        tools.set_worktree_session(WorktreeSession::from_persisted(&persisted));
        let seeded = tools.worktree_session().expect("seeded").clone();
        // Same worktree, seen from both sides.
        assert_eq!(
            session.metadata.worktree.as_deref(),
            Some(seeded.worktree_name.as_str())
        );
        assert_eq!(seeded.worktree_path, record.worktree_path);
        assert_eq!(seeded.worktree_branch, record.worktree_branch);
        assert_eq!(seeded.original_head_commit, record.original_head_commit);
        assert_eq!(seeded.original_cwd, record.original_cwd);

        let kept = tools.execute_with_cancel(
            &worktree_call("t1", EXIT_WORKTREE_TOOL_NAME, json!({"action": "keep"})),
            || false,
        );
        assert!(kept.is_success(), "{}", kept.content);

        // Applying the queued exit the way the host does (`apply_worktree_change`,
        // `ExitWorktreeTool.ts:136-142`) leaves the session and the tool layer
        // describing the same state: the tool dropped its record, the session
        // records the exit, and both name the launch directory.
        match tools.take_worktree_change() {
            Some(WorktreeStateChange::Exited { original_cwd }) => {
                assert_eq!(original_cwd, record.original_cwd);
                session.record_worktree_state(None);
                session.metadata.cwd = Some(original_cwd);
            }
            other => panic!("a successful keep must queue `Exited`: {other:?}"),
        }
        assert!(tools.worktree_session().is_none());
        assert_eq!(session.metadata.worktree, None);
        assert_eq!(session.metadata.worktree_state, Some(Value::Null));
        assert_eq!(
            session.metadata.cwd.as_deref(),
            Some(record.original_cwd.as_str())
        );
    }

    #[test]
    fn clearing_the_seed_restores_the_no_op_refusal() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let home = tempfile::tempdir().unwrap();
        let (worktree, record) = fresh_worktree_record(&repo, "seedclear", true);
        let mut tools = executor(&worktree.path, home.path());
        tools.set_worktree_session(WorktreeSession::from_persisted(&record));
        assert!(tools.worktree_session().is_some());

        // `/resume` into a session that is not inside a worktree:
        // `exitRestoredWorktree` drops the ownership the previous session had
        // (`sessionRestore.ts:380-400`), and the tool must stop claiming it —
        // otherwise `ExitWorktree` would act on someone else's worktree.
        tools.clear_worktree_session();
        assert!(tools.worktree_session().is_none());
        assert_eq!(
            tools.take_worktree_change(),
            None,
            "clearing queues nothing"
        );

        let refused = tools.execute_with_cancel(
            &worktree_call("t1", EXIT_WORKTREE_TOOL_NAME, json!({"action": "remove"})),
            || false,
        );
        assert!(!refused.is_success());
        assert!(
            refused.content.starts_with(
                "<tool_use_error>No-op: there is no active EnterWorktree session to exit."
            ),
            "{}",
            refused.content
        );
        assert!(worktree.path.is_dir(), "a refused call deletes nothing");
        assert_eq!(tools.take_worktree_change(), None);
    }

    /// A `WorktreeRemove` runner holding one command hook, the shape
    /// `executeWorktreeRemoveHook` reads out of the settings snapshot
    /// (`src/utils/hooks.ts:4970-4976` keys on the event alone — no matcher).
    fn worktree_remove_runner(command: crate::hooks::HookCommand) -> ProcessHooks {
        ProcessHooks::new().with_command(HookEvent::WorktreeRemove, command)
    }

    /// The hook command legacy's `WorktreeRemove` contract is written against: a
    /// shell line that deletes the tree it is handed. It reads `worktree_path`
    /// off stdin, which is the documented contract (`:4978-4982` sends
    /// `{…, worktree_path}`), so a port that passed a different key would fail
    /// here rather than silently deleting nothing.
    ///
    /// The Windows arm leaves the tree before deleting it, because the hook is
    /// spawned INSIDE the tree: legacy's `execCommandHook` uses `cwd: safeCwd`
    /// from `getCwd()` (`src/utils/hooks.ts:929-932`), and at cleanup time that
    /// is still the worktree — `cleanupWorktree`'s `process.chdir(originalCwd)`
    /// does not move session state (`src/utils/worktree.ts:823`). Windows
    /// refuses to delete a directory that is a process's cwd, and PowerShell
    /// 5.1's `Set-Location` alone does not move the process cwd (measured: the
    /// delete fails with `InvalidOperationException`/`IOException`), so the
    /// fixture does what a Windows hook author must do — move both the provider
    /// location and the process cwd off the tree first.
    fn remove_hook_command() -> crate::hooks::HookCommand {
        let shell = crate::hooks::HookShell::default_for_platform();
        let script = if cfg!(windows) {
            "$j=[Console]::In.ReadToEnd() | ConvertFrom-Json; \
             $p=$j.worktree_path; \
             $parent=Split-Path -Parent $p; \
             Set-Location -LiteralPath $parent; \
             [System.IO.Directory]::SetCurrentDirectory($parent); \
             Remove-Item -Recurse -Force -LiteralPath $p"
        } else {
            "p=$(cat); rm -rf \"$(printf '%s' \"$p\" | sed -n 's/.*\"worktree_path\":\"\\([^\"]*\\)\".*/\\1/p')\""
        };
        crate::hooks::HookCommand::shell_command(script, shell)
    }

    /// A `WorktreeCreate` runner holding one command hook. Legacy's
    /// `hasWorktreeCreateHook` keys on the event alone (`src/utils/hooks.ts:4911`),
    /// so there is no matcher.
    fn worktree_create_runner(command: crate::hooks::HookCommand) -> ProcessHooks {
        ProcessHooks::new().with_command(HookEvent::WorktreeCreate, command)
    }

    /// The `WorktreeCreate` contract legacy documents (`src/utils/hooks.ts:4928-4957`):
    /// the hook reads `name` off stdin, makes a directory and prints its path on
    /// stdout. Written as a real shell command, so the stdin field name is
    /// asserted rather than assumed — a port that sent `worktree_name` would
    /// create nothing and fail here.
    fn create_hook_command(target: &Path) -> crate::hooks::HookCommand {
        let shell = crate::hooks::HookShell::default_for_platform();
        let literal = |path: &Path| {
            let text = path.to_string_lossy().into_owned();
            if cfg!(windows) {
                format!("'{}'", text.replace('\'', "''"))
            } else {
                format!("'{}'", text.replace('\'', "'\\''"))
            }
        };
        let script = if cfg!(windows) {
            format!(
                "$j=[Console]::In.ReadToEnd() | ConvertFrom-Json; \
                 $p=Join-Path {} $j.name; \
                 New-Item -ItemType Directory -Force -Path $p | Out-Null; \
                 Write-Output $p",
                literal(target)
            )
        } else {
            format!(
                "n=$(cat | sed -n 's/.*\"name\":\"\\([^\"]*\\)\".*/\\1/p'); \
                 p={}/$n; mkdir -p \"$p\" && printf '%s' \"$p\"",
                literal(target)
            )
        };
        crate::hooks::HookCommand::shell_command(script, shell)
    }

    /// The gap this lane closed: `enter` was git-only, so a machine with no
    /// repository could never create a worktree even with a `WorktreeCreate`
    /// hook configured — and `createWorktreeForSession` tries the hook FIRST
    /// (`src/utils/worktree.ts:715-737`).
    ///
    /// The launch directory is deliberately OUTSIDE every repository, so the git
    /// arm cannot accidentally pass this test.
    #[test]
    fn a_worktree_create_hook_makes_enter_take_the_hook_arm() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let trees = outside.path().join("trees");
        fs::create_dir_all(&launch).unwrap();
        fs::create_dir_all(&trees).unwrap();
        assert!(
            find_git_root(&launch).is_none(),
            "{} must be outside every repository, or the git arm could pass this test",
            launch.display()
        );

        let hooks = worktree_create_runner(create_hook_command(&trees));
        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        let mut session = None;
        let message = enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "hooked" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap();

        let record = session.clone().expect("the hook arm records a session");
        let expected = trees.join("hooked");
        assert!(
            expected.is_dir(),
            "the hook received {{name}} and created it: {}",
            expected.display()
        );
        assert_eq!(PathBuf::from(&record.worktree_path), expected);
        // The session really moved: `switch_root` is the Rust `process.chdir`.
        assert_eq!(workspace.root(), canonical_fixture_dir(&expected).unwrap());
        // The hook arm's record has no branch, no launch branch and no baseline
        // (`src/utils/worktree.ts:721-728`); the baseline's absence is what makes
        // a later `remove` fail closed.
        assert_eq!(record.worktree_branch, None);
        assert_eq!(record.original_branch, None);
        assert_eq!(record.original_head_commit, None);
        assert!(record.hook_based, "the hook arm must set `hookBased`");
        assert_eq!(record.worktree_name, "hooked");
        // `branchInfo` is '' with no branch (`EnterWorktreeTool.ts:108-116`).
        assert_eq!(
            message,
            format!(
                "Created worktree at {}. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
                expected.display()
            )
        );
    }

    /// The hook outranks a repository: `createWorktreeForSession` checks
    /// `hasWorktreeCreateHook()` before `findGitRoot`
    /// (`src/utils/worktree.ts:715-731`), so inside a real repo the configured
    /// hook still wins and no git worktree is created.
    #[test]
    fn a_worktree_create_hook_outranks_git_inside_a_repository() {
        let (_dir, repo) = repository();
        let trees = crate::test_support::tempdir();
        let hooks = worktree_create_runner(create_hook_command(trees.path()));

        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "wins" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap();

        let record = session.expect("recorded");
        assert!(record.hook_based);
        assert_eq!(
            PathBuf::from(&record.worktree_path),
            trees.path().join("wins")
        );
        assert!(
            !repo.join(".claude").join("worktrees").join("wins").exists(),
            "the git arm must not have run"
        );
    }

    /// The fallback half of `createWorktreeForSession`: the git arm runs when
    /// `hasWorktreeCreateHook()` is false (`src/utils/worktree.ts:731-770`).
    ///
    /// The runner deliberately holds a `WorktreeRemove` hook and no
    /// `WorktreeCreate` hook. That is the shape a detection bug would misread —
    /// keying on "any worktree hook" instead of the create event, or treating
    /// the presence of a runner as evidence — and it is also the ordinary
    /// settings file of a user who configured removal only. `enter` must still
    /// find the repository and create the worktree with git.
    #[test]
    fn without_a_create_hook_a_repository_still_takes_the_git_arm() {
        let (_dir, repo) = repository();
        let launch_head = rev_parse_head(&repo).expect("one commit exists");
        let hooks = worktree_remove_runner(remove_hook_command());
        assert!(
            hooks.commands_for(HookEvent::WorktreeCreate).is_empty(),
            "the fixture's premise is that no WorktreeCreate hook is configured"
        );

        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        let message = enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "gitfallback" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap();

        let record = session.expect("the git arm records a session");
        let expected = plain(&repo)
            .join(".claude")
            .join("worktrees")
            .join("gitfallback");
        assert!(!record.hook_based, "no create hook means the git arm");
        assert_eq!(PathBuf::from(&record.worktree_path), expected);
        assert!(
            expected.join(".git").exists(),
            "`git worktree add` must have run at {}",
            expected.display()
        );
        assert_eq!(
            record.worktree_branch.as_deref(),
            Some("worktree-gitfallback")
        );
        // The git arm captures the baseline the hook arm cannot
        // (`src/utils/worktree.ts:756-768`), so a later `remove` does not have
        // to fail closed.
        assert_eq!(
            record.original_head_commit.as_deref(),
            Some(launch_head.as_str())
        );
        assert_eq!(root_of(&workspace), expected);
        assert_eq!(
            message,
            format!(
                "Created worktree at {} on branch worktree-gitfallback. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
                expected.display()
            )
        );
    }

    /// `executeWorktreeCreateHook` throws when no hook produced a usable path:
    /// `WorktreeCreate hook failed: ${failedOutputs.join('; ') || 'no successful
    /// output'}` (`src/utils/hooks.ts:4947-4954`). Both arms are asserted because
    /// they are different sentences and the difference is what tells the user
    /// whether the hook failed or simply printed nothing.
    #[test]
    fn a_worktree_create_hook_that_prints_nothing_fails_with_legacys_message() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        fs::create_dir_all(&launch).unwrap();
        let shell = crate::hooks::HookShell::default_for_platform();

        // (a) exits 0 with no output.
        let quiet = worktree_create_runner(crate::hooks::HookCommand::shell_command(
            if cfg!(windows) { "exit 0" } else { ":" },
            shell,
        ));
        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        let mut session = None;
        let error = enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "quiet" }),
            "fallback",
            Some(&quiet),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(error, "WorktreeCreate hook failed: no successful output");
        assert!(session.is_none(), "a failed create records nothing");
        assert_eq!(
            workspace.root(),
            canonical_fixture_dir(&launch).unwrap(),
            "the root did not move"
        );

        // (b) exits non-zero: the failure text is `<command>: <output>`
        // (`:4950`), and a non-zero exit makes a command hook's output its
        // stderr (`:3337-3338`).
        let failing = worktree_create_runner(crate::hooks::HookCommand::shell_command(
            if cfg!(windows) {
                "Write-Error 'boom' ; exit 3"
            } else {
                "echo boom >&2 ; exit 3"
            },
            shell,
        ));
        let error = enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "failing" }),
            "fallback",
            Some(&failing),
        )
        .unwrap_err()
        .to_string();
        assert!(error.starts_with("WorktreeCreate hook failed: "), "{error}");
        assert!(error.contains("boom"), "the hook's own output: {error}");
        assert!(session.is_none());
    }

    /// The control for the two tests above: with no `WorktreeCreate` hook
    /// configured, `enter` is still git-only and still refuses with legacy's
    /// text outside a repository. This is what makes
    /// `a_worktree_create_hook_makes_enter_take_the_hook_arm` discriminate
    /// between "the hook ran" and "every enter works here".
    #[test]
    fn without_a_worktree_create_hook_enter_stays_git_only() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        fs::create_dir_all(&launch).unwrap();
        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        let mut session = None;
        // An EMPTY runner is the "nothing configured" shape
        // (`hasWorktreeCreateHook` false), not a runner with an inert hook.
        let empty = ProcessHooks::new();
        let error = enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "nogit" }),
            "fallback",
            Some(&empty),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "Cannot create a worktree: not in a git repository and no WorktreeCreate hooks are configured. Configure WorktreeCreate/WorktreeRemove hooks in settings.json to use worktree isolation with other VCS systems."
        );
        assert!(session.is_none());
    }

    /// The hook arm and the removal arm agree: a worktree created through
    /// `WorktreeCreate` is `hook_based: true`, so `ExitWorktree` hands it to the
    /// `WorktreeRemove` hook rather than to git — which is the whole reason the
    /// flag exists (`cleanupWorktree`'s split, `src/utils/worktree.ts:825-835`).
    ///
    /// `discard_changes: true` is required in legacy too: the hook arm has no
    /// baseline, so `countWorktreeChanges` returns `null` and `validateInput`
    /// refuses (`ExitWorktreeTool.ts:94-98`).
    #[test]
    fn a_hook_created_worktree_exits_through_the_remove_hook() {
        let _process = crate::test_support::CwdGuard::hold();
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let trees = outside.path().join("trees");
        fs::create_dir_all(&launch).unwrap();
        fs::create_dir_all(&trees).unwrap();

        let create = worktree_create_runner(create_hook_command(&trees));
        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        let mut session = None;
        enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "shared" }),
            "fallback",
            Some(&create),
        )
        .unwrap();
        let created = PathBuf::from(session.as_ref().unwrap().worktree_path.clone());
        assert!(created.is_dir());

        let remove = worktree_remove_runner(remove_hook_command());
        let message = exit_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "action": "remove", "discard_changes": true }),
            Some(&remove),
        )
        .unwrap();

        assert!(
            !created.exists(),
            "the WorktreeRemove hook must have deleted {}",
            created.display()
        );
        assert!(session.is_none());
        let launch_dir = canonical_fixture_dir(&launch).unwrap();
        assert_eq!(workspace.root(), launch_dir, "the root came back");
        // Legacy's message is the ordinary removal text on both arms
        // (`ExitWorktreeTool.ts:308-319`).
        assert_eq!(
            message,
            format!(
                "Exited and removed worktree at {}. Session is now back in {}.",
                created.to_string_lossy(),
                plain(&launch_dir).to_string_lossy()
            )
        );
    }

    /// A hook-based record as one arrives from a legacy transcript: no branch,
    /// no baseline, and `hookBased: true` (`src/utils/worktree.ts:721-728`).
    /// The directory is created by the test; `enter_with_hooks` is the
    /// production path that creates one from scratch.
    fn hook_based_record(
        original: &Path,
        worktree_path: &Path,
        name: &str,
    ) -> crate::session::PersistedWorktreeSession {
        fs::create_dir_all(worktree_path).unwrap();
        crate::session::PersistedWorktreeSession {
            original_cwd: original.to_string_lossy().into_owned(),
            worktree_path: worktree_path.to_string_lossy().into_owned(),
            worktree_name: name.to_owned(),
            worktree_branch: None,
            original_branch: None,
            original_head_commit: None,
            session_id: "hook-session".to_owned(),
            tmux_session_name: None,
            hook_based: true,
        }
    }

    /// The gap this lane closed: a hook-based record has a cleanup arm of its
    /// own (`cleanupWorktree`'s `if (hookBased)` branch,
    /// `src/utils/worktree.ts:825-835`), and `remove` must take it instead of
    /// handing a tree git never created to `git worktree remove`.
    ///
    /// The directory is deliberately OUTSIDE every repository, so the git arm
    /// cannot accidentally succeed: if the port took the git path this test
    /// fails on the refusal rather than passing for the wrong reason.
    #[test]
    fn a_hook_based_record_removes_through_the_worktree_remove_hook() {
        let _process = crate::test_support::CwdGuard::hold();
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let worktree = outside.path().join("hooked");
        fs::create_dir_all(&launch).unwrap();
        assert!(
            find_git_root(&launch).is_none(),
            "{} must be outside every repository, or the git arm could pass this test",
            launch.display()
        );
        // A file inside proves the hook deleted the tree rather than the tree
        // merely being empty.
        let record = hook_based_record(&launch, &worktree, "hooked");
        fs::write(worktree.join("inside.txt"), "x\n").unwrap();

        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        // The session is inside the worktree when `ExitWorktree` runs. Legacy's
        // `cleanupWorktree` chdirs the CLI back to `originalCwd` before it
        // removes anything (`src/utils/worktree.ts:822-823`) and this port does
        // the same; the hook's own CHILD is still spawned in the worktree,
        // because `execCommandHook` uses `getCwd()` (`src/utils/hooks.ts:929-932`),
        // which that chdir does not move. `remove_hook_command` leaves the tree
        // for exactly that reason.
        workspace.switch_root(&worktree).unwrap();
        let mut session = Some(WorktreeSession::from_persisted(&record));
        assert!(session.as_ref().unwrap().hook_based, "the flag must arrive");

        let hooks = worktree_remove_runner(remove_hook_command());
        // `discard_changes: true` is required, and that is legacy's behaviour
        // too, not a convenience for this test: `validateInput` counts changes
        // BEFORE `cleanupWorktree` runs (`ExitWorktreeTool.ts:190-221`), and
        // `countWorktreeChanges` answers `null` for a directory git cannot
        // read — which a hook-created tree outside a repository is — so the
        // gate refuses without explicit confirmation. The arm this test is
        // about is `remove`, and the confirmation is what a user gives.
        let message = exit_with_hooks(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
            Some(&hooks),
        )
        .unwrap();

        assert!(
            !worktree.exists(),
            "the WorktreeRemove hook must have deleted {}",
            worktree.display()
        );
        assert!(session.is_none(), "a successful exit clears the session");
        assert_eq!(workspace.root(), canonical_fixture_dir(&launch).unwrap());
        // Legacy's message is composed after cleanup and does not name the arm
        // (`ExitWorktreeTool.ts:308-319`).
        assert_eq!(
            message,
            format!(
                "Exited and removed worktree at {}. Session is now back in {}.",
                record.worktree_path, record.original_cwd
            )
        );
    }

    /// The no-hook half of the same legacy branch: with a hook-based record and
    /// no `WorktreeRemove` hook configured, `cleanupWorktree` logs a warning and
    /// **leaves the worktree in place** (`src/utils/worktree.ts:830-835`). It
    /// does not fall back to git — a tree git never created would fail there,
    /// and legacy never tries.
    ///
    /// The tool result is legacy's ordinary removal text, because
    /// `ExitWorktreeTool.call` composes its message without knowing which arm
    /// ran (`ExitWorktreeTool.ts:308-319`). The assertion that matters is the
    /// filesystem one.
    #[test]
    fn a_hook_based_record_without_a_hook_leaves_the_worktree_in_place() {
        let _process = crate::test_support::CwdGuard::hold();
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let worktree = outside.path().join("unhooked");
        fs::create_dir_all(&launch).unwrap();
        let record = hook_based_record(&launch, &worktree, "unhooked");

        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        workspace.switch_root(&worktree).unwrap();
        let mut session = Some(WorktreeSession::from_persisted(&record));

        // An EMPTY runner: `commands_for(WorktreeRemove)` is empty, which is
        // exactly legacy's `hasSnapshotHooks || hasRegisteredHooks` false arm
        // returning `false` (`src/utils/hooks.ts:4974-4976`).
        let hooks = ProcessHooks::new();
        assert!(
            hooks.commands_for(HookEvent::WorktreeRemove).is_empty(),
            "the fixture's premise is that no WorktreeRemove hook is configured"
        );
        let message = exit_with_hooks(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
            Some(&hooks),
        )
        .unwrap();

        assert!(
            worktree.is_dir(),
            "legacy leaves a hook-based worktree in place when no hook is configured"
        );
        assert_eq!(
            message,
            format!(
                "Exited and removed worktree at {}. Session is now back in {}.",
                record.worktree_path, record.original_cwd
            )
        );
        // The session still leaves the worktree: `cleanupWorktree` clears it
        // unconditionally after either arm (`:857-858`).
        assert!(session.is_none());
        assert_eq!(workspace.root(), canonical_fixture_dir(&launch).unwrap());

        // `None` — no runner at all — is the same arm, not a panic and not a
        // silent git fallback.
        let mut session = Some(WorktreeSession::from_persisted(&record));
        assert!(
            exit_with_hooks(
                &mut workspace,
                &mut session,
                &json!({"action": "remove", "discard_changes": true}),
                None
            )
            .is_ok()
        );
        assert!(worktree.is_dir());
    }

    /// Regression guard for the other arm: a git-based record must still run
    /// `git worktree remove`, even when a `WorktreeRemove` hook IS configured.
    /// Legacy's split is on `hookBased`, not on whether a hook exists
    /// (`src/utils/worktree.ts:825-855`), so a configured hook must not hijack
    /// a git worktree — the hook only ever runs for the hook-based arm.
    #[test]
    fn a_git_based_record_takes_the_git_arm_even_with_a_hook_configured() {
        let _process = crate::test_support::CwdGuard::hold();
        let (_dir, repo) = repository();
        let (_worktree, record) = fresh_worktree_record(&repo, "gitarm", true);
        assert!(!record.hook_based, "the fixture is a git-based record");
        let worktree_path = PathBuf::from(&record.worktree_path);
        assert!(worktree_path.join(".git").exists());

        let mut workspace = Workspace::new(&worktree_path, &[]).unwrap();
        let mut session = Some(WorktreeSession::from_persisted(&record));

        // A hook that would fail loudly if it ever ran: it removes a path that
        // does not exist and then writes a marker the test can look for.
        let marker = repo.join("hook-ran.txt");
        let shell = crate::hooks::HookShell::default_for_platform();
        let script = if cfg!(windows) {
            format!(
                "Set-Content -LiteralPath '{}' -Value 'ran'",
                marker.display()
            )
        } else {
            format!("echo ran > '{}'", marker.display())
        };
        let hooks = worktree_remove_runner(crate::hooks::HookCommand::shell_command(script, shell));

        let message = exit_with_hooks(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
            Some(&hooks),
        )
        .unwrap();

        assert!(
            !worktree_path.exists(),
            "the git arm must still delete a git worktree"
        );
        assert_eq!(
            message,
            format!(
                "Exited and removed worktree at {}. Session is now back in {}.",
                record.worktree_path, record.original_cwd
            )
        );
        assert!(
            !marker.exists(),
            "a configured WorktreeRemove hook must not run for a git-based record"
        );
        let listed = Command::new("git")
            .args(["worktree", "list", "--porcelain"])
            .current_dir(plain(&repo))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&listed.stdout).into_owned();
        assert!(
            !text.contains(&record.worktree_path),
            "the worktree registration must be gone: {text}"
        );
    }

    /// `from_persisted` must carry `hook_based` in both directions. The
    /// transcript field exists (`src/utils/sessionStorage.ts:2946`) and
    /// `PersistedWorktreeSession` already models it (`rust/session.rs:407`);
    /// dropping it here is what made `remove` take the wrong arm after a
    /// `--resume`.
    #[test]
    fn from_persisted_round_trips_hook_based() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        fs::create_dir_all(&launch).unwrap();

        for hook_based in [true, false] {
            let record = crate::session::PersistedWorktreeSession {
                original_cwd: launch.to_string_lossy().into_owned(),
                worktree_path: launch.join("wt").to_string_lossy().into_owned(),
                worktree_name: "wt".to_owned(),
                worktree_branch: None,
                original_branch: None,
                original_head_commit: None,
                session_id: "s".to_owned(),
                tmux_session_name: None,
                hook_based,
            };
            let session = WorktreeSession::from_persisted(&record);
            assert_eq!(
                session.hook_based, hook_based,
                "from_persisted dropped `hook_based`"
            );
            let persisted = session.to_persisted("s");
            assert_eq!(
                persisted.hook_based, hook_based,
                "to_persisted dropped `hook_based`"
            );
            assert_eq!(
                WorktreeSession::from_persisted(&persisted),
                session,
                "the record must survive a full transcript round trip"
            );
        }

        // The JSON spelling is legacy's, not this port's invention: a transcript
        // written by legacy says `hookBased`, and `serde` must read it.
        let json = json!({
            "originalCwd": launch,
            "worktreePath": launch.join("wt"),
            "worktreeName": "wt",
            "sessionId": "s",
            "hookBased": true
        });
        let parsed = crate::session::PersistedWorktreeSession::from_transcript_value(Some(&json))
            .expect("a legacy transcript row");
        assert!(parsed.hook_based, "`hookBased` must deserialize");
        assert!(WorktreeSession::from_persisted(&parsed).hook_based);
    }

    // -----------------------------------------------------------------------
    // Registered (session) hooks + the base hook input. Legacy anchors:
    // `hasWorktreeCreateHook` (`src/utils/hooks.ts:4910-4920`) and
    // `createBaseHookInput` (`:300-325`).
    // -----------------------------------------------------------------------

    /// Holder for the binary-wide process-environment lock plus the two config
    /// homes it pins. Restores both variables on drop, so a panic inside one of
    /// the tests below cannot leak `CODENESS_CONFIG_DIR` into another test in
    /// this binary — the same rule `test_support::process_env_guard` documents.
    ///
    /// Pinning both homes is what makes the settings half of
    /// [`configured_worktree_hooks_for`] hermetic: `codeness_home/settings.json`
    /// is the user source, `legacy_home/settings.json` (`~/.doge`) is the chain
    /// every legacy read also sees (`rust/config.rs:3061-3081`).
    struct PinnedHomes {
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
        /// The one binary-wide lock, plus cwd restore-on-drop. Declared last so
        /// it outlives `Drop`'s environment restore and only then releases the
        /// lock. The worktree exit paths `process.chdir` internally; without
        /// this, a hook-order test would leave the process in another test's
        /// fixture and a parallel relative-path read would follow it.
        _cwd: crate::test_support::CwdGuard,
    }

    impl PinnedHomes {
        fn new(config_home: &Path, legacy_home: &Path) -> Self {
            let cwd = crate::test_support::CwdGuard::hold();
            let mut previous = Vec::new();
            for (key, value) in [
                ("CODENESS_CONFIG_DIR", config_home),
                ("CLAUDE_CONFIG_DIR", legacy_home),
            ] {
                previous.push((key, std::env::var_os(key)));
                // SAFETY: `CwdGuard::hold` took the same binary-wide lock as
                // `process_env_guard`, and `Drop` restores the exact prior
                // value (or unsets) before that lock is released.
                unsafe {
                    std::env::set_var(key, value);
                }
            }
            Self {
                previous,
                _cwd: cwd,
            }
        }
    }

    impl Drop for PinnedHomes {
        fn drop(&mut self) {
            // SAFETY: still holding the binary-wide lock; `take` empties the
            // list so this runs once.
            unsafe {
                for (key, value) in self.previous.drain(..) {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
    }

    /// Register one command hook under `session_id` in the live process store
    /// ([`crate::hooks::with_session_hooks`]), after clearing that id so a
    /// repeated run cannot stack two entries. The id is unique per test, which
    /// is why the store lock's exclusivity is enough.
    fn register_session_command(
        session_id: &str,
        event: HookEvent,
        command: crate::hooks::HookCommand,
    ) {
        crate::hooks::with_session_hooks(|store| {
            store.clear_session_hooks(session_id);
            store.add_session_hook(
                session_id,
                event,
                "",
                crate::hooks::SessionHook::Command(command),
                None,
                false,
            );
        });
    }

    /// The `create_hook_command` contract plus a copy of the stdin document, so
    /// a test can assert what the hook was actually sent rather than what the
    /// builder intended to send.
    fn capturing_create_hook_command(target: &Path, capture: &Path) -> crate::hooks::HookCommand {
        let shell = crate::hooks::HookShell::default_for_platform();
        let literal = |path: &Path| {
            let text = path.to_string_lossy().into_owned();
            if cfg!(windows) {
                format!("'{}'", text.replace('\'', "''"))
            } else {
                format!("'{}'", text.replace('\'', "'\\''"))
            }
        };
        let script = if cfg!(windows) {
            format!(
                "$raw=[Console]::In.ReadToEnd(); \
                 Set-Content -LiteralPath {} -Value $raw -NoNewline; \
                 $j=$raw | ConvertFrom-Json; \
                 $p=Join-Path {} $j.name; \
                 New-Item -ItemType Directory -Force -Path $p | Out-Null; \
                 Write-Output $p",
                literal(capture),
                literal(target)
            )
        } else {
            format!(
                "raw=$(cat); printf '%s' \"$raw\" > {}; \
                 n=$(printf '%s' \"$raw\" | sed -n 's/.*\"name\":\"\\([^\"]*\\)\".*/\\1/p'); \
                 p={}/$n; mkdir -p \"$p\" && printf '%s' \"$p\"",
                literal(capture),
                literal(target)
            )
        };
        crate::hooks::HookCommand::shell_command(script, shell)
    }

    /// A `WorktreeRemove` hook that records its stdin and leaves the tree alone:
    /// legacy does not verify the directory afterwards (`src/utils/worktree.ts:830-835`),
    /// so this is a legitimate hook and the fixture stays inspectable.
    fn capturing_remove_hook_command(capture: &Path) -> crate::hooks::HookCommand {
        let shell = crate::hooks::HookShell::default_for_platform();
        let text = capture.to_string_lossy().into_owned();
        let script = if cfg!(windows) {
            format!(
                "$raw=[Console]::In.ReadToEnd(); Set-Content -LiteralPath '{}' -Value $raw -NoNewline",
                text.replace('\'', "''")
            )
        } else {
            format!("cat > '{}'", text.replace('\'', "'\\''"))
        };
        crate::hooks::HookCommand::shell_command(script, shell)
    }

    fn captured_payload(path: &Path) -> Value {
        let text = fs::read_to_string(path).unwrap_or_else(|error| {
            panic!("the hook wrote no capture at {}: {error}", path.display())
        });
        serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("the hook's stdin was not JSON ({error}): {text}"))
    }

    /// The directory a hook child was actually spawned in, written by the
    /// fixtures below with the shell's own `pwd`.
    ///
    /// On Windows the PowerShell spelling is
    /// `[System.IO.Directory]::GetCurrentDirectory()` — the process working
    /// directory verbatim, where `Get-Location` would reformat it through the
    /// provider. De-verbatim'd with [`display_path`] so it compares against a
    /// workspace root.
    fn captured_dir(path: &Path) -> PathBuf {
        let text = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("the hook wrote no cwd at {}: {error}", path.display()));
        plain(Path::new(text.trim().trim_matches('"')))
    }

    /// [`capturing_create_hook_command`] plus the child's own `pwd`: it writes
    /// its stdin and working directory, then creates and prints the worktree
    /// path as the create hook must.
    fn cwd_capturing_create_hook_command(
        target: &Path,
        capture: &Path,
        cwd_capture: &Path,
    ) -> crate::hooks::HookCommand {
        let shell = crate::hooks::HookShell::default_for_platform();
        let literal = |path: &Path| {
            let text = path.to_string_lossy().into_owned();
            if cfg!(windows) {
                format!("'{}'", text.replace('\'', "''"))
            } else {
                format!("'{}'", text.replace('\'', "'\\''"))
            }
        };
        let script = if cfg!(windows) {
            format!(
                "$raw=[Console]::In.ReadToEnd(); \
                 Set-Content -LiteralPath {} -Value $raw -NoNewline; \
                 Set-Content -LiteralPath {} -Value ([System.IO.Directory]::GetCurrentDirectory()) -NoNewline; \
                 $j=$raw | ConvertFrom-Json; \
                 $p=Join-Path {} $j.name; \
                 New-Item -ItemType Directory -Force -Path $p | Out-Null; \
                 Write-Output $p",
                literal(capture),
                literal(cwd_capture),
                literal(target)
            )
        } else {
            format!(
                "raw=$(cat); printf '%s' \"$raw\" > {}; \
                 pwd > {}; \
                 n=$(printf '%s' \"$raw\" | sed -n 's/.*\"name\":\"\\([^\"]*\\)\".*/\\1/p'); \
                 p={}/$n; mkdir -p \"$p\" && printf '%s' \"$p\"",
                literal(capture),
                literal(cwd_capture),
                literal(target)
            )
        };
        crate::hooks::HookCommand::shell_command(script, shell)
    }

    /// [`capturing_remove_hook_command`] plus the child's own `pwd`.
    fn cwd_capturing_remove_hook_command(
        capture: &Path,
        cwd_capture: &Path,
    ) -> crate::hooks::HookCommand {
        let shell = crate::hooks::HookShell::default_for_platform();
        let literal = |path: &Path| {
            let text = path.to_string_lossy().into_owned();
            if cfg!(windows) {
                format!("'{}'", text.replace('\'', "''"))
            } else {
                format!("'{}'", text.replace('\'', "'\\''"))
            }
        };
        let script = if cfg!(windows) {
            format!(
                "$raw=[Console]::In.ReadToEnd(); \
                 Set-Content -LiteralPath {} -Value $raw -NoNewline; \
                 Set-Content -LiteralPath {} -Value ([System.IO.Directory]::GetCurrentDirectory()) -NoNewline",
                literal(capture),
                literal(cwd_capture)
            )
        } else {
            format!("cat > {}; pwd > {}", literal(capture), literal(cwd_capture))
        };
        crate::hooks::HookCommand::shell_command(script, shell)
    }

    /// Task 1: a hook registered through the session store — legacy's
    /// `getRegisteredHooks()` / `AppState.sessionHooks` half of
    /// `hasWorktreeCreateHook` (`src/utils/hooks.ts:4913`) — must reach the
    /// runner the gate reads. Before this lane the settings chain was the only
    /// source, so this assertion failed and `enter` fell back to git.
    #[test]
    fn a_session_registered_create_hook_reaches_the_production_runner() {
        let outside = crate::test_support::tempdir();
        let trees = outside.path().join("trees");
        fs::create_dir_all(&trees).unwrap();
        let config_home = tempfile::tempdir().unwrap();
        let legacy_home = tempfile::tempdir().unwrap();
        let _homes = PinnedHomes::new(config_home.path(), legacy_home.path());
        let _store = crate::hooks::lock_session_hooks_store();

        let session_id = "r3-worktree-hooks-detection";
        let command = create_hook_command(&trees);
        register_session_command(session_id, HookEvent::WorktreeCreate, command.clone());

        let hooks = configured_worktree_hooks_for(session_id, outside.path());
        let registered = hooks.commands_for(HookEvent::WorktreeCreate);
        assert_eq!(
            registered
                .iter()
                .filter(|hook| hook.command_text() == command.command_text())
                .count(),
            1,
            "the live session store must contribute exactly its one hook: {registered:?}"
        );
        assert!(
            has_worktree_create_hook(Some(&hooks)),
            "legacy's gate must see a registered hook, not only a settings one"
        );
        assert_eq!(hooks.session_id(), Some(session_id), "the base input's id");
        assert_eq!(
            hooks.session_cwd(),
            Some(outside.path()),
            "the hook child must spawn in the session root, not the process cwd"
        );

        crate::hooks::with_session_hooks(|store| store.clear_session_hooks(session_id));
    }

    /// Task 1, precedence half: the registered hook is detected INSIDE a real
    /// repository, and `createWorktreeForSession` therefore takes the hook arm
    /// before `findGitRoot` (`src/utils/worktree.ts:715-737`) — no
    /// `.claude/worktrees/...` directory may appear.
    #[test]
    fn a_session_registered_create_hook_outranks_git() {
        let (_dir, repo) = repository();
        let trees = crate::test_support::tempdir();
        let config_home = tempfile::tempdir().unwrap();
        let legacy_home = tempfile::tempdir().unwrap();
        let _homes = PinnedHomes::new(config_home.path(), legacy_home.path());
        let _store = crate::hooks::lock_session_hooks_store();

        let session_id = "r3-worktree-hooks-outranks";
        register_session_command(
            session_id,
            HookEvent::WorktreeCreate,
            create_hook_command(trees.path()),
        );
        let hooks = configured_worktree_hooks_for(session_id, &repo);

        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "registered" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap();

        let record = session.expect("the hook arm records a session");
        assert!(
            record.hook_based,
            "the registered hook selected the hook arm"
        );
        assert_eq!(
            PathBuf::from(&record.worktree_path),
            trees.path().join("registered")
        );
        assert!(
            trees.path().join("registered").is_dir(),
            "the registered hook ran"
        );
        assert!(
            !repo
                .join(".claude")
                .join("worktrees")
                .join("registered")
                .exists(),
            "the git arm must not have run"
        );

        crate::hooks::with_session_hooks(|store| store.clear_session_hooks(session_id));
    }

    /// Task 1, precedence the other way: a hook in the settings chain still
    /// outranks a registered one. Both are configured for the same slug, so the
    /// path that comes back names the winner; legacy's
    /// `executeWorktreeCreateHook` takes the first succeeded non-empty output
    /// (`src/utils/hooks.ts:4944-4957`) and `getHooksConfig` pushes the
    /// settings snapshot first (`:1509-1545`).
    #[test]
    fn a_settings_create_hook_still_wins_over_a_registered_one() {
        let outside = crate::test_support::tempdir();
        let settings_trees = outside.path().join("settings-trees");
        let registered_trees = outside.path().join("registered-trees");
        fs::create_dir_all(&settings_trees).unwrap();
        fs::create_dir_all(&registered_trees).unwrap();
        let config_home = tempfile::tempdir().unwrap();
        let legacy_home = tempfile::tempdir().unwrap();
        // The settings hook is written into the user source the production
        // resolver reads, so this test exercises the whole chain rather than a
        // hand-assembled runner.
        let settings_command = create_hook_command(&settings_trees);
        let settings = json!({
            "hooks": {
                "WorktreeCreate": [{
                    "matcher": "",
                    "hooks": [{
                        "type": "command",
                        "command": settings_command.command_text(),
                    }]
                }]
            }
        });
        fs::write(
            config_home.path().join("settings.json"),
            serde_json::to_string_pretty(&settings).unwrap(),
        )
        .unwrap();
        let _homes = PinnedHomes::new(config_home.path(), legacy_home.path());
        let _store = crate::hooks::lock_session_hooks_store();

        let session_id = "r3-worktree-hooks-precedence";
        let registered_command = create_hook_command(&registered_trees);
        register_session_command(
            session_id,
            HookEvent::WorktreeCreate,
            registered_command.clone(),
        );
        // The hook cwd is irrelevant to this precedence question and is
        // re-stamped by `enter_with_hooks`; the launch directory only exists
        // further down.
        let hooks = configured_worktree_hooks_for(session_id, outside.path());
        let create_hooks = hooks.commands_for(HookEvent::WorktreeCreate);
        // The settings hook must be present AND come before the registered one.
        // Both texts are the raw shell scripts (`command_text` unwraps the
        // shell), so the position is what proves the order; the enter below
        // proves the order is what decides the winner.
        let settings_at = create_hooks
            .iter()
            .position(|hook| hook.command_text() == settings_command.command_text())
            .unwrap_or_else(|| panic!("the settings hook must be configured: {create_hooks:?}"));
        let registered_at = create_hooks
            .iter()
            .position(|hook| hook.command_text() == registered_command.command_text())
            .unwrap_or_else(|| panic!("the registered hook must be configured: {create_hooks:?}"));
        assert!(
            settings_at < registered_at,
            "settings hooks run first (getHooksConfig pushes the snapshot first): {create_hooks:?}"
        );

        let launch = outside.path().join("launch");
        fs::create_dir_all(&launch).unwrap();
        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        let mut session = None;
        enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "winner" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap();

        let record = session.expect("the hook arm records a session");
        assert_eq!(
            PathBuf::from(&record.worktree_path),
            settings_trees.join("winner"),
            "the settings hook's output must win"
        );
        assert!(
            !registered_trees.join("winner").exists(),
            "the registered hook must not have run once the settings hook succeeded"
        );

        crate::hooks::with_session_hooks(|store| store.clear_session_hooks(session_id));
    }

    /// Single-quote `path` for the platform's hook shell.
    fn shell_literal(path: &Path) -> String {
        let text = path.to_string_lossy().into_owned();
        if cfg!(windows) {
            format!("'{}'", text.replace('\'', "''"))
        } else {
            format!("'{}'", text.replace('\'', "'\\''"))
        }
    }

    /// A `WorktreeCreate` command hook that appends `label` to `log` and, when
    /// `target` is given, creates `<target>/<name>` and prints it. With no
    /// target it is a configured hook that supplies no path, which is what lets
    /// a test observe a LATER tier running.
    fn logging_create_hook(
        log: &Path,
        label: &str,
        target: Option<&Path>,
    ) -> crate::hooks::HookCommand {
        let shell = crate::hooks::HookShell::default_for_platform();
        let script = match (cfg!(windows), target) {
            (true, None) => format!(
                "Add-Content -LiteralPath {} -Value {label}",
                shell_literal(log)
            ),
            (true, Some(target)) => format!(
                "Add-Content -LiteralPath {} -Value {label}; \
                 $j=[Console]::In.ReadToEnd() | ConvertFrom-Json; \
                 $p=Join-Path {} $j.name; \
                 New-Item -ItemType Directory -Force -Path $p | Out-Null; \
                 Write-Output $p",
                shell_literal(log),
                shell_literal(target)
            ),
            (false, None) => format!("printf '%s\\n' {label} >> {}", shell_literal(log)),
            (false, Some(target)) => format!(
                "printf '%s\\n' {label} >> {}; \
                 n=$(cat | sed -n 's/.*\"name\":\"\\([^\"]*\\)\".*/\\1/p'); \
                 p={}/$n; mkdir -p \"$p\" && printf '%s' \"$p\"",
                shell_literal(log),
                shell_literal(target)
            ),
        };
        crate::hooks::HookCommand::shell_command(script, shell)
    }

    /// A `WorktreeRemove` command hook that appends `label` to `log` and leaves
    /// the tree alone: legacy never verifies the directory afterwards
    /// (`src/utils/worktree.ts:830-835`), so this is a legitimate hook.
    fn logging_remove_hook(log: &Path, label: &str) -> crate::hooks::HookCommand {
        let shell = crate::hooks::HookShell::default_for_platform();
        let script = if cfg!(windows) {
            format!(
                "Add-Content -LiteralPath {} -Value {label}",
                shell_literal(log)
            )
        } else {
            format!("printf '%s\\n' {label} >> {}", shell_literal(log))
        };
        crate::hooks::HookCommand::shell_command(script, shell)
    }

    /// Append one line to a cross-process order log. The shell hooks write with
    /// `Add-Content` / `>>`, so the callback uses the same file and the same one
    /// line per tier.
    fn append_log(log: &Path, line: &str) {
        use std::io::Write as _;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }

    /// The tier labels a test run appended, in write order.
    fn logged_order(log: &Path) -> Vec<String> {
        fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// The R7 residual this lane closes. Legacy's `getHooksConfig` orders each
    /// event's hooks settings snapshot, then registered, then session
    /// (`src/utils/hooks.ts:1509-1545`), and `executeWorktreeCreateHook` takes
    /// the first successful non-empty output (`:4942-4956`). A registered
    /// callback therefore supplies the path ahead of a later session-store
    /// command, and only a settings command can outrank it.
    ///
    /// One settings hook, one registered callback and one session hook are all
    /// configured, each appending its own line to one log:
    ///
    /// * the settings hook prints nothing, so the callback is reached;
    /// * the callback supplies the path, so the session command must not run;
    /// * a second enter whose callback supplies no path runs the session hook
    ///   after the callback, which records the whole order in one log.
    #[test]
    fn a_registered_create_callback_runs_between_the_settings_and_session_hooks() {
        let outside = crate::test_support::tempdir();
        let log = outside.path().join("order.log");
        let settings_trees = outside.path().join("settings-trees");
        let callback_trees = outside.path().join("callback-trees");
        let session_trees = outside.path().join("session-trees");
        for dir in [&settings_trees, &callback_trees, &session_trees] {
            fs::create_dir_all(dir).unwrap();
        }
        let config_home = tempfile::tempdir().unwrap();
        let legacy_home = tempfile::tempdir().unwrap();
        let settings_command = logging_create_hook(&log, "settings", None);
        let settings = json!({
            "hooks": {
                "WorktreeCreate": [{
                    "matcher": "",
                    "hooks": [{
                        "type": "command",
                        "command": settings_command.command_text(),
                    }]
                }]
            }
        });
        fs::write(
            config_home.path().join("settings.json"),
            serde_json::to_string_pretty(&settings).unwrap(),
        )
        .unwrap();
        let _homes = PinnedHomes::new(config_home.path(), legacy_home.path());
        let _store = crate::hooks::lock_session_hooks_store();

        let session_id = "r8-worktree-hook-order-create";
        register_session_command(
            session_id,
            HookEvent::WorktreeCreate,
            logging_create_hook(&log, "session", Some(&session_trees)),
        );

        // The callback logs into the same file, so the three tiers share one
        // order record.
        let callback_log = log.clone();
        let callback_target = callback_trees.clone();
        let hooks = configured_worktree_hooks_for(session_id, outside.path())
            .with_worktree_create_callback(Arc::new(move |input: &Value| -> Result<Value> {
                append_log(&callback_log, "callback");
                let name = input["name"].as_str().unwrap_or_default();
                let path = callback_target.join(name);
                fs::create_dir_all(&path).unwrap();
                Ok(json!({
                    "hookSpecificOutput": {
                        "hookEventName": "WorktreeCreate",
                        "worktreePath": path.to_string_lossy(),
                    }
                }))
            }));

        // The production runner's split: one settings command precedes the
        // registered tier, the appended session command follows it.
        assert_eq!(
            hooks.commands_before_registered(HookEvent::WorktreeCreate),
            1,
            "the settings hook is the tier before the callback; the session store is after it"
        );

        let launch = outside.path().join("launch");
        fs::create_dir_all(&launch).unwrap();
        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        let mut session = None;
        enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "tiered" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap();

        let record = session.expect("the hook arm records a session");
        assert_eq!(
            PathBuf::from(&record.worktree_path),
            callback_trees.join("tiered"),
            "the callback's path must win over the later session command"
        );
        assert!(
            !session_trees.join("tiered").exists(),
            "the session hook must not run once the callback supplied the path"
        );
        assert_eq!(
            logged_order(&log),
            ["settings", "callback"],
            "the settings tier runs, then the callback; the session tier is never reached"
        );

        // Second enter: a callback with no output lets the session tier run, so
        // the log shows the callback ahead of it rather than merely beside it.
        fs::write(&log, "").unwrap();
        let quiet_log = log.clone();
        let quiet = configured_worktree_hooks_for(session_id, outside.path())
            .with_worktree_create_callback(Arc::new(move |_input: &Value| -> Result<Value> {
                append_log(&quiet_log, "callback");
                Ok(json!({}))
            }));
        let second_launch = outside.path().join("launch-2");
        fs::create_dir_all(&second_launch).unwrap();
        let mut workspace = Workspace::new(&second_launch, &[]).unwrap();
        let mut session = None;
        enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "after" }),
            "fallback",
            Some(&quiet),
        )
        .unwrap();

        let record = session.expect("the session hook still supplies a path");
        assert_eq!(
            PathBuf::from(&record.worktree_path),
            session_trees.join("after"),
            "with no callback path, the session tier supplies it"
        );
        assert_eq!(
            logged_order(&log),
            ["settings", "callback", "session"],
            "legacy's tier order: settings, registered callback, session"
        );

        crate::hooks::with_session_hooks(|store| store.clear_session_hooks(session_id));
    }

    /// The removal half of the same order. `executeWorktreeRemoveHook` runs
    /// every configured hook and only reports whether one was configured
    /// (`src/utils/hooks.ts:4993-5002`), so the order log is the observable:
    /// settings command, registered callback, session command.
    #[test]
    fn a_registered_remove_callback_runs_between_the_settings_and_session_hooks() {
        let outside = crate::test_support::tempdir();
        let log = outside.path().join("order.log");
        let launch = outside.path().join("launch");
        let worktree = outside.path().join("hooked");
        fs::create_dir_all(&launch).unwrap();
        assert!(
            find_git_root(&launch).is_none(),
            "{} must be outside every repository, or the git arm could pass this test",
            launch.display()
        );
        let record = hook_based_record(&launch, &worktree, "hooked");

        let config_home = tempfile::tempdir().unwrap();
        let legacy_home = tempfile::tempdir().unwrap();
        let settings_command = logging_remove_hook(&log, "settings");
        let settings = json!({
            "hooks": {
                "WorktreeRemove": [{
                    "matcher": "",
                    "hooks": [{
                        "type": "command",
                        "command": settings_command.command_text(),
                    }]
                }]
            }
        });
        fs::write(
            config_home.path().join("settings.json"),
            serde_json::to_string_pretty(&settings).unwrap(),
        )
        .unwrap();
        let _homes = PinnedHomes::new(config_home.path(), legacy_home.path());
        let _store = crate::hooks::lock_session_hooks_store();

        let session_id = "r8-worktree-hook-order-remove";
        register_session_command(
            session_id,
            HookEvent::WorktreeRemove,
            logging_remove_hook(&log, "session"),
        );

        let callback_log = log.clone();
        let hooks = configured_worktree_hooks_for(session_id, &worktree)
            .with_worktree_remove_callback(Arc::new(move |_input: &Value| -> Result<()> {
                append_log(&callback_log, "callback");
                Ok(())
            }));

        assert_eq!(
            hooks.commands_before_registered(HookEvent::WorktreeRemove),
            1,
            "the settings hook is the tier before the callback; the session store is after it"
        );

        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        workspace.switch_root(&worktree).unwrap();
        let mut session = Some(WorktreeSession::from_persisted(&record));
        exit_with_hooks(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
            Some(&hooks),
        )
        .unwrap();

        assert!(session.is_none(), "a successful exit clears the session");
        assert_eq!(workspace.root(), canonical_fixture_dir(&launch).unwrap());
        assert_eq!(
            logged_order(&log),
            ["settings", "callback", "session"],
            "legacy's tier order: settings, registered callback, session"
        );

        crate::hooks::with_session_hooks(|store| store.clear_session_hooks(session_id));
    }

    /// The source `r3-worktree-hooks` could not feed: legacy's registered
    /// callback (`registerHookCallbacks`, `src/bootstrap/state.ts:1419-1434`) is
    /// what `hasWorktreeCreateHook()` counts besides the settings snapshot
    /// (`src/utils/hooks.ts:4913-4919`), and `executeHooksOutsideREPL` runs it
    /// for `hook.type === 'callback'` (`:3086-3150`). A callback-only
    /// configuration used to fall back to git because the runner had no way to
    /// carry one.
    ///
    /// The launch directory is deliberately OUTSIDE every repository, so the git
    /// arm cannot accidentally pass this test.
    #[test]
    fn a_registered_create_callback_makes_enter_take_the_hook_arm() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let trees = outside.path().join("trees");
        fs::create_dir_all(&launch).unwrap();
        fs::create_dir_all(&trees).unwrap();
        assert!(
            find_git_root(&launch).is_none(),
            "{} must be outside every repository, or the git arm could pass this test",
            launch.display()
        );

        // The callback receives the same document a command hook reads on stdin
        // (`executeHooksOutsideREPL` hands it `hookInput`, `:3096`).
        let seen = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&seen);
        let target = trees.clone();
        let hooks = ProcessHooks::new().with_worktree_create_callback(Arc::new(
            move |input: &Value| -> Result<Value> {
                observed.lock().unwrap().push(input.clone());
                let name = input["name"].as_str().unwrap_or_default();
                let path = target.join(name);
                fs::create_dir_all(&path).unwrap();
                // `:3117-3122`: the document whose `worktreePath` becomes the
                // callback's `output`, which `executeWorktreeCreateHook` then
                // trims into the worktree path (`:4942-4956`).
                Ok(json!({
                    "hookSpecificOutput": {
                        "hookEventName": "WorktreeCreate",
                        "worktreePath": path.to_string_lossy(),
                    }
                }))
            },
        ));

        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        let expected_cwd = plain(workspace.root()).to_string_lossy().into_owned();
        let mut session = None;
        let message = enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "callback-hooked" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap();

        let record = session.clone().expect("the callback arm records a session");
        let expected = trees.join("callback-hooked");
        assert!(
            expected.is_dir(),
            "the callback created it: {}",
            expected.display()
        );
        assert_eq!(PathBuf::from(&record.worktree_path), expected);
        assert!(record.hook_based, "the callback arm sets `hookBased`");
        assert_eq!(record.worktree_branch, None);
        assert_eq!(record.original_head_commit, None);
        assert_eq!(workspace.root(), canonical_fixture_dir(&expected).unwrap());
        assert_eq!(
            message,
            format!(
                "Created worktree at {}. The session is now working in the worktree. Use ExitWorktree to leave mid-session, or exit the session to be prompted.",
                expected.display()
            )
        );

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "the callback ran exactly once: {seen:?}");
        assert_eq!(seen[0]["hook_event_name"], "WorktreeCreate");
        assert_eq!(seen[0]["name"], "callback-hooked");
        assert_eq!(
            seen[0]["cwd"].as_str(),
            Some(expected_cwd.as_str()),
            "the callback gets the same filled base input the command hook does"
        );
    }

    /// The removal half of the same source. `executeWorktreeRemoveHook` counts
    /// `hasSnapshotHooks || hasRegisteredHooks` (`src/utils/hooks.ts:4970-4976`),
    /// so a callback-only configuration must be "configured" and must run; the
    /// answer never depends on the callback's output (`:4993-5002`), which is
    /// why this one deletes the tree — the filesystem is the evidence that it
    /// ran at all.
    ///
    /// The tree is outside every repository, so the git arm cannot accidentally
    /// succeed.
    #[test]
    fn a_registered_remove_callback_removes_a_hook_based_worktree() {
        let _process = crate::test_support::CwdGuard::hold();
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let worktree = outside.path().join("callback-tree");
        fs::create_dir_all(&launch).unwrap();
        assert!(
            find_git_root(&launch).is_none(),
            "{} must be outside every repository, or the git arm could pass this test",
            launch.display()
        );
        let record = hook_based_record(&launch, &worktree, "callback-tree");
        fs::write(worktree.join("inside.txt"), "x\n").unwrap();

        let seen = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&seen);
        let hooks = ProcessHooks::new().with_worktree_remove_callback(Arc::new(
            move |input: &Value| -> Result<()> {
                observed.lock().unwrap().push(input.clone());
                let path = input["worktree_path"].as_str().unwrap_or_default();
                fs::remove_dir_all(path)?;
                Ok(())
            },
        ));

        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        workspace.switch_root(&worktree).unwrap();
        let mut session = Some(WorktreeSession::from_persisted(&record));
        let message = exit_with_hooks(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
            Some(&hooks),
        )
        .unwrap();

        assert!(
            !worktree.exists(),
            "the callback deleted {}",
            worktree.display()
        );
        assert!(session.is_none(), "a successful exit clears the session");
        assert_eq!(workspace.root(), canonical_fixture_dir(&launch).unwrap());
        assert_eq!(
            message,
            format!(
                "Exited and removed worktree at {}. Session is now back in {}.",
                record.worktree_path, record.original_cwd
            )
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "the callback ran exactly once: {seen:?}");
        assert_eq!(seen[0]["hook_event_name"], "WorktreeRemove");
        assert_eq!(
            seen[0]["worktree_path"].as_str(),
            Some(worktree.to_string_lossy().as_ref())
        );
    }

    /// The callback is event-scoped and sits where legacy puts it:
    ///
    /// * a `WorktreeRemove` callback is not a `WorktreeCreate` hook, so inside a
    ///   repository `enter` still takes the git arm — `hasWorktreeCreateHook`
    ///   keys on the event (`src/utils/hooks.ts:4911`);
    /// * with a command hook and a callback both configured, the command's
    ///   output wins: `getHooksConfig` pushes the settings snapshot before the
    ///   registered matchers (`:1519-1529`) and `executeWorktreeCreateHook` takes
    ///   the first successful non-empty output (`:4944-4946`).
    #[test]
    fn a_remove_callback_is_not_a_create_hook_and_a_command_hook_still_wins() {
        let (_dir, repo) = repository();
        let remove_only = ProcessHooks::new().with_worktree_remove_callback(Arc::new(
            |_input: &Value| -> Result<()> {
                panic!("a WorktreeRemove callback must not run for a git-based record")
            },
        ));
        assert!(
            !has_worktree_create_hook(Some(&remove_only)),
            "the gate must key on the create source, not on any worktree hook"
        );

        let mut workspace = Workspace::new(&repo, &[]).unwrap();
        let mut session = None;
        enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "gitwins" }),
            "fallback",
            Some(&remove_only),
        )
        .unwrap();
        let record = session.expect("the git arm records a session");
        assert!(
            !record.hook_based,
            "a remove callback alone must not select the hook arm"
        );
        assert_eq!(
            PathBuf::from(&record.worktree_path),
            plain(&repo)
                .join(".claude")
                .join("worktrees")
                .join("gitwins")
        );

        // Precedence: the command hook's tree is the one that comes back.
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let command_trees = outside.path().join("command-trees");
        let callback_trees = outside.path().join("callback-trees");
        fs::create_dir_all(&launch).unwrap();
        fs::create_dir_all(&command_trees).unwrap();
        fs::create_dir_all(&callback_trees).unwrap();

        let callback_target = callback_trees.clone();
        let hooks = ProcessHooks::new()
            .with_command(
                HookEvent::WorktreeCreate,
                create_hook_command(&command_trees),
            )
            .with_worktree_create_callback(Arc::new(move |input: &Value| -> Result<Value> {
                let name = input["name"].as_str().unwrap_or_default();
                let path = callback_target.join(name);
                fs::create_dir_all(&path).unwrap();
                Ok(json!({
                    "hookSpecificOutput": {
                        "hookEventName": "WorktreeCreate",
                        "worktreePath": path.to_string_lossy(),
                    }
                }))
            }));

        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        let mut session = None;
        enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "ordered" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap();
        let record = session.expect("the hook arm records a session");
        assert_eq!(
            PathBuf::from(&record.worktree_path),
            command_trees.join("ordered"),
            "the command hook's output must win, as the settings source runs first"
        );
    }

    /// The session store's `FunctionHook` entries are NOT a worktree source,
    /// and this test keeps it that way instead of half-wiring a registry.
    ///
    /// Legacy's `hasWorktreeCreateHook()` never reads `AppState.sessionHooks`
    /// (`src/utils/hooks.ts:4910-4920`), and `executeHooksOutsideREPL` rejects
    /// `type: 'function'` outside the REPL (`:3172-3186`), so a function hook
    /// there can never supply a worktree path in legacy either. This port's
    /// store keeps only the hook's identity — a callback is not plain data the
    /// store can hold — so the runner's registered-callback slot is the bridge,
    /// not the store.
    #[test]
    fn a_session_function_hook_does_not_select_the_create_arm() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        fs::create_dir_all(&launch).unwrap();
        let config_home = tempfile::tempdir().unwrap();
        let legacy_home = tempfile::tempdir().unwrap();
        let _homes = PinnedHomes::new(config_home.path(), legacy_home.path());
        let _store = crate::hooks::lock_session_hooks_store();

        let session_id = "r7-worktree-function-hooks-store";
        crate::hooks::with_session_hooks(|store| {
            store.clear_session_hooks(session_id);
            store.add_function_hook(
                session_id,
                HookEvent::WorktreeCreate,
                "",
                "function hooks cannot return a worktree path",
                None,
                Some("r7-fn-1"),
            );
        });

        let hooks = configured_worktree_hooks_for(session_id, outside.path());
        assert!(
            !has_worktree_create_hook(Some(&hooks)),
            "a session function hook must not make legacy's gate true"
        );

        // The arm it would otherwise take is legacy's git-only refusal, not a
        // half-run function hook and not a silent git attempt outside a repo.
        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        let mut session = None;
        let error = enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "fn-only" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "Cannot create a worktree: not in a git repository and no WorktreeCreate hooks are configured. Configure WorktreeCreate/WorktreeRemove hooks in settings.json to use worktree isolation with other VCS systems."
        );
        assert!(session.is_none());

        crate::hooks::with_session_hooks(|store| store.clear_session_hooks(session_id));
    }

    /// `executeWorktreeCreateHook`'s two failure sentences (`:4947-4954`) carry
    /// the callback's own text, with legacy's `callback` label
    /// (`${r.command}: ${r.output.trim() || 'no output'}`, `:4950`).
    #[test]
    fn a_registered_create_callback_failure_uses_legacys_message() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        fs::create_dir_all(&launch).unwrap();
        let mut workspace = Workspace::new(&launch, &[]).unwrap();

        // A thrown callback is `succeeded: false` with the thrown message as its
        // output (`:3134-3148`).
        let failing = ProcessHooks::new().with_worktree_create_callback(Arc::new(
            |_input: &Value| -> Result<Value> { Err(anyhow::anyhow!("boom")) },
        ));
        let mut session = None;
        let error = enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "thrown" }),
            "fallback",
            Some(&failing),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(error, "WorktreeCreate hook failed: callback: boom");
        assert!(session.is_none(), "a failed create records nothing");

        // A document with no path contributes no output, so the batch has none
        // and legacy says so (`:4951-4953`).
        let quiet = ProcessHooks::new().with_worktree_create_callback(Arc::new(
            |_input: &Value| -> Result<Value> { Ok(json!({})) },
        ));
        let error = enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "quiet" }),
            "fallback",
            Some(&quiet),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(error, "WorktreeCreate hook failed: no successful output");
        assert!(session.is_none());
    }

    /// Task 2: every base field `WorktreeCreate` can know is on the wire.
    /// Legacy's `createBaseHookInput` fills `session_id`, `transcript_path` and
    /// `cwd` (`src/utils/hooks.ts:300-325`); before this lane the port sent
    /// `""`, `""` and the process cwd.
    #[test]
    fn a_worktree_create_hook_receives_the_filled_base_input() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let trees = outside.path().join("trees");
        fs::create_dir_all(&launch).unwrap();
        fs::create_dir_all(&trees).unwrap();
        let capture = outside.path().join("create-input.json");
        let config_home = tempfile::tempdir().unwrap();
        let legacy_home = tempfile::tempdir().unwrap();
        let _homes = PinnedHomes::new(config_home.path(), legacy_home.path());

        let session_id = "r3-worktree-hooks-base-input";
        let mut hooks = ProcessHooks::new().with_command(
            HookEvent::WorktreeCreate,
            capturing_create_hook_command(&trees, &capture),
        );
        hooks.set_session_id(session_id);

        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        // The session cwd the hook must be told about: `Workspace::root()` is
        // canonicalized, which is exactly why the expectation is taken from it
        // rather than from the raw temp path.
        let expected_cwd = plain(workspace.root()).to_string_lossy().into_owned();
        let mut session = None;
        enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "observed" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap();

        let payload = captured_payload(&capture);
        assert_eq!(payload["session_id"], session_id);
        assert_eq!(payload["hook_event_name"], "WorktreeCreate");
        assert_eq!(payload["name"], "observed");
        assert_eq!(
            payload["cwd"].as_str(),
            Some(expected_cwd.as_str()),
            "`cwd` is the session cwd, not whatever the process directory happens to be"
        );
        let transcript = payload["transcript_path"]
            .as_str()
            .unwrap_or_else(|| panic!("transcript_path must be a string: {payload}"));
        assert!(
            !transcript.is_empty(),
            "legacy always has a transcript path"
        );
        let data_dir = crate::bootstrap::LifecyclePaths::resolve()
            .expect("a pinned config home resolves")
            .data_dir;
        let expected = crate::git_operation::session_transcript_path(
            &data_dir,
            Path::new(&expected_cwd),
            session_id,
        );
        assert_eq!(
            PathBuf::from(transcript),
            expected,
            "the transcript is the session's JSONL under the launch project directory"
        );
    }

    /// Task 2 for the removal arm, whose `cwd` is the value legacy's `getCwd()`
    /// still reports at cleanup time — the worktree — while the transcript is
    /// keyed on the launch directory (`src/utils/worktree.ts:822-825`,
    /// `src/utils/sessionStorage.ts:202-225`).
    #[test]
    fn a_worktree_remove_hook_receives_the_filled_base_input() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let worktree = outside.path().join("hooked");
        fs::create_dir_all(&launch).unwrap();
        let record = hook_based_record(&launch, &worktree, "hooked");
        let capture = outside.path().join("remove-input.json");
        let config_home = tempfile::tempdir().unwrap();
        let legacy_home = tempfile::tempdir().unwrap();
        let _homes = PinnedHomes::new(config_home.path(), legacy_home.path());

        let session_id = "r3-worktree-hooks-remove-input";
        let mut hooks = ProcessHooks::new().with_command(
            HookEvent::WorktreeRemove,
            capturing_remove_hook_command(&capture),
        );
        hooks.set_session_id(session_id);

        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        workspace.switch_root(&worktree).unwrap();
        // The session cwd at cleanup time: still the worktree, because legacy's
        // `getCwd()` is state and `cleanupWorktree` has not moved it yet.
        let expected_cwd = plain(workspace.root()).to_string_lossy().into_owned();
        let mut session = Some(WorktreeSession::from_persisted(&record));
        exit_with_hooks(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
            Some(&hooks),
        )
        .unwrap();

        let payload = captured_payload(&capture);
        assert_eq!(payload["session_id"], session_id);
        assert_eq!(payload["hook_event_name"], "WorktreeRemove");
        assert_eq!(
            PathBuf::from(payload["worktree_path"].as_str().unwrap()),
            plain(&worktree)
        );
        assert_eq!(
            payload["cwd"].as_str(),
            Some(expected_cwd.as_str()),
            "`getCwd()` has not moved back yet when cleanupWorktree runs"
        );
        let data_dir = crate::bootstrap::LifecyclePaths::resolve()
            .expect("a pinned config home resolves")
            .data_dir;
        let expected =
            crate::git_operation::session_transcript_path(&data_dir, &plain(&launch), session_id);
        assert_eq!(
            PathBuf::from(payload["transcript_path"].as_str().unwrap()),
            expected,
            "the transcript stays under the launch project directory"
        );
    }

    /// Task 1 for the create arm: the hook's CHILD PROCESS spawns in the session
    /// cwd. Legacy's `execCommandHook` passes `cwd: safeCwd` from `getCwd()`
    /// (`src/utils/hooks.ts:929-932`), which at create time is the launch
    /// directory — the hook runs before `createWorktreeForSession` chdirs
    /// (`src/utils/worktree.ts:715-728`). Before this lane the runner carried
    /// only the session id, so the child inherited whatever directory the
    /// process happened to be in, which the payload (`cwd`) already disagreed
    /// with.
    #[test]
    fn a_worktree_create_hook_spawns_in_the_launch_root() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let trees = outside.path().join("trees");
        fs::create_dir_all(&launch).unwrap();
        fs::create_dir_all(&trees).unwrap();
        let capture = outside.path().join("create-input.json");
        let cwd_capture = outside.path().join("create-pwd.txt");
        let config_home = tempfile::tempdir().unwrap();
        let legacy_home = tempfile::tempdir().unwrap();
        let _homes = PinnedHomes::new(config_home.path(), legacy_home.path());
        let _store = crate::hooks::lock_session_hooks_store();

        let session_id = "r4-worktree-hooks-create-cwd";
        register_session_command(
            session_id,
            HookEvent::WorktreeCreate,
            cwd_capturing_create_hook_command(&trees, &capture, &cwd_capture),
        );

        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        // `Workspace::root()` is canonicalized; the runner is expected to hold
        // the de-verbatim form of it (see `configured_worktree_hooks_for`).
        let expected = plain(workspace.root());
        let hooks = configured_worktree_hooks_for(session_id, workspace.root());
        assert_eq!(
            hooks.session_cwd(),
            Some(expected.as_path()),
            "the production runner must carry the session root, not the process cwd"
        );

        let mut session = None;
        enter_with_hooks(
            &mut workspace,
            &mut session,
            &json!({ "name": "spawned" }),
            "fallback",
            Some(&hooks),
        )
        .unwrap();

        assert_eq!(
            captured_dir(&cwd_capture),
            expected,
            "the WorktreeCreate child must run in the launch root"
        );
        // The payload half is R3's and does not change: both now name the same
        // directory, which is the point.
        let payload = captured_payload(&capture);
        let expected_text = expected.to_string_lossy().into_owned();
        assert_eq!(payload["cwd"].as_str(), Some(expected_text.as_str()));
        let record = session.expect("the hook arm records a session");
        assert!(record.hook_based);
        assert_eq!(
            PathBuf::from(&record.worktree_path),
            trees.join("spawned"),
            "the hook still supplies the worktree path"
        );

        crate::hooks::with_session_hooks(|store| store.clear_session_hooks(session_id));
    }

    /// Task 1 for the remove arm: the child spawns in the session cwd, which is
    /// still the worktree when cleanup runs. `cleanupWorktree` chdirs to
    /// `originalCwd` (`src/utils/worktree.ts:823`), but `getCwd()` is session
    /// state and does not move (`src/utils/cwd.ts:19-32`), so `execCommandHook`
    /// resolves `safeCwd` to the worktree (`src/utils/hooks.ts:929-932`) — the
    /// same directory the payload's `cwd` reports. A deleted worktree falls back
    /// to the process directory, which that chdir made `original_cwd`.
    #[test]
    fn a_worktree_remove_hook_spawns_in_the_session_worktree() {
        let outside = crate::test_support::tempdir();
        let launch = outside.path().join("launch");
        let worktree = outside.path().join("hooked");
        fs::create_dir_all(&launch).unwrap();
        let record = hook_based_record(&launch, &worktree, "hooked");
        let capture = outside.path().join("remove-input.json");
        let cwd_capture = outside.path().join("remove-pwd.txt");
        let config_home = tempfile::tempdir().unwrap();
        let legacy_home = tempfile::tempdir().unwrap();
        let _homes = PinnedHomes::new(config_home.path(), legacy_home.path());
        let _store = crate::hooks::lock_session_hooks_store();

        let session_id = "r4-worktree-hooks-remove-cwd";
        register_session_command(
            session_id,
            HookEvent::WorktreeRemove,
            cwd_capturing_remove_hook_command(&capture, &cwd_capture),
        );

        let mut workspace = Workspace::new(&launch, &[]).unwrap();
        workspace.switch_root(&worktree).unwrap();
        let expected = plain(workspace.root());
        let hooks = configured_worktree_hooks_for(session_id, workspace.root());

        let mut session = Some(WorktreeSession::from_persisted(&record));
        exit_with_hooks(
            &mut workspace,
            &mut session,
            &json!({"action": "remove", "discard_changes": true}),
            Some(&hooks),
        )
        .unwrap();

        assert_eq!(
            captured_dir(&cwd_capture),
            expected,
            "the WorktreeRemove child runs in the worktree the session is still in"
        );
        let payload = captured_payload(&capture);
        let expected_text = expected.to_string_lossy().into_owned();
        assert_eq!(payload["cwd"].as_str(), Some(expected_text.as_str()));

        crate::hooks::with_session_hooks(|store| store.clear_session_hooks(session_id));
    }
}
