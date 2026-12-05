//! Memory consolidation ("auto dream") — pure decision core plus the wired
//! turn-end driver.
//!
//! Port of `src/services/autoDream/` (`autoDream.ts` 324 physical lines,
//! `config.ts` 21, `consolidationLock.ts` 140, `consolidationPrompt.ts` 65 =
//! 550 total). The gate pipeline, thresholds, and the consolidation prompt
//! are pure (env/clock/disk stay parameters); the lock functions below are
//! the faithful filesystem port of `consolidationLock.ts` (mtime-as-state,
//! PID-body reclaim, rollback) and [`AutoDreamRunner::run_turn`] is the
//! turn-end driver legacy calls from `src/query/stopHooks.ts:155`.
//!
//! ## WIRED (this round) — the production caller
//!
//! `ask_with_cancel` in the crate root (`rust/main.rs`) runs
//! [`AutoDreamRunner::run_turn`] at turn end
//! (main thread, `--bare` skipped — `stopHooks.ts:136-156`), resolving the
//! live gate inputs from merged settings + env (`autoDreamEnabled`,
//! `tengu_onyx_plover` from `cachedGrowthBookFeatures`, `CLAUDE_CODE_REMOTE`)
//! and the filesystem paths from `crate::prompt_memory` / the session store.
//! The fork itself is injected as [`DreamExecutor`]; main.rs supplies the
//! production implementation (a narrowly-scoped subagent run rooted at the
//! memory dir). Legacy's `registerDreamTask`/`completeDreamTask` UI registry
//! and `appendSystemMessage` have no Rust sink — recorded in the lane notes,
//! not faked.
//!
//! ## What the gates actually are
//!
//! `autoDream.ts:5-8` documents the order this file reproduces: time gate,
//! then session gate, then lock. The enabled gate runs ahead of all of them at
//! `autoDream.ts:128`.

use serde_json::Value;

/// `src/services/autoDream/autoDream.ts:56` — scan throttle window.
pub const SESSION_SCAN_INTERVAL_MS: i64 = 10 * 60 * 1000;

/// `src/services/autoDream/consolidationLock.ts:19` — stale past this even if
/// the holder PID is live (PID-reuse guard).
pub const HOLDER_STALE_MS: i64 = 60 * 60 * 1000;

/// `src/services/autoDream/consolidationLock.ts:16`
pub const LOCK_FILE_NAME: &str = ".consolidate-lock";

/// `src/services/autoDream/autoDream.ts:63-66` (`DEFAULTS`)
pub const DEFAULT_MIN_HOURS: f64 = 24.0;
/// `src/services/autoDream/autoDream.ts:65`
pub const DEFAULT_MIN_SESSIONS: f64 = 5.0;

/// `src/services/autoDream/autoDream.ts:76` — the GrowthBook flag name that
/// carries both the enabled bit and the scheduling knobs.
pub const FEATURE_GATE_NAME: &str = "tengu_onyx_plover";

/// `src/memdir/memdir.ts:34`
pub const ENTRYPOINT_NAME: &str = "MEMORY.md";
/// `src/memdir/memdir.ts:35`
pub const MAX_ENTRYPOINT_LINES: u32 = 200;
/// `src/memdir/memdir.ts:116-117`
pub const DIR_EXISTS_GUIDANCE: &str = "This directory already exists — write to it directly with the Write tool (do not run mkdir or check for its existence).";

/// Scheduling knobs, post-validation. `autoDream.ts:58-61`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    pub min_hours: f64,
    pub min_sessions: f64,
}

impl Default for Thresholds {
    /// `autoDream.ts:63-66`
    fn default() -> Self {
        Thresholds {
            min_hours: DEFAULT_MIN_HOURS,
            min_sessions: DEFAULT_MIN_SESSIONS,
        }
    }
}

/// `src/services/autoDream/autoDream.ts:80-91` — per-field validation of the
/// `tengu_onyx_plover` payload. Legacy guards each field with
/// `typeof x === 'number' && Number.isFinite(x) && x > 0` precisely because
/// "GB cache can return stale wrong-type values" (`autoDream.ts:70-71`), so a
/// absent key, a non-number, a non-finite number, zero, and a negative all
/// fall back to the default independently. The two fields are validated
/// separately: `{minHours: 1}` yields `{1, 5}`, not `{1, 1}`.
///
/// Note on `Number.isFinite`: JSON (and therefore `serde_json::Value`) cannot
/// carry NaN or Infinity, so through this signature that clause is
/// structurally satisfied. It is still enforced, and `positive_finite_or`
/// below is exposed so the NaN/Infinity branch can be pinned by test.
pub fn thresholds_from_gb(gb: Option<&Value>) -> Thresholds {
    let field = |key: &str| -> Option<f64> {
        match gb?.get(key)? {
            Value::Number(n) => n.as_f64(),
            _ => None,
        }
    };
    Thresholds {
        min_hours: positive_finite_or(field("minHours"), DEFAULT_MIN_HOURS),
        min_sessions: positive_finite_or(field("minSessions"), DEFAULT_MIN_SESSIONS),
    }
}

/// The guard body shared by both fields of `autoDream.ts:80-91`.
pub fn positive_finite_or(raw: Option<f64>, default: f64) -> f64 {
    match raw {
        Some(v) if v.is_finite() && v > 0.0 => v,
        _ => default,
    }
}

/// `src/services/autoDream/config.ts:13-21`.
///
/// The user setting wins whenever it is *present* — including when it is
/// `Some(false)`, which suppresses a GrowthBook default of `true`. Only an
/// absent setting (`setting !== undefined`) falls through to the flag.
///
/// The fallthrough is `gb?.enabled === true`, a strict comparison against the
/// literal `true`. So a payload of `{"enabled": 1}`, `{"enabled": "true"}`, or
/// `{"enabled": null}` is *disabled*, not truthy-and-enabled. `gb` here is the
/// whole flag payload, matching the `{| enabled?: unknown |} | null` type at
/// `config.ts:16`.
pub fn is_auto_dream_enabled(setting: Option<bool>, gb: Option<&Value>) -> bool {
    if let Some(s) = setting {
        return s;
    }
    matches!(gb.and_then(|v| v.get("enabled")), Some(Value::Bool(true)))
}

/// Inputs to `src/services/autoDream/autoDream.ts:95-100`, each one already
/// resolved by the caller. Every predicate must hold; the legacy `if` chain
/// short-circuits in the listed order, which is unobservable here since none
/// of the four reads has a side effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GateInputs {
    /// `getKairosActive()` — `autoDream.ts:96`. KAIROS mode uses the disk-skill
    /// dream instead, so auto-dream stands down.
    pub kairos_active: bool,
    /// `getIsRemoteMode()` — `autoDream.ts:97`.
    pub remote_mode: bool,
    /// `isAutoMemoryEnabled()` — `autoDream.ts:98`.
    pub auto_memory_enabled: bool,
    /// `isAutoDreamEnabled()` — `autoDream.ts:99`.
    pub auto_dream_enabled: bool,
}

/// `src/services/autoDream/autoDream.ts:95-100`
pub fn gate_open(g: &GateInputs) -> bool {
    if g.kairos_active {
        return false;
    }
    if g.remote_mode {
        return false;
    }
    if !g.auto_memory_enabled {
        return false;
    }
    g.auto_dream_enabled
}

/// Which gate stopped a turn. The variants are in evaluation order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub enum GateStop {
    /// `autoDream.ts:128` — `!force && !isGateOpen()`. Silent in legacy: it
    /// returns before the first `logForDebugging`, which is why a disabled
    /// install produces no `[autoDream]` line at all.
    Disabled,
    /// `autoDream.ts:141` — also silent.
    TimeGate,
    /// `autoDream.ts:145-150` — logs `[autoDream] scan throttle — …`.
    ScanThrottle,
    /// `autoDream.ts:166-171` — logs `[autoDream] skip — N sessions …`.
    SessionGate,
}

/// Everything past the gates that the forked-agent stage needs. The lock
/// acquire itself is an effect and is NOT modelled; `prior_mtime` is the value
/// legacy hands to `rollbackConsolidationLock` (`autoDream.ts:270`), and
/// `lock_acquired` says whether the caller must acquire it at
/// `autoDream.ts:182` or skip that per the force branch at `autoDream.ts:178`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FirePlan {
    /// `(Date.now() - lastAt) / 3_600_000`, `autoDream.ts:140`.
    pub hours_since: f64,
    /// Session count after the current-session exclusion at
    /// `autoDream.ts:163-165` (which is the caller's job — it needs
    /// `getSessionId()`).
    pub sessions_since: u64,
    pub prior_mtime: i64,
    pub lock_acquired: bool,
    /// `autoDream.ts:196` rounds this for `tengu_auto_dream_fired`.
    pub hours_since_reported: i64,
}

