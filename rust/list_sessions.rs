//! SDK session listing: a port of `src/utils/listSessionsImpl.ts` (410 L) and
//! the portable worktree probe it calls
//! (`src/utils/getWorktreePathsPortable.ts`, 27 L).
//!
//! `listSessionsImpl` answers the SDK's `listSessions({dir, limit, offset,
//! includeWorktrees})`: every session under one project directory (and,
//! optionally, its git worktrees) or across all projects, newest first and
//! paged. It is deliberately metadata-only — a stat pass plus one 64 KiB
//! head/tail read per surviving candidate, never a full transcript parse — so
//! `limit: 20` over a directory holding a thousand sessions costs a thousand
//! stats and about twenty content reads.
//!
//! The field-level half of that already lives in [`crate::session_jsonl`]:
//! the bounded window ([`read_session_lite`]), the JSON string scans, the
//! first-prompt extractor, the first-line sidechain probe, the type-scoped tag
//! scan and the ISO timestamp parse. This module adds the part those
//! primitives do not cover: candidate discovery, the sort/limit walk with its
//! post-filter dedupe, the project/worktree directory expansion, and the
//! [`SessionInfo`] projection.
//!
//! What the legacy file does that is easy to get wrong, and is preserved here:
//!
//! * `limit: 0` and `offset: 0` mean "no limit": neither is a paging request,
//!   so the whole candidate set is read and sorted by its real mtimes
//!   (`read_all_and_sort`) instead of taking the stat-then-batch path.
//! * `offset` alone still forces the stat pass: the walk has to skip rows
//!   before reading past them.
//! * Filtering happens *after* reading, not during discovery: a sidechain
//!   transcript or a metadata-only file costs a read and then drops out, and
//!   dedupe runs on survivors so the newest readable copy of a session id
//!   wins (`apply_sort_and_limit`'s `seen` set).
//! * The worktree scan never matches a project directory by raw prefix for a
//!   short path: `/root/project` must not pick up `/root/project-foo`.
//!
//! Two Rust-side additions, both documented at their definitions: [`SessionInfo`]
//! carries the transcript path its row came from (the SDK shape omits it, but
//! `/resume` restores by importing that file), and the home directory is a
//! parameter of [`list_sessions_in_home`] so tests (and callers that already
//! resolved it) do not have to mutate the process environment.

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::session::{
    MAX_SANITIZED_PATH_LENGTH, find_legacy_project_dir, legacy_config_home, legacy_projects_dir,
    sanitize_path,
};
use crate::session_jsonl::{
    LiteSessionFile, extract_first_prompt_from_head, extract_json_string_field,
    extract_last_json_string_field, extract_session_tag, head_is_sidechain, is_legacy_uuid,
    parse_iso_timestamp_ms, read_session_lite, stat_millis,
};

/// Legacy `SessionInfo` (`src/utils/listSessionsImpl.ts:33-45`), plus the
/// transcript the row was read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub session_id: String,
    /// Legacy `customTitle` for a user title, else the tail's `lastPrompt` or
    /// `summary`, else the first prompt. A session with no title, summary or
    /// prompt at all is filtered out in [`parse_session_info_from_lite`], so
    /// this is never empty.
    pub summary: String,
    /// Epoch milliseconds.
    pub last_modified: u64,
    pub file_size: u64,
    pub custom_title: Option<String>,
    pub first_prompt: Option<String>,
    pub git_branch: Option<String>,
    /// The transcript's own `cwd` field, else the project path the candidate
    /// was discovered under (legacy `projectPath`).
    pub cwd: Option<String>,
    pub tag: Option<String>,
    /// Epoch ms from the first entry's ISO timestamp. `None` when the head
    /// carries no parseable timestamp.
    pub created_at: Option<u64>,
    /// Rust-side addition, not part of legacy's SDK type: the `.jsonl` this
    /// row came from. Legacy's CLI resolves the transcript again from the
    /// session id (`resolveSessionFilePath`); the Rust `/resume` path imports
    /// the file directly, and a worktree row is only reachable through the
    /// exact path the walker found.
    pub file_path: PathBuf,
}

/// Legacy `ListSessionsOptions` (`src/utils/listSessionsImpl.ts:47-66`).
#[derive(Clone, Debug, Default)]
pub struct ListSessionsOptions {
    /// Project directory to list. `None` lists every project directory.
    pub dir: Option<PathBuf>,
    /// Maximum number of sessions to return. `Some(0)` means "no limit",
    /// matching legacy's `limit && limit > 0` test.
    pub limit: Option<usize>,
    /// Sessions to skip from the start of the sorted set. `None` is legacy's
    /// `offset ?? 0`.
    pub offset: Option<usize>,
    /// Include the sessions of every git worktree of `dir`. `None` is
    /// legacy's `includeWorktrees ?? true`.
    pub include_worktrees: Option<bool>,
}

/// One discovered transcript before its metadata is read.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub session_id: String,
    pub file_path: PathBuf,
    /// Epoch milliseconds from the stat pass, or 0 when the caller asked for
    /// no stat (`listCandidates(..., doStat: false)`); [`read_candidate`] then
    /// keeps the mtime read with the file window.
    pub mtime: u64,
    /// Project path used as the `cwd` fallback when the file has no `cwd`.
    pub project_path: Option<String>,
    /// Resolved, case-normalized path used as the stable tie-break when two
    /// copies of a session share an mtime.
    pub normalized_path: String,
}

/// Legacy `READ_BATCH_SIZE` (`src/utils/listSessionsImpl.ts:224`): candidates
/// are read in batches of 32 while walking the sorted list.
const READ_BATCH_SIZE: usize = 32;

/// `getWorktreePathsPortable`'s `execFile` timeout
/// (`src/utils/getWorktreePathsPortable.ts:16`).
const WORKTREE_GIT_TIMEOUT: Duration = Duration::from_millis(5000);

