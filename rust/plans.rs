//! The plan-file store: `src/utils/plans.ts`.
//!
//! Legacy keeps plan files outside the conversation, in a plans directory, so a
//! plan survives `/clear`, compaction, a resume and a fork. `PlanModeState`
//! (`rust/permissions.rs`) already carries the live mode and a slug; this module
//! owns the *store* half that was missing: where the directory is, what a plan
//! file is called, how a resumed transcript names its old slug, and how a fork
//! keeps the two sessions from clobbering one file.
//!
//! # Slug spelling, measured
//!
//! Legacy's `getPlanSlug()` (`plans.ts:32-49`) generates a `word-word-word`
//! slug with `generateWordSlug()` and retries up to ten times when the file
//! already exists. This port binds the slug to the session identity instead
//! (`main.rs` installs the session id, or `api::process_session_id()` when
//! persistence is off). That is not an oversight: two fixtures pin it —
//! `tests/attach_lane_r81.rs::plan_mode_reminder_reports_an_existing_plan_file`
//! seeds `config/plans/lane-r81-plan.md` and expects `--session-id
//! lane-r81-plan` to name exactly that file, and
//! `tests/planmode_lane_r82.rs::the_plan_file_path_does_not_depend_on_session_persistence`
//! expects a `digits-digits-digits` file name on both persistence shapes. The
//! word-slug retry is therefore kept as [`unique_plan_slug`] for callers that
//! generate a *fresh* slug (the fork path), while resume restores whatever slug
//! the transcript recorded.
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::session_jsonl::{EntryKind, TranscriptBlock, TranscriptEntry};
use crate::words::{Rng, generate_word_slug};

/// `MAX_SLUG_RETRIES` (`plans.ts:25`).
pub const MAX_SLUG_RETRIES: usize = 10;

/// `EXIT_PLAN_MODE_V2_TOOL_NAME` (`src/tools/ExitPlanModeTool/constants.ts`),
/// the tool name whose `input.plan` is one of the three recovery sources.
pub const EXIT_PLAN_MODE_TOOL_NAME: &str = "ExitPlanMode";

/// `getPlansDirectory()` (`plans.ts:79-111`): the directory plan files live in.
///
/// * unset/empty setting -> `<config home>/plans`;
/// * a `plansDirectory` setting is resolved against `cwd` and must stay inside
///   it, otherwise the legacy path-traversal guard logs and falls back to the
///   config-home directory;
/// * the directory is created best-effort, as `mkdirSync(..., {recursive:true})`
///   is in legacy.
///
/// `setting.is_some_and(|s| !s.is_empty())` mirrors JS truthiness: an empty
/// string is falsy and does NOT arm the setting.
pub fn plans_directory(config_home: &Path, cwd: &Path, setting: Option<&str>) -> PathBuf {
    let default = config_home.join("plans");
    let Some(setting) = setting.filter(|value| !value.is_empty()) else {
        let _ = fs::create_dir_all(&default);
        return default;
    };
    let candidate = Path::new(setting);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    };
    // `path.resolve` collapses `.`/`..` lexically BEFORE the traversal check;
    // `Path::starts_with` alone would accept `<cwd>/../outside` because its
    // component prefix still matches. Normalize first, then compare
    // component-wise (`resolved.startsWith(cwd + sep) || resolved === cwd`).
    let resolved = normalize_lexically(&resolved);
    let canonical_cwd = canonicalize_nearest_existing(cwd);
    let canonical_resolved = canonicalize_nearest_existing(&resolved);
    if !path_is_within(&canonical_resolved, &canonical_cwd) {
        let _ = fs::create_dir_all(&default);
        return default;
    }
    let _ = fs::create_dir_all(&resolved);
    resolved
}

/// Node's `path.resolve`/`path.normalize` shape: drop `.`, fold `..` into the
/// preceding component, keep the root/prefix.
fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonicalize the longest existing prefix, then re-attach the missing tail.
/// This catches a symlinked plans directory before `create_dir_all` follows
/// it, while still allowing a directory that does not exist yet.
fn canonicalize_nearest_existing(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    let mut tail: Vec<PathBuf> = Vec::new();
    loop {
        if let Ok(mut resolved) = fs::canonicalize(&current) {
            for component in tail.iter().rev() {
                resolved.push(component);
            }
            return normalize_lexically(&resolved);
        }
        let (Some(parent), Some(name)) = (current.parent(), current.file_name()) else {
            return normalize_lexically(path);
        };
        tail.push(PathBuf::from(name));
        current = parent.to_path_buf();
    }
}

fn path_is_within(path: &Path, root: &Path) -> bool {
    let comparable = |value: &Path| {
        crate::fs_operations::normalize_path_for_comparison(&value.to_string_lossy(), cfg!(windows))
    };
    let path = comparable(path);
    let root = comparable(root);
    if path == root {
        return true;
    }
    let separator = std::path::MAIN_SEPARATOR;
    let mut prefix = root;
    if !prefix.ends_with(separator) {
        prefix.push(separator);
    }
    path.starts_with(&prefix)
}