/// The single piece of state legacy threads between turns: `lastSessionScanAt`,
/// declared inside the closure at `src/services/autoDream/autoDream.ts:123`
/// and initialised to `0`, which is why the first turn of a process always
/// clears the throttle. Legacy keeps the whole runner in that closure
/// deliberately (`autoDream.ts:10-11`) so tests get a fresh one per
/// `beforeEach`; holding this struct per-session is the equivalent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScanState {
    pub last_session_scan_at_ms: i64,
}

/// The gate pipeline of `runAutoDream`, `src/services/autoDream/autoDream.ts:125-198`,
/// truncated at the point where it becomes effecting. Returns the stop reason
/// or the firing plan, and advances `scan` exactly where legacy assigns
/// `lastSessionScanAt = Date.now()` — at `autoDream.ts:151`, i.e. only after
/// the time gate has passed and the throttle has not.
///
/// `now_ms` is passed once. Legacy calls `Date.now()` three times in this
/// region (`autoDream.ts:140`, `:144`, `:151`) and could observe a skewed
/// arithmetic against an intervening tick; injecting one instant removes that
/// nondeterminism, and is the one place this port is *more* deterministic than
/// the spec.
///
/// `force` is `isForced()`, hardcoded `false` at `autoDream.ts:105-107` (it is
/// the ant-build-only test override the file describes at `:102-104`). It is
/// kept as a parameter so the force branch's distinct lock behaviour stays
/// pinned, but no external build can reach `force == true`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn evaluate_gates(
    now_ms: i64,
    last_consolidated_at_ms: i64,
    sessions_since: u64,
    thresholds: &Thresholds,
    gate_open: bool,
    force: bool,
    scan: &mut ScanState,
) -> Result<FirePlan, GateStop> {
    // `autoDream.ts:128`
    if !force && !gate_open {
        return Err(GateStop::Disabled);
    }

    // --- Time gate, `autoDream.ts:140-141` ---
    let hours_since = now_ms.saturating_sub(last_consolidated_at_ms) as f64 / 3_600_000.0;
    if !force && hours_since < thresholds.min_hours {
        return Err(GateStop::TimeGate);
    }

    // --- Scan throttle, `autoDream.ts:144-151` ---
    let since_scan_ms = now_ms.saturating_sub(scan.last_session_scan_at_ms);
    if !force && since_scan_ms < SESSION_SCAN_INTERVAL_MS {
        return Err(GateStop::ScanThrottle);
    }
    scan.last_session_scan_at_ms = now_ms;

    // --- Session gate, `autoDream.ts:166-171` ---
    if !force && (sessions_since as f64) < thresholds.min_sessions {
        return Err(GateStop::SessionGate);
    }

    // --- Lock, `autoDream.ts:177-190`. Under force the acquire is skipped and
    // the existing mtime is reused, so rollback becomes a no-op.
    let prior_mtime = if force {
        last_consolidated_at_ms
    } else {
        last_consolidated_at_ms // value the acquire would return; the acquire itself is an effect
    };
    Ok(FirePlan {
        hours_since,
        sessions_since,
        prior_mtime,
        lock_acquired: !force,
        hours_since_reported: math_round(hours_since),
    })
}

/// Faithful `Math.round`: JS rounds half towards **+infinity**, so
/// `Math.round(-2.5) === -2`, whereas `(-2.5f64).round()` is `-3` (half away
/// from zero). Reachable here because `hours_since` goes negative under clock
/// skew or a rollback that stamped a future mtime, and `autoDream.ts:196`
/// reports it through `Math.round`.
pub fn math_round(v: f64) -> i64 {
    if v.is_nan() {
        return 0; // JS gives NaN; there is no integer slot for it.
    }
    (v + 0.5).floor() as i64
}

/// `src/services/autoDream/consolidationPrompt.ts:10-64`.
///
/// Byte-exact against the real legacy export; see
/// `tests::prompt_matches_legacy_vectors`. The template's closing backtick sits
/// immediately after the `${extra}` interpolation
/// (`consolidationPrompt.ts:64`), so with empty `extra` the result ends at
/// "say so." with NO trailing newline.
///
/// `extra` is truthiness-tested in legacy (`extra ? … : ''`), and in JS an
/// all-whitespace string is truthy — so `"   "` DOES get the
/// "## Additional context" trailer. Only the empty string does not.
///
/// `extra` is built by the caller at `autoDream.ts:216-221` from
/// `getAutoMemPath()` / `getProjectDir()` / the scanned session IDs; this
/// function only formats.
pub fn build_consolidation_prompt(memory_root: &str, transcript_dir: &str, extra: &str) -> String {
    let entrypoint = ENTRYPOINT_NAME;
    let guidance = DIR_EXISTS_GUIDANCE;
    let max_entrypoint_lines = MAX_ENTRYPOINT_LINES;
    let trailer = if extra.is_empty() {
        String::new()
    } else {
        format!("\n\n## Additional context\n\n{extra}")
    };
    format!(
        r#"# Dream: Memory Consolidation

You are performing a dream — a reflective pass over your memory files. Synthesize what you've learned recently into durable, well-organized memories so that future sessions can orient quickly.

Memory directory: `{memory_root}`
{guidance}

Session transcripts: `{transcript_dir}` (large JSONL files — grep narrowly, don't read whole files)

---

## Phase 1 — Orient

- `ls` the memory directory to see what already exists
- Read `{entrypoint}` to understand the current index
- Skim existing topic files so you improve them rather than creating duplicates
- If `logs/` or `sessions/` subdirectories exist (assistant-mode layout), review recent entries there

## Phase 2 — Gather recent signal

Look for new information worth persisting. Sources in rough priority order:

1. **Daily logs** (`logs/YYYY/MM/YYYY-MM-DD.md`) if present — these are the append-only stream
2. **Existing memories that drifted** — facts that contradict something you see in the codebase now
3. **Transcript search** — if you need specific context (e.g., "what was the error message from yesterday's build failure?"), grep the JSONL transcripts for narrow terms:
   `grep -rn "<narrow term>" {transcript_dir}/ --include="*.jsonl" | tail -50`

Don't exhaustively read transcripts. Look only for things you already suspect matter.

## Phase 3 — Consolidate

For each thing worth remembering, write or update a memory file at the top level of the memory directory. Use the memory file format and type conventions from your system prompt's auto-memory section — it's the source of truth for what to save, how to structure it, and what NOT to save.

Focus on:
- Merging new signal into existing topic files rather than creating near-duplicates
- Converting relative dates ("yesterday", "last week") to absolute dates so they remain interpretable after time passes
- Deleting contradicted facts — if today's investigation disproves an old memory, fix it at the source

## Phase 4 — Prune and index

Update `{entrypoint}` so it stays under {max_entrypoint_lines} lines AND under ~25KB. It's an **index**, not a dump — each entry should be one line under ~150 characters: `- [Title](file.md) — one-line hook`. Never write memory content directly into it.

- Remove pointers to memories that are now stale, wrong, or superseded
- Demote verbose entries: if an index line is over ~200 chars, it's carrying content that belongs in the topic file — shorten the line, move the detail
- Add pointers to newly important memories
- Resolve contradictions — if two files disagree, fix the wrong one

---

Return a brief summary of what you consolidated, updated, or pruned. If nothing changed (memories are already tight), say so.{trailer}"#
    )
}

use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

// Legacy `src/services/autoDream/consolidationLock.ts` moved onto the real
// filesystem, with `getAutoMemPath()` handed in as `memory_dir` (the caller
// resolves it through `crate::prompt_memory::resolve_memory_directories` —
// this module still reads no env and no settings, it just touches the disk
// now). The lock file's mtime IS `lastConsolidatedAt` (`:1`); the body is the
// holder's PID (`:52-55`).

/// Milliseconds since the Unix epoch, the unit every gate in this module works
/// in. `SystemTime` cannot go backwards on error here; an epoch failure yields
/// 0 the way `Date.now()` never does, so callers inject their own `now_ms` in
/// tests.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(millis_since_epoch)
        .unwrap_or(0)
}