/// Legacy `listSessionsImpl(options)` (`src/utils/listSessionsImpl.ts:439-454`).
///
/// The config home (`~/.doge`, or `CLAUDE_CONFIG_DIR`) is resolved here, as
/// legacy's `getProjectsDir()` does. A home that cannot be resolved is the one
/// error legacy's promise rejects with (`getClaudeConfigHomeDir` throws); every
/// per-directory failure below is one of legacy's `catch` arms and yields an
/// empty list instead.
pub fn list_sessions_impl(options: &ListSessionsOptions) -> Result<Vec<SessionInfo>> {
    Ok(list_sessions_in_home(&legacy_config_home()?, options))
}

/// [`list_sessions_impl`] with the config home supplied by the caller.
///
/// `config_home` is the directory legacy calls the Claude config home — the
/// parent of `projects/`. It is a parameter so a caller that already resolved
/// it (the `/resume` picker, which has a data home) and a test driving a
/// temporary tree do not have to read or mutate `CLAUDE_CONFIG_DIR`.
pub fn list_sessions_in_home(
    config_home: &Path,
    options: &ListSessionsOptions,
) -> Vec<SessionInfo> {
    let offset = options.offset.unwrap_or(0);
    // Legacy `:444-446`: only stat when the sorted order is needed before
    // every candidate is read. `limit: 0` is "no limit", so it does not.
    let do_stat = options.limit.is_some_and(|limit| limit > 0) || offset > 0;

    let candidates = match &options.dir {
        Some(dir) => gather_project_candidates(
            config_home,
            dir,
            options.include_worktrees.unwrap_or(true),
            do_stat,
        ),
        None => gather_all_candidates(config_home, do_stat),
    };

    if !do_stat {
        return read_all_and_sort(&candidates);
    }
    apply_sort_and_limit(candidates, options.limit, offset)
}

// ---------------------------------------------------------------------------
// Field extraction — legacy `parseSessionInfoFromLite`
// ---------------------------------------------------------------------------

/// Legacy `parseSessionInfoFromLite` (`src/utils/listSessionsImpl.ts:79-149`).
///
/// Returns `None` for a sidechain transcript or for a metadata-only file with
/// no extractable summary, which is what removes both from the SDK listing.
///
/// The precedence is listSessionsImpl's own, not `readLiteMetadata`'s, so this
/// function deliberately does not build on
/// [`lite_metadata_from_window`](crate::session_jsonl::lite_metadata_from_window):
/// the title chain here is a `||` chain (an empty `customTitle` falls through
/// to the AI title), `firstPrompt` is the head scan alone, and `summary` folds
/// the tail's `lastPrompt`/`summary` in front of it.
///
/// `file_path` is the Rust-side fourth argument (legacy's third positional
/// argument is `projectPath`); it is stored as [`SessionInfo::file_path`].
pub fn parse_session_info_from_lite(
    session_id: &str,
    file_path: &Path,
    lite: &LiteSessionFile,
    project_path: Option<&str>,
) -> Option<SessionInfo> {
    // `:86-94`: only the first line decides sidechain status.
    if head_is_sidechain(&lite.head) {
        return None;
    }
    let custom_title = [
        extract_last_json_string_field(&lite.tail, "customTitle"),
        extract_last_json_string_field(&lite.head, "customTitle"),
        extract_last_json_string_field(&lite.tail, "aiTitle"),
        extract_last_json_string_field(&lite.head, "aiTitle"),
    ]
    .into_iter()
    .flatten()
    .find(|value| !value.is_empty());
    // The portable `extractFirstPromptFromHead` has no built-in-command set:
    // every `<command-name>` match is remembered as a fallback and never
    // expanded with its arguments. Treating every command name as built-in is
    // exactly that behaviour in the shared extractor, whose other rules (bash
    // input, meta/tool-result skips, 200-character cut) are the same.
    let first_prompt = truthy(Some(extract_first_prompt_from_head(
        &lite.head,
        &|_: &str| true,
    )));
    // `:106-111`: the first entry's ISO timestamp, `Date.parse`d.
    let created_at = extract_json_string_field(&lite.head, "timestamp")
        .and_then(|value| parse_iso_timestamp_ms(&value));
    // `:115-119`: title, then what the user was last doing, then the fallback.
    let summary = custom_title
        .clone()
        .or_else(|| truthy(extract_last_json_string_field(&lite.tail, "lastPrompt")))
        .or_else(|| truthy(extract_last_json_string_field(&lite.tail, "summary")))
        .or_else(|| first_prompt.clone())?;
    let git_branch = truthy(extract_last_json_string_field(&lite.tail, "gitBranch"))
        .or_else(|| truthy(extract_json_string_field(&lite.head, "gitBranch")));
    let cwd = truthy(extract_json_string_field(&lite.head, "cwd"))
        .or_else(|| project_path.map(ToOwned::to_owned));
    Some(SessionInfo {
        session_id: session_id.to_owned(),
        summary,
        last_modified: lite.mtime,
        file_size: lite.size,
        custom_title,
        first_prompt,
        git_branch,
        cwd,
        // `:132-135`: only a `{"type":"tag"` line counts, so a `tag` key in a
        // tool input cannot win over the session's own tag.
        tag: extract_session_tag(&lite.tail),
        created_at,
        file_path: file_path.to_path_buf(),
    })
}