const MAX_PLAN_COMPONENT_LEN: usize = 96;

fn plan_component_hash(value: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn is_reserved_windows_stem(stem: &str) -> bool {
    let stem = stem.to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|digit| digit.len() == 1 && matches!(digit.as_bytes()[0], b'1'..=b'9'))
}

/// A transcript or session file is untrusted input. Plan slugs are generated
/// as `word-word-word`, so any separator, device name, or other filename
/// spelling is normalized to one safe component and suffixed with a stable
/// hash. Valid generated slugs are returned byte-for-byte.
fn safe_plan_component(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect();
    let truncated: String = cleaned.chars().take(MAX_PLAN_COMPONENT_LEN).collect();
    let needs_disambiguation =
        truncated != raw || truncated.is_empty() || is_reserved_windows_stem(&truncated);
    if !needs_disambiguation {
        return truncated;
    }
    let base = if truncated.is_empty() {
        "plan"
    } else {
        truncated.as_str()
    };
    format!("{base}-{:016x}", plan_component_hash(raw))
}

/// `join(getPlansDirectory(), `${planSlug}.md`)`, with the subagent suffix
/// (`plans.ts:113-129`): `{slug}-agent-{agentId}.md`.
///
/// The suffix is unreachable in this port today because agent contexts cannot
/// enter plan mode (`EnterPlanMode` rejects them), but it is the store's file
/// format and is pinned by a unit test rather than left to be re-derived.
/// Legacy decides with `if (!agentId)`, so an EMPTY id is the main
/// conversation's `{slug}.md`, never `{slug}-agent-.md`.
pub fn plan_file_name(slug: &str, agent_id: Option<&str>) -> String {
    let slug = safe_plan_component(slug);
    match agent_id.filter(|agent_id| !agent_id.is_empty()) {
        Some(agent_id) => format!("{slug}-agent-{}.md", safe_plan_component(agent_id)),
        None => format!("{slug}.md"),
    }
}

/// `getPlanFilePath()` (`plans.ts:119-129`) for an explicit directory/slug.
pub fn plan_file_path(plans_dir: &Path, slug: &str, agent_id: Option<&str>) -> PathBuf {
    plans_dir.join(plan_file_name(slug, agent_id))
}

/// `getPlanSlug()`'s collision loop (`plans.ts:37-47`): draw a word slug, and
/// if that plan file exists draw again, at most [`MAX_SLUG_RETRIES`] times.
///
/// Legacy does not fail when every draw collides: the loop exits and the LAST
/// generated slug is used. That quirk is preserved.
pub fn unique_plan_slug<R: Rng>(plans_dir: &Path, rng: &mut R) -> String {
    let mut slug = String::new();
    for _ in 0..MAX_SLUG_RETRIES {
        slug = generate_word_slug(rng);
        if !plan_file_path(plans_dir, &slug, None).exists() {
            break;
        }
    }
    slug
}