fn millis_since_epoch(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// `consolidationLock.ts:29-36` — mtime of the lock file, 0 when absent or
/// unreadable.
pub fn read_last_consolidated_at(memory_dir: &Path) -> i64 {
    fs::metadata(memory_dir.join(LOCK_FILE_NAME))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(millis_since_epoch)
        .unwrap_or(0)
}

/// `consolidationLock.ts:46-84`. Returns the pre-acquire mtime on success (the
/// value a later rollback rewinds to; `mtimeMs ?? 0` at `:83`), or `None` when
/// blocked by a live holder or a lost write race. The stale-even-if-live check
/// is `:60` plus the PID liveness of `:61`, wired to
/// [`crate::native_installer::is_process_running`] — the ported
/// `genericProcessUtils.isProcessRunning` — so a crashed holder's lock is
/// reclaimed exactly as legacy does.
pub fn try_acquire_consolidation_lock(
    memory_dir: &Path,
    now_ms: i64,
    holder_pid: i64,
    is_running: impl Fn(i64) -> bool,
) -> Option<i64> {
    let path = memory_dir.join(LOCK_FILE_NAME);
    let stat = fs::metadata(&path).ok();
    let mtime_ms = stat
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok().map(millis_since_epoch));
    // `:50-58` — stat and body together, body parse tolerant: an unparseable
    // body reads as `undefined`, which falls to the reclaim branch below.
    let holder = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| raw.trim().parse::<i64>().ok());
    if let Some(mtime) = mtime_ms {
        if now_ms.saturating_sub(mtime) < HOLDER_STALE_MS {
            // `:61` — a live PID under the stale window blocks; dead PID or
            // unparseable body reclaim. `is_process_running` applies the
            // PID <= 1 guard legacy's `Number.isFinite` does not need.
            if holder.is_some_and(|pid| pid > 1 && is_running(pid)) {
                return None;
            }
        }
    }
    // `:71` — the memory dir may not exist yet.
    fs::create_dir_all(memory_dir).ok()?;
    fs::write(&path, holder_pid.to_string()).ok()?;
    // `:75-81` — two reclaimers both write; the loser bails on re-read.
    let verify = fs::read_to_string(&path).ok()?;
    if verify.trim().parse::<i64>().ok() != Some(holder_pid) {
        return None;
    }
    Some(mtime_ms.unwrap_or(0))
}

/// `consolidationLock.ts:91-108` — rewind the mtime after a failed fork.
/// `prior_mtime == 0` restores the no-file state by unlinking; otherwise the
/// body is cleared (so this still-running process does not look like it holds)
/// and the mtime is set back.
pub fn rollback_consolidation_lock(memory_dir: &Path, prior_mtime: i64) {
    let path = memory_dir.join(LOCK_FILE_NAME);
    let result = (|| -> std::io::Result<()> {
        if prior_mtime == 0 {
            match fs::remove_file(&path) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error),
            }
        }
        fs::write(&path, "")?;
        // `utimes` in Node takes seconds; `FileTimes::set_modified` takes a
        // SystemTime, which is the same wall-clock fact in a different unit.
        let when = UNIX_EPOCH + std::time::Duration::from_millis(prior_mtime.max(0) as u64);
        let file = fs::OpenOptions::new().write(true).open(&path)?;
        file.set_times(fs::FileTimes::new().set_modified(when))
    })();
    if let Err(error) = result {
        // Legacy only logs (`:104-107`): "next trigger delayed to minHours".
        eprintln!(
            "codeness: [autoDream] rollback failed: {error} — next trigger delayed to minHours"
        );
    }
}

/// `consolidationLock.ts:130-140` — the optimistic stamp used by a manual
/// `/dream`: best-effort write of the PID body (which moves the mtime to now).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn record_consolidation(memory_dir: &Path, holder_pid: i64) {
    fs::create_dir_all(memory_dir).ok();
    fs::write(memory_dir.join(LOCK_FILE_NAME), holder_pid.to_string()).ok();
}