/// JS truthiness for a scanned string: `""` is falsy, so legacy's `||` chain
/// moves on to the next source.
fn truthy(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

// ---------------------------------------------------------------------------
// Candidate discovery — stat-only pass
// ---------------------------------------------------------------------------

/// Legacy `listCandidates` (`src/utils/listSessionsImpl.ts:169-198`): the
/// `<uuid>.jsonl` files of one project directory, optionally stat'ed.
///
/// A missing or unreadable directory is legacy's `catch` arm and yields an
/// empty list. The UUID check is `validateUuid` on the stem, so a hand-named
/// transcript in a project directory is never a resume candidate here.
/// `doStat: false` leaves `mtime` at 0; the caller must sort and dedupe after
/// reading the file contents instead.
pub fn list_candidates(
    project_dir: &Path,
    do_stat: bool,
    project_path: Option<&str>,
) -> Vec<Candidate> {
    let Ok(entries) = fs::read_dir(project_dir) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = file_name.strip_suffix(".jsonl") else {
            continue;
        };
        if !is_legacy_uuid(stem) {
            continue;
        }
        let file_path = entry.path();
        let mtime = if do_stat {
            let Ok(metadata) = fs::metadata(&file_path) else {
                continue;
            };
            stat_millis(metadata.modified()).unwrap_or(0)
        } else {
            0
        };
        let normalized_path = normalized_path_key(&file_path);
        candidates.push(Candidate {
            session_id: stem.to_owned(),
            file_path,
            mtime,
            project_path: project_path.map(ToOwned::to_owned),
            normalized_path,
        });
    }
    candidates
}

/// Legacy `readCandidate` (`src/utils/listSessionsImpl.ts:204-216`).
fn read_candidate(candidate: &Candidate) -> Option<SessionInfo> {
    let lite = read_session_lite(&candidate.file_path)?;
    let mut info = parse_session_info_from_lite(
        &candidate.session_id,
        &candidate.file_path,
        &lite,
        candidate.project_path.as_deref(),
    )?;
    // The stat-pass mtime is the sort key; with `doStat: false` it is a 0
    // placeholder and the window's own mtime stands.
    if candidate.mtime > 0 {
        info.last_modified = candidate.mtime;
    }
    Some(info)
}

// ---------------------------------------------------------------------------
// Sort + limit
// ---------------------------------------------------------------------------

/// Legacy `compareDesc` (`src/utils/listSessionsImpl.ts:230-233`):
/// `lastModified` descending, then session id descending, so an mtime tie has
/// a deterministic order across runs and filesystems.
fn compare_desc(left: &Candidate, right: &Candidate) -> std::cmp::Ordering {
    right
        .mtime
        .cmp(&left.mtime)
        .then_with(|| right.session_id.cmp(&left.session_id))
        .then_with(|| right.normalized_path.cmp(&left.normalized_path))
}

/// Legacy `applySortAndLimit` (`src/utils/listSessionsImpl.ts:235-271`).
///
/// Candidates are sorted before anything is read, then read in batches until
/// `limit` survivors have been collected. Dedupe is post-filter on purpose: a
/// session whose newest-mtime copy is unreadable must not disappear in favour
/// of an older readable copy, so the walk keeps the first *readable* copy it
/// meets in mtime order.
fn apply_sort_and_limit(
    mut candidates: Vec<Candidate>,
    limit: Option<usize>,
    offset: usize,
) -> Vec<SessionInfo> {
    candidates.sort_by(compare_desc);

    // `limit: 0` means "no limit" (legacy `:244`).
    let want = limit.filter(|limit| *limit > 0).unwrap_or(usize::MAX);
    let mut sessions: Vec<SessionInfo> = Vec::new();
    let mut skipped = 0usize;
    let mut seen: HashSet<String> = HashSet::new();
    let mut index = 0usize;
    while index < candidates.len() && sessions.len() < want {
        let batch_end = (index + READ_BATCH_SIZE).min(candidates.len());
        let results: Vec<Option<SessionInfo>> = candidates[index..batch_end]
            .iter()
            .map(read_candidate)
            .collect();
        for result in results {
            // Legacy's inner loop checks the limit before advancing `i`, so a
            // batch that fills the last slot stops walking where it stopped.
            if sessions.len() >= want {
                break;
            }
            index += 1;
            let Some(info) = result else {
                continue;
            };
            if !seen.insert(info.session_id.clone()) {
                continue;
            }
            if skipped < offset {
                skipped += 1;
                continue;
            }
            sessions.push(info);
        }
    }
    sessions
}

/// Legacy `readAllAndSort` (`src/utils/listSessionsImpl.ts:278-299`): the
/// no-paging path. Every candidate is read, deduped by session id on the real
/// mtimes from the file window, then sorted newest first.
fn read_all_and_sort(candidates: &[Candidate]) -> Vec<SessionInfo> {
    let mut by_id: HashMap<String, SessionInfo> = HashMap::new();
    for info in candidates.iter().filter_map(read_candidate) {
        match by_id.entry(info.session_id.clone()) {
            Entry::Occupied(mut existing) => {
                let better = info.last_modified > existing.get().last_modified
                    || (info.last_modified == existing.get().last_modified
                        && normalized_path_key(&info.file_path)
                            > normalized_path_key(&existing.get().file_path));
                if better {
                    existing.insert(info);
                }
            }
            Entry::Vacant(entry) => {
                entry.insert(info);
            }
        }
    }
    let mut sessions: Vec<SessionInfo> = by_id.into_values().collect();
    sessions.sort_by(|left, right| {
        right
            .last_modified
            .cmp(&left.last_modified)
            .then_with(|| right.session_id.cmp(&left.session_id))
            .then_with(|| {
                normalized_path_key(&right.file_path).cmp(&normalized_path_key(&left.file_path))
            })
    });
    sessions
}

// ---------------------------------------------------------------------------
// Project directory enumeration (single project vs all projects)
// ---------------------------------------------------------------------------