/// `getPlan()` (`plans.ts:135-144`): file contents, or `None` on any read
/// failure. Legacy distinguishes ENOENT from other errors only to log; the
/// caller-visible answer is `null` either way.
pub fn read_plan_file(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// The write half of `ExitPlanMode` (`permissions.rs::write_plan`): create the
/// directory, then commit UTF-8 through the shared atomic writer. A crash or
/// failed rename leaves the previous plan intact instead of truncating it.
pub fn write_plan_file(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::fs_atomic::write_atomic(
        path,
        content.as_bytes(),
        &crate::fs_atomic::WriteOptions::default(),
    )
    .map_err(|error| std::io::Error::other(error.to_string()))
}

/// `getSlugFromLog()` (`plans.ts:149-151`): the FIRST transcript entry that
/// carries a slug. Empty strings are falsy in JS and are skipped here too.
pub fn slug_from_transcript(entries: &[TranscriptEntry]) -> Option<String> {
    entries
        .iter()
        .find_map(|entry| entry.slug.as_deref().filter(|slug| !slug.is_empty()))
        .map(str::to_owned)
}

/// `recoverPlanFromMessages()` (`plans.ts:279-326`), newest entry first.
///
/// Three shapes, exactly as legacy documents them:
/// 1. an `ExitPlanMode` tool_use whose `input.plan` is a non-empty string;
/// 2. a user entry with a non-empty `planContent` field;
/// 3. an `attachment` entry of type `plan_file_reference` with a non-empty
///    `planContent`.
pub fn recover_plan_from_transcript(entries: &[TranscriptEntry]) -> Option<String> {
    for entry in entries.iter().rev() {
        match entry.kind {
            EntryKind::Assistant => {
                for block in &entry.blocks {
                    if let TranscriptBlock::ToolUse { name, input, .. } = block
                        && name == EXIT_PLAN_MODE_TOOL_NAME
                        && let Some(plan) = input
                            .get("plan")
                            .and_then(Value::as_str)
                            .filter(|plan| !plan.is_empty())
                    {
                        return Some(plan.to_owned());
                    }
                }
            }
            EntryKind::User => {
                if let Some(plan) = entry
                    .raw
                    .get("planContent")
                    .and_then(Value::as_str)
                    .filter(|plan| !plan.is_empty())
                {
                    return Some(plan.to_owned());
                }
            }
            EntryKind::Attachment => {
                let attachment = entry.raw.get("attachment");
                let is_plan_reference = attachment
                    .and_then(|attachment| attachment.get("type"))
                    .and_then(Value::as_str)
                    == Some("plan_file_reference");
                if is_plan_reference
                    && let Some(plan) = attachment
                        .and_then(|attachment| attachment.get("planContent"))
                        .and_then(Value::as_str)
                        .filter(|plan| !plan.is_empty())
                {
                    return Some(plan.to_owned());
                }
            }
            _ => {}
        }
    }
    None
}

/// `findFileSnapshotEntry(messages, 'plan')` (`plans.ts:332-353`): the most
/// recent `file_snapshot` system entry, and within it the `plan` row.
///
/// Legacy's guard includes `'snapshotFiles' in msg`, so an entry that is a
/// `file_snapshot` but carries no `snapshotFiles` is SKIPPED and the scan
/// continues backwards. Only a snapshot that has the array ends the scan, and
/// within it `return files.find(...)` never walks further back.
fn find_file_snapshot_plan(entries: &[TranscriptEntry]) -> Option<String> {
    for entry in entries.iter().rev() {
        if entry.kind != EntryKind::System || entry.subtype.as_deref() != Some("file_snapshot") {
            continue;
        }
        let Some(files) = entry.raw.get("snapshotFiles").and_then(Value::as_array) else {
            continue;
        };
        let plan = files
            .iter()
            .find(|file| file.get("key").and_then(Value::as_str) == Some("plan"))?;
        return plan
            .get("content")
            .and_then(Value::as_str)
            .filter(|content| !content.is_empty())
            .map(str::to_owned);
    }
    None
}

/// What a resume learned about the session's plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumedPlan {
    /// The slug the resumed session must install.
    pub slug: String,
    /// Whether the plan file is on disk after the restore attempt.
    pub file_exists: bool,
}

/// `getEnvironmentKind()` (`outputsScanner.ts:20-27`): recovery is allowed only
/// for `byoc` / `anthropic_cloud` sessions, because local files persist.
pub fn is_remote_environment(value: Option<&str>) -> bool {
    matches!(value, Some("byoc" | "anthropic_cloud"))
}

/// `copyPlanForResume()`'s READ + recovery half (`plans.ts:177-230`) for a slug
/// the caller already knows — either `getSlugFromLog`'s answer or the Rust
/// session's recorded `metadata.plan_slug`, which is this port's name for the
/// same thing.
///
/// Legacy's shape is one flow, not two: read the file, and only a read that
/// fails with ENOENT may recover (and only in a remote environment). A read
/// that fails any other way — a directory at the plan path, an unreadable
/// file — is logged and answered `false` WITHOUT recovery (`:183-187`), so a
/// path that merely *exists* is not a restored plan.
pub fn restore_plan_file(
    plans_dir: &Path,
    slug: &str,
    entries: &[TranscriptEntry],
    remote: bool,
) -> bool {
    let path = plan_file_path(plans_dir, slug, None);
    match fs::read_to_string(&path) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if !remote {
                return false;
            }
            let recovered =
                find_file_snapshot_plan(entries).or_else(|| recover_plan_from_transcript(entries));
            recovered
                .as_deref()
                .is_some_and(|plan| write_plan_file(&path, plan).is_ok())
        }
        Err(_) => false,
    }
}

/// `copyPlanForResume()` (`plans.ts:164-231`).
///
/// The slug restore is unconditional, matching legacy's `setPlanSlug` before
/// the read. The *recovery* write is remote-only: in a local session a missing
/// plan file stays missing (legacy `:189-191`). Recovery prefers the newest
/// file snapshot, then the three message shapes. The read/recover decision
/// itself is [`restore_plan_file`], shared with the known-slug caller so both
/// paths answer legacy's ENOENT rule identically.
pub fn plan_for_resume(
    plans_dir: &Path,
    entries: &[TranscriptEntry],
    remote: bool,
) -> Option<ResumedPlan> {
    let slug = slug_from_transcript(entries)?;
    let file_exists = restore_plan_file(plans_dir, &slug, entries, remote);
    Some(ResumedPlan { slug, file_exists })
}