/// `listSessionsTouchedSince` (`consolidationLock.ts:118-124`): session ids
/// whose transcript file was touched after `since_ms`. The Rust store is
/// `data_dir/sessions/<id>.json` (one flat directory, `SessionStore::new`),
/// so the scan walks that shape rather than legacy's per-project JSONL
/// candidates; `cwd`, when given, reproduces legacy's per-cwd project scoping
/// through each file's recorded `metadata.cwd` (a session whose workspace
/// moved counts as untouched in its old directory, which is legacy's
/// behaviour too). `exclude_session_id` is the caller-side current-session
/// filter at `autoDream.ts:163-165`. Nested transcript directories simply
/// contribute nothing (legacy treats that scan as a skip-gate where
/// undercounting is safe — `:115-117`).
pub fn sessions_touched_since(
    sessions_dir: &Path,
    since_ms: i64,
    exclude_session_id: Option<&str>,
    cwd: Option<&str>,
) -> Vec<String> {
    let Ok(entries) = fs::read_dir(sessions_dir) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else {
            continue;
        };
        if exclude_session_id == Some(stem.as_str()) {
            continue;
        }
        let touched = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(millis_since_epoch)
            .unwrap_or(0);
        if touched <= since_ms {
            continue;
        }
        if let Some(wanted) = cwd {
            // One JSON read per candidate that already passed the mtime
            // pre-filter; the file is small (`SessionStore::save` writes the
            // whole session) and this scan runs at most once per throttle
            // window.
            let owned = fs::read_to_string(&path)
                .ok()
                .and_then(|text| {
                    let value: Value = serde_json::from_str(&text).ok()?;
                    value
                        .pointer("/metadata/cwd")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            let same = if cfg!(windows) {
                owned.eq_ignore_ascii_case(wanted)
            } else {
                owned == wanted
            };
            if !same {
                continue;
            }
        }
        ids.push(stem);
    }
    ids
}

/// The `extra` trailer the autoDream caller builds at `autoDream.ts:216-221`:
/// the read-only-Bash tool-constraint note plus the session-id list, passed to
/// [`build_consolidation_prompt`] verbatim. Byte-faithful to the template
/// literal, including its leading blank lines (the legacy string starts with a
/// newline pair right after the backtick at `:216`).
pub fn build_fire_extra(session_ids: &[String]) -> String {
    format!(
        "\n\n**Tool constraints for this run:** Bash is restricted to read-only commands (`ls`, `find`, `grep`, `cat`, `stat`, `wc`, `head`, `tail`, and similar). Anything that writes, redirects to a file, or modifies state will be denied. Plan your exploration with this in mind \u{2014} no need to probe.\n\nSessions since last consolidation ({}):\n{}",
        session_ids.len(),
        session_ids
            .iter()
            .map(|id| format!("- {id}"))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

// ---------------------------------------------------------------------------
// The turn-end driver — the wired production caller
// ---------------------------------------------------------------------------

/// One firing past every gate: the exact values legacy hands to
/// `registerDreamTask` + `runForkedAgent` (`autoDream.ts:204-233`).
#[derive(Debug, Clone)]
pub struct DreamFire {
    pub prompt: String,
    pub session_ids: Vec<String>,
    pub plan: FirePlan,
    /// `getAutoMemPath()` as the driver resolved it — the executor's child
    /// workspace root, the Rust stand-in for legacy's
    /// `createAutoMemCanUseTool` write confinement.
    pub memory_dir: PathBuf,
}

/// What a dream run produced. `Err` asks the driver to roll the lock back,
/// exactly like the `catch` at `autoDream.ts:258-271`.
pub trait DreamExecutor: Send + Sync {
    fn execute(&self, fire: &DreamFire) -> Result<(), String>;
}

/// Where a turn's auto-dream attempt stopped. The variants mirror legacy's
/// silent returns and the one log line each gate prints.
#[derive(Debug, Clone, PartialEq)]
pub enum DreamOutcome {
    /// Gates closed (or no executor installed): legacy returns before the
    /// first debug log, so a disabled install produces no `[autoDream]` line.
    Disabled,
    /// Time gate: `hours_since < min_hours` (`autoDream.ts:141`).
    TimeGate { hours_since: f64 },
    /// Scan throttle (`autoDream.ts:145-150`).
    ScanThrottle { since_scan_ms: i64 },
    /// Session gate (`autoDream.ts:166-171`).
    SessionGate { sessions_since: usize },
    /// The lock stayed held by a live process (`:189`).
    LockHeld,
    /// Every gate passed and the executor accepted the run.
    Fired { sessions_since: usize },
    /// The executor reported failure; the lock was rewound to `prior_mtime`.
    FailedRolledBack { prior_mtime: i64 },
}

/// Per-session state the driver threads between turns — legacy's closure-scoped
/// `lastSessionScanAt` inside `initAutoDream` (`autoDream.ts:123`).
#[derive(Default)]
pub struct AutoDreamRunner {
    pub scan: ScanState,
}

/// Everything the driver reads from the filesystem, as paths resolved by the
/// caller. `memory_dir` is `getAutoMemPath()`; `sessions_dir` is the Rust-native
/// session store (the legacy equivalent is the per-cwd transcript project dir —
/// see [`sessions_touched_since`]); `transcript_dir` is what the prompt
/// advertises for Phase 2 searching (`getProjectDir(getOriginalCwd())`).
/// `session_cwd` reproduces legacy's per-cwd project scoping on the flat Rust
/// store, and `current_session_id` is the exclusion at `autoDream.ts:163-165`.
pub struct DreamPaths<'a> {
    pub memory_dir: &'a Path,
    pub sessions_dir: &'a Path,
    pub transcript_dir: &'a Path,
    pub current_session_id: Option<&'a str>,
    pub session_cwd: Option<&'a str>,
}

impl AutoDreamRunner {
    /// The turn-end call legacy makes from `stopHooks.ts:155`
    /// (`executeAutoDream`) minus the forked-agent machinery, which is
    /// injected as [`DreamExecutor`]. Every filesystem read happens at the
    /// same point legacy performs it (after the enabled and time gates, so a
    /// disabled install touches nothing). `force` keeps the
    /// ant-build-only override branch of [`evaluate_gates`] testable; no
    /// production caller passes `true` (`autoDream.ts:105-107`).
    pub fn run_turn(
        &mut self,
        now_ms: i64,
        paths: &DreamPaths<'_>,
        thresholds: &Thresholds,
        gates_open: bool,
        force: bool,
        holder_pid: i64,
        is_running: impl Fn(i64) -> bool,
        executor: Option<&dyn DreamExecutor>,
    ) -> DreamOutcome {
        // `autoDream.ts:128` — a closed gate returns before any filesystem
        // work. An absent executor is treated the same way: nothing can fire,
        // and half-wiring (acquire a lock nobody will run under) would strand
        // the mtime.
        if (!force && !gates_open) || executor.is_none() {
            return DreamOutcome::Disabled;
        }

        let last_at = read_last_consolidated_at(paths.memory_dir);
        let hours_since = now_ms.saturating_sub(last_at) as f64 / 3_600_000.0;
        if !force && hours_since < thresholds.min_hours {
            return DreamOutcome::TimeGate { hours_since };
        }
        let since_scan_ms = now_ms.saturating_sub(self.scan.last_session_scan_at_ms);
        if !force && since_scan_ms < SESSION_SCAN_INTERVAL_MS {
            return DreamOutcome::ScanThrottle { since_scan_ms };
        }
        self.scan.last_session_scan_at_ms = now_ms;

        let session_ids = sessions_touched_since(
            paths.sessions_dir,
            last_at,
            paths.current_session_id,
            paths.session_cwd,
        );
        if !force && (session_ids.len() as f64) < thresholds.min_sessions {
            return DreamOutcome::SessionGate {
                sessions_since: session_ids.len(),
            };
        }

        // Lock: `autoDream.ts:177-190`. Under force the acquire is skipped and
        // the existing mtime is reused, so rollback is a no-op.
        let prior_mtime = if force {
            last_at
        } else {
            match try_acquire_consolidation_lock(paths.memory_dir, now_ms, holder_pid, is_running) {
                Some(prior) => prior,
                None => return DreamOutcome::LockHeld,
            }
        };

        let extra = build_fire_extra(&session_ids);
        let prompt = build_consolidation_prompt(
            &paths.memory_dir.to_string_lossy(),
            &paths.transcript_dir.to_string_lossy(),
            &extra,
        );
        let fire = DreamFire {
            prompt,
            plan: FirePlan {
                hours_since,
                sessions_since: session_ids.len() as u64,
                prior_mtime,
                lock_acquired: !force,
                hours_since_reported: math_round(hours_since),
            },
            session_ids,
            memory_dir: paths.memory_dir.to_path_buf(),
        };
        match executor.expect("checked above").execute(&fire) {
            Ok(()) => DreamOutcome::Fired {
                sessions_since: fire.plan.sessions_since as usize,
            },
            Err(_) => {
                rollback_consolidation_lock(paths.memory_dir, prior_mtime);
                DreamOutcome::FailedRolledBack { prior_mtime }
            }
        }
    }
}

#[cfg(test)]
mod runner_tests {
    use super::*;
    use std::io::Write as _;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct RecordingExecutor {
        fires: Arc<Mutex<Vec<DreamFire>>>,
        fail: bool,
    }

    impl DreamExecutor for RecordingExecutor {
        fn execute(&self, fire: &DreamFire) -> Result<(), String> {
            self.fires.lock().unwrap().push(fire.clone());
            if self.fail {
                Err("fixture fork failed".into())
            } else {
                Ok(())
            }
        }
    }

    fn seed_sessions(store: &Path, count: usize) {
        std::fs::create_dir_all(store).unwrap();
        let base = now_ms();
        for index in 0..count {
            let path = store.join(format!("session-{index}.json"));
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"{}").unwrap();
            let when = std::time::UNIX_EPOCH
                + std::time::Duration::from_millis((base - index as i64 * 100).max(1) as u64);
            file.set_times(std::fs::FileTimes::new().set_modified(when))
                .unwrap();
        }
    }

    struct Fixture {
        dir: tempfile::TempDir,
        memory: PathBuf,
        sessions: PathBuf,
        transcripts: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let memory = dir.path().join("memory");
        let sessions = dir.path().join("sessions");
        let transcripts = dir.path().join("projects").join("demo");
        std::fs::create_dir_all(&transcripts).unwrap();
        Fixture {
            dir,
            memory,
            sessions,
            transcripts,
        }
    }

    impl Fixture {
        fn paths<'c>(&'c self, current: Option<&'c str>) -> DreamPaths<'c> {
            DreamPaths {
                memory_dir: &self.memory,
                sessions_dir: &self.sessions,
                transcript_dir: &self.transcripts,
                current_session_id: current,
                session_cwd: None,
            }
        }
    }

    fn open_gates() -> Thresholds {
        Thresholds {
            min_hours: 0.0,
            min_sessions: 2.0,
        }
    }

    #[test]
    fn closed_gate_touches_no_filesystem_and_never_fires() {
        let fixture = fixture();
        let executor = RecordingExecutor {
            fires: Arc::new(Mutex::new(Vec::new())),
            fail: false,
        };
        let mut runner = AutoDreamRunner::default();
        let outcome = runner.run_turn(
            now_ms(),
            &fixture.paths(None),
            &Thresholds::default(),
            false,
            false,
            std::process::id() as i64,
            |_| false,
            Some(&executor),
        );
        assert_eq!(outcome, DreamOutcome::Disabled);
        assert!(executor.fires.lock().unwrap().is_empty());
        assert!(
            !fixture.memory.join(LOCK_FILE_NAME).exists(),
            "a disabled install never creates the lock"
        );
    }

    #[test]
    fn session_gate_counts_only_sessions_touched_after_the_lock_and_skips_current() {
        let fixture = fixture();
        // An old consolidation, then three touched sessions; the current one is
        // excluded like `autoDream.ts:163-165`.
        std::fs::create_dir_all(&fixture.memory).unwrap();
        let lock = fixture.memory.join(LOCK_FILE_NAME);
        std::fs::write(&lock, "1").unwrap();
        let ancient = std::time::UNIX_EPOCH + std::time::Duration::from_secs(3 * 24 * 3600);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(ancient))
            .unwrap();
        seed_sessions(&fixture.sessions, 3);
        let executor = RecordingExecutor {
            fires: Arc::new(Mutex::new(Vec::new())),
            fail: false,
        };
        let mut runner = AutoDreamRunner::default();
        let outcome = runner.run_turn(
            now_ms(),
            &fixture.paths(Some("session-2")),
            &open_gates(),
            true,
            false,
            4242,
            |_| false,
            Some(&executor),
        );
        assert_eq!(
            outcome,
            DreamOutcome::Fired { sessions_since: 2 },
            "3 touched, minus the current session = 2 >= threshold"
        );
        let fires = executor.fires.lock().unwrap();
        assert_eq!(fires.len(), 1);
        // The driver preserves read-dir order; the set, not the sequence, is
        // what the session gate counts.
        let mut ids = fires[0].session_ids.clone();
        ids.sort();
        assert_eq!(ids, vec!["session-0", "session-1"]);
        assert!(
            fires[0]
                .prompt
                .contains("Sessions since last consolidation (2):")
        );
        assert!(fires[0].prompt.contains("- session-0"));
        assert!(fires[0].plan.lock_acquired);
        assert_eq!(fires[0].plan.prior_mtime, ancient_ms_floor());
    }

    fn ancient_ms_floor() -> i64 {
        (std::time::UNIX_EPOCH + std::time::Duration::from_secs(3 * 24 * 3600))
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    #[test]
    fn executor_failure_rolls_the_lock_back_to_the_prior_mtime() {
        let fixture = fixture();
        // Seed an old consolidation so `prior_mtime` is nonzero: a rollback
        // from an absent lock (prior 0) would UNLINK instead, which is the
        // other branch pinned by `rollback_rewinds_mtime_and_zero_unlinks`.
        std::fs::create_dir_all(&fixture.memory).unwrap();
        let lock = fixture.memory.join(LOCK_FILE_NAME);
        std::fs::write(&lock, "1").unwrap();
        let ancient = std::time::UNIX_EPOCH + std::time::Duration::from_secs(3 * 24 * 3600);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(ancient))
            .unwrap();
        seed_sessions(&fixture.sessions, 3);
        let executor = RecordingExecutor {
            fires: Arc::new(Mutex::new(Vec::new())),
            fail: true,
        };
        let mut runner = AutoDreamRunner::default();
        let outcome = runner.run_turn(
            now_ms(),
            &fixture.paths(None),
            &open_gates(),
            true,
            false,
            4242,
            |_| false,
            Some(&executor),
        );
        let prior = match outcome {
            DreamOutcome::FailedRolledBack { prior_mtime } => prior_mtime,
            other => panic!("unexpected {other:?}"),
        };
        let after = read_last_consolidated_at(&fixture.memory);
        assert!(
            (after - prior).abs() <= 2_000,
            "mtime rewound: {after} vs {prior}"
        );
        assert_eq!(
            std::fs::read_to_string(fixture.memory.join(LOCK_FILE_NAME)).unwrap(),
            "",
            "the body was cleared so this process stops looking like a holder"
        );
    }

    #[test]
    fn a_live_holder_blocks_the_fire() {
        let fixture = fixture();
        std::fs::create_dir_all(&fixture.memory).unwrap();
        let lock = fixture.memory.join(LOCK_FILE_NAME);
        std::fs::write(&lock, "777").unwrap();
        // The mtime must predate the sessions or the time gate passes but the
        // session scan finds nothing and stops earlier than the lock.
        let when = std::time::UNIX_EPOCH
            + std::time::Duration::from_millis((now_ms() - 60_000).max(1) as u64);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(when))
            .unwrap();
        seed_sessions(&fixture.sessions, 3);
        let executor = RecordingExecutor {
            fires: Arc::new(Mutex::new(Vec::new())),
            fail: false,
        };
        let mut runner = AutoDreamRunner::default();
        let outcome = runner.run_turn(
            now_ms(),
            &fixture.paths(None),
            &open_gates(),
            true,
            false,
            4242,
            |pid| pid == 777,
            Some(&executor),
        );
        assert_eq!(outcome, DreamOutcome::LockHeld);
        assert!(executor.fires.lock().unwrap().is_empty());
    }

    #[test]
    fn gates_short_circuit_in_legacy_order_before_the_lock() {
        let fixture = fixture();
        let executor = RecordingExecutor {
            fires: Arc::new(Mutex::new(Vec::new())),
            fail: false,
        };
        let mut runner = AutoDreamRunner::default();
        let paths = fixture.paths(None);
        // Fresh store: no lock file → `last_at = 0`, so the 24 h time gate
        // passes; the scan clock starts at 0 so the throttle passes; the
        // session scan finds nothing → the session gate stops it
        // (`autoDream.ts:166-171`).
        let first = runner.run_turn(
            now_ms(),
            &paths,
            &Thresholds {
                min_hours: 24.0,
                min_sessions: 5.0,
            },
            true,
            false,
            4242,
            |_| false,
            Some(&executor),
        );
        assert_eq!(first, DreamOutcome::SessionGate { sessions_since: 0 });
        assert!(
            !fixture.sessions.exists(),
            "the store did not exist and must not be created by a scan"
        );
        // The same instant now sits inside the throttle window. (Under a
        // parallel test run the second `now_ms()` may be a few ms later
        // than the first scan stamp, so match the kind, not a zero delta.)
        let second = runner.run_turn(
            now_ms(),
            &paths,
            &Thresholds {
                min_hours: 24.0,
                min_sessions: 5.0,
            },
            true,
            false,
            4242,
            |_| false,
            Some(&executor),
        );
        assert!(
            matches!(second, DreamOutcome::ScanThrottle { .. }),
            "{second:?}"
        );
        // A now-stamped lock puts the time gate first — the enabled gate
        // runs ahead of it at `:128`, and the mtime read at `:133` is the
        // ONLY filesystem touch before the stop.
        std::fs::create_dir_all(&fixture.memory).unwrap();
        std::fs::write(fixture.memory.join(LOCK_FILE_NAME), "1").unwrap();
        let mut fresh_runner = AutoDreamRunner::default();
        let third = fresh_runner.run_turn(
            now_ms(),
            &paths,
            &Thresholds {
                min_hours: 24.0,
                min_sessions: 1.0,
            },
            true,
            false,
            4242,
            |_| false,
            Some(&executor),
        );
        assert!(
            matches!(third, DreamOutcome::TimeGate { hours_since } if hours_since < 0.01),
            "fresh lock: {third:?}"
        );
        assert!(executor.fires.lock().unwrap().is_empty());
    }

    #[test]
    fn scan_throttle_advances_only_after_it_passes() {
        let fixture = fixture();
        std::fs::create_dir_all(&fixture.memory).unwrap();
        seed_sessions(&fixture.sessions, 3);
        let executor = RecordingExecutor {
            fires: Arc::new(Mutex::new(Vec::new())),
            fail: false,
        };
        let mut runner = AutoDreamRunner::default();
        let now = now_ms();
        let first = runner.run_turn(
            now,
            &fixture.paths(None),
            &open_gates(),
            true,
            false,
            4242,
            |_| false,
            Some(&executor),
        );
        assert!(matches!(first, DreamOutcome::Fired { .. }), "{first:?}");
        assert_eq!(runner.scan.last_session_scan_at_ms, now);
        // The same clock value now sits inside the throttle window. The
        // negative `min_hours` tolerates the clock skew between the injected
        // `now` and the lock mtime the successful acquire just stamped
        // (system time, a hair later), which would otherwise stop the second
        // call at the time gate before the throttle is reached.
        let second = runner.run_turn(
            now,
            &fixture.paths(None),
            &Thresholds {
                min_hours: -1.0,
                min_sessions: 2.0,
            },
            true,
            false,
            4242,
            |_| false,
            Some(&executor),
        );
        assert!(
            matches!(second, DreamOutcome::ScanThrottle { since_scan_ms: 0 }),
            "{second:?}"
        );
        assert_eq!(
            runner.scan.last_session_scan_at_ms, now,
            "throttled scans do not advance"
        );
    }

    #[test]
    fn force_skips_the_lock_acquire_entirely() {
        let fixture = fixture();
        std::fs::create_dir_all(&fixture.memory).unwrap();
        std::fs::write(fixture.memory.join(LOCK_FILE_NAME), "777").unwrap();
        let mut runner = AutoDreamRunner::default();
        let outcome = runner.run_turn(
            now_ms(),
            &fixture.paths(None),
            &Thresholds::default(),
            false,
            true,
            4242,
            |_| true,
            Some(&RecordingExecutor {
                fires: Arc::new(Mutex::new(Vec::new())),
                fail: false,
            }),
        );
        assert!(matches!(outcome, DreamOutcome::Fired { .. }), "{outcome:?}");
        // `autoDream.ts:178-179`: under force the body stays untouched.
        assert_eq!(
            std::fs::read_to_string(fixture.memory.join(LOCK_FILE_NAME)).unwrap(),
            "777"
        );
    }

    #[test]
    fn no_executor_disables_even_with_gates_wide_open() {
        let fixture = fixture();
        let mut runner = AutoDreamRunner::default();
        let outcome = runner.run_turn(
            now_ms(),
            &fixture.paths(None),
            &Thresholds::default(),
            true,
            false,
            4242,
            |_| false,
            None,
        );
        assert_eq!(outcome, DreamOutcome::Disabled);
        assert!(!fixture.memory.join(LOCK_FILE_NAME).exists());
    }
}