/// Legacy `canonicalizePath` (`src/utils/sessionStoragePortable.ts:339-345`):
/// realpath plus NFC, falling back to NFC alone when realpath fails (the
/// directory does not exist yet).
///
/// The Windows verbatim prefix `fs::canonicalize` returns is stripped: Node's
/// `realpath` reports the normal spelling and every worktree comparison
/// downstream is `sanitizePath(...) == directory name` string equality against
/// the names on disk.
pub fn canonicalize_path(dir: &Path) -> PathBuf {
    match fs::canonicalize(dir) {
        Ok(resolved) => crate::config::normalize_path_nfc(&plain_path(&resolved)),
        Err(_) => crate::config::normalize_path_nfc(dir),
    }
}

/// Stable, case-normalized key for deterministic same-mtime tie-breaks.
fn normalized_path_key(path: &Path) -> String {
    let text = crate::config::normalize_path_nfc(path)
        .to_string_lossy()
        .into_owned();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

/// Drop the `\\?\` / `\\?\UNC\server\share` verbatim form Node never produces.
fn plain_path(path: &Path) -> PathBuf {
    let text = path.as_os_str().to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// Legacy `getWorktreePathsPortable(cwd)`
/// (`src/utils/getWorktreePathsPortable.ts:12-27`): the `worktree` lines of
/// `git worktree list --porcelain`, prefix-stripped and NFC-normalized.
///
/// Every failure collapses to `[]` — a spawn failure, a non-zero exit (the
/// promisified `execFile` rejects), the 5 s timeout, and empty stdout. Git
/// always lists the main worktree, so a result of length <= 1 means "no linked
/// worktrees" to the caller.
pub fn get_worktree_paths_portable(cwd: &Path) -> Vec<PathBuf> {
    let Some(stdout) = git_stdout_with_timeout(
        cwd,
        &["worktree", "list", "--porcelain"],
        WORKTREE_GIT_TIMEOUT,
    ) else {
        return Vec::new();
    };
    parse_worktree_listing(&stdout)
}

/// The parsing half of `getWorktreePathsPortable`, split out so the line rule
/// is testable without a repository. `split('\n')` (not `lines()`) keeps
/// legacy's exact behaviour for a CRLF listing.
fn parse_worktree_listing(stdout: &str) -> Vec<PathBuf> {
    stdout
        .split('\n')
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(|path| crate::config::normalize_path_nfc(Path::new(path)))
        .collect()
}

/// Run `git <args>` in `cwd` and return stdout when it exits successfully
/// inside `timeout`.
///
/// The pipe is drained on a helper thread so a large worktree listing cannot
/// fill the pipe buffer and deadlock the child that this thread is waiting on;
/// on timeout the child is killed before the reader is joined. `stderr` is
/// discarded because legacy ignores it (`getWorktreePathsPortable` only reads
/// `stdout`).
fn git_stdout_with_timeout(cwd: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut buffer = Vec::new();
        let _ = pipe.read_to_end(&mut buffer);
        let _ = sender.send(buffer);
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    // A grandchild can keep the inherited stdout pipe open after `git` exits.
    // Waiting on `read_to_end` would then hang `list_sessions` indefinitely, so
    // the drain thread reports through a channel and is abandoned on timeout.
    // Killing the direct child above is best-effort; the caller still returns.
    let remaining = deadline.saturating_duration_since(Instant::now());
    let bytes = receiver.recv_timeout(remaining).ok()?;
    if !status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Legacy `gatherProjectCandidates` (`src/utils/listSessionsImpl.ts:309-401`)
/// without the worktree probe, which [`gather_project_candidates`] supplies.
fn gather_project_candidates_in(
    config_home: &Path,
    canonical_dir: &Path,
    worktree_paths: &[PathBuf],
    do_stat: bool,
) -> Vec<Candidate> {
    let project_path = canonical_dir.to_string_lossy().into_owned();
    // `:328-332`: no linked worktrees — just this project's directory.
    if worktree_paths.len() <= 1 {
        let Some(project_dir) = find_project_dir(config_home, canonical_dir) else {
            return Vec::new();
        };
        return list_candidates(&project_dir, do_stat, Some(&project_path));
    }

    let projects_dir = legacy_projects_dir(config_home);
    let case_insensitive = cfg!(windows);

    // `:340-347`: longest sanitized prefix first, so a nested worktree wins
    // over the repository root it lives in.
    let mut indexed: Vec<(PathBuf, String)> = worktree_paths
        .iter()
        .map(|path| {
            let sanitized = sanitize_path(&path.to_string_lossy());
            let prefix = if case_insensitive {
                sanitized.to_lowercase()
            } else {
                sanitized
            };
            (path.clone(), prefix)
        })
        .collect();
    indexed.sort_by(|left, right| right.1.len().cmp(&left.1.len()));

    let Ok(dirents) = fs::read_dir(&projects_dir) else {
        // `:350-357`: a projects directory that cannot be read falls back to
        // the single project dir.
        let Some(project_dir) = find_project_dir(config_home, canonical_dir) else {
            return Vec::new();
        };
        return list_candidates(&project_dir, do_stat, Some(&project_path));
    };

    let mut all: Vec<Candidate> = Vec::new();
    let mut seen_dirs: HashSet<String> = HashSet::new();

    // `:361-371`: always include the user's actual directory, which may be a
    // subdirectory of a worktree root and therefore match no prefix.
    if let Some(project_dir) = find_project_dir(config_home, canonical_dir) {
        let dir_base = project_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        seen_dirs.insert(if case_insensitive {
            dir_base.to_lowercase()
        } else {
            dir_base
        });
        all.extend(list_candidates(&project_dir, do_stat, Some(&project_path)));
    }

    for entry in dirents.flatten() {
        // `dirent.isDirectory()` does not follow a symlink; neither does
        // `DirEntry::file_type()`.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let raw_name = entry.file_name().to_string_lossy().into_owned();
        let dir_name = if case_insensitive {
            raw_name.to_lowercase()
        } else {
            raw_name
        };
        if seen_dirs.contains(&dir_name) {
            continue;
        }
        for (worktree_path, prefix) in &indexed {
            // `:378-385`: exact match for a short path (so `/root/project`
            // cannot match `/root/project-foo`); the `startsWith` arm exists
            // for a truncated name, where the hash suffix may differ between
            // Bun and Node.
            let is_match = dir_name == *prefix
                || (prefix.len() >= MAX_SANITIZED_PATH_LENGTH
                    && dir_name.starts_with(&format!("{prefix}-")));
            if is_match {
                seen_dirs.insert(dir_name.clone());
                let worktree_text = worktree_path.to_string_lossy().into_owned();
                all.extend(list_candidates(
                    &entry.path(),
                    do_stat,
                    Some(&worktree_text),
                ));
                break;
            }
        }
    }

    all
}

/// Legacy `gatherProjectCandidates`: canonicalize `dir`, probe its worktrees,
/// then scan every project directory those worktrees map to.
fn gather_project_candidates(
    config_home: &Path,
    dir: &Path,
    include_worktrees: bool,
    do_stat: bool,
) -> Vec<Candidate> {
    let canonical_dir = canonicalize_path(dir);
    let worktree_paths = if include_worktrees {
        get_worktree_paths_portable(&canonical_dir)
    } else {
        Vec::new()
    };
    gather_project_candidates_in(config_home, &canonical_dir, &worktree_paths, do_stat)
}

/// Legacy `findProjectDir` (`src/utils/sessionStoragePortable.ts:354-380`):
/// the exact sanitized project directory, else the long-path prefix scan that
/// tolerates the Bun-vs-Node hash mismatch. `None` when neither matches.
pub(crate) fn find_project_dir(config_home: &Path, dir: &Path) -> Option<PathBuf> {
    find_legacy_project_dir(config_home, dir)
}

/// Legacy `gatherAllCandidates` (`src/utils/listSessionsImpl.ts:406-423`):
/// every `*.jsonl` candidate under every project directory.
///
/// `projectPath` is undefined on this arm (legacy passes none), so a file
/// without its own `cwd` field has no `cwd` fallback.
fn gather_all_candidates(config_home: &Path, do_stat: bool) -> Vec<Candidate> {
    let projects_dir = legacy_projects_dir(config_home);
    let Ok(dirents) = fs::read_dir(&projects_dir) else {
        return Vec::new();
    };
    let mut all = Vec::new();
    for entry in dirents.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        all.extend(list_candidates(&entry.path(), do_stat, None));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    const ID_1: &str = "aaaaaaaa-1111-4111-8111-111111111111";
    const ID_2: &str = "bbbbbbbb-2222-4222-8222-222222222222";
    const ID_3: &str = "cccccccc-3333-4333-8333-333333333333";

    fn session_line(prompt: &str) -> String {
        format!(
            "{}\n",
            json!({
                "type": "user",
                "uuid": "u1",
                "parentUuid": null,
                "sessionId": "s",
                "timestamp": "2026-01-02T03:04:05.000Z",
                "cwd": "C:\\workspace\\repo",
                "gitBranch": "main",
                "message": {"content": prompt}
            })
        )
    }

    fn project_dir(home: &Path, project: &Path) -> PathBuf {
        legacy_projects_dir(home).join(sanitize_path(&canonicalize_path(project).to_string_lossy()))
    }

    /// Write a transcript into `<home>/projects/<sanitizePath(project)>/` with
    /// a fixed mtime, the way the walker will find it.
    fn write_session(home: &Path, project: &Path, id: &str, mtime: i64, body: &str) -> PathBuf {
        let dir = project_dir(home, project);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.jsonl"));
        fs::write(&path, body).unwrap();
        filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(mtime, 0)).unwrap();
        path
    }

    fn options_for(project: &Path) -> ListSessionsOptions {
        ListSessionsOptions {
            dir: Some(project.to_path_buf()),
            ..ListSessionsOptions::default()
        }
    }

    #[test]
    fn candidates_are_uuid_jsonl_files_and_stat_only_when_asked() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        let dir = project_dir(home.path(), &project);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{ID_1}.jsonl")), session_line("first")).unwrap();
        fs::write(dir.join("not-a-session.jsonl"), session_line("stray")).unwrap();
        fs::write(dir.join(format!("{ID_2}.json")), session_line("wrong ext")).unwrap();

        let stat = list_candidates(&dir, true, Some("C:/repo"));
        assert_eq!(stat.len(), 1);
        assert_eq!(stat[0].session_id, ID_1);
        assert!(stat[0].mtime > 0);
        assert_eq!(stat[0].project_path.as_deref(), Some("C:/repo"));

        let unstat = list_candidates(&dir, false, None);
        assert_eq!(unstat.len(), 1);
        assert_eq!(unstat[0].mtime, 0);
        assert!(unstat[0].project_path.is_none());

        // A project directory that does not exist is legacy's `catch` arm.
        assert!(list_candidates(&dir.join("missing"), true, None).is_empty());
    }

    #[test]
    fn a_session_reports_the_lite_fields_with_legacy_precedence() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        let body = format!(
            "{}{}{}{}",
            session_line("the first prompt"),
            // Legacy writes the type key first; serde_json's BTreeMap sorts it
            // and the strict `{"type":"tag"` prefix check would miss it.
            "{\"type\":\"tag\",\"tag\":\"release-1\"}\n".to_owned(),
            format!(
                "{}\n",
                json!({"type": "summary", "summary": "an ai summary", "aiTitle": "ai title"})
            ),
            format!(
                "{}\n",
                json!({"type": "custom-title", "customTitle": "user title"})
            ),
        );
        let path = write_session(home.path(), &project, ID_1, 1_700_000_100, &body);

        let sessions = list_sessions_in_home(home.path(), &options_for(&project));
        assert_eq!(sessions.len(), 1);
        let info = &sessions[0];
        assert_eq!(info.session_id, ID_1);
        assert_eq!(info.summary, "user title");
        assert_eq!(info.custom_title.as_deref(), Some("user title"));
        assert_eq!(info.first_prompt.as_deref(), Some("the first prompt"));
        assert_eq!(info.git_branch.as_deref(), Some("main"));
        assert_eq!(info.cwd.as_deref(), Some("C:\\workspace\\repo"));
        assert_eq!(info.tag.as_deref(), Some("release-1"));
        assert_eq!(info.last_modified, 1_700_000_100_000);
        assert_eq!(info.file_path, path);
        assert_eq!(info.file_size, fs::metadata(&path).unwrap().len());
        let expected_created = time::OffsetDateTime::parse(
            "2026-01-02T03:04:05Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap()
        .unix_timestamp_nanos()
        .div_euclid(1_000_000) as u64;
        assert_eq!(info.created_at, Some(expected_created));
    }

    #[test]
    fn lists_the_first_visible_prompt_and_omits_a_purely_hidden_session() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir(&project).unwrap();
        let mixed = json!({"type":"user", "message":{"content":[
            {"type":"text", "text":"<ide_sel"},
            {"type":"text", "text":"ection>private context"},
            {"type":"text", "text":" and a private tail</ide_selection>\n公开问题 🦀"},
            {"type":"text", "text":"another visible block"}
        ]}})
        .to_string();
        let private = session_line(
            "<system-reminder><command-name>/private</command-name></system-reminder>",
        );
        let named = format!(
            "{private}{}\n",
            json!({"type":"custom-title", "customTitle":"Explicit title"})
        );
        let public_path = write_session(home.path(), &project, ID_1, 100, &mixed);
        let hidden_path = write_session(home.path(), &project, ID_2, 300, &private);
        write_session(home.path(), &project, ID_3, 200, &named);

        let rows = list_sessions_in_home(home.path(), &options_for(&project));
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0].session_id.as_str(), rows[0].summary.as_str()),
            (ID_3, "Explicit title")
        );
        assert_eq!(rows[0].first_prompt, None);
        assert_eq!(
            (rows[1].session_id.as_str(), rows[1].summary.as_str()),
            (ID_1, "公开问题 🦀")
        );
        assert_eq!(rows[1].first_prompt.as_deref(), Some("公开问题 🦀"));
        assert_eq!(fs::read_to_string(public_path).unwrap(), mixed);
        assert_eq!(fs::read_to_string(hidden_path).unwrap(), private);
    }

    #[test]
    fn summary_and_first_prompt_fall_back_in_legacy_order() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();

        // No custom title: the tail's lastPrompt wins over the first prompt.
        write_session(
            home.path(),
            &project,
            ID_1,
            1_700_000_300,
            &format!(
                "{}{}",
                session_line("the first prompt"),
                format!(
                    "{}\n",
                    json!({"type": "user", "lastPrompt": "latest prompt"})
                )
            ),
        );
        // Tail summary with no prompt at all is listable.
        write_session(
            home.path(),
            &project,
            ID_2,
            1_700_000_200,
            &format!(
                "{}\n",
                json!({"type": "summary", "summary": "summary only"})
            ),
        );
        // A tag key inside a tool input must not become the session tag.
        write_session(
            home.path(),
            &project,
            ID_3,
            1_700_000_100,
            &format!(
                "{}{}",
                session_line("third prompt"),
                format!(
                    "{}\n",
                    json!({"type": "assistant", "message": {"content": [
                        {"type": "tool_use", "name": "Bash", "input": {"tag": "docker"}}
                    ]}})
                )
            ),
        );

        let sessions = list_sessions_in_home(home.path(), &options_for(&project));
        assert_eq!(sessions.len(), 3);
        assert_eq!(sessions[0].session_id, ID_1);
        assert_eq!(sessions[0].summary, "latest prompt");
        assert_eq!(
            sessions[0].first_prompt.as_deref(),
            Some("the first prompt")
        );
        assert_eq!(sessions[1].session_id, ID_2);
        assert_eq!(sessions[1].summary, "summary only");
        assert!(sessions[1].first_prompt.is_none());
        assert_eq!(sessions[2].session_id, ID_3);
        assert!(sessions[2].tag.is_none());
    }

    #[test]
    fn custom_title_wins_even_when_the_ai_title_came_first() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        write_session(
            home.path(),
            &project,
            ID_1,
            1_700_000_100,
            &format!(
                "{}{}{}",
                session_line("prompt"),
                format!("{}\n", json!({"type": "summary", "aiTitle": "ai title"})),
                format!(
                    "{}\n",
                    json!({"type": "custom-title", "customTitle": "mine"})
                )
            ),
        );
        let sessions = list_sessions_in_home(home.path(), &options_for(&project));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].summary, "mine");
        // The first prompt is still reported verbatim next to the title.
        assert_eq!(sessions[0].first_prompt.as_deref(), Some("prompt"));
    }

    #[test]
    fn paging_sorts_newest_first_and_pages_the_sorted_set() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        for (index, id) in [ID_1, ID_2, ID_3].into_iter().enumerate() {
            write_session(
                home.path(),
                &project,
                id,
                1_700_000_100 + index as i64 * 100,
                &session_line(&format!("prompt {index}")),
            );
        }

        let all = list_sessions_in_home(home.path(), &options_for(&project));
        assert_eq!(
            all.iter()
                .map(|info| info.session_id.as_str())
                .collect::<Vec<_>>(),
            vec![ID_3, ID_2, ID_1]
        );

        let first_page = list_sessions_in_home(
            home.path(),
            &ListSessionsOptions {
                limit: Some(2),
                ..options_for(&project)
            },
        );
        assert_eq!(
            first_page
                .iter()
                .map(|info| info.session_id.as_str())
                .collect::<Vec<_>>(),
            vec![ID_3, ID_2]
        );

        let second_page = list_sessions_in_home(
            home.path(),
            &ListSessionsOptions {
                limit: Some(2),
                offset: Some(2),
                ..options_for(&project)
            },
        );
        assert_eq!(
            second_page
                .iter()
                .map(|info| info.session_id.as_str())
                .collect::<Vec<_>>(),
            vec![ID_1]
        );

        // offset without a limit skips and keeps the rest.
        let after_offset = list_sessions_in_home(
            home.path(),
            &ListSessionsOptions {
                offset: Some(1),
                ..options_for(&project)
            },
        );
        assert_eq!(
            after_offset
                .iter()
                .map(|info| info.session_id.as_str())
                .collect::<Vec<_>>(),
            vec![ID_2, ID_1]
        );

        // limit: 0 is "no limit", not "no rows".
        let unlimited = list_sessions_in_home(
            home.path(),
            &ListSessionsOptions {
                limit: Some(0),
                ..options_for(&project)
            },
        );
        assert_eq!(unlimited.len(), 3);
    }

    #[test]
    fn a_mtime_tie_breaks_on_session_id_descending() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        write_session(
            home.path(),
            &project,
            ID_1,
            1_700_000_100,
            &session_line("one"),
        );
        write_session(
            home.path(),
            &project,
            ID_2,
            1_700_000_100,
            &session_line("two"),
        );
        let sessions = list_sessions_in_home(home.path(), &options_for(&project));
        assert_eq!(
            sessions
                .iter()
                .map(|info| info.session_id.as_str())
                .collect::<Vec<_>>(),
            vec![ID_2, ID_1]
        );
    }

    #[test]
    fn paging_skips_filtered_candidates_before_filling_the_limit() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        // The newest candidate is a sidechain and the next is metadata-only;
        // `limit: 1` must still reach the third, readable session.
        write_session(
            home.path(),
            &project,
            ID_3,
            1_700_000_300,
            &format!(
                "{}\n",
                json!({
                    "type": "user",
                    "isSidechain": true,
                    "cwd": "C:\\workspace\\repo",
                    "message": {"content": "subagent"}
                })
            ),
        );
        write_session(
            home.path(),
            &project,
            ID_2,
            1_700_000_200,
            &format!(
                "{}\n",
                json!({"type": "system", "subtype": "turn_duration"})
            ),
        );
        write_session(
            home.path(),
            &project,
            ID_1,
            1_700_000_100,
            &session_line("readable"),
        );

        let page = list_sessions_in_home(
            home.path(),
            &ListSessionsOptions {
                limit: Some(1),
                ..options_for(&project)
            },
        );
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].session_id, ID_1);
    }

    #[test]
    fn malformed_and_metadata_only_files_are_skipped() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        let dir = project_dir(home.path(), &project);
        fs::create_dir_all(&dir).unwrap();

        // Zero-byte file: `readSessionLite` returns null on the empty head.
        fs::write(dir.join(format!("{ID_1}.jsonl")), "").unwrap();
        // Garbage that carries no cwd, title, summary or prompt.
        fs::write(dir.join(format!("{ID_2}.jsonl")), "{not json at all}\n").unwrap();
        // A sidechain transcript is never a session.
        fs::write(
            dir.join(format!("{ID_3}.jsonl")),
            format!(
                "{}\n",
                json!({
                    "type": "user",
                    "isSidechain": true,
                    "cwd": "C:\\workspace\\repo",
                    "message": {"content": "subagent"}
                })
            ),
        )
        .unwrap();
        // A malformed line in the middle does not hide a real first prompt:
        // the window scan never parses the whole file.
        let survivor = dir.join("dddddddd-4444-4444-8444-444444444444.jsonl");
        fs::write(
            &survivor,
            format!("{}{}{}", session_line("survives"), "{broken\n", "{}\n"),
        )
        .unwrap();

        let sessions = list_sessions_in_home(home.path(), &options_for(&project));
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].session_id,
            "dddddddd-4444-4444-8444-444444444444"
        );
        assert_eq!(sessions[0].summary, "survives");
    }

    #[test]
    fn an_unknown_project_directory_lists_nothing() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        write_session(
            home.path(),
            &project,
            ID_1,
            1_700_000_100,
            &session_line("prompt"),
        );

        let missing = home.path().join("other-repo");
        assert!(list_sessions_in_home(home.path(), &options_for(&missing)).is_empty());
    }

    #[test]
    fn all_projects_lists_every_project_directory() {
        let home = tempfile::tempdir().unwrap();
        let alpha = home.path().join("alpha");
        let beta = home.path().join("beta");
        fs::create_dir_all(&alpha).unwrap();
        fs::create_dir_all(&beta).unwrap();
        write_session(
            home.path(),
            &alpha,
            ID_1,
            1_700_000_100,
            &session_line("alpha prompt"),
        );
        write_session(
            home.path(),
            &beta,
            ID_2,
            1_700_000_200,
            &session_line("beta prompt"),
        );

        let sessions = list_sessions_in_home(home.path(), &ListSessionsOptions::default());
        assert_eq!(
            sessions
                .iter()
                .map(|info| info.session_id.as_str())
                .collect::<Vec<_>>(),
            vec![ID_2, ID_1]
        );
        // No project path was supplied on this arm, so each row keeps the
        // transcript's own cwd.
        assert_eq!(sessions[0].cwd.as_deref(), Some("C:\\workspace\\repo"));
    }

    #[test]
    fn all_projects_dedupes_a_session_id_onto_its_newest_copy() {
        let home = tempfile::tempdir().unwrap();
        let alpha = home.path().join("alpha");
        let beta = home.path().join("beta");
        fs::create_dir_all(&alpha).unwrap();
        fs::create_dir_all(&beta).unwrap();
        let older = write_session(
            home.path(),
            &alpha,
            ID_1,
            1_700_000_100,
            &session_line("older copy"),
        );
        let newer = write_session(
            home.path(),
            &beta,
            ID_1,
            1_700_000_900,
            &session_line("newer copy"),
        );

        let sessions = list_sessions_in_home(home.path(), &ListSessionsOptions::default());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].last_modified, 1_700_000_900_000);
        assert_eq!(sessions[0].summary, "newer copy");
        assert_eq!(sessions[0].file_path, newer);
        assert_ne!(sessions[0].file_path, older);
    }

    #[test]
    fn equal_mtime_copies_are_deduped_by_normalized_path() {
        let home = tempfile::tempdir().unwrap();
        let alpha = home.path().join("alpha");
        let beta = home.path().join("beta");
        fs::create_dir_all(&alpha).unwrap();
        fs::create_dir_all(&beta).unwrap();
        write_session(
            home.path(),
            &alpha,
            ID_1,
            1_700_000_100,
            &session_line("alpha copy"),
        );
        let beta_path = write_session(
            home.path(),
            &beta,
            ID_1,
            1_700_000_100,
            &session_line("beta copy"),
        );

        // Repeating the listing must choose the same copy every time: the
        // normalized path breaks the mtime tie, so HashMap iteration order
        // cannot decide the winner.
        for _ in 0..3 {
            let sessions = list_sessions_in_home(home.path(), &ListSessionsOptions::default());
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].summary, "beta copy");
            assert_eq!(sessions[0].file_path, beta_path);
        }
    }

    #[test]
    fn worktree_expansion_scans_every_worktree_project_directory() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        let worktree = home.path().join("repo-wt");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&worktree).unwrap();
        let canonical_project = canonicalize_path(&project);
        let canonical_worktree = canonicalize_path(&worktree);
        write_session(
            home.path(),
            &project,
            ID_1,
            1_700_000_100,
            &session_line("main worktree"),
        );
        write_session(
            home.path(),
            &worktree,
            ID_2,
            1_700_000_200,
            // No cwd field: the row must fall back to the worktree path.
            &format!(
                "{}\n",
                json!({
                    "type": "user",
                    "message": {"content": "worktree prompt"}
                })
            ),
        );

        let candidates = gather_project_candidates_in(
            home.path(),
            &canonical_project,
            &[canonical_project.clone(), canonical_worktree.clone()],
            true,
        );
        assert_eq!(candidates.len(), 2);
        let expected_worktree = canonical_worktree.to_string_lossy().into_owned();
        let worktree_row = candidates
            .iter()
            .find(|candidate| candidate.session_id == ID_2)
            .expect("the worktree session is discovered");
        assert_eq!(
            worktree_row.project_path.as_deref(),
            Some(expected_worktree.as_str())
        );

        // The main project directory is included once, not once per worktree.
        assert_eq!(
            candidates
                .iter()
                .filter(|candidate| candidate.session_id == ID_1)
                .count(),
            1
        );

        let sessions = list_sessions_in_home(
            home.path(),
            &ListSessionsOptions {
                dir: Some(project.clone()),
                include_worktrees: Some(false),
                ..ListSessionsOptions::default()
            },
        );
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, ID_1);
    }

    #[test]
    fn worktree_listing_parsing_strips_the_worktree_prefix() {
        let listing = concat!(
            "worktree C:\\repo\n",
            "HEAD 1234567890abcdef\n",
            "branch refs/heads/main\n",
            "\n",
            "worktree C:\\repo worktree\n",
            "HEAD abcdef1234567890\n",
            "detached\n",
            "\n",
        );
        let paths = parse_worktree_listing(listing);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("C:\\repo"),
                PathBuf::from("C:\\repo worktree"),
            ]
        );
        assert!(parse_worktree_listing("").is_empty());
    }

    #[test]
    fn missing_cwd_does_not_block_worktree_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-repo");
        let started = Instant::now();
        assert!(get_worktree_paths_portable(&missing).is_empty());
        assert!(
            started.elapsed() < WORKTREE_GIT_TIMEOUT,
            "a missing cwd must fail immediately, not wait for the git timeout"
        );
    }

    #[test]
    fn an_unparseable_timestamp_leaves_created_at_unset() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        write_session(
            home.path(),
            &project,
            ID_1,
            1_700_000_100,
            &format!(
                "{}\n",
                json!({
                    "type": "user",
                    "timestamp": "not a date",
                    "message": {"content": "prompt"}
                })
            ),
        );
        let sessions = list_sessions_in_home(home.path(), &options_for(&project));
        assert_eq!(sessions.len(), 1);
        assert!(sessions[0].created_at.is_none());
        // No cwd in the file: the project path is the fallback.
        let expected_cwd = canonicalize_path(&project).to_string_lossy().into_owned();
        assert_eq!(sessions[0].cwd.as_deref(), Some(expected_cwd.as_str()));
    }

    #[test]
    fn read_session_lite_rejects_an_empty_or_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.jsonl");
        fs::write(&empty, "").unwrap();
        assert!(read_session_lite(&empty).is_none());
        assert!(read_session_lite(&dir.path().join("missing.jsonl")).is_none());

        let filled = dir.path().join("filled.jsonl");
        fs::write(&filled, session_line("prompt")).unwrap();
        let lite = read_session_lite(&filled).expect("a readable file has a window");
        assert_eq!(lite.head, lite.tail);
        assert!(lite.size > 0);
        assert!(lite.mtime > 0);
    }
}