/// `copyPlanForFork()` (`plans.ts:239-264`): copy the source plan to the fork's
/// own file. A missing source (or any I/O error) answers `false`, as legacy's
/// ENOENT arm does.
pub fn copy_plan_for_fork(plans_dir: &Path, source_slug: &str, new_slug: &str) -> bool {
    let source = plan_file_path(plans_dir, source_slug, None);
    let target = plan_file_path(plans_dir, new_slug, None);
    if let Some(parent) = target.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    fs::copy(source, target).is_ok()
}

/// `persistFileSnapshotIfRemote` (`plans.ts:360-397`) — the tool-layer CALL
/// half. Legacy fires it from `ExitPlanModeV2Tool.call` right after an edited
/// plan is written to disk (`ExitPlanModeV2Tool.ts:256-261`); the remote gate
/// is INSIDE the function (`getEnvironmentKind() === null` -> return,
/// `plans.ts:361-363`), so a local session never snapshots — its plan file
/// persists on its own.
///
/// The transcript WRITE belongs to the session host (`main.rs`'s
/// `persist_file_snapshot_if_remote` + `file_snapshot_entry`), which owns the
/// `Session`. This half therefore queues the plan path process-wide; the host
/// drains [`take_pending_file_snapshots`] at turn commit and appends the
/// `file_snapshot` entry, mirroring legacy's fire-and-forget
/// `void persistFileSnapshotIfRemote()` -> `recordTranscript`. Returns whether
/// a snapshot was queued; never fails, as legacy's catch-all `logError` arm.
pub fn persist_file_snapshot_if_remote(plan_path: Option<&Path>) -> bool {
    persist_file_snapshot_if_remote_in(
        plan_path,
        std::env::var("CLAUDE_CODE_ENVIRONMENT_KIND")
            .ok()
            .as_deref(),
    )
}

/// [`persist_file_snapshot_if_remote`] with the environment kind injected, so
/// tests never touch the process environment. `CLAUDE_CODE_ENVIRONMENT_KIND`
/// is the variable legacy's `getEnvironmentKind` reads
/// (`outputsScanner.ts:25-27`).
pub fn persist_file_snapshot_if_remote_in(
    plan_path: Option<&Path>,
    environment_kind: Option<&str>,
) -> bool {
    if !is_remote_environment(environment_kind) {
        return false;
    }
    let Some(plan_path) = plan_path else {
        return false;
    };
    // `const plan = getPlan(); if (plan)` (`plans.ts:368-379`): a missing OR
    // EMPTY plan file is falsy and snapshots nothing.
    if read_plan_file(plan_path).is_none_or(|plan| plan.is_empty()) {
        return false;
    }
    pending_file_snapshots()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(plan_path.to_path_buf());
    true
}