#[cfg(test)]
mod lock_tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn touch_mtime(path: &std::path::Path, millis_ago: i64) {
        let when =
            UNIX_EPOCH + Duration::from_millis(now_ms().max(millis_ago) as u64 - millis_ago as u64);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)
            .unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(when))
            .unwrap();
    }

    #[test]
    fn missing_lock_reads_as_zero() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_last_consolidated_at(dir.path()), 0);
    }

    #[test]
    fn lock_mtime_is_last_consolidated_at() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LOCK_FILE_NAME), "1234").unwrap();
        touch_mtime(&dir.path().join(LOCK_FILE_NAME), 60_000);
        let read = read_last_consolidated_at(dir.path());
        assert!(
            (now_ms() - read - 60_000).abs() < 5_000,
            "read {read}, expected ~{}",
            now_ms() - 60_000
        );
    }

    #[test]
    fn first_acquire_creates_the_dir_and_returns_zero_prior() {
        let dir = tempfile::tempdir().unwrap();
        let memory = dir.path().join("memory");
        let prior = try_acquire_consolidation_lock(&memory, now_ms(), 4242, |_| false)
            .expect("no prior lock: the acquire wins");
        assert_eq!(prior, 0, "absent lock means prior mtime 0 (`mtimeMs ?? 0`)");
        assert_eq!(
            std::fs::read_to_string(memory.join(LOCK_FILE_NAME)).unwrap(),
            "4242"
        );
    }

    #[test]
    fn live_holder_under_the_stale_window_blocks_the_acquire() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LOCK_FILE_NAME), "777").unwrap();
        let acquired = try_acquire_consolidation_lock(dir.path(), now_ms(), 4242, |pid| pid == 777);
        assert_eq!(acquired, None, "consolidationLock.ts:61-66");
        // A blocked attempt returns before any write: the original body
        // survives untouched (`consolidationLock.ts:61-66`).
        assert_eq!(
            std::fs::read_to_string(dir.path().join(LOCK_FILE_NAME)).unwrap(),
            "777"
        );
    }

    #[test]
    fn dead_holder_reclaims_even_fresh_and_stale_locks_expire() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LOCK_FILE_NAME), "777").unwrap();
        // Fresh mtime, dead PID → reclaim (`:67-68`).
        let prior = try_acquire_consolidation_lock(dir.path(), now_ms(), 4242, |_| false)
            .expect("dead holder reclaims");
        assert!(prior > 0, "the pre-acquire mtime is returned for rollback");
        // A different process can now be blocked by OUR live hold.
        let blocked = try_acquire_consolidation_lock(dir.path(), now_ms(), 999, |pid| pid == 4242);
        assert_eq!(blocked, None);
        // Past HOLDER_STALE_MS the lock expires even with a live PID (`:60`,
        // the PID-reuse guard).
        let later = now_ms() + HOLDER_STALE_MS + 1;
        let reclaimed = try_acquire_consolidation_lock(dir.path(), later, 999, |_| true)
            .expect("stale window closed the hold");
        assert!(reclaimed > 0);
    }

    #[test]
    fn rollback_rewinds_mtime_and_zero_unlinks() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LOCK_FILE_NAME), "4242").unwrap();
        touch_mtime(&dir.path().join(LOCK_FILE_NAME), 0);
        let prior = read_last_consolidated_at(dir.path());
        std::thread::sleep(Duration::from_millis(5));
        rollback_consolidation_lock(dir.path(), prior);
        assert!(std::fs::metadata(dir.path().join(LOCK_FILE_NAME)).is_ok());
        assert_eq!(
            read_last_consolidated_at(dir.path()),
            prior,
            "body cleared, mtime rewound"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(LOCK_FILE_NAME)).unwrap(),
            ""
        );
        rollback_consolidation_lock(dir.path(), 0);
        assert!(
            !dir.path().join(LOCK_FILE_NAME).exists(),
            "prior 0 restores the no-file state (`:96-98`)"
        );
        // Rollback of a missing file is silent in legacy (catch + log); it must
        // not panic here either.
        rollback_consolidation_lock(dir.path(), 123);
    }

    #[test]
    fn record_consolidation_stamps_now_optimistically() {
        let dir = tempfile::tempdir().unwrap();
        let memory = dir.path().join("memory");
        record_consolidation(&memory, 4242);
        assert_eq!(
            std::fs::read_to_string(memory.join(LOCK_FILE_NAME)).unwrap(),
            "4242"
        );
        assert!(read_last_consolidated_at(&memory) > 0);
    }

    fn write_session(sessions: &std::path::Path, id: &str, touched_ms_ago: i64) {
        let path = sessions.join(format!("{id}.json"));
        std::fs::write(&path, "{}").unwrap();
        touch_mtime(&path, touched_ms_ago);
    }

    #[test]
    fn sessions_touched_since_filters_mtime_and_current_id() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        write_session(&sessions, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", 10);
        write_session(&sessions, "11111111-2222-3333-4444-555555555555", 10);
        write_session(&sessions, "current", 10);
        write_session(&sessions, "ancient", 10 * 60 * 60 * 1000);
        std::fs::write(sessions.join("note.txt"), "not a session").unwrap();
        let since = now_ms() - 60_000;
        let mut ids = sessions_touched_since(&sessions, since, Some("current"), None);
        ids.sort();
        assert_eq!(
            ids,
            [
                "11111111-2222-3333-4444-555555555555".to_owned(),
                "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_owned()
            ],
            "old files and the current session are excluded; non-json ignored"
        );
        assert!(sessions_touched_since(&dir.path().join("missing"), since, None, None).is_empty());
    }

    #[test]
    fn sessions_touched_since_filters_by_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        // The Rust store is flat, so legacy's per-cwd project scoping comes
        // from each file's recorded `metadata.cwd` (`SessionMetadata::cwd`).
        // Forward slashes keep the embedded JSON valid on every platform;
        // the comparison below exercises the Windows case-fold branch with
        // a differing case.
        for (id, cwd) in [("here", "C:/work/a"), ("there", "C:/work/b")] {
            let path = sessions.join(format!("{id}.json"));
            std::fs::write(
                &path,
                format!(r#"{{"version":2,"id":"{id}","metadata":{{"cwd":"{cwd}"}}}}"#),
            )
            .unwrap();
        }
        let since = now_ms() - 60_000;
        let ids = sessions_touched_since(&sessions, since, None, Some("c:/work/A"));
        assert_eq!(
            ids,
            if cfg!(windows) {
                // The case-folded match (`same_working_directory` semantics)
                // finds exactly the one file.
                vec!["here".to_owned()]
            } else {
                // Exact match on Unix: no case folding, nothing matches.
                Vec::new()
            },
            "windows case-folds the cwd comparison, unix does not"
        );
        // No cwd given → everything touched counts (the driver's
        // legacy-parity branch when the session store predates cwd metadata).
        let mut all = sessions_touched_since(&sessions, since, None, None);
        all.sort();
        assert_eq!(all, ["here".to_owned(), "there".to_owned()]);
    }

    #[test]
    fn fire_extra_matches_the_legacy_template() {
        let ids = vec!["s1".to_owned(), "s2".to_owned()];
        let extra = build_fire_extra(&ids);
        assert!(
            extra.starts_with("\n\n**Tool constraints for this run:**"),
            "{extra}"
        );
        assert!(
            extra.contains("Sessions since last consolidation (2):\n- s1\n- s2"),
            "{extra}"
        );
        assert!(
            !extra.ends_with('\n'),
            "the legacy literal ends after the last id"
        );
        // Empty list still renders the header with a zero count.
        assert!(build_fire_extra(&[]).contains("Sessions since last consolidation (0):\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn gb(s: Value) -> Value {
        s
    }

    // ---- thresholds: autoDream.ts:80-91 ----

    #[test]
    fn thresholds_fall_back_to_defaults_when_flag_absent() {
        assert_eq!(thresholds_from_gb(None), Thresholds::default());
        assert_eq!(
            thresholds_from_gb(Some(&Value::Null)),
            Thresholds::default()
        );
        assert_eq!(
            thresholds_from_gb(Some(&json!({}))),
            Thresholds {
                min_hours: 24.0,
                min_sessions: 5.0
            }
        );
    }

    #[test]
    fn thresholds_validate_each_field_independently() {
        // half-overridden: the other field still defaults
        assert_eq!(
            thresholds_from_gb(Some(&gb(json!({"minHours": 1})))),
            Thresholds {
                min_hours: 1.0,
                min_sessions: 5.0
            }
        );
        assert_eq!(
            thresholds_from_gb(Some(&gb(json!({"minHours": 24, "minSessions": 5})))),
            Thresholds {
                min_hours: 24.0,
                min_sessions: 5.0
            }
        );
    }

    #[test]
    fn thresholds_reject_wrong_json_types() {
        // "GB cache can return stale wrong-type values" (autoDream.ts:70-71)
        for bad in [
            json!({"minHours": "24"}),
            json!({"minHours": null}),
            json!({"minHours": true}),
            json!({"minHours": [24]}),
            json!({"minHours": {"v": 24}}),
        ] {
            assert_eq!(
                thresholds_from_gb(Some(&bad)).min_hours,
                DEFAULT_MIN_HOURS,
                "payload {bad}"
            );
        }
    }

    #[test]
    fn thresholds_reject_non_positive_numbers() {
        // discriminator is `> 0`, so 0 itself is rejected
        assert_eq!(positive_finite_or(Some(0.0), 7.0), 7.0);
        assert_eq!(positive_finite_or(Some(-0.0), 7.0), 7.0); // -0.0 > 0.0 is false
        assert_eq!(positive_finite_or(Some(-1.0), 7.0), 7.0);
        assert_eq!(positive_finite_or(Some(f64::NAN), 7.0), 7.0);
        assert_eq!(positive_finite_or(Some(f64::INFINITY), 7.0), 7.0);
        assert_eq!(positive_finite_or(Some(f64::NEG_INFINITY), 7.0), 7.0);
        assert_eq!(positive_finite_or(None, 7.0), 7.0);
        assert_eq!(
            positive_finite_or(Some(f64::MIN_POSITIVE), 7.0),
            f64::MIN_POSITIVE
        );
        assert_eq!(positive_finite_or(Some(0.5), 7.0), 0.5);
    }

    // ---- enabled: config.ts:13-21 ----

    #[test]
    fn enabled_user_setting_wins_even_when_false() {
        let on = json!({"enabled": true});
        assert!(is_auto_dream_enabled(Some(true), Some(&on)));
        // setting !== undefined short-circuits before the flag is consulted
        assert!(!is_auto_dream_enabled(Some(false), Some(&on)));
        assert!(!is_auto_dream_enabled(Some(false), None));
    }

    #[test]
    fn enabled_fallthrough_requires_literal_true() {
        assert!(is_auto_dream_enabled(None, Some(&json!({"enabled": true}))));
        assert!(!is_auto_dream_enabled(
            None,
            Some(&json!({"enabled": false}))
        ));
        // `gb?.enabled === true` is strict: truthy-but-not-true is disabled
        assert!(!is_auto_dream_enabled(None, Some(&json!({"enabled": 1}))));
        assert!(!is_auto_dream_enabled(
            None,
            Some(&json!({"enabled": "true"}))
        ));
        assert!(!is_auto_dream_enabled(
            None,
            Some(&json!({"enabled": null}))
        ));
        assert!(!is_auto_dream_enabled(None, Some(&json!({}))));
        assert!(!is_auto_dream_enabled(None, Some(&Value::Null)));
        assert!(!is_auto_dream_enabled(None, None));
    }

    // ---- gate: autoDream.ts:95-100 ----

    #[test]
    fn gate_needs_all_four_predicates() {
        let all_ok = GateInputs {
            kairos_active: false,
            remote_mode: false,
            auto_memory_enabled: true,
            auto_dream_enabled: true,
        };
        assert!(gate_open(&all_ok));
        let mut bad = all_ok;
        bad.kairos_active = true;
        assert!(!gate_open(&bad), "KAIROS uses the disk-skill dream instead");
        let mut bad = all_ok;
        bad.remote_mode = true;
        assert!(!gate_open(&bad));
        let mut bad = all_ok;
        bad.auto_memory_enabled = false;
        assert!(!gate_open(&bad));
        let mut bad = all_ok;
        bad.auto_dream_enabled = false;
        assert!(!gate_open(&bad));
        assert!(!gate_open(&GateInputs::default()), "default = all off");
    }

    // ---- the pipeline: autoDream.ts:125-198 ----

    const HR: i64 = 3_600_000;

    fn ready() -> (Thresholds, ScanState) {
        (
            Thresholds {
                min_hours: 24.0,
                min_sessions: 5.0,
            },
            ScanState::default(),
        )
    }

    fn run(
        now: i64,
        last: i64,
        sessions: u64,
        cfg: &Thresholds,
        open: bool,
        force: bool,
        scan: &mut ScanState,
    ) -> Result<FirePlan, GateStop> {
        evaluate_gates(now, last, sessions, cfg, open, force, scan)
    }

    #[test]
    fn disabled_gate_stops_first_and_touches_no_state() {
        let (cfg, mut scan) = ready();
        let r = run(25 * HR, 0, 99, &cfg, false, false, &mut scan);
        assert_eq!(r, Err(GateStop::Disabled));
        assert_eq!(
            scan.last_session_scan_at_ms, 0,
            "a disabled turn must not consume the scan throttle"
        );
    }

    #[test]
    fn time_gate_boundary_is_inclusive_at_min_hours() {
        let (cfg, mut scan) = ready();
        // `hoursSince < cfg.minHours` → return. Exactly 24h is NOT < 24, so it passes.
        let r = run(24 * HR - 1, 0, 5, &cfg, true, false, &mut scan);
        assert_eq!(r, Err(GateStop::TimeGate), "23h59m59.999s must stop");
        assert_eq!(
            scan.last_session_scan_at_ms, 0,
            "a turn stopped by the time gate must not consume the throttle"
        );
        let (cfg, mut scan) = ready();
        assert_eq!(
            run(24 * HR, 0, 5, &cfg, true, false, &mut scan),
            Ok(FirePlan {
                hours_since: 24.0,
                sessions_since: 5,
                prior_mtime: 0,
                lock_acquired: true,
                hours_since_reported: 24
            }),
            "exactly 24h must fire"
        );
        // 1ms past the boundary also fires
        let (cfg, mut scan) = ready();
        assert!(run(24 * HR + 1, 0, 5, &cfg, true, false, &mut scan).is_ok());
    }

    #[test]
    fn fractional_threshold_discriminates_on_the_correct_side() {
        // min_hours = 2.5: 2.4h stops, 2.5h passes
        let cfg = Thresholds {
            min_hours: 2.5,
            min_sessions: 1.0,
        };
        let mut scan = ScanState::default();
        assert_eq!(
            run((2 * HR) + (24 * MIN), 0, 1, &cfg, true, false, &mut scan),
            Err(GateStop::TimeGate)
        );
        let mut scan = ScanState::default();
        assert!(
            run(
                (2.5 * 3_600_000.0) as i64,
                0,
                1,
                &cfg,
                true,
                false,
                &mut scan
            )
            .is_ok()
        );

        // min_sessions = 2.5: a float threshold, so 2 sessions stop and 3 pass.
        // now is 3h out so the scan throttle (stamp 0) cannot pre-empt it.
        let cfg = Thresholds {
            min_hours: 0.0,
            min_sessions: 2.5,
        };
        let mut scan = ScanState::default();
        assert_eq!(
            run(3 * HR, 0, 2, &cfg, true, false, &mut scan),
            Err(GateStop::SessionGate)
        );
        let mut scan = ScanState::default();
        assert!(run(3 * HR, 0, 3, &cfg, true, false, &mut scan).is_ok());
    }

    const MIN: i64 = 60_000;

    #[test]
    fn session_gate_boundary_is_inclusive_at_min_sessions() {
        let (cfg, mut scan) = ready();
        assert_eq!(
            run(25 * HR, 0, 4, &cfg, true, false, &mut scan),
            Err(GateStop::SessionGate),
            "minSessions 5, 4 sessions → skip"
        );
        let (cfg, mut scan) = ready();
        assert_eq!(
            run(25 * HR, 0, 5, &cfg, true, false, &mut scan)
                .unwrap()
                .sessions_since,
            5
        );
        let (cfg, mut scan) = ready();
        assert!(run(25 * HR, 0, 6, &cfg, true, false, &mut scan).is_ok());
    }

    #[test]
    fn scan_throttle_boundary_and_state_threading() {
        // The time gate passes every turn once it has opened, so the throttle
        // is what stops a per-turn rescan (autoDream.ts:54-56).
        let (cfg, mut scan) = ready();
        let t0 = 25 * HR; // comfortably past the 24h time gate
        let first = run(t0, 0, 4, &cfg, true, false, &mut scan);
        assert_eq!(first, Err(GateStop::SessionGate));
        assert_eq!(
            scan.last_session_scan_at_ms, t0,
            "the scan stamp advances even when the session gate then fails"
        );
        // 9m59s later: throttle holds.
        let r = run(t0 + 10 * MIN - 1, 0, 4, &cfg, true, false, &mut scan);
        assert_eq!(r, Err(GateStop::ScanThrottle));
        assert_eq!(
            scan.last_session_scan_at_ms, t0,
            "a throttled turn must not restamp"
        );
        // exactly 10m: passes (`sinceScanMs < SESSION_SCAN_INTERVAL_MS`).
        let r = run(t0 + 10 * MIN, 0, 9, &cfg, true, false, &mut scan);
        assert_eq!(r.unwrap().sessions_since, 9);
        assert_eq!(scan.last_session_scan_at_ms, t0 + 10 * MIN);
    }

    #[test]
    fn first_turn_ever_clears_the_throttle_because_the_stamp_is_zero() {
        // `let lastSessionScanAt = 0` (autoDream.ts:123)
        let (cfg, mut scan) = ready();
        assert_eq!(scan.last_session_scan_at_ms, 0);
        assert!(run(25 * HR, 0, 5, &cfg, true, false, &mut scan).is_ok());
    }

    #[test]
    fn gate_order_is_time_then_throttle_then_sessions() {
        // Arrange a turn where every gate would fail, and confirm the reported
        // stop is the cheapest one, matching autoDream.ts:5-8.
        let cfg = Thresholds {
            min_hours: 24.0,
            min_sessions: 5.0,
        };
        let mut scan = ScanState {
            last_session_scan_at_ms: 100,
        };
        // time gate fails (now < last) AND throttle is open AND sessions fail
        // → must report TimeGate
        assert_eq!(
            run(50, 1000, 0, &cfg, true, false, &mut scan),
            Err(GateStop::TimeGate)
        );
        // time gate passes, throttle open, sessions fail → must report
        // ScanThrottle, i.e. throttle is checked BEFORE sessions
        let mut scan = ScanState {
            last_session_scan_at_ms: 25 * HR,
        };
        assert_eq!(
            run(25 * HR + MIN, 0, 0, &cfg, true, false, &mut scan),
            Err(GateStop::ScanThrottle)
        );
        // throttle clear, sessions fail → SessionGate (the last gate standing)
        let mut scan = ScanState::default();
        assert_eq!(
            run(25 * HR, 0, 0, &cfg, true, false, &mut scan),
            Err(GateStop::SessionGate)
        );
    }

    #[test]
    fn force_bypasses_gates_but_still_advances_the_scan_and_skips_the_lock() {
        // `isForced()` is hardcoded false (autoDream.ts:105-107), so this path
        // is unreachable in an external build; pinned so a future
        // ant-build-only override cannot silently change its lock semantics.
        let (cfg, mut scan) = ready();
        let plan = run(0, 5_000_000, 0, &cfg, false, true, &mut scan).unwrap();
        assert!(
            !plan.lock_acquired,
            "force skips tryAcquireConsolidationLock"
        );
        assert_eq!(
            plan.prior_mtime, 5_000_000,
            "force reuses the existing mtime so rollback is a no-op (autoDream.ts:178-180)"
        );
        assert_eq!(scan.last_session_scan_at_ms, 0, "stamp set to now");
        // non-force on the same inputs DOES require the lock
        let (cfg, mut scan) = ready();
        let plan = run(100 * HR, 5_000_000, 5, &cfg, true, false, &mut scan).unwrap();
        assert!(plan.lock_acquired);
        assert_eq!(plan.prior_mtime, 5_000_000);
    }

    #[test]
    fn negative_hours_survive_the_gates_and_round_js_style() {
        // Lock mtime in the future (rollback or clock skew) → negative hours,
        // which passes `< minHours` only under force.
        let cfg = Thresholds {
            min_hours: 24.0,
            min_sessions: 1.0,
        };
        let mut scan = ScanState::default();
        assert_eq!(
            run(0, 10 * HR, 1, &cfg, true, false, &mut scan),
            Err(GateStop::TimeGate)
        );
        assert_eq!(math_round(-2.5), -2, "JS rounds half toward +inf");
        assert_eq!(
            (-2.5f64).round() as i64,
            -3,
            "Rust rounds half away from zero"
        );
        assert_eq!(math_round(2.5), 3);
        assert_eq!(math_round(-0.5), 0);
        assert_eq!(math_round(0.5), 1);
        assert_eq!(math_round(23.9999), 24);
        let mut scan = ScanState::default();
        let plan = run(0, 10 * HR, 1, &cfg, true, true, &mut scan).unwrap();
        assert_eq!(plan.hours_since, -10.0);
        assert_eq!(plan.hours_since_reported, -10);
    }

    // ---- prompt: consolidationPrompt.ts:10-64 ----

    /// FNV-1a 64-bit over the UTF-8 bytes — the same hash the bun oracle used,
    /// so the vectors below are a real byte comparison, not a length check.
    fn fnv1a64(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    #[test]
    fn prompt_matches_legacy_vectors() {
        // Produced by driving the REAL buildConsolidationPrompt export under
        // bun 1.4.0 (.tmp-laneAD-probe/probe5.mjs, 5 cases enumerated — not
        // sampled) and reading utf16len / utf8 bytes / fnv1a64 off the result.
        let cases: &[(&str, &str, &str, usize, usize, &str)] = &[
            (
                "plain",
                "/root/mem",
                "/root/proj",
                2786,
                2818,
                "90712c1254bcde42",
            ),
            (
                "extra",
                "/root/mem",
                "/root/proj",
                2824,
                2856,
                "10ce64a583cc2f8a",
            ),
            (
                "win",
                "C:\\Users\\x\\.codeness\\memory",
                "C:\\Users\\x\\.codeness\\projects\\p",
                2923,
                2955,
                "1000e60e0a12bd60",
            ),
            ("empty", "", "", 2783, 2815, "5c0d3a7a00252009"),
            ("ws", "m", "t", 2788, 2820, "a8ebc34c3ab6326a"),
        ];
        let extras = [
            "",
            "\n\nEXTRA BODY\n",
            "\n\nSessions since last consolidation (2):\n- aaa\n- bbb",
            "x",
            "   ",
        ];
        for ((name, a, b, u16len, blen, hash), extra) in cases.iter().zip(extras.iter()) {
            let got = build_consolidation_prompt(a, b, extra);
            assert_eq!(got.len(), *blen, "{name}: utf8 byte length");
            assert_eq!(got.chars().count(), *u16len, "{name}: UTF-16 code units");
            assert_eq!(
                format!("{:x}", fnv1a64(got.as_bytes())),
                *hash,
                "{name}: fnv1a64"
            );
        }
    }

    #[test]
    fn prompt_interpolates_both_paths_in_all_three_places() {
        let p = build_consolidation_prompt("MEMROOT", "TRANSDIR", "");
        assert!(p.contains("Memory directory: `MEMROOT`"));
        assert!(p.contains("Session transcripts: `TRANSDIR` (large JSONL"));
        assert!(
            p.contains("grep -rn \"<narrow term>\" TRANSDIR/ --include=\"*.jsonl\" | tail -50")
        );
        assert!(p.contains("Update `MEMORY.md` so it stays under 200 lines"));
        assert!(p.contains(DIR_EXISTS_GUIDANCE));
        assert!(p.starts_with("# Dream: Memory Consolidation\n"));
    }

    #[test]
    fn prompt_trailer_follows_js_truthiness_not_rust_is_empty() {
        // `extra ? … : ''` — whitespace-only is truthy in JS.
        let with_ws = build_consolidation_prompt("m", "t", "   ");
        assert!(with_ws.ends_with("\n\n## Additional context\n\n   "));
        let with_none = build_consolidation_prompt("m", "t", "");
        assert!(
            with_none.ends_with("say so."),
            "the template closes right after the extra interpolation, so empty extra ends at the period"
        );
        assert!(!with_none.contains("Additional context"));
        assert_eq!(
            with_none.as_bytes()[with_none.len() - 1],
            b'.',
            "last byte of the empty-extra prompt is the period, not a newline"
        );
    }
}