/// Drain the plan paths queued by [`persist_file_snapshot_if_remote`] since
/// the last call. The session host appends one `file_snapshot` transcript
/// entry per path (its writer re-reads the plan, as legacy's `getPlan()` read
/// happens inside the writer) and saves the session.
pub fn take_pending_file_snapshots() -> Vec<PathBuf> {
    std::mem::take(
        &mut *pending_file_snapshots()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

/// Process-wide because the tool layer (`plan_mode::exit`) has no `Session`
/// handle — the same shape as `tty.rs`'s `transcript_sink` global, and for the
/// same reason: the host owns the session, the tools only report to it.
fn pending_file_snapshots() -> &'static std::sync::Mutex<Vec<PathBuf>> {
    static PENDING: std::sync::OnceLock<std::sync::Mutex<Vec<PathBuf>>> =
        std::sync::OnceLock::new();
    PENDING.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// Serializes tests that touch the process-wide snapshot queue (and, in
/// `plan_mode`, the environment kind) across modules.
#[cfg(test)]
pub(crate) fn snapshot_test_lock() -> std::sync::MutexGuard<'static, ()> {
    crate::test_support::process_env_guard()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::words::ScriptedRng;

    fn entry(kind: EntryKind, raw: Value) -> TranscriptEntry {
        // `TranscriptEntry` has no `Default` impl: its `kind` is required on the
        // wire, so every field is spelled once here instead of deriving a
        // misleading default.
        TranscriptEntry {
            kind,
            uuid: None,
            parent_uuid: None,
            logical_parent_uuid: None,
            session_id: None,
            cwd: None,
            timestamp: None,
            git_branch: None,
            version: None,
            user_type: None,
            entrypoint: None,
            slug: None,
            is_sidechain: false,
            is_meta: false,
            is_compact_summary: false,
            level: None,
            subtype: None,
            agent_id: None,
            message_id: None,
            forked_from: None,
            compact_metadata: None,
            blocks: Vec::new(),
            raw,
        }
    }

    #[test]
    fn plans_directory_defaults_to_the_config_home_and_creates_it() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let cwd = dir.path().join("project");
        fs::create_dir_all(&cwd).unwrap();
        let plans = plans_directory(&config, &cwd, None);
        assert_eq!(plans, config.join("plans"));
        assert!(plans.is_dir(), "the directory must be created");
        // An empty setting is falsy in JS and must not arm the traversal check.
        assert_eq!(
            plans_directory(&config, &cwd, Some("")),
            config.join("plans")
        );
    }

    #[test]
    fn plans_directory_honors_a_setting_inside_the_project_and_rejects_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let cwd = dir.path().join("project");
        fs::create_dir_all(&cwd).unwrap();

        let inside = plans_directory(&config, &cwd, Some("work-plans"));
        assert_eq!(inside, cwd.join("work-plans"));
        assert!(inside.is_dir());

        let absolute = cwd.join("absolute-plans");
        let absolute_text = absolute.to_string_lossy().into_owned();
        assert_eq!(
            plans_directory(&config, &cwd, Some(&absolute_text)),
            absolute
        );

        // `../outside` would escape the project root; legacy logs and falls back.
        assert_eq!(
            plans_directory(&config, &cwd, Some("../outside")),
            config.join("plans")
        );
        // A sibling whose name only starts with the cwd's name is not inside it.
        let sibling = cwd.parent().unwrap().join(format!(
            "{}-sibling",
            cwd.file_name().unwrap().to_string_lossy()
        ));
        let sibling_text = sibling.to_string_lossy().into_owned();
        assert_eq!(
            plans_directory(&config, &cwd, Some(&sibling_text)),
            config.join("plans")
        );
        let outside = dir.path().join("outside-plans");
        let outside_text = outside.to_string_lossy().into_owned();
        assert_eq!(
            plans_directory(&config, &cwd, Some(&outside_text)),
            config.join("plans"),
            "an absolute path outside the project must not be honored"
        );
        assert!(
            !outside.exists(),
            "the rejected outside directory must not be created"
        );
    }

    #[cfg(windows)]
    #[test]
    fn plans_directory_rejects_a_symlink_that_escapes_the_project() {
        use std::os::windows::fs::symlink_dir;

        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let cwd = dir.path().join("project");
        let outside = dir.path().join("outside-plans");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let link = cwd.join("linked-plans");
        if symlink_dir(&outside, &link).is_err() {
            // Some Windows hosts require Developer Mode or SeCreateSymbolicLink
            // for this fixture; the lexical containment test above still runs.
            return;
        }

        assert_eq!(
            plans_directory(&config, &cwd, Some("linked-plans")),
            config.join("plans"),
            "a symlink target outside the project must not be accepted"
        );
    }

    #[test]
    fn plan_file_names_carry_the_agent_suffix_only_for_agents() {
        let plans = Path::new("plans");
        assert_eq!(
            plan_file_name("gleaming-brewing-phoenix", None),
            "gleaming-brewing-phoenix.md"
        );
        assert_eq!(
            plan_file_name("gleaming-brewing-phoenix", Some("agent-7")),
            "gleaming-brewing-phoenix-agent-agent-7.md"
        );
        assert_eq!(
            plan_file_path(plans, "slug", Some("a")),
            plans.join("slug-agent-a.md")
        );
        // `createAgentId()` (`src/types/ids.ts:38`) answers `a` + optional
        // `<label>-` + 16 hex chars, so a real suffix is
        // `<slug>-agent-a<label>-<hex>.md` — one `-agent-`, never two.
        let real = "a-explore-0123456789abcdef";
        assert_eq!(
            plan_file_name("gleaming-brewing-phoenix", Some(real)),
            "gleaming-brewing-phoenix-agent-a-explore-0123456789abcdef.md"
        );
        assert_eq!(
            plan_file_path(plans, "slug", Some("a0123456789abcdef")),
            plans.join("slug-agent-a0123456789abcdef.md")
        );
        // `getPlanFilePath()` decides on truthiness (`!agentId`), so an EMPTY
        // id is the main-conversation file, not a `-agent-.md` suffix.
        assert_eq!(plan_file_name("slug", Some("")), "slug.md");
    }

    #[test]
    fn plan_slugs_cannot_escape_the_plans_directory() {
        let plans = Path::new("plans");
        for slug in [
            "../outside",
            r"..\outside",
            "/absolute",
            r"C:\absolute",
            "nested/../../outside",
            "CON",
        ] {
            let path = plan_file_path(plans, slug, None);
            assert_eq!(
                path.parent(),
                Some(plans),
                "{slug:?} must stay a direct child of the plans directory"
            );
            assert_ne!(path, plans.join("outside.md"));
        }
        let agent = plan_file_path(plans, "safe", Some(r"..\escape"));
        assert_eq!(agent.parent(), Some(plans));
        assert!(
            agent
                .file_name()
                .is_some_and(|name| !name.to_string_lossy().contains('/')),
            "agent suffix must not introduce a separator: {}",
            agent.display()
        );
    }

    #[test]
    fn unique_slugs_retry_past_existing_files_and_use_the_last_draw_on_exhaustion() {
        let dir = tempfile::tempdir().unwrap();
        let plans = dir.path();
        // Draws 0 and 1 select different words in every table, so a scripted
        // [0,0,0] then [1,1,1] produces two distinct slugs.
        let first = generate_word_slug(&mut ScriptedRng::new(&[0, 0, 0]));
        let second = generate_word_slug(&mut ScriptedRng::new(&[1, 1, 1]));
        assert_ne!(first, second);
        fs::write(plan_file_path(plans, &first, None), "old").unwrap();

        let mut rng = ScriptedRng::new(&[0, 0, 0, 1, 1, 1]);
        assert_eq!(unique_plan_slug(plans, &mut rng), second);

        // Every draw collides: the loop runs exactly MAX_SLUG_RETRIES times and
        // answers the last slug, as legacy's `for` loop does.
        fs::write(plan_file_path(plans, &second, None), "old").unwrap();
        let mut draws = Vec::new();
        for _ in 0..MAX_SLUG_RETRIES {
            draws.extend_from_slice(&[0, 0, 0]);
        }
        let mut exhausted = ScriptedRng::new(&draws);
        assert_eq!(unique_plan_slug(plans, &mut exhausted), first);
    }

    #[test]
    fn plan_files_round_trip_and_missing_files_answer_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = plan_file_path(dir.path(), "my-plan", None);
        assert_eq!(read_plan_file(&path), None);
        write_plan_file(&path, "# Plan\n\nstep\n").unwrap();
        assert_eq!(read_plan_file(&path).as_deref(), Some("# Plan\n\nstep\n"));
    }

    #[test]
    fn the_first_slugged_transcript_entry_wins_and_empty_slugs_are_skipped() {
        let mut first = entry(EntryKind::User, Value::Null);
        first.slug = Some(String::new());
        let mut second = entry(EntryKind::Assistant, Value::Null);
        second.slug = Some("first-real".into());
        let mut third = entry(EntryKind::User, Value::Null);
        third.slug = Some("later".into());
        assert_eq!(
            slug_from_transcript(&[first, second, third]).as_deref(),
            Some("first-real")
        );
        assert_eq!(slug_from_transcript(&[]), None);
    }

    #[test]
    fn recovery_prefers_the_newest_message_shape() {
        let old = TranscriptBlock::ToolUse {
            id: "t1".into(),
            name: EXIT_PLAN_MODE_TOOL_NAME.into(),
            input: serde_json::json!({"plan": "# Old plan"}),
        };
        let mut old_entry = entry(
            EntryKind::Assistant,
            serde_json::json!({"type": "assistant"}),
        );
        old_entry.blocks = vec![old];

        let mut plan_content = entry(
            EntryKind::User,
            serde_json::json!({"type": "user", "planContent": "# User plan"}),
        );
        plan_content.kind = EntryKind::User;

        let mut attachment = entry(
            EntryKind::Attachment,
            serde_json::json!({
                "type": "attachment",
                "attachment": {"type": "plan_file_reference", "planContent": "# Snapshot plan"},
            }),
        );
        attachment.kind = EntryKind::Attachment;

        assert_eq!(
            recover_plan_from_transcript(&[old_entry.clone(), plan_content.clone()]).as_deref(),
            Some("# User plan"),
            "the newest matching entry wins"
        );
        assert_eq!(
            recover_plan_from_transcript(&[plan_content, attachment]).as_deref(),
            Some("# Snapshot plan")
        );
        assert_eq!(
            recover_plan_from_transcript(&[old_entry]).as_deref(),
            Some("# Old plan")
        );
        assert_eq!(
            recover_plan_from_transcript(&[entry(EntryKind::User, Value::Null)]),
            None
        );
    }

    #[test]
    fn the_most_recent_file_snapshot_is_used_even_without_a_plan_row() {
        let with_plan = entry(
            EntryKind::System,
            serde_json::json!({
                "type": "system",
                "subtype": "file_snapshot",
                "snapshotFiles": [{"key": "plan", "content": "# Snapshot"}],
            }),
        );
        let mut newer_without_plan = entry(
            EntryKind::System,
            serde_json::json!({
                "type": "system",
                "subtype": "file_snapshot",
                "snapshotFiles": [{"key": "todos", "content": "[]"}],
            }),
        );
        newer_without_plan.subtype = Some("file_snapshot".into());
        let mut older = with_plan;
        older.subtype = Some("file_snapshot".into());
        assert_eq!(
            find_file_snapshot_plan(&[older.clone(), newer_without_plan]),
            None,
            "legacy returns on the newest snapshot and never looks further back"
        );
        assert_eq!(
            find_file_snapshot_plan(&[older.clone()]).as_deref(),
            Some("# Snapshot")
        );

        // A `file_snapshot` entry with no `snapshotFiles` array is skipped by
        // legacy's `'snapshotFiles' in msg` guard, so the scan continues to the
        // older snapshot that does carry the plan.
        let mut shapeless = entry(
            EntryKind::System,
            serde_json::json!({"type": "system", "subtype": "file_snapshot"}),
        );
        shapeless.subtype = Some("file_snapshot".into());
        assert_eq!(
            find_file_snapshot_plan(&[older, shapeless]).as_deref(),
            Some("# Snapshot")
        );
    }

    /// `copyPlanForResume`'s read rule (`plans.ts:177-230`) for a slug the
    /// caller already knows: a successful read is `true`, ENOENT is the ONLY
    /// recoverable failure, and recovery writes only in a remote environment.
    #[test]
    fn restore_plan_file_reads_first_and_recovers_only_enoent_remotely() {
        let dir = tempfile::tempdir().unwrap();
        let plans = dir.path();
        let path = plan_file_path(plans, "known", None);
        let mut snapshot = entry(
            EntryKind::System,
            serde_json::json!({
                "type": "system",
                "subtype": "file_snapshot",
                "snapshotFiles": [{"key": "plan", "content": "# Snapshot"}],
            }),
        );
        snapshot.subtype = Some("file_snapshot".into());

        // Missing + local: no slug restore invents a file.
        assert!(!restore_plan_file(
            plans,
            "known",
            &[snapshot.clone()],
            false
        ));
        assert!(!path.exists());

        // Missing + remote: the snapshot is written byte-for-byte.
        assert!(restore_plan_file(plans, "known", &[snapshot], true));
        assert_eq!(read_plan_file(&path).as_deref(), Some("# Snapshot"));

        // Existing: reported true and never rewritten, even in a remote session.
        fs::write(&path, "# On disk").unwrap();
        assert!(restore_plan_file(plans, "known", &[], true));
        assert_eq!(read_plan_file(&path).as_deref(), Some("# On disk"));

        // A directory at the plan path is a non-ENOENT read failure: legacy
        // logs it and answers false without attempting recovery.
        let directory = plans.join("directory.md");
        fs::create_dir(&directory).unwrap();
        assert!(!restore_plan_file(plans, "directory", &[], true));
        assert!(directory.is_dir());
    }

    /// Legacy's resume has a single slug source (`getSlugFromLog`,
    /// `plans.ts:164-171`), so one session cannot record two. The port can:
    /// `metadata.plan_slug` (what the session actually wrote) and a transcript
    /// entry's `slug` (history copied by a fork) may name different files.
    /// [`restore_plan_file`]'s contract for that shape is that the CALLER's
    /// slug names the file — an entry's own slug never redirects the write, and
    /// a local session still writes nothing under either name.
    #[test]
    fn restore_plan_file_uses_the_callers_slug_not_the_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let plans = dir.path();
        let mut assistant = entry(
            EntryKind::Assistant,
            serde_json::json!({"type": "assistant"}),
        );
        assistant.slug = Some("transcript-slug".into());
        assistant.blocks = vec![TranscriptBlock::ToolUse {
            id: "t1".into(),
            name: EXIT_PLAN_MODE_TOOL_NAME.into(),
            input: serde_json::json!({"plan": "# Transcript plan"}),
        }];
        let recorded = plan_file_path(plans, "session-recorded", None);
        let transcript = plan_file_path(plans, "transcript-slug", None);

        // Missing + local: no file under the caller's slug or the entry's.
        assert!(!restore_plan_file(
            plans,
            "session-recorded",
            std::slice::from_ref(&assistant),
            false
        ));
        assert!(!recorded.exists() && !transcript.exists());

        // Missing + remote: the write lands on the caller's slug only.
        assert!(restore_plan_file(
            plans,
            "session-recorded",
            std::slice::from_ref(&assistant),
            true
        ));
        assert_eq!(
            read_plan_file(&recorded).as_deref(),
            Some("# Transcript plan")
        );
        assert_eq!(
            read_plan_file(&transcript),
            None,
            "a transcript entry's slug must not become a second plan file"
        );

        // The transcript-derived caller still answers legacy's slug for the
        // same entries; only the metadata caller overrides it.
        let resumed = plan_for_resume(plans, &[assistant], true).unwrap();
        assert_eq!(resumed.slug, "transcript-slug");
        assert!(resumed.file_exists);
        assert_eq!(
            read_plan_file(&transcript).as_deref(),
            Some("# Transcript plan")
        );
    }

    #[test]
    fn resume_restores_the_slug_and_only_recovers_when_remote() {
        let dir = tempfile::tempdir().unwrap();
        let plans = dir.path();
        let mut resumed = entry(EntryKind::User, serde_json::json!({"type": "user"}));
        resumed.slug = Some("resumed-plan".into());
        let mut assistant = entry(
            EntryKind::Assistant,
            serde_json::json!({"type": "assistant"}),
        );
        assistant.blocks = vec![TranscriptBlock::ToolUse {
            id: "t1".into(),
            name: EXIT_PLAN_MODE_TOOL_NAME.into(),
            input: serde_json::json!({"plan": "# Recovered"}),
        }];

        let local = plan_for_resume(plans, &[resumed.clone(), assistant.clone()], false).unwrap();
        assert_eq!(local.slug, "resumed-plan");
        assert!(!local.file_exists);
        assert!(
            !plan_file_path(plans, "resumed-plan", None).exists(),
            "a local resume must not invent a missing plan file"
        );

        let remote = plan_for_resume(plans, &[resumed, assistant], true).unwrap();
        assert_eq!(remote.slug, "resumed-plan");
        assert!(remote.file_exists);
        assert_eq!(
            read_plan_file(&plan_file_path(plans, "resumed-plan", None)).as_deref(),
            Some("# Recovered")
        );

        // An existing file is reported without recovery and stays byte-identical.
        fs::write(plan_file_path(plans, "resumed-plan", None), "# On disk").unwrap();
        let existing = plan_for_resume(plans, &[resumed_for("resumed-plan")], false).unwrap();
        assert!(existing.file_exists);
        assert_eq!(
            read_plan_file(&plan_file_path(plans, "resumed-plan", None)).as_deref(),
            Some("# On disk")
        );
    }

    fn resumed_for(slug: &str) -> TranscriptEntry {
        let mut entry = entry(EntryKind::User, serde_json::json!({"type": "user"}));
        entry.slug = Some(slug.into());
        entry
    }

    #[test]
    fn fork_copies_the_source_plan_and_reports_a_missing_source() {
        let dir = tempfile::tempdir().unwrap();
        let plans = dir.path();
        assert!(!copy_plan_for_fork(plans, "source", "fork"));
        write_plan_file(&plan_file_path(plans, "source", None), "# Shared").unwrap();
        assert!(copy_plan_for_fork(plans, "source", "fork"));
        assert_eq!(
            read_plan_file(&plan_file_path(plans, "fork", None)).as_deref(),
            Some("# Shared")
        );
        // The source is untouched.
        assert_eq!(
            read_plan_file(&plan_file_path(plans, "source", None)).as_deref(),
            Some("# Shared")
        );
    }

    #[test]
    fn remote_environment_matches_the_legacy_allow_list() {
        assert!(is_remote_environment(Some("byoc")));
        assert!(is_remote_environment(Some("anthropic_cloud")));
        assert!(!is_remote_environment(Some("local")));
        assert!(!is_remote_environment(None));
    }

    /// `plans.ts:360-397`: the snapshot is remote-only, and a missing/empty
    /// plan snapshots nothing. The queue is the seam the session host drains;
    /// these assertions pin what WOULD be written without a real session.
    #[test]
    fn file_snapshot_queue_is_remote_only_and_skips_missing_or_empty_plans() {
        let _guard = snapshot_test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plan.md");
        let _ = take_pending_file_snapshots();

        // Local sessions: `getEnvironmentKind()` is null (unset) or a
        // non-remote kind; either way nothing is queued.
        assert!(!persist_file_snapshot_if_remote_in(Some(&path), None));
        assert!(!persist_file_snapshot_if_remote_in(
            Some(&path),
            Some("local")
        ));
        // Remote, but no plan file / no path at all.
        assert!(!persist_file_snapshot_if_remote_in(
            Some(&path),
            Some("byoc")
        ));
        assert!(!persist_file_snapshot_if_remote_in(
            None,
            Some("anthropic_cloud")
        ));
        // Remote, but an EMPTY plan: `if (plan)` is JS falsiness.
        fs::write(&path, "").unwrap();
        assert!(!persist_file_snapshot_if_remote_in(
            Some(&path),
            Some("byoc")
        ));
        assert!(take_pending_file_snapshots().is_empty());

        // Remote with a real plan: both remote kinds queue, in call order,
        // and the drain empties the queue.
        fs::write(&path, "# Plan\n").unwrap();
        assert!(persist_file_snapshot_if_remote_in(
            Some(&path),
            Some("byoc")
        ));
        assert!(persist_file_snapshot_if_remote_in(
            Some(&path),
            Some("anthropic_cloud")
        ));
        assert_eq!(
            take_pending_file_snapshots(),
            vec![path.clone(), path.clone()]
        );
        assert!(take_pending_file_snapshots().is_empty());
    }
}
