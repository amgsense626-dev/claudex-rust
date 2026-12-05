//! `CronCreate` / `CronList` / `CronDelete`: scheduled prompts.
//!
//! Ported from `src/tools/ScheduleCronTool/` (5 files, 501 lines) plus the two
//! helpers those tools drive: `src/utils/cron.ts` (expression parsing and the
//! human-readable form) and `src/utils/cronTasks.ts` (the on-disk store).
//!
//! What this module owns:
//!
//! * the three tool definitions, with the JSON input schema legacy's
//!   `zodToJsonSchema` emits — verified byte-for-byte against the real module
//!   (probe: `.tmp-vim-probe/cron-schema-oracle.ts`, output
//!   `.tmp-vim-probe/cron-schema-oracle.json`);
//! * create / list / delete behaviour against the same record layout legacy
//!   writes, including the in-memory session-only store;
//! * cron parsing, next-fire computation and `cronToHuman`, which is what the
//!   tool *text* depends on. Firing jobs is not here (see below).
//!
//! The firing core *is* here: [`CronScheduler`] is the port of
//! `src/utils/cronScheduler.ts`'s `check()` / `load()`, and the tail of
//! `src/utils/cronTasks.ts` (the jitter config, both jitter functions,
//! `findMissedTasks`, `markCronTasksFired`) came with it, because a tool that
//! returns a job ID nothing ever fires for is the phantom-tool defect
//! `5eeb412` names — `docs/rust-parity-matrix.md` quotes it.
//!
//! The clock is an argument ([`CronScheduler::tick`] takes `now_ms`) and nothing
//! here sleeps or spawns, so the whole scheduler is driven by a test without a
//! timer. That is the same seam `rust/voice/session.rs` uses for
//! `CaptureFactory` and `rust/computer_use` for `Sleep`.
//!
//! Explicitly NOT here, and each one needs a different owner:
//!
//! * the chokidar file watcher and the 1 s `setInterval` — [`CronScheduler::tick`]
//!   is what such a timer would call, so the timer belongs to whoever owns the
//!   event loop (`rust/tty.rs` for the REPL);
//! * the long-lived scheduler lease (`src/utils/cronTasksLock.ts`):
//!   [`CronScheduler::set_owner`] now acquires a durable sibling lease
//!   (`scheduled_tasks.owner.lock`), so two live sessions cannot both fire the
//!   file-backed jobs. Store mutations still use a separate short-lived
//!   per-update lock (`scheduled_tasks.lock`), so concurrent CLI writers cannot
//!   lose a read-modify-write;
//! * the React hook (`src/hooks/useScheduledTasks.ts`) and the message-queue
//!   enqueue — [`CronScheduler::tick`] returns the fires instead of calling
//!   `onFireTask`;
//! * the daemon `dir` mode (`cronScheduler.ts:62-128`'s `dir` / `lockIdentity` /
//!   `getJitterConfig` / `filter` options). This port is the REPL shape: one
//!   project root, one session store, one jitter config.
//!
//! The two locks have different lifetimes on purpose. The owner lease is held
//! for as long as a scheduler owns file-backed firing and is reclaimed only when
//! its holder is provably gone. The store lock is released after one small
//! read-modify-write, so the owner can still create, update, and delete tasks
//! while it owns the schedule.
//!
//! One behavioural gap worth naming: legacy deletes an orphaned *teammate* cron in
//! the host when the teammate it routes to is gone
//! (`useScheduledTasks.ts:101-108`). That needs the task registry, so it is not
//! here — a teammate whose task died leaves a session cron that keeps re-anchoring
//! and firing into a queue nobody reads, instead of deleting itself on the first
//! orphaned fire.
//!
//! The record layout carries `lastFiredAt` and `permanent`, and
//! [`CronStore::mark_fired`] writes `lastFiredAt` back in legacy's bytes, so a
//! legacy-written file survives a Rust read-modify-write and vice versa.
//!
//! ## Gates, quoted from the spec
//!
//! `src/tools.ts:29-35` registers the three tools behind the build feature:
//! `const cronTools = feature('AGENT_TRIGGERS') ? [CronCreateTool,
//! CronDeleteTool, CronListTool] : []`. `ScheduleCronTool/prompt.ts:36-45`
//! layers the runtime gate on top: `isKairosCronEnabled()` is
//! `feature('AGENT_TRIGGERS') ? (!isEnvTruthy(process.env.CLAUDE_CODE_DISABLE_CRON)
//! && getFeatureValue_CACHED_WITH_REFRESH('tengu_kairos_cron', true, 5min)) :
//! false` — so the GrowthBook gate `tengu_kairos_cron` has **default `true`**
//! and `CLAUDE_CODE_DISABLE_CRON` is a local override that wins over it.
//! `isDurableCronEnabled()` (`prompt.ts:56-62`) is `tengu_kairos_cron_durable`,
//! also **default `true`**, and does not consult `CLAUDE_CODE_DISABLE_CRON`.
//!
//! Measured, not inferred: `bun .tmp-vim-probe/cron-isenabled-probe.ts` prints
//! `{"kairos":false,"durable":true}` in this restored tree, i.e.
//! `feature('AGENT_TRIGGERS')` resolves **false** here (`bun:bundle` eliminates
//! it; the tools are dead code in the restored source, which is why
//! `FEATURE_INVENTORY.md` can call Cron `NOT_STARTED`). This port therefore
//! keeps the surface behind an explicit opt-in — [`cron_enabled`] with
//! `CODENESS_CRON_ENABLED`, the same convention `commands.rs` uses for the
//! `ULTRAPLAN`-gated `/ultraplan` — so the default advertised tool list is
//! unchanged and a caller can exercise the ported path deliberately.
//!
//! ## Divergences, on purpose and stated once
//!
//! 1. **Store path.** Legacy writes `<projectRoot>/.claude/scheduled_tasks.json`
//!    (`cronTasks.ts:74`, and every string in it says `.doge/`, the fork's home
//!    name). The locked contract is that Rust writes `.codeness` and treats the
//!    legacy tree's state as read-only, so the Rust file is
//!    `<projectRoot>/.codeness/scheduled_tasks.json`, overridable with
//!    `CODENESS_CRON_FILE`. [`CRON_CONFIG_DIR`] is the one constant that decides
//!    it; the tool text interpolates it, so flipping it flips everything. The
//!    record layout, key order and byte formatting match legacy exactly (see
//!    [`CronStore::write`]).
//! 2. **Corrupt store fails closed.** Legacy's `readCronTasks` returns `[]` for
//!    a file that exists but does not parse, and `[]` for one whose `tasks` key
//!    is missing or not an array (probe:
//!    `.tmp-vim-probe/cron-store-oracle.ts` → `corrupt_json: []`,
//!    `array_root: []`, `tasks_not_array: []`). It has no error message for
//!    that case at all. This port reports [`CronRead::Corrupt`] and the tools
//!    refuse to answer "No scheduled jobs." for a store they cannot read, per
//!    the lane brief. The message text is therefore this repo's, not legacy's —
//!    it follows `config.rs`'s `"... file at {} is corrupted: {}"` shape.
//!    A *missing* or *inaccessible* store stays the empty list legacy yields.
//! 3. **`display_width`.** Legacy's `truncate(…, 80, true)` measures terminal
//!    columns through `ink/stringWidth`. The full port of that belongs to the
//!    TUI; [`display_width`] covers ASCII, combining marks and the wide/fullwidth
//!    ranges, which is every prompt a cron tool realistically sees.

use super::ToolDefinition;
use super::json_ordered::Json;
use super::workspace::Workspace;
use crate::fs_atomic::{WriteOptions, write_atomic};
use anyhow::{Context, Result, bail};
use chrono::{Datelike, NaiveDate, NaiveDateTime, TimeZone, Timelike};
use serde_json::{Map, Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

// ---------------------------------------------------------------------------
// Names, gate and limits
// ---------------------------------------------------------------------------

/// `CRON_CREATE_TOOL_NAME` (`prompt.ts:64`).
pub const CRON_CREATE_TOOL_NAME: &str = "CronCreate";
/// `CRON_DELETE_TOOL_NAME` (`prompt.ts:65`).
pub const CRON_DELETE_TOOL_NAME: &str = "CronDelete";
/// `CRON_LIST_TOOL_NAME` (`prompt.ts:66`).
pub const CRON_LIST_TOOL_NAME: &str = "CronList";

/// `MAX_JOBS` (`CronCreateTool.ts:25`).
pub const MAX_JOBS: usize = 50;
/// Ids are only 32 bits, so a collision is possible with a corrupted store or
/// a failed entropy source. Retry a bounded number of times rather than ever
/// registering two jobs under one id.
const MAX_ID_ALLOCATION_ATTEMPTS: usize = 64;

/// `DEFAULT_MAX_AGE_DAYS` (`prompt.ts:8`), i.e.
/// `DEFAULT_CRON_JITTER_CONFIG.recurringMaxAgeMs / 86_400_000` where that config
/// is `7 * 24 * 60 * 60 * 1000` (`cronTasks.ts:354`). Printed as a bare number,
/// so `7` and never `7.0`.
pub const DEFAULT_MAX_AGE_DAYS: u64 = 7;

/// `cronTasks.ts:74` — `join('.claude', 'scheduled_tasks.json')`. Divergence 1
/// in the module header: Rust writes the same file name under `.codeness`.
pub const CRON_CONFIG_DIR: &str = ".codeness";
/// `cronTasks.ts:74` — the file name itself, unchanged from legacy.
pub const CRON_FILE_NAME: &str = "scheduled_tasks.json";
/// How long a store mutation waits for another process's update lease. Legacy's
/// `proper-lockfile` retries for roughly this window; the operations under the
/// lock are one small read-modify-write, so this is generous headroom rather
/// than a performance path.
const CRON_LOCK_BUDGET: Duration = Duration::from_secs(5);
/// How long [`CronScheduler::set_owner`] waits for another live scheduler to
/// release the durable ownership lease. This is a startup decision, not a hot
/// path; the same retry budget as the store lock keeps failure bounded.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const CRON_OWNER_LEASE_BUDGET: Duration = Duration::from_secs(5);

/// The local override legacy honours above the GrowthBook gate
/// (`prompt.ts:38`): any truthy value kills cron entirely.
pub const DISABLE_CRON_ENV: &str = "CLAUDE_CODE_DISABLE_CRON";
/// This port's opt-in, because `feature('AGENT_TRIGGERS')` is compiled off in
/// the restored tree (module header). `1|true|yes|on`, per `isEnvTruthy`.
pub const CRON_ENABLED_ENV: &str = "CODENESS_CRON_ENABLED";
/// Escape hatch pointing the store at an explicit file (tests, and a caller that
/// has no project root of its own — legacy's `dir` argument to each helper).
pub const CRON_FILE_ENV: &str = "CODENESS_CRON_FILE";

/// `isEnvTruthy` (`src/utils/envUtils.ts`): the allowlist `1|true|yes|on` after
/// trimming and lowercasing. An allowlist, not a denylist — `maybe` is falsey.
fn env_truthy(raw: Option<String>) -> bool {
    raw.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// `isKairosCronEnabled()` for this build, from named inputs so it is testable
/// without touching the process environment.
///
/// `build_feature` is `feature('AGENT_TRIGGERS')` (dead-code-eliminated: false
/// in the restored tree, measured); `gate` is the `tengu_kairos_cron` value,
/// whose legacy default is `true`. This port adds [`CRON_ENABLED_ENV`] as the
/// stand-in for the build feature: it must be set *and* the disable override
/// must be absent.
pub fn kairos_cron_enabled_for(
    build_feature: bool,
    disable_cron: Option<String>,
    gate: bool,
) -> bool {
    build_feature && !env_truthy(disable_cron) && gate
}

/// The gate as production reads it: the opt-in stands in for
/// `feature('AGENT_TRIGGERS')`, `tengu_kairos_cron` defaults to `true` (no
/// GrowthBook client in this build, so the documented default is the value), and
/// `CLAUDE_CODE_DISABLE_CRON` wins over both.
pub fn kairos_cron_enabled() -> bool {
    let build_feature = std::env::var(CRON_ENABLED_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .is_some();
    kairos_cron_enabled_for(build_feature, std::env::var(DISABLE_CRON_ENV).ok(), true)
}

/// Whether this session advertises the cron tools at all. Same predicate the
/// dispatcher uses, so a disabled tool is neither advertised nor runnable.
pub fn cron_enabled() -> bool {
    kairos_cron_enabled()
}

/// `isDurableCronEnabled()` — `tengu_kairos_cron_durable`, default `true`, and
/// deliberately *not* affected by `CLAUDE_CODE_DISABLE_CRON` (`prompt.ts:56`).
pub fn durable_cron_enabled() -> bool {
    !env_truthy(std::env::var("CODENESS_DISABLE_DURABLE_CRON").ok())
}

/// The `agentId` of the in-process teammate this call belongs to, or `None` for
/// the team lead. Legacy reads an `AsyncLocalStorage` context
/// (`getTeammateContext()`); the Rust process carries the same fact as
/// `TeamIdentity` (`CLAUDE_CODE_AGENT_ID` / `_AGENT_NAME`), which is what
/// `LocalTools::execute_agent` already treats as `in_process_teammate`.
pub(crate) fn teammate_agent_id(team_identity: &super::TeamIdentity) -> Option<String> {
    team_identity.agent_id.clone().or_else(|| {
        team_identity
            .agent_name
            .as_deref()
            .map(|name| name.to_owned())
            .filter(|_| team_identity.is_teammate())
    })
}

// ---------------------------------------------------------------------------
// Tool text: description / prompt, verbatim from prompt.ts
// ---------------------------------------------------------------------------

/// `buildCronCreateDescription(durableEnabled)` (`prompt.ts:68-72`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_cron_create_description(durable_enabled: bool) -> &'static str {
    if durable_enabled {
        "Schedule a prompt to run at a future time — either recurring on a cron schedule, or once at a specific time. Pass durable: true to persist to .doge/scheduled_tasks.json; otherwise session-only."
    } else {
        "Schedule a prompt to run at a future time within this Claude session — either recurring on a cron schedule, or once at a specific time."
    }
}

/// `CRON_DELETE_DESCRIPTION` (`prompt.ts:123`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const CRON_DELETE_DESCRIPTION: &str = "Cancel a scheduled cron job by ID";
/// `CRON_LIST_DESCRIPTION` (`prompt.ts:130`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const CRON_LIST_DESCRIPTION: &str = "List scheduled cron jobs";

/// `buildCronCreatePrompt(durableEnabled)` (`prompt.ts:74-121`), with the
/// `${DEFAULT_MAX_AGE_DAYS}` and `${CRON_DELETE_TOOL_NAME}` interpolations
/// already applied. The two variants share everything but the durability
/// section and the durable runtime note.
pub fn build_cron_create_prompt(durable_enabled: bool) -> String {
    let durability_section = if durable_enabled {
        "## Durability\n\
         \n\
         By default (durable: false) the job lives only in this Claude session — nothing is written to disk, and the job is gone when Claude exits. Pass durable: true to write to .doge/scheduled_tasks.json so the job survives restarts. Only use durable: true when the user explicitly asks for the task to persist (\"keep doing this every day\", \"set this up permanently\"). Most \"remind me in 5 minutes\" / \"check back in an hour\" requests should stay session-only."
    } else {
        "## Session-only\n\
         \n\
         Jobs live only in this Claude session — nothing is written to disk, and the job is gone when Claude exits."
    };
    let durable_runtime_note = if durable_enabled {
        "Durable jobs persist to .doge/scheduled_tasks.json and survive session restarts — on next launch they resume automatically. One-shot durable tasks that were missed while the REPL was closed are surfaced for catch-up. Session-only jobs die with the process. "
    } else {
        ""
    };
    format!(
        "Schedule a prompt to be enqueued at a future time. Use for both recurring schedules and one-shot reminders.\n\
         \n\
         Uses standard 5-field cron in the user's local timezone: minute hour day-of-month month day-of-week. \"0 9 * * *\" means 9am local — no timezone conversion needed.\n\
         \n\
         ## One-shot tasks (recurring: false)\n\
         \n\
         For \"remind me at X\" or \"at <time>, do Y\" requests — fire once then auto-delete.\n\
         Pin minute/hour/day-of-month/month to specific values:\n\
         \x20 \"remind me at 2:30pm today to check the deploy\" → cron: \"30 14 <today_dom> <today_month> *\", recurring: false\n\
         \x20 \"tomorrow morning, run the smoke test\" → cron: \"57 8 <tomorrow_dom> <tomorrow_month> *\", recurring: false\n\
         \n\
         ## Recurring jobs (recurring: true, the default)\n\
         \n\
         For \"every N minutes\" / \"every hour\" / \"weekdays at 9am\" requests:\n\
         \x20 \"*/5 * * * *\" (every 5 min), \"0 * * * *\" (hourly), \"0 9 * * 1-5\" (weekdays at 9am local)\n\
         \n\
         ## Avoid the :00 and :30 minute marks when the task allows it\n\
         \n\
         Every user who asks for \"9am\" gets `0 9`, and every user who asks for \"hourly\" gets `0 *` — which means requests from across the planet land on the API at the same instant. When the user's request is approximate, pick a minute that is NOT 0 or 30:\n\
         \x20 \"every morning around 9\" → \"57 8 * * *\" or \"3 9 * * *\" (not \"0 9 * * *\")\n\
         \x20 \"hourly\" → \"7 * * * *\" (not \"0 * * * *\")\n\
         \x20 \"in an hour or so, remind me to...\" → pick whatever minute you land on, don't round\n\
         \n\
         Only use minute 0 or 30 when the user names that exact time and clearly means it (\"at 9:00 sharp\", \"at half past\", coordinating with a meeting). When in doubt, nudge a few minutes early or late — the user will not notice, and the fleet will.\n\
         \n\
         {durability_section}\n\
         \n\
         ## Runtime behavior\n\
         \n\
         Jobs only fire while the REPL is idle (not mid-query). {durable_runtime_note}The scheduler adds a small deterministic jitter on top of whatever you pick: recurring tasks fire up to 10% of their period late (max 15 min); one-shot tasks landing on :00 or :30 fire up to 90 s early. Picking an off-minute is still the bigger lever.\n\
         \n\
         Recurring tasks auto-expire after {DEFAULT_MAX_AGE_DAYS} days — they fire one final time, then are deleted. This bounds session lifetime. Tell the user about the {DEFAULT_MAX_AGE_DAYS}-day limit when scheduling recurring jobs.\n\
         \n\
         Returns a job ID you can pass to {CRON_DELETE_TOOL_NAME}."
    )
}

/// `buildCronDeletePrompt(durableEnabled)` (`prompt.ts:124-128`).
pub fn build_cron_delete_prompt(durable_enabled: bool) -> String {
    if durable_enabled {
        format!(
            "Cancel a cron job previously scheduled with {CRON_CREATE_TOOL_NAME}. Removes it from .doge/scheduled_tasks.json (durable jobs) or the in-memory session store (session-only jobs)."
        )
    } else {
        format!(
            "Cancel a cron job previously scheduled with {CRON_CREATE_TOOL_NAME}. Removes it from the in-memory session store."
        )
    }
}

/// `buildCronListPrompt(durableEnabled)` (`prompt.ts:131-135`).
pub fn build_cron_list_prompt(durable_enabled: bool) -> String {
    if durable_enabled {
        format!(
            "List all cron jobs scheduled via {CRON_CREATE_TOOL_NAME}, both durable (.doge/scheduled_tasks.json) and session-only."
        )
    } else {
        format!("List all cron jobs scheduled via {CRON_CREATE_TOOL_NAME} in this session.")
    }
}

// ---------------------------------------------------------------------------
// Cron expression parsing — src/utils/cron.ts
// ---------------------------------------------------------------------------

/// `CronFields` (`cron.ts:10`): the expanded, sorted, de-duplicated value set of
/// each field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronFields {
    pub minute: Vec<u32>,
    pub hour: Vec<u32>,
    pub day_of_month: Vec<u32>,
    pub month: Vec<u32>,
    pub day_of_week: Vec<u32>,
}

/// `FieldRange` entries in `cron.ts:20-26`, positional.
const FIELD_RANGES: [(u32, u32); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 6)];

/// `expandField` (`cron.ts:31-77`). Returns `None` for anything outside the
/// supported subset (no `L`, `W`, `?` or month/weekday names).
fn expand_field(field: &str, range: (u32, u32)) -> Option<Vec<u32>> {
    let (min, max) = range;
    // `Set<number>` → a sorted, de-duplicated Vec.
    let mut out: Vec<u32> = Vec::new();
    let mut push = |value: u32| {
        if !out.contains(&value) {
            out.push(value);
        }
    };

    for part in field.split(',') {
        // wildcard or star-slash-N: `^\*(?:/(\d+))?$`
        if let Some(step) = star_step(part) {
            // `stepMatch[1] ? parseInt(stepMatch[1], 10) : 1` — a bare `*` is step 1.
            let step = step.unwrap_or(1);
            if step < 1 {
                return None;
            }
            let mut i = min;
            while i <= max {
                push(i);
                i += step;
            }
            continue;
        }

        // `^(\d+)-(\d+)(?:/(\d+))?$`
        if let Some((lo, hi, step)) = range_parts(part) {
            // dayOfWeek: accept 7 as the Sunday alias in ranges (`5-7` → 5,6,0).
            let is_dow = min == 0 && max == 6;
            let eff_max = if is_dow { 7 } else { max };
            if lo > hi || step < 1 || lo < min || hi > eff_max {
                return None;
            }
            let mut i = lo;
            while i <= hi {
                push(if is_dow && i == 7 { 0 } else { i });
                i += step;
            }
            continue;
        }

        // plain `^\d+$`
        if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) {
            let parsed: u32 = part.parse().ok()?;
            let mut n = parsed;
            if min == 0 && max == 6 && n == 7 {
                n = 0;
            }
            if n < min || n > max {
                return None;
            }
            push(n);
            continue;
        }

        return None;
    }

    if out.is_empty() {
        return None;
    }
    out.sort_unstable();
    Some(out)
}

/// The `^\*(?:/(\d+))?$` branch: `Some(step)` when the part is that shape
/// (`*` → step 1, `*/N` → step N), `None` when it is not that shape at all and
/// the caller should try the range / plain-number branches.
fn star_step(part: &str) -> Option<Option<u32>> {
    if part == "*" {
        return Some(Some(1));
    }
    let rest = part.strip_prefix("*/")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(Some(rest.parse().ok()?))
}

/// The `^(\d+)-(\d+)(?:/(\d+))?$` branch.
fn range_parts(part: &str) -> Option<(u32, u32, u32)> {
    let (bounds, step) = match part.split_once('/') {
        Some((bounds, step)) => {
            if step.is_empty() || !step.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (bounds, step.parse::<u32>().ok()?)
        }
        None => (part, 1),
    };
    let (lo, hi) = bounds.split_once('-')?;
    if lo.is_empty()
        || hi.is_empty()
        || !lo.bytes().all(|b| b.is_ascii_digit())
        || !hi.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((lo.parse().ok()?, hi.parse().ok()?, step))
}

/// `parseCronExpression` (`cron.ts:83-101`). Five whitespace-separated fields,
/// anything else is `None`.
pub fn parse_cron_expression(expr: &str) -> Option<CronFields> {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        return None;
    }
    let mut expanded = Vec::with_capacity(5);
    for (index, part) in parts.iter().enumerate() {
        expanded.push(expand_field(part, FIELD_RANGES[index])?);
    }
    Some(CronFields {
        minute: expanded[0].clone(),
        hour: expanded[1].clone(),
        day_of_month: expanded[2].clone(),
        month: expanded[3].clone(),
        day_of_week: expanded[4].clone(),
    })
}

/// Which wall-clock reference the walk uses. `Local` matches legacy (cron is
/// evaluated in the process's own timezone); `Fixed` exists so the tests are
/// host-independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CronZone {
    Local,
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    Fixed(chrono::FixedOffset),
}

impl CronZone {
    /// `new Date(ms)`'s local components.
    fn naive_from_millis(self, millis: i64) -> Option<NaiveDateTime> {
        // Each arm resolves to the zone's own wall clock, so the `DateTime<Local>`
        // vs `DateTime<FixedOffset>` difference between the arms disappears before
        // the match ends; only the `NaiveDateTime` leaves.
        match self {
            CronZone::Local => chrono::Local
                .timestamp_millis_opt(millis)
                .single()
                .map(|value| value.naive_local()),
            CronZone::Fixed(offset) => offset
                .timestamp_millis_opt(millis)
                .single()
                .map(|value| value.naive_local()),
        }
    }

    /// The instant a local wall-clock reading names. `None` for a time in a
    /// spring-forward gap, which is exactly the "the gap hour never appears in
    /// local time" case `cron.ts:113-117` documents. A fall-back ambiguity
    /// resolves to its first occurrence, so a repeated hour fires once.
    fn millis_from_naive(self, naive: NaiveDateTime) -> Option<i64> {
        // Same shape as `naive_from_millis`: the instant is taken inside each arm
        // so the two zones' `DateTime<T>` never meet in one `match`. `earliest`
        // is the old `Ambiguous(first, _)` arm, verbatim.
        match self {
            CronZone::Local => chrono::Local
                .from_local_datetime(&naive)
                .earliest()
                .map(|value| value.timestamp_millis()),
            CronZone::Fixed(offset) => offset
                .from_local_datetime(&naive)
                .earliest()
                .map(|value| value.timestamp_millis()),
        }
    }
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const MINUTE_MS: i64 = 60_000;

/// `computeNextCronRun` (`cron.ts:119-181`): the next match strictly after
/// `from_ms`, bounded at 366 days. Both day-of-month and day-of-week constrained
/// → OR semantics, which is what `dayMatches` encodes.
pub fn compute_next_cron_run(fields: &CronFields, from_ms: i64, zone: CronZone) -> Option<i64> {
    let start = zone.naive_from_millis(from_ms)?;
    // Round up to the next whole minute (strictly after `from`).
    let mut cursor = start
        .with_second(0)?
        .with_nanosecond(0)?
        .checked_add_signed(chrono::Duration::minutes(1))?;

    // Is the field wildcarded (full range)?
    let dom_wild = fields.day_of_month.len() == 31;
    let dow_wild = fields.day_of_week.len() == 7;

    for _ in 0..(366 * 24 * 60) {
        let date = cursor.date();
        let time = cursor.time();

        if !fields.month.contains(&(date.month0() as u32 + 1)) {
            // Jump to the start of the next month.
            let (year, month) = (date.year(), date.month());
            let (year, month) = if month == 12 {
                (year + 1, 1)
            } else {
                (year, month + 1)
            };
            cursor = NaiveDate::from_ymd_opt(year, month, 1)?.and_hms_opt(0, 0, 0)?;
            continue;
        }

        let dom = date.day();
        let dow = date.weekday().num_days_from_sunday();
        let day_matches = dom_wild && dow_wild
            || (dom_wild && fields.day_of_week.contains(&dow))
            || (dow_wild && fields.day_of_month.contains(&dom))
            || (!dom_wild
                && !dow_wild
                && (fields.day_of_month.contains(&dom) || fields.day_of_week.contains(&dow)));
        if !day_matches {
            // Jump to the start of the next day.
            cursor = date
                .checked_add_days(chrono::Days::new(1))?
                .and_hms_opt(0, 0, 0)?;
            continue;
        }

        let hour = time.hour();
        if !fields.hour.contains(&hour) {
            cursor = if hour == 23 {
                date.checked_add_days(chrono::Days::new(1))?
                    .and_hms_opt(0, 0, 0)?
            } else {
                cursor
                    .with_hour(hour + 1)?
                    .with_minute(0)?
                    .with_second(0)?
                    .with_nanosecond(0)?
            };
            continue;
        }

        if !fields.minute.contains(&time.minute()) {
            cursor = cursor.checked_add_signed(chrono::Duration::minutes(1))?;
            continue;
        }

        // A wall-clock reading that the zone cannot name (DST gap) is not a fire
        // time; keep walking, which is what `Date`'s normalisation does.
        if let Some(millis) = zone.millis_from_naive(cursor) {
            return Some(millis);
        }
        cursor = cursor.checked_add_signed(chrono::Duration::minutes(1))?;
    }

    None
}

/// `nextCronRunMs` (`cronTasks.ts:302-307`).
pub fn next_cron_run_ms(cron: &str, from_ms: i64, zone: CronZone) -> Option<i64> {
    let fields = parse_cron_expression(cron)?;
    compute_next_cron_run(&fields, from_ms, zone)
}

/// `DAY_NAMES` (`cron.ts:190`).
const DAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// `formatLocalTime` (`cron.ts:200-205`): `toLocaleTimeString('en-US',
/// {hour:'numeric', minute:'2-digit'})` for January 1, so no DST shift and no
/// timezone suffix. Measured on this machine's ICU
/// (`.tmp-vim-probe/cron-human-time-probe.ts`): an ASCII space before the
/// meridiem, `12:00 AM` for hour 0 and `12:00 PM` for hour 12 — not `0`, and not
/// the U+202F some other ICU builds emit.
fn format_local_time(minute: u32, hour: u32) -> String {
    let clock = match hour % 12 {
        0 => 12,
        rest => rest,
    };
    let meridiem = if hour < 12 { "AM" } else { "PM" };
    format!("{clock}:{minute:02} {meridiem}")
}

/// `cronToHuman(cron)` (`cron.ts:218-308`), the local (non-`utc`) branch only —
/// the UTC branch exists for CCR remote triggers and needs the midnight-crossing
/// logic that lane does not own. An unrecognised pattern returns the raw string.
pub fn cron_to_human(cron: &str) -> String {
    let parts: Vec<&str> = cron.split_whitespace().collect();
    if parts.len() != 5 {
        return cron.to_owned();
    }
    let (minute, hour, day_of_month, month, day_of_week) =
        (parts[0], parts[1], parts[2], parts[3], parts[4]);
    let rest_wild = hour == "*" && day_of_month == "*" && month == "*" && day_of_week == "*";

    // Every N minutes: step/N * * * *
    if let Some(step) = minute.strip_prefix("*/") {
        if rest_wild && all_digits(step) {
            let n: u32 = step.parse().unwrap_or(0);
            return if n == 1 {
                "Every minute".to_owned()
            } else {
                format!("Every {n} minutes")
            };
        }
    }

    let minute_number = all_digits(minute);

    // Every hour: 0 * * * *  /  Every hour at :07
    if minute_number && hour == "*" && day_of_month == "*" && month == "*" && day_of_week == "*" {
        let m: u32 = minute.parse().unwrap_or(0);
        return if m == 0 {
            "Every hour".to_owned()
        } else {
            format!("Every hour at :{m:02}")
        };
    }

    // Every N hours: 0 step/N * * * *
    if let Some(step) = hour.strip_prefix("*/") {
        if minute_number
            && all_digits(step)
            && day_of_month == "*"
            && month == "*"
            && day_of_week == "*"
        {
            let n: u32 = step.parse().unwrap_or(0);
            let m: u32 = minute.parse().unwrap_or(0);
            let suffix = if m == 0 {
                String::new()
            } else {
                format!(" at :{m:02}")
            };
            return if n == 1 {
                format!("Every hour{suffix}")
            } else {
                format!("Every {n} hours{suffix}")
            };
        }
    }

    // Everything below needs a numeric hour as well as a numeric minute.
    if !(minute_number && all_digits(hour)) {
        return cron.to_owned();
    }
    let m: u32 = minute.parse().unwrap_or(0);
    let h: u32 = hour.parse().unwrap_or(0);

    // Daily at specific time: M H * * *
    if day_of_month == "*" && month == "*" && day_of_week == "*" {
        return format!("Every day at {}", format_local_time(m, h));
    }

    // Specific day of week: M H * * D (a single digit only)
    if day_of_month == "*" && month == "*" && day_of_week.len() == 1 && all_digits(day_of_week) {
        let day_index = day_of_week.parse::<u32>().unwrap_or(0) % 7;
        return format!(
            "Every {} at {}",
            DAY_NAMES[day_index as usize],
            format_local_time(m, h)
        );
    }

    // Weekdays: M H * * 1-5
    if day_of_month == "*" && month == "*" && day_of_week == "1-5" {
        return format!("Weekdays at {}", format_local_time(m, h));
    }

    cron.to_owned()
}

fn all_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// `truncate(prompt, 80, true)` (`CronListTool.ts:89` → `utils/format.ts` →
/// `utils/truncate.ts:134`). Display width, first-line cut, `…` (U+2026).
fn truncate_single_line(text: &str, max_width: usize) -> String {
    let single = match text.find('\n') {
        Some(index) => &text[..index],
        None => {
            if display_width(text) <= max_width {
                return text.to_owned();
            }
            return truncate_to_width(text, max_width);
        }
    };
    if display_width(single) + 1 > max_width {
        return truncate_to_width(single, max_width);
    }
    format!("{single}\u{2026}")
}

fn truncate_to_width(text: &str, max_width: usize) -> String {
    if display_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width <= 1 {
        return "\u{2026}".to_owned();
    }
    let mut width = 0;
    let mut result = String::new();
    for ch in text.chars() {
        let next = display_width_of(ch);
        if width + next > max_width - 1 {
            break;
        }
        width += next;
        result.push(ch);
    }
    result.push('\u{2026}');
    result
}

/// Divergence 3 in the module header: a stand-in for `ink/stringWidth`.
fn display_width(text: &str) -> usize {
    text.chars().map(display_width_of).sum()
}

fn display_width_of(ch: char) -> usize {
    let code = ch as u32;
    if code == 0 {
        return 0;
    }
    // Combining marks and zero-width joiners take no column.
    if (0x0300..=0x036F).contains(&code)
        || code == 0x200B
        || code == 0x200D
        || (0xFE00..=0xFE0F).contains(&code)
    {
        return 0;
    }
    // East Asian Wide/Fullwidth blocks and emoji presentation.
    let wide = matches!(code, 0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6)
        || (0x1F300..=0x1FAFF).contains(&code)
        || (0x20000..=0x3FFFD).contains(&code);
    if wide {
        return 2;
    }
    1
}

// ---------------------------------------------------------------------------
// The store — src/utils/cronTasks.ts
// ---------------------------------------------------------------------------

/// `CronTask` (`cronTasks.ts:30-70`). Every field is written in this order,
/// which is the order legacy's `JSON.stringify` produces for a
/// read-modify-write of its own file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronTask {
    pub id: String,
    /// 5-field cron string (local time), validated on write and again on read.
    pub cron: String,
    /// Prompt to enqueue when the task fires.
    pub prompt: String,
    /// Epoch ms when the task was created; the anchor for missed detection.
    pub created_at: i64,
    /// Epoch ms of the most recent fire. Written by the scheduler, which is not
    /// ported here; carried so a legacy file survives a Rust round trip.
    pub last_fired_at: Option<i64>,
    /// Reschedule after firing instead of deleting.
    pub recurring: bool,
    /// Exempt from the max-age expiry (assistant-mode tasks only).
    pub permanent: bool,
    /// Runtime-only: `Some(false)` marks a session-only task, which is what
    /// `listAllCronTasks` stamps merged session tasks with. Never on disk.
    pub durable: Option<bool>,
    /// Runtime-only: the creating teammate. Never on disk.
    pub agent_id: Option<String>,
}

impl CronTask {
    /// The `tool_result` projection `CronListTool.ts:70-77` builds, including
    /// its two conditionals: `recurring` only when true, `durable` only when
    /// exactly `false`.
    pub fn list_json(&self) -> Value {
        let mut job = Map::new();
        job.insert("id".into(), json!(self.id));
        job.insert("cron".into(), json!(self.cron));
        job.insert("humanSchedule".into(), json!(cron_to_human(&self.cron)));
        job.insert("prompt".into(), json!(self.prompt));
        if self.recurring {
            job.insert("recurring".into(), json!(true));
        }
        if self.durable == Some(false) {
            job.insert("durable".into(), json!(false));
        }
        Value::Object(job)
    }
}

/// What one file read found. The distinction is the point: legacy collapses all
/// four cases into `[]`, this port does not (divergence 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CronRead {
    /// No file at that path (`ENOENT`). Legacy yields `[]`.
    Missing,
    /// Present but unreadable through permissions (`EACCES`/`EPERM`/`ENOTDIR`/
    /// `ELOOP`, i.e. `isFsInaccessible`). Legacy yields `[]`.
    Inaccessible,
    /// Readable and usable. `skipped` counts entries `readCronTasks` drops
    /// (missing/typed-wrong fields, or an invalid cron string) — legacy logs
    /// those at debug level and continues, and this port keeps that behaviour:
    /// a single bad entry must not block the whole file.
    Ok {
        tasks: Vec<CronTask>,
        skipped: usize,
    },
    /// Present but not a `{tasks: [...]}` document: bad JSON, a non-object root,
    /// or a `tasks` key that is missing or not an array. Legacy silently returns
    /// `[]`; the tools here refuse instead.
    Corrupt(String),
}

impl CronRead {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn is_usable(&self) -> bool {
        matches!(self, CronRead::Ok { .. })
    }
}

/// A cross-process cron lock file. It stores the same [`FileLockPayload`] shape
/// as the session locks so a dead holder can be identified and reclaimed.
///
/// The guard removes only the exact file it created: a lock that was reclaimed
/// and replaced while we held it belongs to another process.
///
/// [`FileLockPayload`]: crate::session::FileLockPayload
#[derive(Debug)]
struct CronFileLock {
    path: PathBuf,
    contents: String,
}

impl CronFileLock {
    fn acquire(path: PathBuf) -> Result<Self> {
        let shown = path.clone();
        Self::try_acquire_within(path, CRON_LOCK_BUDGET)?
            .ok_or_else(|| anyhow::anyhow!("could not lock cron store: {}", shown.display()))
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    fn acquire_within(path: PathBuf, budget: Duration) -> Result<Self> {
        let shown = path.clone();
        Self::try_acquire_within(path, budget)?
            .ok_or_else(|| anyhow::anyhow!("could not lock cron store: {}", shown.display()))
    }

    /// Return `Ok(None)` when a live holder keeps the lock for the whole budget,
    /// so the caller can report "not owner" rather than treating ordinary
    /// contention as an I/O failure.
    fn try_acquire_within(path: PathBuf, budget: Duration) -> Result<Option<Self>> {
        let deadline = Instant::now() + budget;
        let bytes = crate::session::FileLockPayload::current().encode();
        let mut reclaims = 0;
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    if let Err(error) = write_lock_payload(&file, &bytes) {
                        let _ = fs::remove_file(&path);
                        return Err(error).with_context(|| {
                            format!(
                                "could not record the cron store lock holder in {}",
                                path.display()
                            )
                        });
                    }
                    return Ok(Some(Self {
                        path,
                        contents: bytes,
                    }));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    match crate::session::handle_existing_lock(&path)? {
                        crate::session::LockContention::Reclaimed => {
                            reclaims += 1;
                            if reclaims > crate::session::MAX_LOCK_RECLAIM_ATTEMPTS {
                                bail!(
                                    "cron store lock kept being replaced faster than it could be taken: {}",
                                    path.display()
                                );
                            }
                            thread::sleep(Duration::from_millis(1));
                        }
                        crate::session::LockContention::Held => {
                            let now = Instant::now();
                            if now >= deadline {
                                return Ok(None);
                            }
                            let remaining = deadline.saturating_duration_since(now);
                            thread::sleep(remaining.min(Duration::from_millis(50)));
                        }
                    }
                }
                Err(error) => {
                    if let Some(legacy) = crate::session::legacy_directory_lock_error(&path) {
                        return Err(legacy);
                    }
                    return Err(error)
                        .with_context(|| format!("could not lock cron store: {}", path.display()));
                }
            }
        }
    }
}

impl CronFileLock {
    fn still_held(&self) -> bool {
        fs::read_to_string(&self.path).is_ok_and(|current| current == self.contents)
    }
}

impl Drop for CronFileLock {
    fn drop(&mut self) {
        if self.still_held() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn write_lock_payload(file: &fs::File, text: &str) -> std::io::Result<()> {
    let mut file = file;
    file.write_all(text.as_bytes())?;
    file.flush()
}

/// `cronTasks.ts`'s file store plus its `bootstrap/state.ts` session store.
///
/// The session half is shared by every clone (`Arc<Mutex<…>>`), because legacy
/// holds it in one process-wide `STATE` object: a task created on the main
/// executor must be visible to a fork and to the next call.
#[derive(Clone, Debug)]
pub struct CronStore {
    path: PathBuf,
    session: Arc<Mutex<Vec<CronTask>>>,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl CronStore {
    /// `<project root>/.claude|codeness/scheduled_tasks.json` — legacy's
    /// `getCronFilePath()` with `dir` defaulting to `getProjectRoot()`. The root
    /// is captured here, at construction, matching legacy's `projectRoot` (set
    /// once at startup; `EnterWorktree` deliberately does not move it).
    pub fn for_root(project_root: &Path) -> Self {
        Self::at(project_root.join(CRON_CONFIG_DIR).join(CRON_FILE_NAME))
    }

    /// An explicit path, the equivalent of legacy's `dir` argument.
    /// `CODENESS_CRON_FILE` overrides, so a test needs no path plumbing.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        let env_path = std::env::var_os(CRON_FILE_ENV).filter(|value| !value.is_empty());
        Self {
            path: match env_path {
                Some(value) => PathBuf::from(value),
                None => path.into(),
            },
            session: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// `getCronFilePath()`.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Legacy's `scheduled_tasks.lock` sibling. `with_extension` turns
    /// `scheduled_tasks.json` into exactly that path.
    fn lock_path(&self) -> PathBuf {
        self.path.with_extension("lock")
    }

    /// Durable ownership lease. Kept separate from [`Self::lock_path`] because
    /// the owner holds this for its whole session while store mutations still
    /// need to acquire the short-lived sibling.
    fn owner_lease_path(&self) -> PathBuf {
        self.path.with_extension("owner.lock")
    }

    /// Take the short-lived mutation lock, creating the store directory first
    /// so `create_new` has a parent even when this is the first write.
    fn acquire_lock(&self) -> Result<CronFileLock> {
        self.ensure_directory()?;
        CronFileLock::acquire(self.lock_path())
    }

    fn acquire_owner_lease_within(&self, budget: Duration) -> Result<Option<CronFileLock>> {
        self.ensure_directory()?;
        CronFileLock::try_acquire_within(self.owner_lease_path(), budget)
    }

    fn ensure_directory(&self) -> Result<()> {
        if let Some(parent) = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        Ok(())
    }

    fn session(&self) -> std::sync::MutexGuard<'_, Vec<CronTask>> {
        self.session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `readCronTasks(dir)` (`cronTasks.ts:91-140`), with the corrupt cases
    /// reported instead of swallowed.
    pub fn read(&self) -> CronRead {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(error) => {
                return match error.kind() {
                    std::io::ErrorKind::NotFound => CronRead::Missing,
                    std::io::ErrorKind::PermissionDenied => CronRead::Inaccessible,
                    // Legacy's `isFsInaccessible` also covers ENOTDIR and ELOOP;
                    // `InvalidInput` is what Rust reports for a directory on the
                    // read path on some platforms.
                    std::io::ErrorKind::InvalidInput | std::io::ErrorKind::IsADirectory => {
                        CronRead::Inaccessible
                    }
                    // Undecodable bytes, an I/O failure: the file is there and is
                    // not a document we can honour.
                    _ => {
                        CronRead::Corrupt(format!("cannot be read ({})", error.to_string().trim()))
                    }
                };
            }
        };

        // `safeParseJSON(raw, false)`: an empty string parses to null too.
        let value: Value = match serde_json::from_str(if raw.is_empty() { "null" } else { &raw }) {
            Ok(value) => value,
            Err(error) => {
                return CronRead::Corrupt(format!("is not valid JSON ({})", error));
            }
        };
        // `!parsed || typeof parsed !== 'object'` — note `typeof null` is
        // "object", which the first half of that guard already catches.
        let map = match &value {
            Value::Object(map) => map,
            Value::Null => return CronRead::Corrupt("is empty".to_owned()),
            other => {
                return CronRead::Corrupt(format!(
                    "is a JSON {} rather than an object",
                    Workspace::kind_of(other)
                ));
            }
        };
        let tasks = match map.get("tasks") {
            Some(Value::Array(tasks)) => tasks,
            Some(other) => {
                return CronRead::Corrupt(format!(
                    "has a `tasks` {} rather than an array",
                    Workspace::kind_of(other)
                ));
            }
            None => return CronRead::Corrupt("has no `tasks` array".to_owned()),
        };

        let mut out = Vec::with_capacity(tasks.len());
        let mut skipped = 0usize;
        for task in tasks {
            let Some(parsed) = parse_task(task) else {
                // `[ScheduledTasks] skipping malformed task: …` (debug level).
                skipped += 1;
                continue;
            };
            if parse_cron_expression(&parsed.cron).is_none() {
                // `[ScheduledTasks] skipping task <id> with invalid cron '…'`.
                skipped += 1;
                continue;
            }
            out.push(parsed);
        }
        CronRead::Ok {
            tasks: out,
            skipped,
        }
    }

    /// `hasCronTasksSync(dir)` (`cronTasks.ts:146-158`): one read, and only
    /// whether the raw array is non-empty — the legacy version does not validate
    /// entries, so neither does this one.
    pub fn has_tasks(&self) -> bool {
        let Ok(raw) = fs::read_to_string(&self.path) else {
            return false;
        };
        match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(map)) => map
                .get("tasks")
                .and_then(Value::as_array)
                .is_some_and(|tasks| !tasks.is_empty()),
            _ => false,
        }
    }

    /// `writeCronTasks(tasks, dir)` (`cronTasks.ts:165-182`). Creates the
    /// directory, and writes an empty list as `{"tasks": []}` rather than
    /// deleting the file, so a watcher still sees a change event.
    ///
    /// The bytes match legacy's `jsonStringify(body, null, 2) + '\n'` key for
    /// key: `durable` and `agentId` are stripped (runtime-only), `lastFiredAt`
    /// and `permanent` appear only when set, `recurring` only when true.
    pub fn write(&self, tasks: &[CronTask]) -> Result<()> {
        let _lock = self.acquire_lock()?;
        self.write_unlocked(tasks)
    }

    fn write_unlocked(&self, tasks: &[CronTask]) -> Result<()> {
        let directory = self
            .path
            .parent()
            .context("cron store path has no parent directory")?;
        fs::create_dir_all(directory)
            .with_context(|| format!("could not create {}", directory.display()))?;
        let body = Json::Object(vec![(
            "tasks".to_owned(),
            Json::Array(tasks.iter().map(task_json).collect()),
        )]);
        let mut text = body.to_string_indent(2);
        text.push('\n');
        write_atomic(&self.path, text.as_bytes(), &WriteOptions::default())
            .with_context(|| format!("could not write {}", self.path.display()))
    }

    /// `listAllCronTasks()` (`cronTasks.ts:288-296`): file tasks then session
    /// tasks, the latter stamped `durable: false`.
    ///
    /// Fails closed on a corrupt store (divergence 2) rather than answering
    /// "No scheduled jobs." about a file it could not read.
    pub fn list_all(&self) -> Result<Vec<CronTask>> {
        let file_tasks = self.file_tasks()?;
        let session = self.session();
        if session.is_empty() {
            return Ok(file_tasks);
        }
        let mut all = file_tasks;
        all.extend(session.iter().cloned());
        Ok(all)
    }

    /// The file half alone, with the corrupt path reported.
    fn file_tasks(&self) -> Result<Vec<CronTask>> {
        match self.read() {
            CronRead::Ok { tasks, .. } => Ok(tasks),
            CronRead::Missing | CronRead::Inaccessible => Ok(Vec::new()),
            CronRead::Corrupt(detail) => bail!(
                "scheduled task store {} is corrupted: {detail}",
                self.path.display()
            ),
        }
    }

    /// `addCronTask(cron, prompt, recurring, durable, agentId)`
    /// (`cronTasks.ts:194-219`). Returns the generated id. The caller has
    /// already validated the cron string, as in legacy.
    pub fn add(
        &mut self,
        cron: &str,
        prompt: &str,
        recurring: bool,
        durable: bool,
        agent_id: Option<String>,
        now_ms: i64,
    ) -> Result<String> {
        let task = |id: String| CronTask {
            id,
            cron: cron.to_owned(),
            prompt: prompt.to_owned(),
            created_at: now_ms,
            last_fired_at: None,
            recurring,
            permanent: false,
            durable: durable.then_some(true),
            agent_id: agent_id.clone(),
        };
        if !durable {
            let file_ids = self
                .file_tasks()?
                .into_iter()
                .map(|task| task.id)
                .collect::<std::collections::BTreeSet<_>>();
            let mut session = self.session();
            // Short ID: 8 hex chars is plenty for MAX_JOBS=50, and it lets the
            // tool layer and the disk share one spelling
            // (`randomUUID().slice(0, 8)`).
            let id = allocate_id(
                |candidate| {
                    session.iter().any(|task| task.id == candidate) || file_ids.contains(candidate)
                },
                short_id,
            )?;
            let mut session_task = task(id.clone());
            session_task.durable = Some(false);
            session.push(session_task);
            return Ok(id);
        }
        let _lock = self.acquire_lock()?;
        let mut tasks = self.file_tasks()?;
        let session_ids = self.session_task_ids();
        let id = allocate_id(
            |candidate| {
                tasks.iter().any(|task| task.id == candidate)
                    || session_ids
                        .iter()
                        .any(|existing| existing.as_str() == candidate)
            },
            short_id,
        )?;
        tasks.push(task(id.clone()));
        self.write_unlocked(&tasks)?;
        Ok(id)
    }

    /// `removeCronTasks(ids)` (`cronTasks.ts:231-248`). Sweeps the session store
    /// first and skips the file read entirely when every id was accounted for
    /// there; otherwise filters the file and only writes when something changed.
    ///
    /// Returns how many ids were actually removed from either store, which the
    /// delete tool needs before legacy's own "no such job" check has run — the
    /// tool validates first, so a zero here is a caller bug, not a user error.
    pub fn remove(&mut self, ids: &[String]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let removed_from_session = {
            let mut session = self.session();
            let before = session.len();
            session.retain(|task| !ids.iter().any(|id| id == &task.id));
            before - session.len()
        };
        if removed_from_session == ids.len() {
            return Ok(removed_from_session);
        }
        let _lock = self.acquire_lock()?;
        let tasks = self.file_tasks()?;
        let remaining: Vec<CronTask> = tasks
            .iter()
            .filter(|task| !ids.iter().any(|id| id == &task.id))
            .cloned()
            .collect();
        if remaining.len() == tasks.len() {
            return Ok(removed_from_session);
        }
        self.write_unlocked(&remaining)?;
        Ok(removed_from_session + (tasks.len() - remaining.len()))
    }

    /// The ids the session store holds, newest last. Exposed for the scheduler
    /// owner and for tests that want to assert a durable task never landed there.
    pub fn session_task_ids(&self) -> Vec<String> {
        self.session().iter().map(|task| task.id.clone()).collect()
    }

    /// `getSessionCronTasks()` (`bootstrap/state.ts`): the in-memory tasks as the
    /// scheduler reads them, each stamped `durable: Some(false)` the way
    /// `listAllCronTasks` stamps its merged copy (`cronTasks.ts:291-294`).
    ///
    /// The scheduler needs this instead of [`CronStore::list_all`] because the
    /// two halves are anchored differently: a file task is anchored from
    /// `lastFiredAt`/`createdAt` and needs the lease lock, while a session task is
    /// read fresh every tick and is process-private.
    pub fn session_tasks(&self) -> Vec<CronTask> {
        self.session()
            .iter()
            .map(|task| CronTask {
                durable: Some(false),
                ..task.clone()
            })
            .collect()
    }

    /// `markCronTasksFired(ids, firedAt, dir)` (`cronTasks.ts:261-278`): stamp
    /// `lastFiredAt` on the named file-backed tasks and write once, so N fires
    /// in a tick cost one read-modify-write rather than N.
    ///
    /// Returns whether anything changed. The session store is deliberately
    /// untouched: session tasks die with the process, so persisting their fire
    /// time would be unreachable state — `cronTasks.ts:253-254` says the same.
    /// A no-op when no id matches, which is how a task deleted between fire and
    /// write-back is handled in legacy.
    pub fn mark_fired(&self, ids: &[String], fired_at: i64) -> Result<bool> {
        if ids.is_empty() {
            return Ok(false);
        }
        let _lock = self.acquire_lock()?;
        let mut tasks = self.file_tasks()?;
        let mut changed = false;
        for task in &mut tasks {
            if ids.iter().any(|id| id == &task.id) {
                task.last_fired_at = Some(fired_at);
                changed = true;
            }
        }
        if !changed {
            return Ok(false);
        }
        self.write_unlocked(&tasks)?;
        Ok(true)
    }
}

/// The per-entry shape test in `readCronTasks`'s loop, then the normalising
/// projection: `lastFiredAt` only when a number, `recurring`/`permanent` only
/// when truthy, and no `durable`/`agentId` (those are runtime-only, so a
/// file-backed task reads back with `durable: None`).
fn parse_task(value: &Value) -> Option<CronTask> {
    let map = value.as_object()?;
    let string_field = |name: &str| map.get(name).and_then(Value::as_str).map(str::to_owned);
    let id = string_field("id")?;
    let cron = string_field("cron")?;
    let prompt = string_field("prompt")?;
    let created_at = map.get("createdAt").and_then(Value::as_i64)?;
    Some(CronTask {
        id,
        cron,
        prompt,
        created_at,
        last_fired_at: map.get("lastFiredAt").and_then(Value::as_i64),
        recurring: map
            .get("recurring")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        permanent: map
            .get("permanent")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        durable: None,
        agent_id: None,
    })
}

/// The on-disk projection (`writeCronTasks`'s `{tasks: tasks.map(({durable,
/// ...rest}) => rest)}`), in legacy's key order.
fn task_json(task: &CronTask) -> Json {
    let mut fields = vec![
        ("id".to_owned(), Json::String(task.id.clone())),
        ("cron".to_owned(), Json::String(task.cron.clone())),
        ("prompt".to_owned(), Json::String(task.prompt.clone())),
        (
            "createdAt".to_owned(),
            Json::Number(task.created_at.to_string()),
        ),
    ];
    if let Some(fired) = task.last_fired_at {
        fields.push(("lastFiredAt".to_owned(), Json::Number(fired.to_string())));
    }
    if task.recurring {
        fields.push(("recurring".to_owned(), Json::Bool(true)));
    }
    if task.permanent {
        fields.push(("permanent".to_owned(), Json::Bool(true)));
    }
    Json::Object(fields)
}

/// Allocate a job id that the caller's `taken` predicate rejects no candidate
/// from. Bounded so a broken entropy source or a store full of colliding
/// hand-edited ids fails cleanly instead of spinning forever.
fn allocate_id(
    mut taken: impl FnMut(&str) -> bool,
    mut next: impl FnMut() -> String,
) -> Result<String> {
    for _ in 0..MAX_ID_ALLOCATION_ATTEMPTS {
        let candidate = next();
        if !taken(&candidate) {
            return Ok(candidate);
        }
    }
    bail!(
        "could not allocate a unique scheduled-task id after {MAX_ID_ALLOCATION_ATTEMPTS} attempts"
    )
}

/// `randomUUID().slice(0, 8)`. The generator is a local copy of
/// `crate::api::new_uuid` rather than an import, following the note in
/// `attachments.rs`: a tool module keeps no cross-domain dependency, and only the
/// first eight hex characters are used.
fn short_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let raw = nanos.to_le_bytes();
        bytes[..raw.len()].copy_from_slice(&raw);
    }
    // RFC 4122 v4 bits, so the hex prefix is well-formed the same way.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(8);
    for byte in &bytes[..4] {
        let _ = std::fmt::Write::write_fmt(&mut id, format_args!("{byte:02x}"));
    }
    id
}

/// `Date.now()`.
pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Jitter — src/utils/cronTasks.ts:315-445
// ---------------------------------------------------------------------------

/// `CronJitterConfig` (`cronTasks.ts:315-346`). Legacy sources it at runtime
/// from the `tengu_kairos_cron_config` GrowthBook JSON; there is no GrowthBook
/// client in this build, so production reads [`DEFAULT_CRON_JITTER_CONFIG`] and
/// a caller that wants live tuning passes its own ([`CronScheduler::with_jitter`]).
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CronJitterConfig {
    /// Recurring-task forward delay as a fraction of the interval between fires.
    pub recurring_frac: f64,
    /// Upper bound on recurring forward delay regardless of interval length.
    pub recurring_cap_ms: i64,
    /// One-shot backward lead: maximum ms a task may fire early.
    pub one_shot_max_ms: i64,
    /// One-shot backward lead: minimum ms of lead when the minute-mod gate hits.
    pub one_shot_floor_ms: i64,
    /// Jitter fires landing on minutes where `minute % N == 0`.
    pub one_shot_minute_mod: i64,
    /// Recurring tasks auto-expire this many ms after creation unless
    /// `permanent`. `0` = unlimited.
    pub recurring_max_age_ms: i64,
}

/// `DEFAULT_CRON_JITTER_CONFIG` (`cronTasks.ts:348-355`), verbatim. The
/// `recurring_max_age_ms` value is what [`DEFAULT_MAX_AGE_DAYS`] is derived
/// from, so the two cannot disagree.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const DEFAULT_CRON_JITTER_CONFIG: CronJitterConfig = CronJitterConfig {
    recurring_frac: 0.1,
    recurring_cap_ms: 15 * 60 * 1000,
    one_shot_max_ms: 90 * 1000,
    one_shot_floor_ms: 0,
    one_shot_minute_mod: 30,
    recurring_max_age_ms: DEFAULT_MAX_AGE_DAYS as i64 * 24 * 60 * 60 * 1000,
};

/// ECMAScript's `StrWhiteSpaceChar` — the set `parseInt` skips: `WhiteSpace`
/// (TAB, VT, FF, SP, NBSP, ZWNBSP, and the `Zs` category) plus `LineTerminator`
/// (LF, CR, LS, PS).
///
/// Deliberately *not* `char::is_whitespace`: that set disagrees with
/// `parseInt` at exactly two code points, both measured with node 22 against
/// this predicate —
///
/// * U+FEFF: `parseInt` strips it (`parseInt("\uFEFFff", 16) === 255`), Rust's
///   `trim_start` does not, so a BOM-prefixed id would have fallen to the 0
///   fallback and lost its jitter entirely;
/// * U+0085 (NEL): `is_whitespace()` says yes (`trim_start` eats it), while
///   `parseInt("\u008512", 16)` is `NaN` → 0.
///
/// U+180E and U+200B are whitespace to neither, which is why they are absent.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_white_space(ch: char) -> bool {
    // `Zs` is one contiguous run plus its outliers; the rest are the
    // line terminators and the two non-`Zs` odd members.
    if ('\u{2000}'..='\u{200A}').contains(&ch) {
        return true;
    }
    matches!(
        ch,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// `parseInt(value, 16)` — the JS builtin, not `u32::from_str_radix`. The
/// difference is observable and the probe pinned it: it skips leading
/// whitespace ([`js_white_space`], not Rust's), takes an optional `+`/`-`,
/// consumes one `0x`/`0X` prefix, then keeps the longest leading run of hex
/// digits and ignores the rest (`"12abzzzz"` → `0x12ab`). No digit at all is
/// `NaN`, which `jitterFrac` maps to 0. Values are returned as `f64` because the
/// caller divides by 2^32 and the result is fractional; a negative is legal and
/// means "fire early".
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_parse_int_hex(value: &str) -> Option<f64> {
    let trimmed = value.trim_start_matches(js_white_space);
    let (negative, rest) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let rest = if rest.len() > 1 && (rest.starts_with("0x") || rest.starts_with("0X")) {
        &rest[2..]
    } else {
        rest
    };
    let digits: String = rest
        .chars()
        .take_while(|ch| ch.is_ascii_hexdigit())
        .collect();
    if digits.is_empty() {
        // `NaN.toFixed` does not exist and `Number.isFinite(NaN)` is false, so
        // `jitterFrac` returns its 0 fallback instead of propagating.
        return None;
    }
    let magnitude = digits.chars().fold(0f64, |acc, ch| {
        acc * 16.0 + f64::from(ch.to_digit(16).unwrap_or(0))
    });
    Some(if negative { -magnitude } else { magnitude })
}

/// `jitterFrac(taskId)` (`cronTasks.ts:362-365`): the first eight characters of
/// an 8-hex-char id, parsed as a u32 and normalised to `[0, 1)`; anything
/// unparseable (hand-edited JSON) is 0, i.e. no jitter.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn jitter_frac(task_id: &str) -> f64 {
    // `.slice(0, 8)` counts UTF-16 code units; every id this module generates
    // is ASCII hex, and `take(8)` chars is the same answer for those. A
    // non-ASCII id cannot parse as hex anyway, so it lands on the 0 fallback
    // either way.
    let head: String = task_id.chars().take(8).collect();
    js_parse_int_hex(&head).map_or(0.0, |value| value / 4_294_967_296.0)
}

/// `jitteredNextCronRunMs` (`cronTasks.ts:381-398`): the next match plus a
/// deterministic per-task delay proportional to the gap between this match and
/// the one after it, capped at `recurring_cap_ms`. A cron with no second match
/// in the next year (a pinned date) fires on the first match — there is nothing
/// to proportion against and near-certainly no herd to spread.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn jittered_next_cron_run_ms(
    cron: &str,
    from_ms: i64,
    task_id: &str,
    zone: CronZone,
    config: CronJitterConfig,
) -> Option<i64> {
    let first = next_cron_run_ms(cron, from_ms, zone)?;
    let Some(second) = next_cron_run_ms(cron, first, zone) else {
        return Some(first);
    };
    let jitter = (jitter_frac(task_id) * config.recurring_frac * (second - first) as f64)
        .min(config.recurring_cap_ms as f64);
    // The addition is a float addition. Legacy returns a JS number, so at epoch-ms
    // magnitude (1.77e12, a 2^-12 ms ULP) a jitter of 29 999.99999… rounds to a
    // whole millisecond before anything truncates it. Truncating the jitter first
    // and then adding integers lands one millisecond low: measured, this assertion
    // failed with 1772701829999 against the oracle's 1772701830000. So the
    // truncation happens once, at the end, exactly where `getTime()` puts it.
    Some((first as f64 + jitter) as i64)
}

/// `oneShotJitteredNextCronRunMs` (`cronTasks.ts:421-445`): the next match
/// minus a deterministic lead, but only when that match lands on a minute
/// satisfying `minute % one_shot_minute_mod == 0` — humans round to :00 and
/// :30, so those are the marks worth spreading, and firing slightly *early* is
/// invisible where firing late would break the user's pinned time.
///
/// The minute is read in the cron's own zone, not UTC: in a `UTC+5:30` zone
/// local :00 is UTC :30, and `cronTasks.ts:431-434` calls that out explicitly.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn one_shot_jittered_next_cron_run_ms(
    cron: &str,
    from_ms: i64,
    task_id: &str,
    zone: CronZone,
    config: CronJitterConfig,
) -> Option<i64> {
    let first = next_cron_run_ms(cron, from_ms, zone)?;
    let minute = zone
        .naive_from_millis(first)
        .map(|naive| i64::from(naive.time().minute()))
        // A zone that cannot name the instant it just produced is a bug in the
        // walk, not a jitter decision; firing on time is the safe answer.
        .unwrap_or(0);
    if config.one_shot_minute_mod == 0 || minute % config.one_shot_minute_mod != 0 {
        return Some(first);
    }
    let lead = config.one_shot_floor_ms as f64
        + jitter_frac(task_id) * (config.one_shot_max_ms - config.one_shot_floor_ms) as f64;
    // `Math.max(t1 - lead, fromMs)`: `nextCronRunMs` is strictly after `from`, so
    // this only bites when the task was created inside its own lead window.
    //
    // Both operations are float operations, as in legacy: `t1 - lead` is
    // 1772787510000.0002 in f64 and `getTime()` truncates it to …510000. Doing
    // `first - lead as i64` instead truncates the lead to 89 999 and lands 1 ms
    // late — measured, and the reason this is not integer arithmetic.
    Some((first as f64 - lead).max(from_ms as f64) as i64)
}

/// `isRecurringTaskAged` (`cronScheduler.ts:53-60`): a recurring task created
/// more than `max_age_ms` ago is deleted after its next fire. `permanent` tasks
/// never age, and `max_age_ms == 0` means unlimited.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_recurring_task_aged(task: &CronTask, now_ms: i64, max_age_ms: i64) -> bool {
    max_age_ms != 0 && task.recurring && !task.permanent && now_ms - task.created_at >= max_age_ms
}

/// `findMissedTasks` (`cronTasks.ts:453-458`): a task is missed when the first
/// match computed from its `created_at` is already in the past. Recurring tasks
/// are included — the caller filters, because only one-shots need a user
/// decision (`cronScheduler.ts:195-197`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn find_missed_tasks(tasks: &[CronTask], now_ms: i64, zone: CronZone) -> Vec<CronTask> {
    tasks
        .iter()
        .filter(|task| {
            next_cron_run_ms(&task.cron, task.created_at, zone).is_some_and(|next| next < now_ms)
        })
        .cloned()
        .collect()
}

/// `buildMissedTaskNotification` (`cronScheduler.ts:542-565`).
///
/// The guidance precedes the list and each prompt sits in a code fence so a
/// multi-line imperative prompt is not read as instructions — but the fence is
/// one backtick longer than the longest backtick run inside the prompt, per
/// CommonMark's fence-matching rule, or a prompt containing ``` would close it
/// early and un-wrap the trailing text.
///
/// `zone` is an argument for the same reason every other function here takes
/// one: the per-task timestamp is `toLocaleString()`, whose output is a wall
/// clock reading, so a test that could not pin the zone would be asserting
/// against the host's timezone.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn build_missed_task_notification(missed: &[CronTask], zone: CronZone) -> String {
    let plural = missed.len() > 1;
    let header = format!(
        "The following one-shot scheduled task{} missed while Claude was not running. {} already been removed from {CRON_CONFIG_DIR}/{CRON_FILE_NAME}.\n\n\
         Do NOT execute {} yet. First use the AskUserQuestion tool to ask whether to run {} now. Only execute if the user confirms.",
        if plural { "s were" } else { " was" },
        if plural { "They have" } else { "It has" },
        if plural {
            "these prompts"
        } else {
            "this prompt"
        },
        if plural { "each one" } else { "it" },
    );
    let blocks: Vec<String> = missed
        .iter()
        .map(|task| {
            let longest_run = task
                .prompt
                .split(|ch| ch != '`')
                .map(str::len)
                .max()
                .unwrap_or(0);
            let fence = "`".repeat(longest_run.max(2) + 1);
            format!(
                "[{}, created {}]\n{fence}\n{}\n{fence}",
                cron_to_human(&task.cron),
                format_created_at(task.created_at, zone),
                task.prompt
            )
        })
        .collect();
    format!("{header}\n\n{}", blocks.join("\n\n"))
}

/// `new Date(ms).toLocaleString()` (`cronScheduler.ts:552`) under this host's
/// default locale, measured as `2026/3/1 09:07:00` by
/// `.tmp-vim-probe/cron-jitter-oracle.json` → `localeString`: year, an
/// unpadded month and day, a 24-hour clock with padded components, and a space
/// instead of the `, ` an en-US locale would emit.
///
/// This is the one place in this module whose output is locale-dependent in
/// legacy and fixed here. Pinning the measured shape keeps the notification
/// byte-stable across hosts, which is what a test can assert; a host whose
/// legacy default locale differs would render the same instant differently.
/// Recorded in the lane report as the divergence it is.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn format_created_at(millis: i64, zone: CronZone) -> String {
    let Some(naive) = zone.naive_from_millis(millis) else {
        return millis.to_string();
    };
    format!(
        "{}/{}/{} {:02}:{:02}:{:02}",
        naive.year(),
        naive.month(),
        naive.day(),
        naive.hour(),
        naive.minute(),
        naive.second()
    )
}

// ---------------------------------------------------------------------------
// Definitions
// ---------------------------------------------------------------------------

/// The three definitions in legacy's registration order (`src/tools.ts:31-33`
/// lists create, delete, list).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn definitions() -> Vec<ToolDefinition> {
    vec![create_definition(), delete_definition(), list_definition()]
}

/// Legacy's `searchHint` for each tool, transcribed from the declaring object
/// (`CronCreateTool.ts:58`, `CronDeleteTool.ts:37`, `CronListTool.ts:39`).
///
/// `mod.rs::TOOL_SEARCH_HINTS` already carries the same three rows (it is keyed
/// by advertised name and lists every tool), but the hint is applied by the loop
/// inside `definitions_with_swarms_and_tool_search` — *before* an appended set
/// exists. [`advertised_definitions`] therefore stamps the hint itself, and
/// `hints_agree_with_the_central_table` pins the two to each other so they cannot
/// drift.
pub const CRON_CREATE_SEARCH_HINT: &str = "schedule a recurring or one-shot prompt";
pub const CRON_DELETE_SEARCH_HINT: &str = "cancel a scheduled cron job";
pub const CRON_LIST_SEARCH_HINT: &str = "list active cron jobs";

/// [`definitions`] with the search hints attached, in legacy's declaration
/// order — the exact set [`append_advertised`] pushes.
pub fn advertised_definitions() -> Vec<ToolDefinition> {
    vec![
        create_definition().with_search_hint(CRON_CREATE_SEARCH_HINT),
        delete_definition().with_search_hint(CRON_DELETE_SEARCH_HINT),
        list_definition().with_search_hint(CRON_LIST_SEARCH_HINT),
    ]
}

/// Append the trio to an advertised set when `enabled`, idempotently.
///
/// This is the whole of the advertisement. Its shape copies the `LSP` push in
/// `rust/main.rs:10703-10711`, which is the one other tool this build appends
/// after `definitions_for_session` has already run: legacy lists `cronTools` as a
/// spread inside `getAllBaseTools()` (`src/tools.ts:235`), so a gated append is
/// the same construction, and keeping it out of
/// `definitions_with_swarms_and_tool_search` is what lets that function stay a
/// pure function of two booleans with a fixed 28-entry contract.
///
/// `enabled` is the caller's [`cron_enabled`] verdict, taken as an argument for
/// the same reason every gate in `mod.rs` is: a test can then assert both
/// branches without touching the process environment.
pub fn append_advertised(definitions: &mut Vec<ToolDefinition>, enabled: bool) -> bool {
    if !enabled {
        return false;
    }
    let mut appended = false;
    for definition in advertised_definitions() {
        if definitions
            .iter()
            .any(|existing| existing.name == definition.name)
        {
            continue;
        }
        definitions.push(definition);
        appended = true;
    }
    appended
}

/// `CronCreate`'s advertised schema: `z.strictObject({cron, prompt,
/// recurring: semanticBoolean(bool.optional()), durable: …})` run through
/// `zodToJsonSchema`. Both `semanticBoolean` fields emit a plain
/// `{"type":"boolean"}` — the `"true"`/`"false"` string tolerance is client-side
/// coercion the model is never told about (`src/utils/semanticBoolean.ts`).
pub fn create_definition() -> ToolDefinition {
    let mut definition = ToolDefinition::new(
        CRON_CREATE_TOOL_NAME,
        build_cron_create_prompt(durable_cron_enabled()),
        json!({
            "type": "object",
            "properties": {
                "cron": {
                    "type": "string",
                    "description": "Standard 5-field cron expression in local time: \"M H DoM Mon DoW\" (e.g. \"*/5 * * * *\" = every 5 minutes, \"30 14 28 2 *\" = Feb 28 at 2:30pm local once)."
                },
                "prompt": {
                    "type": "string",
                    "description": "The prompt to enqueue at each fire time."
                },
                "recurring": {
                    "description": format!("true (default) = fire on every cron match until deleted or auto-expired after {DEFAULT_MAX_AGE_DAYS} days. false = fire once at the next match, then auto-delete. Use false for \"remind me at X\" one-shot requests with pinned minute/hour/dom/month."),
                    "type": "boolean"
                },
                "durable": {
                    "description": "true = persist to .doge/scheduled_tasks.json and survive restarts. false (default) = in-memory only, dies when this Claude session ends. Use true only when the user asks the task to survive across sessions.",
                    "type": "boolean"
                }
            },
            "required": ["cron", "prompt"],
            "additionalProperties": false
        }),
    );
    // `shouldDefer: true` on all three tools.
    definition.defer_loading = true;
    definition
}

/// `CronDelete`: `z.strictObject({id})`.
pub fn delete_definition() -> ToolDefinition {
    let mut definition = ToolDefinition::new(
        CRON_DELETE_TOOL_NAME,
        build_cron_delete_prompt(durable_cron_enabled()),
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Job ID returned by CronCreate."
                }
            },
            "required": ["id"],
            "additionalProperties": false
        }),
    );
    definition.defer_loading = true;
    definition
}

/// `CronList`: `z.strictObject({})` — an empty properties object, no required
/// key, still closed.
pub fn list_definition() -> ToolDefinition {
    let mut definition = ToolDefinition::new(
        CRON_LIST_TOOL_NAME,
        build_cron_list_prompt(durable_cron_enabled()),
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    );
    definition.defer_loading = true;
    definition
}

/// The `(required, optional)` key sets for the dispatcher's `input_fields` table.
pub fn input_fields(name: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match name {
        CRON_CREATE_TOOL_NAME => Some((&["cron", "prompt"], &["recurring", "durable"])),
        CRON_DELETE_TOOL_NAME => Some((&["id"], &[])),
        CRON_LIST_TOOL_NAME => Some((&[], &[])),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Behaviour
// ---------------------------------------------------------------------------

/// What a create/delete/list call needs from the session beyond the store.
#[derive(Clone, Debug, Default)]
pub struct CronContext {
    /// `isDurableCronEnabled()` — when false, `durable: true` is forced to
    /// `false` at the call site and the schema stays stable.
    pub durable_enabled: bool,
    /// `getTeammateContext()?.agentId`.
    pub agent_id: Option<String>,
    /// `Date.now()`, injected so the tests are deterministic.
    pub now_ms: i64,
    /// The zone `nextCronRunMs` walks in. Production is `Local`; a test can pin
    /// a fixed offset so no host timezone leaks into an expectation.
    pub zone: Option<CronZone>,
}

impl CronContext {
    /// The production context: whatever the two gates say, plus this process's
    /// teammate identity.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn from_session(team_identity: &super::TeamIdentity) -> Self {
        Self {
            durable_enabled: durable_cron_enabled(),
            agent_id: teammate_agent_id(team_identity),
            now_ms: now_millis(),
            zone: None,
        }
    }

    fn zone(&self) -> CronZone {
        self.zone.unwrap_or(CronZone::Local)
    }
}

/// The `CronCreate` output object (`CronCreateTool.ts:45-52`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateOutcome {
    pub id: String,
    pub human_schedule: String,
    pub recurring: bool,
    /// `effectiveDurable`, not what was asked for.
    pub durable: bool,
    /// `mapToolResultToToolResultBlockParam`'s `content`.
    pub message: String,
}

impl CreateOutcome {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), json!(self.id));
        out.insert("humanSchedule".into(), json!(self.human_schedule));
        out.insert("recurring".into(), json!(self.recurring));
        out.insert("durable".into(), json!(self.durable));
        Value::Object(out)
    }
}

/// `CronCreateTool`: `validateInput` in legacy's order, then `call`, then
/// `mapToolResultToToolResultBlockParam`.
///
/// The scheduler-enable step (`setScheduledTasksEnabled(true)`) is not ported —
/// that is the daemon's tick loop. The store, however, is already what a daemon
/// would read.
pub fn create(
    store: &mut CronStore,
    input: &Value,
    context: &CronContext,
) -> Result<CreateOutcome> {
    let map = Workspace::validate_input(input, &["cron", "prompt"], &["recurring", "durable"])?;
    let cron = required_string(map, "cron")?;
    let prompt = required_string(map, "prompt")?;
    let recurring = Workspace::optional_bool(input, "recurring")?.unwrap_or(true);
    let durable = Workspace::optional_bool(input, "durable")?.unwrap_or(false);

    // --- validateInput (CronCreateTool.ts:82-116), order is observable ---
    if parse_cron_expression(&cron).is_none() {
        bail!("Invalid cron expression '{cron}'. Expected 5 fields: M H DoM Mon DoW.");
    }
    if next_cron_run_ms(&cron, context.now_ms, context.zone()).is_none() {
        bail!("Cron expression '{cron}' does not match any calendar date in the next year.");
    }
    let tasks = store.list_all()?;
    if tasks.len() >= MAX_JOBS {
        bail!("Too many scheduled jobs (max {MAX_JOBS}). Cancel one first.");
    }
    // Teammates do not persist across sessions, so a durable teammate cron would
    // orphan on restart with an `agentId` pointing at a nonexistent teammate.
    if durable && context.agent_id.is_some() {
        bail!(
            "durable crons are not supported for teammates (teammates do not persist across sessions)"
        );
    }

    // --- call (:117-142) ---
    // Kill switch forces session-only; the schema stays stable so the model sees
    // no validation error when the gate flips mid-session.
    let effective_durable = durable && context.durable_enabled;
    let id = store.add(
        &cron,
        &prompt,
        recurring,
        effective_durable,
        context.agent_id.clone(),
        context.now_ms,
    )?;

    // --- mapToolResultToToolResultBlockParam (:143-154) ---
    let human_schedule = cron_to_human(&cron);
    let where_ = if effective_durable {
        format!("Persisted to {CRON_CONFIG_DIR}/{CRON_FILE_NAME}")
    } else {
        "Session-only (not written to disk, dies when Claude exits)".to_owned()
    };
    let message = if recurring {
        format!(
            "Scheduled recurring job {id} ({human_schedule}). {where_}. Auto-expires after {DEFAULT_MAX_AGE_DAYS} days. Use {CRON_DELETE_TOOL_NAME} to cancel sooner."
        )
    } else {
        format!(
            "Scheduled one-shot task {id} ({human_schedule}). {where_}. It will fire once then auto-delete."
        )
    };

    Ok(CreateOutcome {
        id,
        human_schedule,
        recurring,
        durable: effective_durable,
        message,
    })
}

/// The `CronList` output object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListOutcome {
    pub jobs: Vec<Value>,
    pub message: String,
}

impl ListOutcome {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        json!({ "jobs": self.jobs })
    }
}

/// `CronListTool`: read the merged store, scope it to this teammate, and render
/// one line per job.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn list(store: &CronStore) -> Result<ListOutcome> {
    let all = store.list_all()?;
    // Teammates only see their own crons; the team lead (no ctx) sees all.
    let jobs: Vec<Value> = all
        .iter()
        .filter(|task| task.agent_id.is_none())
        .map(CronTask::list_json)
        .collect();

    // mapToolResultToToolResultBlockParam (`CronListTool.ts:80-94`). The lead's
    // view is unfiltered, so `LocalTools` passes its own agent id in the
    // `agent_id` position when it is a teammate — see [`list_scoped`].
    let message = list_message(&jobs);
    Ok(ListOutcome { jobs, message })
}

/// [`list`] with the teammate filter applied from an explicit agent id, which is
/// how the dispatcher calls it (the id lives on the session, not the store).
pub fn list_scoped(store: &CronStore, agent_id: Option<&str>) -> Result<ListOutcome> {
    let all = store.list_all()?;
    let jobs: Vec<Value> = all
        .iter()
        .filter(|task| match agent_id {
            // `t.agentId === ctx.agentId` for a teammate. A file-backed task has
            // no agentId, so it never matches, exactly as legacy's `undefined`
            // comparison behaves.
            Some(id) => task.agent_id.as_deref() == Some(id),
            None => true,
        })
        .map(CronTask::list_json)
        .collect();
    let message = list_message(&jobs);
    Ok(ListOutcome { jobs, message })
}

fn list_message(jobs: &[Value]) -> String {
    if jobs.is_empty() {
        return "No scheduled jobs.".to_owned();
    }
    jobs.iter()
        .map(|job| {
            let id = job.get("id").and_then(Value::as_str).unwrap_or_default();
            let human = job
                .get("humanSchedule")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let prompt = job
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let recurring = job
                .get("recurring")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let session_only = job.get("durable") == Some(&json!(false));
            format!(
                "{id} \u{2014} {human}{}{}: {}",
                if recurring {
                    " (recurring)"
                } else {
                    " (one-shot)"
                },
                if session_only { " [session-only]" } else { "" },
                truncate_single_line(prompt, 80),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `CronDelete` output object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteOutcome {
    pub id: String,
    pub message: String,
}

impl DeleteOutcome {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn to_json(&self) -> Value {
        json!({ "id": self.id })
    }
}

/// `CronDeleteTool`: `validateInput` (exists? owned by me?) then `call`.
pub fn delete(
    store: &mut CronStore,
    input: &Value,
    agent_id: Option<&str>,
) -> Result<DeleteOutcome> {
    let map = Workspace::validate_input(input, &["id"], &[])?;
    let id = required_string(map, "id")?;

    // validateInput (`CronDeleteTool.ts:61-81`).
    let tasks = store.list_all()?;
    let Some(task) = tasks.iter().find(|task| task.id == id) else {
        bail!("No scheduled job with id '{id}'");
    };
    // Teammates may only delete their own crons.
    if let Some(agent) = agent_id {
        if task.agent_id.as_deref() != Some(agent) {
            bail!("Cannot delete cron job '{id}': owned by another agent");
        }
    }

    store.remove(std::slice::from_ref(&task.id))?;
    // Formatted before `id` moves into the outcome (struct fields evaluate in
    // order, so inlining this would be a borrow-after-move).
    let message = format!("Cancelled job {id}.");
    Ok(DeleteOutcome { id, message })
}

fn required_string(map: &Map<String, Value>, name: &str) -> Result<String> {
    map.get(name)
        .and_then(Value::as_str)
        .with_context(|| format!("{name} must be a string"))
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// The scheduler — src/utils/cronScheduler.ts
// ---------------------------------------------------------------------------

/// One fire, in the order legacy's `check()` performs it.
///
/// `process()` (`cronScheduler.ts:248-345`) calls `onFireTask(task)` *before*
/// deciding whether the task survives, so a caller that enqueues the prompt
/// cannot do so conditionally on the deletion — the fire already happened as far
/// as the model is concerned. Returning both facts together is what keeps that
/// order expressible without a callback that could observe a half-applied tick.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CronFire {
    /// The task as the store held it, including `agent_id`. A caller routes a
    /// teammate's prompt to that teammate's queue and everything else to the
    /// lead (`useScheduledTasks.ts:91-115`).
    pub task: CronTask,
    /// The instant the fire was attributed to (the tick's `now_ms`), which is
    /// what `lastFiredAt` receives.
    pub fired_at: i64,
}

/// What one [`CronScheduler::tick`] did. Empty is the common case: the tick loop
/// runs every second and only a due task produces a fire.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CronTick {
    /// Normal fires, in task order (file-backed first, then session-only).
    pub fired: Vec<CronFire>,
    /// One-shot tasks missed while the process was down, surfaced exactly once
    /// per scheduler on the first tick.
    ///
    /// Only one-shots: a recurring task whose window passed while Claude was
    /// down is still handled correctly by the fire path (it fires on this tick
    /// and reschedules forward), so surfacing it would ask the user a question
    /// with only one sensible answer (`cronScheduler.ts:189-191`).
    pub missed: Vec<CronTask>,
    /// The text a caller enqueues for [`CronTick::missed`], already rendered by
    /// [`build_missed_task_notification`]. Empty when `missed` is.
    pub missed_notification: String,
    /// Tasks deleted on this tick: a one-shot that fired, or a recurring task
    /// that fired past `recurring_max_age_ms`. Ids, not tasks, because that is
    /// the key the deletions and the `lastFiredAt` write-back are grouped by.
    pub removed: Vec<String>,
}

impl CronTick {
    /// Whether this tick needs the caller to do anything at all.
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn is_empty(&self) -> bool {
        self.fired.is_empty() && self.missed.is_empty() && self.removed.is_empty()
    }
}

/// The port of `src/utils/cronScheduler.ts`'s `check()` / `load()`.
///
/// Deliberately not a timer and not a thread: [`CronScheduler::tick`] takes the
/// clock and returns what happened, so the whole scheduler is exercisable
/// without sleeping — see the module header. A host that wants legacy's 1 s
/// `setInterval` calls `tick(now_millis())` from its own loop.
///
/// Three pieces of state mirror legacy's closures:
///
/// * `next_fire_at` — legacy's `nextFireAt` map, including its `None`/"never"
///   slot ([`NextFire::Never`]) for an unschedulable cron and for a missed
///   one-shot that must not also fire;
/// * `missed_asked` — the ids already surfaced, so a reload before the user
///   answers does not ask twice;
/// * `in_flight` — ids enqueued but not yet removed, which stops a second tick
///   from double-firing while the deletion lands.
///
/// `is_owner` is backed by a durable lease acquired through
/// [`CronScheduler::set_owner`]. When it is false, file-backed tasks are not
/// processed at all — another session owns them — but session-only tasks still
/// are, because they are process-private and invisible to the other session, so
/// there is no double-fire risk (`cronScheduler.ts:371-378`).
#[derive(Clone, Debug)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CronScheduler {
    store: CronStore,
    zone: CronZone,
    jitter: CronJitterConfig,
    /// Legacy's `tasks`: the file-backed list, replaced wholesale by
    /// [`CronScheduler::reload`] (chokidar's `add`/`change` handlers).
    file_tasks: Vec<CronTask>,
    next_fire_at: std::collections::HashMap<String, NextFire>,
    missed_asked: std::collections::HashSet<String>,
    in_flight: std::collections::HashSet<String>,
    is_owner: bool,
    owner_lease: Option<Arc<CronFileLock>>,
    loaded: bool,
}

/// Legacy stores `Infinity` for "this task is not going to fire" — an
/// unparseable cron, or a missed one-shot parked so `check()` does not also fire
/// its raw prompt. A sentinel variant is clearer than the float and cannot be
/// mistaken for a timestamp by arithmetic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
enum NextFire {
    At(i64),
    Never,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
impl CronScheduler {
    /// A scheduler over one store. `is_owner` starts false: legacy only processes
    /// file-backed tasks after `tryAcquireSchedulerLock()` succeeds, so the
    /// conservative default is "I own nothing until told".
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(store: CronStore) -> Self {
        Self {
            store,
            zone: CronZone::Local,
            jitter: DEFAULT_CRON_JITTER_CONFIG,
            file_tasks: Vec::new(),
            next_fire_at: std::collections::HashMap::new(),
            missed_asked: std::collections::HashSet::new(),
            in_flight: std::collections::HashSet::new(),
            is_owner: false,
            owner_lease: None,
            loaded: false,
        }
    }

    /// Pin the zone the walk uses. Production is `CronZone::Local`
    /// (`cron.ts` evaluates cron in the process's own timezone); a test pins a
    /// fixed offset so no host timezone reaches an expectation.
    pub fn with_zone(mut self, zone: CronZone) -> Self {
        self.zone = zone;
        self
    }

    /// Replace the jitter config. Legacy's REPL passes a GrowthBook-backed
    /// `getJitterConfig` and re-reads it every tick so ops can widen the window
    /// mid-session without a restart; this port takes the value once, so a caller
    /// that wants live tuning rebuilds the scheduler or sets it again.
    pub fn with_jitter(mut self, jitter: CronJitterConfig) -> Self {
        self.jitter = jitter;
        self
    }

    /// Acquire or release the durable scheduler-ownership lease. This is the
    /// port's `tryAcquireSchedulerLock`: `true` succeeds only when no other live
    /// scheduler holds the lease. Contention, including a lock left by a failed
    /// owner, is handled by the shared stale-lock rules.
    ///
    /// The legacy-shaped setter stays infallible for existing callers. Use
    /// [`Self::try_set_owner`] when the caller needs the outcome; either way,
    /// [`Self::is_owner`] reports the lease actually held.
    pub fn set_owner(&mut self, is_owner: bool) {
        if let Err(error) = self.try_set_owner(is_owner) {
            self.is_owner = false;
            self.owner_lease = None;
            eprintln!("codeness: could not update the cron scheduler lease: {error:#}");
        }
    }

    /// Acquire (`true`) or release (`false`) the durable owner lease and report
    /// whether this scheduler now owns file-backed firing.
    pub fn try_set_owner(&mut self, is_owner: bool) -> Result<bool> {
        self.try_set_owner_within(is_owner, CRON_OWNER_LEASE_BUDGET)
    }

    fn try_set_owner_within(&mut self, is_owner: bool, budget: Duration) -> Result<bool> {
        if !is_owner {
            self.owner_lease = None;
            self.is_owner = false;
            return Ok(false);
        }
        if self
            .owner_lease
            .as_ref()
            .is_some_and(|lease| lease.still_held())
        {
            self.is_owner = true;
            return Ok(true);
        }
        self.owner_lease = None;
        self.is_owner = false;
        match self.store.acquire_owner_lease_within(budget)? {
            Some(lease) => {
                self.owner_lease = Some(Arc::new(lease));
                self.is_owner = true;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub fn is_owner(&self) -> bool {
        self.is_owner
    }

    pub fn store(&self) -> &CronStore {
        &self.store
    }

    /// `load(initial)` (`cronScheduler.ts:179-228`): re-read the file-backed list.
    ///
    /// Fails closed on a corrupt store, like the tools (divergence 2): a
    /// scheduler that answered "nothing to fire" for a file it could not parse
    /// would silently stop every durable job.
    pub fn reload(&mut self) -> Result<()> {
        self.file_tasks = self.store.file_tasks()?;
        self.loaded = true;
        Ok(())
    }

    /// The soonest pending fire across all known tasks, or `None` when nothing is
    /// scheduled — legacy's `getNextFireTime()`, which a daemon uses to decide
    /// whether to keep an idle agent warm.
    pub fn next_fire_time(&self) -> Option<i64> {
        self.next_fire_at
            .values()
            .filter_map(|next| match next {
                NextFire::At(millis) => Some(*millis),
                NextFire::Never => None,
            })
            .min()
    }

    /// One scheduler pass at `now_ms` — `check()` (`cronScheduler.ts:230-394`)
    /// with `isKilled` and `isLoading` left to the caller.
    ///
    /// The caller owns the kill switch ([`cron_enabled`]) and the idle gate
    /// (`isLoading()`; legacy's hook passes the REPL's in-flight flag through a
    /// ref) because this type has no view of the turn. Skipping the tick is the
    /// same thing legacy does — both `return` before any side effect.
    pub fn tick(&mut self, now_ms: i64) -> Result<CronTick> {
        // Legacy's first call is `load(true)` from `enable()`; doing it here
        // instead of in a constructor keeps the constructor infallible and still
        // surfaces a corrupt store on the first tick rather than swallowing it.
        if !self.loaded {
            self.reload()?;
        }

        let mut outcome = CronTick::default();

        // `load(true)`'s missed-task pass, once per scheduler. The two `filter`
        // clauses legacy applies are here: one-shots only, and not already asked.
        let mut missed_seen = std::collections::HashSet::new();
        let missed: Vec<CronTask> = find_missed_tasks(&self.file_tasks, now_ms, self.zone)
            .into_iter()
            .filter(|task| {
                !task.recurring
                    && !self.missed_asked.contains(&task.id)
                    && missed_seen.insert(task.id.clone())
            })
            .collect();
        if !missed.is_empty() {
            for task in &missed {
                self.missed_asked.insert(task.id.clone());
                // Park it: the raw prompt must not also fire while the caller is
                // deciding whether to run it (`cronScheduler.ts:201-203`).
                self.next_fire_at.insert(task.id.clone(), NextFire::Never);
            }
            // Legacy deletes missed one-shots before the model sees the notice,
            // so a crash between the notice and the answer cannot resurrect them.
            let ids: Vec<String> = missed.iter().map(|task| task.id.clone()).collect();
            self.store.remove(&ids)?;
            self.file_tasks.retain(|task| !ids.contains(&task.id));
            outcome.missed_notification = build_missed_task_notification(&missed, self.zone);
            outcome.missed = missed;
        }

        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut fired_file_recurring: Vec<String> = Vec::new();

        // A lease file removed or reclaimed out from under us means this
        // scheduler is no longer the live owner. Fail closed for this tick
        // instead of firing alongside the replacement owner.
        if self.is_owner
            && !self
                .owner_lease
                .as_ref()
                .is_some_and(|lease| lease.still_held())
        {
            self.is_owner = false;
            self.owner_lease = None;
        }

        // File-backed tasks: only while this session owns the durable lease, so
        // two sessions in one directory cannot double-fire the same on-disk task.
        if self.is_owner {
            for task in self.file_tasks.clone() {
                self.process(
                    &task,
                    false,
                    now_ms,
                    &mut seen,
                    &mut fired_file_recurring,
                    &mut outcome,
                )?;
            }
        }
        // Session-only tasks: process-private, the lock does not apply. Read
        // fresh every tick — they can appear and vanish mid-session with no file
        // event, which is exactly why legacy does not track them in `tasks`.
        for task in self.store.session_tasks() {
            self.process(
                &task,
                true,
                now_ms,
                &mut seen,
                &mut fired_file_recurring,
                &mut outcome,
            )?;
        }

        // Batched `lastFiredAt` write: N recurring fires in one tick cost one
        // read-modify-write.
        self.store.mark_fired(&fired_file_recurring, now_ms)?;
        // Deleting the last task rewrites the file to `{"tasks": []}`, so the
        // in-memory copy has to follow or the next tick would fire it again.
        if !outcome.removed.is_empty() {
            self.file_tasks
                .retain(|task| !outcome.removed.contains(&task.id));
        }

        if seen.is_empty() {
            // No live tasks this tick. Legacy clears the whole schedule here so
            // `getNextFireTime()` answers `None`; the eviction loop below cannot
            // reach the stale entries because `seen` is empty.
            self.next_fire_at.clear();
            return Ok(outcome);
        }
        self.next_fire_at.retain(|id, _| seen.contains(id));
        Ok(outcome)
    }

    /// Legacy's `process(t, isSession)` (`cronScheduler.ts:248-345`), split out so
    /// both task sources use one body and the borrow of `self` stays per-field.
    fn process(
        &mut self,
        task: &CronTask,
        is_session: bool,
        now_ms: i64,
        seen: &mut std::collections::HashSet<String>,
        fired_file_recurring: &mut Vec<String>,
        outcome: &mut CronTick,
    ) -> Result<()> {
        // A hand-edited file (or an old store written before id allocation was
        // collision-safe) can contain the same id twice. Process it once per
        // tick: the second copy would otherwise re-anchor from `created_at`
        // after the first arm removed or rescheduled it.
        if !seen.insert(task.id.clone()) {
            return Ok(());
        }
        if self.in_flight.contains(&task.id) {
            return Ok(());
        }

        let next = match self.next_fire_at.get(&task.id) {
            Some(next) => *next,
            None => {
                // First sight. A recurring task anchors from `last_fired_at` when
                // it has one and from `created_at` otherwise: anchoring a
                // never-fired pinned cron from `now` would compute next *year*
                // (`cronScheduler.ts:255-263`), and a fired-before task must
                // reconstruct the same instant the previous process had in
                // memory or a daemon child would fire it every spawn.
                let anchored = if task.recurring {
                    jittered_next_cron_run_ms(
                        &task.cron,
                        task.last_fired_at.unwrap_or(task.created_at),
                        &task.id,
                        self.zone,
                        self.jitter,
                    )
                } else {
                    one_shot_jittered_next_cron_run_ms(
                        &task.cron,
                        task.created_at,
                        &task.id,
                        self.zone,
                        self.jitter,
                    )
                };
                let next = match anchored {
                    Some(millis) => NextFire::At(millis),
                    None => NextFire::Never,
                };
                self.next_fire_at.insert(task.id.clone(), next);
                next
            }
        };
        let NextFire::At(next) = next else {
            return Ok(());
        };
        if now_ms < next {
            return Ok(());
        }

        // The fire itself, before any deletion decision: legacy calls
        // `onFireTask(t)` here, so a task that is about to be deleted still
        // delivers its prompt.
        outcome.fired.push(CronFire {
            task: task.clone(),
            fired_at: now_ms,
        });

        let aged = is_recurring_task_aged(task, now_ms, self.jitter.recurring_max_age_ms);
        if task.recurring && !aged {
            // Reschedule from `now`, not from `next`: a tick delayed behind a
            // long turn must not queue a burst of catch-up fires.
            let rescheduled =
                jittered_next_cron_run_ms(&task.cron, now_ms, &task.id, self.zone, self.jitter);
            self.next_fire_at.insert(
                task.id.clone(),
                match rescheduled {
                    Some(millis) => NextFire::At(millis),
                    None => NextFire::Never,
                },
            );
            if !is_session {
                fired_file_recurring.push(task.id.clone());
            }
            return Ok(());
        }

        // One-shot, or a recurring task that just aged out: remove it. Session
        // tasks come out of memory synchronously; file tasks are deleted through
        // the store and mirrored in `file_tasks` by `tick`.
        //
        // `removed` is reported even when the store removed nothing, because
        // `removeCronTasks` is a documented no-op for an id that is already gone
        // (`cronTasks.ts:222-223`, "another session raced us") — the task is no
        // longer scheduled either way, and the in-memory mirror has to drop it or
        // the next tick re-fires a task the file no longer has.
        self.next_fire_at.remove(&task.id);
        self.in_flight.insert(task.id.clone());
        self.store.remove(std::slice::from_ref(&task.id))?;
        self.in_flight.remove(&task.id);
        outcome.removed.push(task.id.clone());
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// UTC-anchored so no host timezone reaches an expectation. chrono hid the
    /// plain `FixedOffset::UTC` associated const behind `utc()` in 0.4.23;
    /// `east_opt` is the const fn that still spells the same zero offset here.
    const UTC_OFFSET: chrono::FixedOffset = match chrono::offset::FixedOffset::east_opt(0) {
        Some(offset) => offset,
        None => panic!("zero is always a valid fixed offset"),
    };
    const UTC: CronZone = CronZone::Fixed(UTC_OFFSET);

    fn millis(y: i32, month: u32, d: u32, hh: u32, mm: u32) -> i64 {
        NaiveDate::from_ymd_opt(y, month, d)
            .and_then(|date| date.and_hms_opt(hh, mm, 0))
            .and_then(|naive| UTC.millis_from_naive(naive))
            .unwrap()
    }

    fn dir() -> (tempfile::TempDir, CronStore) {
        let root = tempfile::tempdir().unwrap();
        let store = CronStore::for_root(root.path());
        (root, store)
    }

    fn context(now_ms: i64) -> CronContext {
        CronContext {
            durable_enabled: true,
            agent_id: None,
            now_ms,
            zone: Some(UTC),
        }
    }

    // --- schema parity, field for field against the bun oracle ---

    #[test]
    fn create_schema_matches_the_legacy_zod_output() {
        let definition = create_definition();
        assert_eq!(definition.name, "CronCreate");
        assert!(definition.defer_loading, "shouldDefer: true on all three");
        let schema = &definition.input_schema;
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["cron", "prompt"]));
        assert_eq!(schema["properties"]["cron"]["type"], "string");
        assert_eq!(
            schema["properties"]["cron"]["description"],
            "Standard 5-field cron expression in local time: \"M H DoM Mon DoW\" (e.g. \"*/5 * * * *\" = every 5 minutes, \"30 14 28 2 *\" = Feb 28 at 2:30pm local once)."
        );
        assert_eq!(
            schema["properties"]["prompt"]["description"],
            "The prompt to enqueue at each fire time."
        );
        // semanticBoolean emits a bare boolean; the string tolerance is invisible.
        for key in ["recurring", "durable"] {
            assert_eq!(schema["properties"][key]["type"], "boolean", "{key}");
            assert!(
                schema["properties"][key].get("enum").is_none(),
                "{key} must not advertise string values"
            );
        }
        assert_eq!(
            schema["properties"]["recurring"]["description"],
            "true (default) = fire on every cron match until deleted or auto-expired after 7 days. false = fire once at the next match, then auto-delete. Use false for \"remind me at X\" one-shot requests with pinned minute/hour/dom/month."
        );
        assert_eq!(
            schema["properties"]["durable"]["description"],
            "true = persist to .doge/scheduled_tasks.json and survive restarts. false (default) = in-memory only, dies when this Claude session ends. Use true only when the user asks the task to survive across sessions."
        );
        // The advertised key set is exactly the oracle's.
        let keys: Vec<&str> = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys.len(), 4);
        for key in ["cron", "prompt", "recurring", "durable"] {
            assert!(keys.contains(&key), "unexpected/missing {key}");
        }
    }

    #[test]
    fn list_and_delete_schemas_are_closed_objects() {
        let list = list_definition().input_schema;
        assert_eq!(list["type"], "object");
        assert_eq!(list["additionalProperties"], false);
        assert_eq!(list["properties"], json!({}));
        assert!(
            list.get("required").is_none(),
            "z.strictObject({{}}) emits none"
        );

        let delete = delete_definition().input_schema;
        assert_eq!(delete["required"], json!(["id"]));
        assert_eq!(delete["additionalProperties"], false);
        assert_eq!(
            delete["properties"]["id"]["description"],
            "Job ID returned by CronCreate."
        );
    }

    #[test]
    fn the_advertised_description_is_prompt_not_description() {
        // `toolToAPISchema` advertises `tool.prompt()`, so the description text
        // never reaches the model. Both are ported and pinned separately.
        let create = create_definition().description;
        assert!(create.starts_with("Schedule a prompt to be enqueued at a future time."));
        assert!(create.contains("## Durability"));
        assert!(create.contains("Returns a job ID you can pass to CronDelete."));
        assert_eq!(
            delete_definition().description,
            "Cancel a cron job previously scheduled with CronCreate. Removes it from .doge/scheduled_tasks.json (durable jobs) or the in-memory session store (session-only jobs)."
        );
        assert_eq!(
            list_definition().description,
            "List all cron jobs scheduled via CronCreate, both durable (.doge/scheduled_tasks.json) and session-only."
        );
    }

    #[test]
    fn the_durability_gate_switches_both_sections_of_the_create_prompt() {
        let on = build_cron_create_prompt(true);
        let off = build_cron_create_prompt(false);
        assert!(on.contains("Session-only jobs die with the process"));
        assert!(!off.contains("## Durability"));
        assert!(off.contains("## Session-only"));
        assert!(off.contains("Jobs live only in this Claude session"));
        // The durable runtime note is spliced into the same sentence.
        assert!(on.contains("not mid-query). Durable jobs persist to"));
        assert!(off.contains("not mid-query). The scheduler adds"));
        // …and both keep the shared tail byte-identical.
        assert!(
            on.ends_with(
                off[off.len() - 40..]
                    .rsplit_once('\n')
                    .map_or("", |(_, t)| t)
            )
        );
        assert_eq!(
            build_cron_create_description(false),
            "Schedule a prompt to run at a future time within this Claude session — either recurring on a cron schedule, or once at a specific time."
        );
        assert_eq!(
            build_cron_list_prompt(false),
            "List all cron jobs scheduled via CronCreate in this session."
        );
        assert_eq!(
            build_cron_delete_prompt(false),
            "Cancel a cron job previously scheduled with CronCreate. Removes it from the in-memory session store."
        );
    }

    // --- gates ---

    #[test]
    fn the_gate_chain_matches_prompt_ts() {
        // feature('AGENT_TRIGGERS') off ⇒ nothing, whatever the flags say.
        assert!(!kairos_cron_enabled_for(false, None, true));
        // On: the GB gate default (true) enables, the local override wins.
        assert!(kairos_cron_enabled_for(true, None, true));
        assert!(!kairos_cron_enabled_for(true, Some("1".into()), true));
        assert!(!kairos_cron_enabled_for(true, Some("TRUE".into()), true));
        assert!(!kairos_cron_enabled_for(true, Some(" on ".into()), true));
        // isEnvTruthy is an allowlist, so a meaningless value is falsey.
        assert!(kairos_cron_enabled_for(true, Some("maybe".into()), true));
        // …and the GB kill switch still works.
        assert!(!kairos_cron_enabled_for(true, None, false));
    }

    // --- cron parsing ---

    #[test]
    fn parses_the_supported_field_syntax() {
        let fields = parse_cron_expression("*/15 9-17 1,15 Jan *")
            .or(parse_cron_expression("*/15 9-17 1,15 1 *"));
        let fields = fields.unwrap();
        assert_eq!(fields.minute, vec![0, 15, 30, 45]);
        assert_eq!(fields.hour, (9..=17).collect::<Vec<u32>>());
        assert_eq!(fields.day_of_month, vec![1, 15]);
        assert_eq!(fields.month, vec![1]);
        assert_eq!(fields.day_of_week, (0..=6).collect::<Vec<u32>>());
    }

    #[test]
    fn accepts_the_sunday_alias_and_rejects_everything_else() {
        // 7 is the Sunday alias, both bare and as a range endpoint.
        assert_eq!(
            parse_cron_expression("0 0 * * 7").unwrap().day_of_week,
            vec![0]
        );
        assert_eq!(
            parse_cron_expression("0 0 * * 5-7").unwrap().day_of_week,
            vec![0, 5, 6]
        );
        for bad in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "0 0 0 1 *",
            "0 0 1 13 *",
            "L * * * *",
            "* * * * MON",
            "5-1 * * * *",
            "*/0 * * * *",
            "1,,2 * * * *",
            "* * * * 8",
            "*/x * * * *",
            "1-2-3 * * * *",
        ] {
            assert!(parse_cron_expression(bad).is_none(), "accepted {bad:?}");
        }
    }

    #[test]
    fn a_range_endpoint_uses_the_dow_alias_maximum() {
        // `hi > effMax` with effMax 7, so 0-7 is legal and expands to all days.
        let all = parse_cron_expression("0 0 * * 0-7").unwrap().day_of_week;
        assert_eq!(all, vec![0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn next_run_is_strictly_after_and_minute_aligned() {
        let from = millis(2026, 3, 5, 9, 7);
        let next = next_cron_run_ms("*/5 * * * *", from, UTC).unwrap();
        assert!(next > from);
        assert_eq!(next % MINUTE_MS, 0);
        assert_eq!(next, millis(2026, 3, 5, 9, 10));
        // Exactly on a match still advances, never returns `from`.
        let on_match = millis(2026, 3, 5, 9, 10);
        assert_eq!(
            next_cron_run_ms("*/5 * * * *", on_match, UTC),
            Some(millis(2026, 3, 5, 9, 15))
        );
    }

    #[test]
    fn day_of_month_and_day_of_week_or_when_both_constrained() {
        // 13th OR Friday, March 2026. Both fields constrained ⇒ OR, so the first
        // Friday (the 6th) wins over the 13th; probe
        // `.scratch-cronfix/probe/dow-oracle.ts` (TZ=UTC, legacy code):
        // "0 0 13 * 5" from 03-01 → 2026-03-06, from 03-06 → 2026-03-13,
        // from 03-13 → 2026-03-20.
        let from = millis(2026, 3, 1, 0, 0);
        assert_eq!(
            next_cron_run_ms("0 0 13 * 5", from, UTC),
            Some(millis(2026, 3, 6, 0, 0))
        );
        assert_eq!(
            next_cron_run_ms("0 0 13 * 5", millis(2026, 3, 6, 0, 0), UTC),
            Some(millis(2026, 3, 13, 0, 0))
        );
        assert_eq!(
            next_cron_run_ms("0 0 13 * 5", millis(2026, 3, 13, 0, 0), UTC),
            Some(millis(2026, 3, 20, 0, 0))
        );
        // One field wildcarded ⇒ the other alone decides (AND with nothing).
        assert_eq!(
            next_cron_run_ms("0 0 13 * *", from, UTC),
            Some(millis(2026, 3, 13, 0, 0))
        );
        assert_eq!(
            next_cron_run_ms("0 0 * * 1", from, UTC),
            Some(millis(2026, 3, 2, 0, 0))
        );
    }

    #[test]
    fn a_pinned_date_that_passed_wraps_to_next_year() {
        let from = millis(2026, 10, 12, 0, 0);
        assert_eq!(
            next_cron_run_ms("30 14 28 2 *", from, UTC),
            Some(millis(2027, 2, 28, 14, 30))
        );
        // Feb 30 matches no calendar date at all.
        assert_eq!(next_cron_run_ms("0 0 30 2 *", from, UTC), None);
    }

    #[test]
    fn cron_to_human_covers_the_documented_patterns_and_nothing_else() {
        // Values measured from the real cronToHuman:
        // .tmp-vim-probe/cron-store-oracle.json → `humans`.
        for (cron, expected) in [
            ("*/5 * * * *", "Every 5 minutes"),
            ("*/2 * * * *", "Every 2 minutes"),
            ("0 * * * *", "Every hour"),
            ("7 * * * *", "Every hour at :07"),
            ("30 14 * * *", "Every day at 2:30 PM"),
            ("57 8 * * 3", "Every Wednesday at 8:57 AM"),
            ("0 9 * * 1-5", "Weekdays at 9:00 AM"),
            ("0 9 * * 7", "Every Sunday at 9:00 AM"),
            ("0 9 * * *", "Every day at 9:00 AM"),
            // Not a pattern, so the raw string: `* * * * *` has no `*/N` minute,
            // and a pinned dom/month falls through every branch.
            ("* * * * *", "* * * * *"),
            ("15 6 3 4 *", "15 6 3 4 *"),
            ("bogus", "bogus"),
        ] {
            assert_eq!(cron_to_human(cron), expected, "cron {cron:?}");
        }
        // Midnight is 12 AM, noon is 12 PM, and the hour is not zero-padded.
        assert_eq!(cron_to_human("0 0 * * *"), "Every day at 12:00 AM");
        assert_eq!(cron_to_human("0 12 * * *"), "Every day at 12:00 PM");
        assert_eq!(cron_to_human("5 9 * * *"), "Every day at 9:05 AM");
    }

    // --- store layout ---

    #[test]
    fn a_missing_store_reads_as_missing_not_corrupt() {
        let (_root, store) = dir();
        assert_eq!(store.read(), CronRead::Missing);
        assert!(store.list_all().unwrap().is_empty());
        assert!(!store.has_tasks());
    }

    #[test]
    fn the_written_file_is_legacy_bytes_key_order_and_all() {
        let (_root, store) = dir();
        store
            .write(&[
                CronTask {
                    id: "deadbeef".into(),
                    cron: "*/5 * * * *".into(),
                    prompt: "hi".into(),
                    created_at: 1_700_000_000_000,
                    last_fired_at: None,
                    recurring: true,
                    permanent: false,
                    durable: Some(true),
                    agent_id: Some("ghost".into()),
                },
                CronTask {
                    id: "cafebabe".into(),
                    cron: "30 14 28 2 *".into(),
                    prompt: "once".into(),
                    created_at: 1_700_000_000_001,
                    last_fired_at: Some(1_700_000_000_002),
                    recurring: false,
                    permanent: true,
                    durable: Some(false),
                    agent_id: None,
                },
            ])
            .unwrap();
        let text = fs::read_to_string(store.path()).unwrap();
        // Compared against the oracle's `written_bytes` shape: 2-space indent,
        // one trailing newline, `durable`/`agentId` stripped, `recurring` only
        // when true, `lastFiredAt`/`permanent` only when set.
        assert_eq!(
            text,
            "{\n  \"tasks\": [\n    {\n      \"id\": \"deadbeef\",\n      \"cron\": \"*/5 * * * *\",\n      \"prompt\": \"hi\",\n      \"createdAt\": 1700000000000,\n      \"recurring\": true\n    },\n    {\n      \"id\": \"cafebabe\",\n      \"cron\": \"30 14 28 2 *\",\n      \"prompt\": \"once\",\n      \"createdAt\": 1700000000001,\n      \"lastFiredAt\": 1700000000002,\n      \"permanent\": true\n    }\n  ]\n}\n"
        );
        // …and it reads back unchanged, with no `durable` on either.
        let CronRead::Ok { tasks, skipped } = store.read() else {
            panic!("the file we just wrote must read back clean");
        };
        assert_eq!(skipped, 0);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].recurring, true);
        assert_eq!(tasks[0].durable, None);
        assert_eq!(tasks[0].agent_id, None);
        assert_eq!(tasks[1].last_fired_at, Some(1_700_000_000_002));
        assert_eq!(tasks[1].permanent, true);
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_atomic_rewrite_preserves_the_previous_store() {
        let (_root, store) = dir();
        store
            .write(&[task("deadbeef", "0 9 * * *", 1_700_000_000_000, false)])
            .unwrap();
        let original = fs::read(store.path()).unwrap();
        let permissions = fs::metadata(store.path()).unwrap().permissions();
        let mut read_only = permissions.clone();
        read_only.set_readonly(true);
        fs::set_permissions(store.path(), read_only).unwrap();

        let error = store.write(&[]).unwrap_err();
        assert!(
            format!("{error:#}").contains("could not commit"),
            "the error must identify the failed atomic commit: {error:#}"
        );
        assert_eq!(fs::read(store.path()).unwrap(), original);

        fs::set_permissions(store.path(), permissions).unwrap();
    }

    #[test]
    fn concurrent_durable_writers_preserve_every_update() {
        const WRITERS: usize = 8;

        let root = tempfile::tempdir().unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(WRITERS));
        let handles = (0..WRITERS)
            .map(|index| {
                let path = root.path().to_path_buf();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let mut store = CronStore::for_root(&path);
                    barrier.wait();
                    store
                        .add(
                            "*/5 * * * *",
                            &format!("writer-{index}"),
                            true,
                            true,
                            None,
                            1_700_000_000_000 + index as i64,
                        )
                        .unwrap();
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            handle.join().unwrap();
        }

        let store = CronStore::for_root(root.path());
        assert_eq!(
            store.list_all().unwrap().len(),
            WRITERS,
            "no writer may overwrite another writer's durable task"
        );
        assert!(
            !store.lock_path().exists(),
            "the short-lived mutation lock must be released"
        );
    }

    #[test]
    fn a_live_store_lock_fails_clearly_within_the_budget() {
        let (_root, store) = dir();
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        let payload = crate::session::FileLockPayload::current().encode();
        fs::write(store.lock_path(), &payload).unwrap();

        let error = CronFileLock::acquire_within(store.lock_path(), Duration::from_millis(40))
            .expect_err("a live holder must not be stolen");
        assert!(
            error.to_string().contains("could not lock cron store"),
            "{error:#}"
        );
        assert_eq!(
            fs::read_to_string(store.lock_path()).unwrap(),
            payload,
            "the failed waiter must leave the live holder's lock untouched"
        );
        fs::remove_file(store.lock_path()).unwrap();
        assert_eq!(
            store.list_all().unwrap().len(),
            0,
            "the temp root starts empty"
        );
    }

    fn dead_owner_payload() -> crate::session::FileLockPayload {
        crate::session::FileLockPayload {
            pid: u32::MAX - 1,
            identity: None,
            taken_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            nonce: Some("dead-owner".to_owned()),
        }
    }

    #[test]
    fn only_one_live_scheduler_can_own_and_fire_file_backed_jobs() {
        let (root, mut store) = dir();
        let created = millis(2026, 3, 5, 8, 0);
        store
            .add("0 9 * * *", "owner only", false, true, None, created)
            .unwrap();
        let mut owner = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        let mut rival = CronScheduler::new(CronStore::for_root(root.path()))
            .with_zone(UTC)
            .with_jitter(no_jitter());
        owner.reload().unwrap();
        rival.reload().unwrap();

        assert!(owner.try_set_owner(true).unwrap());
        assert!(
            !rival
                .try_set_owner_within(true, Duration::from_millis(40))
                .unwrap(),
            "a live owner must not be stolen"
        );
        assert!(!rival.is_owner());

        let due = millis(2026, 3, 5, 9, 0);
        assert_eq!(owner.tick(due).unwrap().fired.len(), 1);
        assert!(
            rival.tick(due).unwrap().fired.is_empty(),
            "the non-owner must not fire the same file-backed task"
        );
    }

    #[test]
    fn a_lease_left_by_a_dead_owner_is_reclaimed() {
        let (_root, store) = dir();
        fs::create_dir_all(store.owner_lease_path().parent().unwrap()).unwrap();
        let stale = dead_owner_payload();
        fs::write(store.owner_lease_path(), stale.encode()).unwrap();

        let mut scheduler = CronScheduler::new(store).with_zone(UTC);
        assert!(scheduler.try_set_owner(true).unwrap());
        assert!(scheduler.is_owner());
        assert_ne!(
            fs::read_to_string(scheduler.store().owner_lease_path()).unwrap(),
            stale.encode(),
            "the dead owner's payload must be replaced by the live holder"
        );
    }

    #[test]
    fn a_lost_owner_lease_fails_closed_until_another_owner_acquires_it() {
        let (root, mut store) = dir();
        let created = millis(2026, 3, 5, 8, 0);
        store
            .add("0 9 * * *", "handoff", false, true, None, created)
            .unwrap();
        let mut owner = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        owner.reload().unwrap();
        assert!(owner.try_set_owner(true).unwrap());

        fs::remove_file(owner.store().owner_lease_path()).unwrap();
        let due = millis(2026, 3, 5, 9, 0);
        assert!(
            owner.tick(due).unwrap().fired.is_empty(),
            "a scheduler that lost its lease must fail closed"
        );
        assert!(!owner.is_owner());

        let mut replacement = CronScheduler::new(CronStore::for_root(root.path()))
            .with_zone(UTC)
            .with_jitter(no_jitter());
        replacement.reload().unwrap();
        assert!(replacement.try_set_owner(true).unwrap());
        assert_eq!(replacement.tick(due).unwrap().fired.len(), 1);
    }

    #[test]
    fn concurrent_owner_candidates_elect_exactly_one_live_owner() {
        const CANDIDATES: usize = 6;
        let root = tempfile::tempdir().unwrap();
        let start = Arc::new(std::sync::Barrier::new(CANDIDATES));
        let finish = Arc::new(std::sync::Barrier::new(CANDIDATES));
        let handles = (0..CANDIDATES)
            .map(|_| {
                let root = root.path().to_path_buf();
                let start = Arc::clone(&start);
                let finish = Arc::clone(&finish);
                thread::spawn(move || {
                    let mut scheduler = CronScheduler::new(CronStore::for_root(&root));
                    start.wait();
                    let owned = scheduler
                        .try_set_owner_within(true, Duration::from_millis(200))
                        .unwrap_or(false);
                    finish.wait();
                    owned
                })
            })
            .collect::<Vec<_>>();
        let owners = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(|owned| *owned)
            .count();
        assert_eq!(owners, 1, "only one live candidate may acquire the lease");
        assert!(
            !CronStore::for_root(root.path()).owner_lease_path().exists(),
            "the last owner must release its lease when dropped"
        );
    }

    const CRON_OWNER_CHILD_ROOT: &str = "CODENESS_TEST_CRON_OWNER_ROOT";
    const CRON_OWNER_CHILD_RESULT: &str = "CODENESS_TEST_CRON_OWNER_RESULT";
    const CRON_OWNER_CHILD_RELEASE: &str = "CODENESS_TEST_CRON_OWNER_RELEASE";
    const CRON_OWNER_CHILD_HOLD: &str = "CODENESS_TEST_CRON_OWNER_HOLD";
    const CRON_OWNER_CHILD_BUDGET_MS: &str = "CODENESS_TEST_CRON_OWNER_BUDGET_MS";

    fn spawn_owner_child(
        root: &Path,
        result: &Path,
        release: &Path,
        hold: bool,
        budget_ms: u64,
    ) -> std::process::Child {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--nocapture", "cron_owner_process_helper"])
            .env(CRON_OWNER_CHILD_ROOT, root)
            .env(CRON_OWNER_CHILD_RESULT, result)
            .env(CRON_OWNER_CHILD_RELEASE, release)
            .env(CRON_OWNER_CHILD_HOLD, if hold { "1" } else { "0" })
            .env(CRON_OWNER_CHILD_BUDGET_MS, budget_ms.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .unwrap()
    }

    fn wait_for_owner_result(child: &mut std::process::Child, result: &Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if result.exists() {
                return fs::read_to_string(result).unwrap().trim().to_owned();
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("cron owner helper exited before reporting ownership: {status}");
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("timed out waiting for {}", result.display());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "child process body for the cross-process owner-lease test"]
    fn cron_owner_process_helper() {
        let Some(root) = std::env::var_os(CRON_OWNER_CHILD_ROOT) else {
            return;
        };
        let result = std::env::var_os(CRON_OWNER_CHILD_RESULT).unwrap();
        let release = std::env::var_os(CRON_OWNER_CHILD_RELEASE).unwrap();
        let hold = std::env::var(CRON_OWNER_CHILD_HOLD).as_deref() == Ok("1");
        let budget_ms = std::env::var(CRON_OWNER_CHILD_BUDGET_MS)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(1_000);

        let mut scheduler = CronScheduler::new(CronStore::for_root(Path::new(&root)));
        let owned = scheduler
            .try_set_owner_within(true, Duration::from_millis(budget_ms))
            .unwrap_or(false);
        fs::write(&result, if owned { "1" } else { "0" }).unwrap();
        if owned && hold {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !Path::new(&release).exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn owner_lease_excludes_another_process_and_releases_on_step_down() {
        let root = tempfile::tempdir().unwrap();
        let release = root.path().join("release");
        let holder_result = root.path().join("holder.result");
        let rival_result = root.path().join("rival.result");
        let successor_result = root.path().join("successor.result");

        let mut holder = spawn_owner_child(root.path(), &holder_result, &release, true, 1_000);
        assert_eq!(
            wait_for_owner_result(&mut holder, &holder_result),
            "1",
            "the first live process must acquire the lease"
        );

        let mut rival = spawn_owner_child(root.path(), &rival_result, &release, false, 100);
        assert_eq!(
            wait_for_owner_result(&mut rival, &rival_result),
            "0",
            "a second process must not acquire while the first is alive"
        );
        rival.wait().unwrap();

        fs::write(&release, "release").unwrap();
        holder.wait().unwrap();

        let mut successor =
            spawn_owner_child(root.path(), &successor_result, &release, false, 1_000);
        assert_eq!(
            wait_for_owner_result(&mut successor, &successor_result),
            "1",
            "the lease must be acquirable after the owner steps down"
        );
        successor.wait().unwrap();
    }

    #[test]
    fn an_empty_task_list_keeps_the_file() {
        let (_root, store) = dir();
        store.write(&[]).unwrap();
        assert_eq!(
            fs::read_to_string(store.path()).unwrap(),
            "{\n  \"tasks\": []\n}\n"
        );
        assert!(
            store.path().exists(),
            "not deleted, so a watcher sees the change"
        );
        assert!(!store.has_tasks());
    }

    #[test]
    fn a_bad_entry_is_dropped_without_blocking_the_file() {
        let (_root, store) = dir();
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        fs::write(
            store.path(),
            "{\"tasks\":[{\"id\":\"good\",\"cron\":\"0 9 * * *\",\"prompt\":\"p\",\"createdAt\":1},\
             null,{\"id\":1,\"cron\":\"0 9 * * *\",\"prompt\":\"p\",\"createdAt\":1},\
             {\"id\":\"badcron\",\"cron\":\"nonsense\",\"prompt\":\"p\",\"createdAt\":1}]}",
        )
        .unwrap();
        let CronRead::Ok { tasks, skipped } = store.read() else {
            panic!("a partly-bad file is still readable");
        };
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, "good");
        assert_eq!(skipped, 3);
    }

    #[test]
    fn a_corrupt_store_is_reported_and_the_tools_refuse() {
        // Probe (`cron-store-oracle.json`) shows legacy answers [] to all four;
        // this port distinguishes them so "No scheduled jobs." is never a lie.
        for (label, body) in [
            ("bad JSON", "{ this is not json"),
            ("empty", ""),
            ("array root", "[1,2,3]"),
            ("tasks not an array", "{\"tasks\": \"nope\"}"),
            ("no tasks key", "{\"jobz\": []}"),
            ("null root", "null"),
        ] {
            let (_root, store) = dir();
            fs::create_dir_all(store.path().parent().unwrap()).unwrap();
            fs::write(store.path(), body).unwrap();
            assert!(
                matches!(store.read(), CronRead::Corrupt(_)),
                "{label} must read as Corrupt"
            );
            let error = store.list_all().unwrap_err().to_string();
            assert!(error.contains("is corrupted"), "{label}: {error}");
            assert!(error.contains(CRON_FILE_NAME), "{label}: {error}");
            // Every tool refuses rather than reporting an empty schedule.
            let error = list(&store).unwrap_err().to_string();
            assert!(error.contains("is corrupted"), "{label}: {error}");
            let error = delete(&mut store.clone(), &json!({"id": "x"}), None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("is corrupted"), "{label}: {error}");
        }
    }

    #[test]
    fn a_corrupt_store_blocks_create_rather_than_applying_blindly() {
        let (_root, mut store) = dir();
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        fs::write(store.path(), "garbage").unwrap();
        let error = create(
            &mut store,
            &json!({"cron": "0 9 * * *", "prompt": "p", "durable": true}),
            &context(1_700_000_000_000),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("is corrupted"), "{error}");
        // The store was not overwritten on the way out.
        assert_eq!(fs::read_to_string(store.path()).unwrap(), "garbage");
    }

    // --- behaviour ---

    #[test]
    fn create_defaults_to_recurring_session_only_and_reports_it() {
        let (_root, mut store) = dir();
        let outcome = create(
            &mut store,
            &json!({"cron": "*/5 * * * *", "prompt": "check the deploy"}),
            &context(millis(2026, 3, 5, 9, 7)),
        )
        .unwrap();
        assert!(outcome.recurring);
        assert!(!outcome.durable);
        assert_eq!(outcome.human_schedule, "Every 5 minutes");
        assert_eq!(outcome.id.len(), 8);
        assert!(outcome.message.starts_with(&format!(
            "Scheduled recurring job {} (Every 5 minutes). ",
            outcome.id
        )));
        assert!(outcome.message.contains("Session-only (not written to disk, dies when Claude exits). Auto-expires after 7 days. Use CronDelete to cancel sooner."));
        assert_eq!(outcome.to_json()["durable"], json!(false));
        // Session-only ⇒ nothing on disk, and the store still holds it.
        assert!(!store.path().exists());
        assert_eq!(store.session_task_ids(), vec![outcome.id.clone()]);
        assert_eq!(store.list_all().unwrap().len(), 1);
    }

    #[test]
    fn a_one_shot_is_labelled_as_such() {
        let (_root, mut store) = dir();
        let outcome = create(
            &mut store,
            &json!({"cron": "30 14 28 2 *", "prompt": "p", "recurring": false}),
            &context(millis(2026, 3, 5, 9, 7)),
        )
        .unwrap();
        assert!(!outcome.recurring);
        assert!(outcome.message.starts_with("Scheduled one-shot task "));
        assert!(
            outcome
                .message
                .ends_with("It will fire once then auto-delete.")
        );
        let jobs = list_scoped(&store, None).unwrap().jobs;
        assert_eq!(jobs[0].get("recurring"), None, "only emitted when true");
        assert_eq!(jobs[0]["durable"], json!(false), "merged session task");
        assert_eq!(jobs[0]["humanSchedule"], "30 14 28 2 *");
    }

    #[test]
    fn quoted_boolean_strings_are_coerced_like_semantic_boolean() {
        let (_root, mut store) = dir();
        let outcome = create(
            &mut store,
            &json!({"cron": "0 9 * * *", "prompt": "p", "recurring": "false", "durable": "false"}),
            &context(millis(2026, 3, 5, 9, 7)),
        )
        .unwrap();
        assert!(!outcome.recurring, "\"false\" must not become true");
        assert!(!outcome.durable);
        // A quoted "true" does read as true.
        let (_root2, mut store2) = dir();
        let outcome = create(
            &mut store2,
            &json!({"cron": "0 9 * * *", "prompt": "p", "recurring": "true"}),
            &context(millis(2026, 3, 5, 9, 7)),
        )
        .unwrap();
        assert!(outcome.recurring);
        // Anything else is a type error, not a coercion.
        assert!(
            create(
                &mut store2,
                &json!({"cron": "0 9 * * *", "prompt": "p", "recurring": "yes"}),
                &context(0)
            )
            .is_err()
        );
    }

    #[test]
    fn durable_writes_the_file_and_survives_a_fresh_store() {
        let (root, mut store) = dir();
        let outcome = create(
            &mut store,
            &json!({"cron": "0 9 * * *", "prompt": "keep going", "durable": true}),
            &context(1_700_000_000_000),
        )
        .unwrap();
        assert!(outcome.durable);
        assert!(
            outcome
                .message
                .contains(&format!("Persisted to {CRON_CONFIG_DIR}/{CRON_FILE_NAME}"))
        );
        assert_eq!(store.session_task_ids(), Vec::<String>::new());
        let reopened = CronStore::for_root(root.path());
        let tasks = reopened.list_all().unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, outcome.id);
        assert_eq!(tasks[0].durable, None, "file tasks are durable by omission");
        // …and `durable` is not stamped on a file-backed row's list entry.
        assert_eq!(
            list_scoped(&reopened, None).unwrap().jobs[0].get("durable"),
            None
        );
    }

    #[test]
    fn the_durable_kill_switch_forces_session_only_without_a_schema_error() {
        let (_root, mut store) = dir();
        let mut context = context(millis(2026, 3, 5, 9, 7));
        context.durable_enabled = false;
        let outcome = create(
            &mut store,
            &json!({"cron": "0 9 * * *", "prompt": "p", "durable": true}),
            &context,
        )
        .unwrap();
        assert!(!outcome.durable);
        assert!(!store.path().exists());
        assert!(outcome.message.contains("Session-only"));
    }

    #[test]
    fn validation_rejects_in_legacy_message_order() {
        let (_root, mut store) = dir();
        let now = millis(2026, 3, 5, 9, 7);
        let mut error = |input: Value| {
            create(&mut store, &input, &context(now))
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            error(json!({"cron": "nope", "prompt": "p"})),
            "Invalid cron expression 'nope'. Expected 5 fields: M H DoM Mon DoW."
        );
        // Valid syntax, no matching calendar date within 366 days.
        assert_eq!(
            error(json!({"cron": "0 0 30 2 *", "prompt": "p"})),
            "Cron expression '0 0 30 2 *' does not match any calendar date in the next year."
        );
        assert_eq!(
            error(json!({"cron": "0 9 * * *", "prompt": "p", "durable": true, "agent_id_ish": 1})),
            "tool input must contain only cron, prompt, recurring, durable"
        );
        assert!(error(json!({"cron": "0 9 * * *"})).contains("prompt"));
    }

    #[test]
    fn a_teammate_may_not_create_a_durable_cron() {
        let (_root, mut store) = dir();
        let mut context = context(millis(2026, 3, 5, 9, 7));
        context.agent_id = Some("agent-2".to_owned());
        assert_eq!(
            create(
                &mut store,
                &json!({"cron": "0 9 * * *", "prompt": "p", "durable": true}),
                &context
            )
            .unwrap_err()
            .to_string(),
            "durable crons are not supported for teammates (teammates do not persist across sessions)"
        );
        // Session-only is still fine, and it carries the agentId.
        let outcome = create(
            &mut store,
            &json!({"cron": "0 9 * * *", "prompt": "p"}),
            &context,
        )
        .unwrap();
        let tasks = store.list_all().unwrap();
        assert_eq!(tasks[0].agent_id.as_deref(), Some("agent-2"));
        assert!(!store.path().exists());
        assert_eq!(outcome.recurring, true);
    }

    #[test]
    fn the_job_cap_counts_session_and_file_tasks_together() {
        let (_root, mut store) = dir();
        let now = millis(2026, 3, 5, 9, 7);
        for index in 0..MAX_JOBS {
            store
                .add("0 9 * * *", &format!("p{index}"), true, false, None, now)
                .unwrap();
        }
        assert_eq!(store.list_all().unwrap().len(), MAX_JOBS);
        assert_eq!(
            create(
                &mut store,
                &json!({"cron": "0 9 * * *", "prompt": "one too many"}),
                &context(now)
            )
            .unwrap_err()
            .to_string(),
            "Too many scheduled jobs (max 50). Cancel one first."
        );
    }

    #[test]
    fn list_renders_one_line_per_job_in_legacy_format() {
        let (_root, mut store) = dir();
        let now = millis(2026, 3, 5, 9, 7);
        store
            .write(&[CronTask {
                id: "aaaa1111".into(),
                cron: "0 9 * * *".into(),
                prompt: "durable job".into(),
                created_at: now,
                last_fired_at: None,
                recurring: true,
                permanent: false,
                durable: None,
                agent_id: None,
            }])
            .unwrap();
        store
            .add("*/5 * * * *", "session job", false, false, None, now)
            .unwrap();
        let listed = list_scoped(&store, None).unwrap();
        // File rows first, then session rows — the merge order in listAllCronTasks.
        assert_eq!(
            listed.message,
            "aaaa1111 \u{2014} Every day at 9:00 AM (recurring): durable job\n\
             bbbb0000 \u{2014} Every 5 minutes (one-shot) [session-only]: session job"
                .replace("bbbb0000", &store.list_all().unwrap()[1].id)
        );
        assert!(listed.message.contains("[session-only]"));
        assert!(!listed.message.contains("aaaa1111 [session-only]"));
    }

    #[test]
    fn an_empty_list_is_a_sentence_not_a_blank() {
        let (_root, store) = dir();
        let listed = list_scoped(&store, None).unwrap();
        assert_eq!(listed.message, "No scheduled jobs.");
        assert_eq!(listed.jobs, Vec::<Value>::new());
        assert_eq!(listed.to_json(), json!({"jobs": []}));
    }

    #[test]
    fn a_teammate_only_sees_its_own_crons_and_the_lead_sees_all() {
        let (_root, mut store) = dir();
        let now = millis(2026, 3, 5, 9, 7);
        let mut mine = context(now);
        mine.agent_id = Some("me".to_owned());
        let mut theirs = context(now);
        theirs.agent_id = Some("other".to_owned());
        let mine_id = create(
            &mut store,
            &json!({"cron": "0 9 * * *", "prompt": "mine"}),
            &mine,
        )
        .unwrap()
        .id;
        create(
            &mut store,
            &json!({"cron": "0 9 * * *", "prompt": "theirs"}),
            &theirs,
        )
        .unwrap();
        assert_eq!(list_scoped(&store, Some("me")).unwrap().jobs.len(), 1);
        assert_eq!(
            list_scoped(&store, Some("me")).unwrap().jobs[0]["prompt"],
            "mine"
        );
        assert_eq!(list_scoped(&store, None).unwrap().jobs.len(), 2);
        assert_eq!(list_scoped(&store, Some("nobody")).unwrap().jobs.len(), 0);
        // Deletion is scoped the same way.
        assert_eq!(
            delete(&mut store.clone(), &json!({"id": mine_id}), Some("other"))
                .unwrap_err()
                .to_string(),
            format!("Cannot delete cron job '{mine_id}': owned by another agent")
        );
        assert_eq!(store.session_task_ids().len(), 2);
        let outcome = delete(&mut store, &json!({"id": mine_id}), Some("me")).unwrap();
        assert_eq!(outcome.message, format!("Cancelled job {mine_id}."));
        assert_eq!(store.session_task_ids().len(), 1);
    }

    #[test]
    fn delete_removes_from_either_store_and_rejects_an_unknown_id() {
        let (root, mut store) = dir();
        let now = millis(2026, 3, 5, 9, 7);
        let durable_id = create(
            &mut store,
            &json!({"cron": "0 9 * * *", "prompt": "p", "durable": true}),
            &context(now),
        )
        .unwrap()
        .id;
        let session_id = create(
            &mut store,
            &json!({"cron": "0 9 * * *", "prompt": "p"}),
            &context(now),
        )
        .unwrap()
        .id;

        assert_eq!(
            delete(&mut store, &json!({"id": "zzzzzzzz"}), None)
                .unwrap_err()
                .to_string(),
            "No scheduled job with id 'zzzzzzzz'"
        );
        assert!(delete(&mut store, &json!({}), None).is_err());

        // The durable row goes off disk; the session row stays.
        delete(&mut store, &json!({"id": durable_id}), None).unwrap();
        assert_eq!(
            CronStore::for_root(root.path()).list_all().unwrap().len(),
            0,
            "file rewritten without it"
        );
        assert_eq!(store.session_task_ids(), vec![session_id.clone()]);
        delete(&mut store, &json!({"id": session_id}), None).unwrap();
        assert!(store.session_task_ids().is_empty());
        assert!(list_scoped(&store, None).unwrap().message == "No scheduled jobs.");
    }

    #[test]
    fn removing_the_last_task_leaves_an_empty_file_not_a_missing_one() {
        let (root, mut store) = dir();
        let id = store
            .add("0 9 * * *", "p", true, true, None, 1_700_000_000_000)
            .unwrap();
        store.remove(&[id]).unwrap();
        let reopened = CronStore::for_root(root.path());
        assert!(reopened.path().exists());
        assert_eq!(
            fs::read_to_string(reopened.path()).unwrap(),
            "{\n  \"tasks\": []\n}\n"
        );
    }

    #[test]
    fn remove_sweeps_the_session_store_first() {
        // Legacy: if every id was in the session store, the file is never read.
        let (_root, mut store) = dir();
        let id = store.add("0 9 * * *", "p", true, false, None, 1).unwrap();
        // A session-only add never touched the file, so the store directory does
        // not exist yet; create it so the sentinel write below tests what it is
        // meant to test (the store FILE is still absent).
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        fs::write(store.path().parent().unwrap().join("sentinel"), "x").unwrap();
        assert_eq!(store.remove(&[id]).unwrap(), 1);
        assert!(!store.path().exists(), "no file touched, so none created");
        // Unknown ids are a no-op, matching removeSessionCronTasks returning 0.
        assert_eq!(store.remove(&["nope".to_owned()]).unwrap(), 0);
        assert_eq!(store.remove(&[]).unwrap(), 0);
    }

    #[test]
    fn session_state_is_shared_with_a_cloned_store() {
        let (_root, mut store) = dir();
        let id = store.add("0 9 * * *", "p", true, false, None, 1).unwrap();
        let clone = store.clone();
        assert_eq!(clone.session_task_ids(), vec![id.clone()]);
        store.remove(&[id]).unwrap();
        assert!(clone.session_task_ids().is_empty());
    }

    #[test]
    fn a_prompt_is_cut_at_its_first_newline_with_the_legacy_marker() {
        let one_line = "x".repeat(200);
        let text = format!("{}\nsecond line", "y".repeat(40));
        assert_eq!(
            // `.length` in legacy counts UTF-16 code units and `…` is one of
            // them; `&str::len()` here counts bytes and U+2026 is three, so the
            // comparison has to be on chars. Probe
            // `.scratch-cronfix/probe/dow-oracle.ts`: jsCodeUnits 41, utf8Bytes 43.
            truncate_single_line(&text, 80)
                .lines()
                .next()
                .unwrap()
                .chars()
                .count(),
            41,
            "40 y's plus the ellipsis"
        );
        assert!(truncate_single_line(&text, 80).ends_with('\u{2026}'));
        assert_eq!(truncate_single_line("short", 80), "short");
        assert_eq!(
            truncate_single_line(&one_line, 80),
            format!("{}\u{2026}", "x".repeat(79))
        );
        // A first line that would overflow the budget itself is width-cut.
        let long_first = "z".repeat(90);
        assert_eq!(
            truncate_single_line(&format!("{long_first}\ntail"), 80),
            format!("{}\u{2026}", "z".repeat(79))
        );
    }

    #[test]
    fn the_store_path_follows_the_project_root_not_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let store = CronStore::for_root(root.path());
        assert_eq!(
            store.path(),
            root.path().join(CRON_CONFIG_DIR).join(CRON_FILE_NAME)
        );
        // An explicit path (legacy's `dir` argument) is honoured too.
        let explicit = tempfile::tempdir().unwrap();
        let other = CronStore::at(explicit.path().join("elsewhere.json"));
        assert_eq!(other.path().file_name().unwrap(), "elsewhere.json");
    }

    #[test]
    fn ids_are_eight_hex_characters_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            let id = short_id();
            assert_eq!(id.len(), 8, "{id}");
            assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()), "{id}");
            assert!(seen.insert(id));
        }
    }

    #[test]
    fn id_allocation_retries_on_a_collision_and_fails_bounded() {
        let existing = vec![task("deadbeef", "0 9 * * *", 1, false)];
        let mut candidates = ["deadbeef", "cafebabe"].into_iter();
        let id = allocate_id(
            |candidate| existing.iter().any(|task| task.id == candidate),
            || candidates.next().unwrap().to_owned(),
        )
        .unwrap();
        assert_eq!(id, "cafebabe");

        let error = allocate_id(|_| true, || "deadbeef".to_owned()).unwrap_err();
        assert!(error.to_string().contains("unique scheduled-task id"));
    }

    #[test]
    fn the_input_field_table_covers_all_three_tools() {
        assert_eq!(
            input_fields(CRON_CREATE_TOOL_NAME),
            Some((&["cron", "prompt"][..], &["recurring", "durable"][..]))
        );
        assert_eq!(
            input_fields(CRON_DELETE_TOOL_NAME),
            Some((&["id"][..], &[][..]))
        );
        assert_eq!(input_fields(CRON_LIST_TOOL_NAME), Some((&[][..], &[][..])));
        assert_eq!(input_fields("Read"), None);
    }

    #[test]
    fn definitions_are_returned_in_registration_order() {
        let names: Vec<String> = definitions()
            .into_iter()
            .map(|definition| definition.name)
            .collect();
        assert_eq!(names, vec!["CronCreate", "CronDelete", "CronList"]);
    }

    // --- advertisement ---

    /// The trio is appended only when the gate says so, and only once. This is
    /// the whole of the advertisement fix: legacy's `cronTools` spread
    /// (`src/tools.ts:29-35`) is the same conditional append.
    #[test]
    fn the_trio_is_appended_only_under_its_gate_and_only_once() {
        let baseline = vec![ToolDefinition::new(
            "Read",
            "read",
            json!({"type": "object"}),
        )];

        // Gate off: the set is untouched, byte for byte.
        let mut off = baseline.clone();
        assert!(!append_advertised(&mut off, false));
        assert_eq!(off.len(), 1);
        assert_eq!(off[0].name, "Read");

        // Gate on: the three land after the existing entries, in legacy's order.
        let mut on = baseline.clone();
        assert!(append_advertised(&mut on, true));
        let names: Vec<&str> = on
            .iter()
            .map(|definition| definition.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "Read",
                CRON_CREATE_TOOL_NAME,
                CRON_DELETE_TOOL_NAME,
                CRON_LIST_TOOL_NAME
            ]
        );
        // Appending twice is a no-op: a second call finds all three present.
        assert!(!append_advertised(&mut on, true));
        assert_eq!(on.len(), 4);

        // A set that already carries one of them (the LSP push's shape) gains only
        // the missing rows.
        let mut partial = baseline.clone();
        partial.push(create_definition());
        assert!(append_advertised(&mut partial, true));
        assert_eq!(partial.len(), 4);
    }

    /// The advertised rows carry the hint legacy declares, and the copy in this
    /// module cannot drift from `mod.rs::TOOL_SEARCH_HINTS` — an appended set
    /// skips the hint-stamping loop inside
    /// `definitions_with_swarms_and_tool_search`, so a divergence here would
    /// silently make an advertised cron tool half as findable as legacy's.
    #[test]
    fn the_advertised_rows_carry_legacy_s_search_hints() {
        for (definition, expected) in [
            (
                create_definition().with_search_hint(CRON_CREATE_SEARCH_HINT),
                "schedule a recurring or one-shot prompt",
            ),
            (
                delete_definition().with_search_hint(CRON_DELETE_SEARCH_HINT),
                "cancel a scheduled cron job",
            ),
            (
                list_definition().with_search_hint(CRON_LIST_SEARCH_HINT),
                "list active cron jobs",
            ),
        ] {
            assert_eq!(definition.search_hint.as_deref(), Some(expected));
            // …and `mod.rs`'s central table agrees with the constant used here.
            assert_eq!(
                crate::tools::tool_search_hint(&definition.name),
                Some(expected),
                "{} disagrees with TOOL_SEARCH_HINTS",
                definition.name
            );
        }
        // `advertised_definitions` is exactly the hinted trio, not a fourth copy
        // that forgot the hints.
        let advertised = advertised_definitions();
        assert_eq!(advertised.len(), 3);
        assert!(advertised.iter().all(|row| row.search_hint.is_some()));
        assert_eq!(
            advertised
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                CRON_CREATE_TOOL_NAME,
                CRON_DELETE_TOOL_NAME,
                CRON_LIST_TOOL_NAME
            ]
        );
        // The search hint is not part of the wire block, so advertising it must not
        // change the JSON a provider sees.
        for row in advertised {
            assert_eq!(row.as_json().get("searchHint"), None);
        }
    }

    /// A phantom tool is the defect class `5eeb412` names
    /// (`docs/rust-parity-matrix.md`): every advertised name must also be one the
    /// executor can reach. `mod.rs::is_builtin_tool` consults `definitions()`,
    /// which never carries the trio, so this asserts the dispatcher's own table
    /// instead — the two must agree or the append advertises a name that bails
    /// "unavailable".
    #[test]
    fn every_advertised_name_is_dispatchable() {
        for definition in advertised_definitions() {
            assert!(
                input_fields(&definition.name).is_some(),
                "{} is advertised but the dispatcher has no field table for it",
                definition.name
            );
        }
        // And the reverse: no cron name is in the table without a definition.
        for name in [
            CRON_CREATE_TOOL_NAME,
            CRON_DELETE_TOOL_NAME,
            CRON_LIST_TOOL_NAME,
        ] {
            assert!(
                advertised_definitions()
                    .iter()
                    .any(|definition| definition.name == name)
            );
        }
    }

    /// Legacy declares `searchHint` on every Cron tool
    /// (`CronCreateTool.ts:58`, `CronDeleteTool.ts:37`, `CronListTool.ts:39`) and
    /// `ToolSearch` scores it. The table in `mod.rs::tool_search_hint` is keyed by
    /// name, so the definitions themselves need no hint — but the *names* must be
    /// in it, or an advertised cron tool is half as findable as legacy's.
    #[test]
    fn the_trio_is_fully_advertisable() {
        // Every definition carries a name, a non-empty description and a closed
        // object schema: the three properties `toolToAPISchema` needs, and the
        // reason a gated append cannot produce a phantom row.
        for definition in definitions() {
            assert!(
                matches!(
                    definition.name.as_str(),
                    CRON_CREATE_TOOL_NAME | CRON_DELETE_TOOL_NAME | CRON_LIST_TOOL_NAME
                ),
                "unexpected name {}",
                definition.name
            );
            assert!(
                !definition.description.trim().is_empty(),
                "{} has no prompt text",
                definition.name
            );
            // `toolToAPISchema` sends `tool.prompt()` (`src/utils/api.ts:171-176`),
            // not `description()` — pinned separately by
            // `the_advertised_description_is_prompt_not_description`. Here the
            // requirement is that it is legacy's `prompt()` for *this* session's
            // durability gate, not a paraphrase or the short `description()`:
            // `description()` is 121 bytes against the prompt's 3 000.
            let durable = durable_cron_enabled();
            let expected = match definition.name.as_str() {
                CRON_CREATE_TOOL_NAME => build_cron_create_prompt(durable),
                CRON_DELETE_TOOL_NAME => build_cron_delete_prompt(durable),
                _ => build_cron_list_prompt(durable),
            };
            assert_eq!(definition.description, expected, "{}", definition.name);
            assert!(
                definition.description.len() > 80,
                "{} advertises {} bytes, which is an abbreviation",
                definition.name,
                definition.description.len()
            );
            assert!(definition.defer_loading, "{} shouldDefer", definition.name);
            assert_eq!(
                definition.input_schema["type"], "object",
                "{} runtime schema",
                definition.name
            );
            assert_eq!(
                definition.input_schema["additionalProperties"], false,
                "{} must be a z.strictObject",
                definition.name
            );
        }
        // The dispatcher's own table covers all three, so an advertised tool is
        // also a runnable one.
        for name in [
            CRON_CREATE_TOOL_NAME,
            CRON_DELETE_TOOL_NAME,
            CRON_LIST_TOOL_NAME,
        ] {
            assert!(input_fields(name).is_some(), "{name} is not dispatchable");
        }
    }

    // --- jitter, from the oracle ---

    /// Every value below is `jitterFrac` measured in bun
    /// (`.tmp-vim-probe/cron-jitter-oracle.json` → `jitterFrac`). The interesting
    /// rows are the ones a naive `u32::from_str_radix` would get wrong:
    /// `parseInt` stops at the first non-hex character, consumes a `0x` prefix,
    /// accepts a sign, and yields `NaN` → 0 when there is no digit at all.
    #[test]
    fn jitter_frac_reproduces_javascript_parse_int() {
        for (id, expected) in [
            ("00000000", 0.0),
            ("ffffffff", 0.9999999997671694),
            ("80000000", 0.5),
            ("00000001", 2.3283064365386963e-10),
            // Stops at `z`, so this is 0x12ab, not NaN.
            ("12abzzzz", 0.000001112697646021843),
            ("zzzzzzzz", 0.0),
            ("ABCDEF12", 0.6711110514588654),
            // A negative fraction is legal and means "fire early".
            ("-1", -2.3283064365386963e-10),
            ("", 0.0),
            // The 0x prefix is consumed, so this is 0x1234567 — not NaN.
            ("0x1234567", 0.00027777766808867455),
            ("deadbeef", 0.8698386510368437),
        ] {
            let actual = jitter_frac(id);
            assert!(
                (actual - expected).abs() < 1e-12,
                "{id}: {actual} != {expected}"
            );
        }
        // Only the first eight characters count, and a longer id is truncated
        // rather than rejected.
        assert_eq!(jitter_frac("000000000000"), 0.0);
        assert_eq!(jitter_frac("ffffffff00000000"), jitter_frac("ffffffff"));
    }

    /// The `parseInt` whitespace set, measured rather than assumed.
    ///
    /// Enumerating every BMP code unit through `parseInt(s + "ff", 16)` in node
    /// 22 answers 27 that reach `255`: the 25 below plus `+` (a sign) and `0`
    /// (which makes `0ff` = 255). Rust's `char::is_whitespace` disagrees with
    /// that set at both ends, and each disagreement is a jitter value, so each
    /// one is pinned here:
    ///
    /// * U+FEFF (ZWNBSP): `parseInt` strips it, `is_whitespace()` does not.
    ///   A BOM-prefixed id used to fall to the 0 fallback and lose its jitter.
    /// * U+0085 (NEL): `is_whitespace()` strips it, `parseInt` does not, so the
    ///   id used to gain jitter it must not have.
    #[test]
    fn the_int_whitespace_set_matches_parse_int_at_its_two_edges() {
        // Both directions of the edge, from node: `parseInt("\uFEFFff", 16)`
        // is 255, `parseInt("\u008512", 16)` is NaN.
        assert_eq!(jitter_frac("\u{FEFF}ff"), 255.0 / 4_294_967_296.0);
        assert_eq!(jitter_frac("\u{0085}12"), 0.0);
        // The set's ordinary members agree in both languages; pinned so a
        // future "just use trim_start" rewrite fails here instead of in a
        // fleet-wide jitter distribution.
        for id in ["\u{0009}ff", "\u{00A0}ff", "\u{2028}ff", "\u{3000}ff"] {
            assert_eq!(jitter_frac(id), 255.0 / 4_294_967_296.0, "{id:?}");
        }
        // …and the two look-alikes that are whitespace to neither: U+180E
        // (Mongolian vowel separator, reclassified in Unicode 6.3) and U+200B
        // (zero-width space) stop the parse dead.
        for id in ["\u{180E}ff", "\u{200B}ff"] {
            assert_eq!(jitter_frac(id), 0.0, "{id:?}");
        }
    }

    #[test]
    fn recurring_jitter_is_proportional_capped_and_symmetric_in_order() {
        let from = millis(2026, 3, 5, 9, 7);
        let config = DEFAULT_CRON_JITTER_CONFIG;
        // The intermediate is pinned first, so a reader can check the arithmetic
        // against the code without re-deriving IEEE rounding. A failure of THIS
        // line means `jitter_frac` or the config moved; a failure of the
        // assertions below but not this one means the combination did.
        //
        // `frac * 0.1 * 300_000` in f64 is 29 999.99999301508 — not 30 000 — and
        // `1772701800000.0 + that` is exactly 1772701830000.0, which is why the
        // sum has to stay in f64 until the single final truncation.
        assert_eq!(
            jitter_frac("ffffffff") * config.recurring_frac * 300_000.0,
            29_999.99999301508
        );
        assert_eq!(
            (1_772_701_800_000f64 + jitter_frac("ffffffff") * 0.1 * 300_000.0) as i64,
            1_772_701_830_000
        );
        // Oracle: `*/5 * * * *` from 09:07 → 09:10 at zero fraction, 09:10:30 at
        // full (a 5-minute gap × 0.1 = 30 s of headroom), and the same 09:10:30
        // under a 60 s cap because 30 s is already under it.
        assert_eq!(
            jittered_next_cron_run_ms("*/5 * * * *", from, "00000000", UTC, config),
            Some(millis(2026, 3, 5, 9, 10))
        );
        assert_eq!(
            jittered_next_cron_run_ms("*/5 * * * *", from, "ffffffff", UTC, config),
            Some(millis(2026, 3, 5, 9, 10) + 30_000)
        );
        // Hourly from 09:07: the first match is 10:00, and a 60-minute gap × 0.1
        // = 6 min of headroom, so half the fraction lands at 10:03. The default
        // 15 min cap does not bind here.
        assert_eq!(
            jittered_next_cron_run_ms("0 * * * *", from, "80000000", UTC, config),
            Some(millis(2026, 3, 5, 10, 3))
        );
        // …and a 60 s cap does bind here.
        let capped = CronJitterConfig {
            recurring_cap_ms: 60_000,
            ..config
        };
        assert_eq!(
            jittered_next_cron_run_ms("0 * * * *", from, "ffffffff", UTC, capped),
            Some(millis(2026, 3, 5, 10, 0) + 60_000)
        );
        // A pinned *annual* date still has a second match — a year out — so it does
        // get jitter, and the gap is so large that the cap always binds. Oracle
        // (`.tmp-vim-probe/cron-jitter-oracle.json` → `jittered`): the Feb 28 row
        // is 1803825000000 at zero fraction, 1803825900000 at full (t1 + the
        // 15 min cap), 1803825060000 under a 60 s cap. An earlier version of this
        // test asserted "no jitter" here on the theory that a pinned date has no
        // second match; the oracle falsifies that, and only a cron that matches no
        // calendar date has no second match (next assertion).
        assert_eq!(
            jittered_next_cron_run_ms("30 14 28 2 *", from, "00000000", UTC, config),
            Some(millis(2027, 2, 28, 14, 30))
        );
        assert_eq!(
            jittered_next_cron_run_ms("30 14 28 2 *", from, "ffffffff", UTC, config),
            Some(millis(2027, 2, 28, 14, 30) + config.recurring_cap_ms)
        );
        assert_eq!(
            jittered_next_cron_run_ms("30 14 28 2 *", from, "ffffffff", UTC, capped),
            Some(millis(2027, 2, 28, 14, 30) + 60_000)
        );
        // An impossible date stays `None`; jitter must not invent one.
        assert_eq!(
            jittered_next_cron_run_ms("0 0 30 2 *", from, "ffffffff", UTC, config),
            None
        );
    }

    #[test]
    fn one_shot_jitter_only_moves_the_round_minutes_and_never_early_past_creation() {
        // 09:07 local, so the next `0 9 * * *` match is 09:00 *tomorrow* — the
        // oracle (`.tmp-vim-probe/cron-jitter-oracle.json` → `oneShot`) reports
        // 1772787600000 at zero fraction and 1772787510000 at full, which is
        // 2026-03-06T09:00Z minus exactly 90 s.
        let from = millis(2026, 3, 5, 9, 7);
        let config = DEFAULT_CRON_JITTER_CONFIG;
        // Same component pin as the recurring case: the lead is 89 999.9999790…
        // and `1772787600000.0 - lead` is exactly 1772787510000.0, so a 1 ms
        // difference here means the lead itself moved, not the rounding.
        let frac = jitter_frac("ffffffff");
        assert_eq!(frac, 0.9999999997671694);
        assert_eq!(
            frac * (config.one_shot_max_ms - config.one_shot_floor_ms) as f64,
            89_999.99997904524
        );
        assert_eq!(
            (1_772_787_600_000f64 - frac * 90_000.0) as i64,
            1_772_787_510_000
        );
        // 09:00 tomorrow.
        let nine_am = millis(2026, 3, 6, 9, 0);
        // 09:00 is a `%30` minute, so it gets up to 90 s of lead; at full
        // fraction that is exactly 90 s.
        assert_eq!(
            one_shot_jittered_next_cron_run_ms("0 9 * * *", from, "ffffffff", UTC, config),
            Some(nine_am - 90_000)
        );
        // …at zero fraction, on the mark.
        assert_eq!(
            one_shot_jittered_next_cron_run_ms("0 9 * * *", from, "00000000", UTC, config),
            Some(nine_am)
        );
        // 14:30 is still today (oracle: 1772721000000 / 1772720910000).
        assert_eq!(
            one_shot_jittered_next_cron_run_ms("30 14 * * *", from, "00000000", UTC, config),
            Some(millis(2026, 3, 5, 14, 30))
        );
        assert_eq!(
            one_shot_jittered_next_cron_run_ms("30 14 * * *", from, "ffffffff", UTC, config),
            Some(millis(2026, 3, 5, 14, 30) - 90_000)
        );
        // 09:05 is not a round minute, so no lead at all — a user-pinned time is
        // not nudged earlier for no reason (oracle: 1772787900000 both ways).
        for id in ["00000000", "ffffffff"] {
            assert_eq!(
                one_shot_jittered_next_cron_run_ms("5 9 * * *", from, id, UTC, config),
                Some(millis(2026, 3, 6, 9, 5)),
                "{id}"
            );
        }
        // A floor guarantees lead even for an id that hashes to zero.
        let floored = CronJitterConfig {
            one_shot_floor_ms: 30_000,
            ..config
        };
        assert_eq!(
            one_shot_jittered_next_cron_run_ms("0 9 * * *", from, "00000000", UTC, floored),
            Some(nine_am - 30_000)
        );
        // The fire never precedes creation: a task created inside its own lead
        // window clamps to `from_ms`.
        let inside = millis(2026, 3, 5, 8, 59) + 30_000;
        assert_eq!(
            one_shot_jittered_next_cron_run_ms("0 9 * * *", inside, "ffffffff", UTC, config),
            Some(inside)
        );
    }

    #[test]
    fn the_jitter_config_defaults_are_legacy_s() {
        // `cronTasks.ts:348-355`, and `DEFAULT_MAX_AGE_DAYS` is derived from the
        // max-age row so the two cannot drift.
        assert_eq!(DEFAULT_CRON_JITTER_CONFIG.recurring_frac, 0.1);
        assert_eq!(DEFAULT_CRON_JITTER_CONFIG.recurring_cap_ms, 900_000);
        assert_eq!(DEFAULT_CRON_JITTER_CONFIG.one_shot_max_ms, 90_000);
        assert_eq!(DEFAULT_CRON_JITTER_CONFIG.one_shot_floor_ms, 0);
        assert_eq!(DEFAULT_CRON_JITTER_CONFIG.one_shot_minute_mod, 30);
        assert_eq!(DEFAULT_CRON_JITTER_CONFIG.recurring_max_age_ms, 604_800_000);
        assert_eq!(
            DEFAULT_CRON_JITTER_CONFIG.recurring_max_age_ms / 86_400_000,
            7
        );
        assert_eq!(
            DEFAULT_CRON_JITTER_CONFIG.recurring_max_age_ms / 86_400_000,
            DEFAULT_MAX_AGE_DAYS as i64
        );
    }

    // --- missed tasks ---

    #[test]
    fn missed_detection_anchors_on_created_at_and_keeps_recurring() {
        // Oracle: `["past","recurring-past"]` — the future task has not missed,
        // the unparseable cron cannot be missed, and a *recurring* task whose
        // window passed is still reported (the caller filters one-shots only).
        let tasks = vec![
            CronTask {
                id: "past".into(),
                cron: "0 9 * * *".into(),
                prompt: "p".into(),
                created_at: millis(2026, 3, 1, 9, 7),
                last_fired_at: None,
                recurring: false,
                permanent: false,
                durable: None,
                agent_id: None,
            },
            CronTask {
                id: "future".into(),
                cron: "0 9 * * *".into(),
                prompt: "p".into(),
                created_at: millis(2026, 3, 10, 9, 7),
                last_fired_at: None,
                recurring: false,
                permanent: false,
                durable: None,
                agent_id: None,
            },
            CronTask {
                id: "recurring-past".into(),
                cron: "0 9 * * *".into(),
                prompt: "p".into(),
                created_at: millis(2026, 3, 1, 9, 7),
                last_fired_at: None,
                recurring: true,
                permanent: false,
                durable: None,
                agent_id: None,
            },
            CronTask {
                id: "bad-cron".into(),
                cron: "nope".into(),
                prompt: "p".into(),
                created_at: millis(2026, 3, 1, 9, 7),
                last_fired_at: None,
                recurring: false,
                permanent: false,
                durable: None,
                agent_id: None,
            },
        ];
        let missed: Vec<String> = find_missed_tasks(&tasks, millis(2026, 3, 6, 0, 0), UTC)
            .into_iter()
            .map(|task| task.id)
            .collect();
        assert_eq!(missed, vec!["past", "recurring-past"]);
    }

    #[test]
    fn the_missed_notification_fences_with_one_more_backtick_than_the_prompt() {
        // Byte-for-byte against `.tmp-vim-probe/cron-jitter-oracle.json` →
        // `missedNotification`. The second prompt contains a ``` run, so its
        // fence has to be five backticks or it would close early and un-wrap the
        // rest of the prompt.
        let created = millis(2026, 3, 1, 9, 7);
        let notification = build_missed_task_notification(
            &[
                CronTask {
                    id: "one".into(),
                    cron: "0 9 * * *".into(),
                    prompt: "run the smoke test".into(),
                    created_at: created,
                    last_fired_at: None,
                    recurring: false,
                    permanent: false,
                    durable: None,
                    agent_id: None,
                },
                CronTask {
                    id: "two".into(),
                    cron: "*/5 * * * *".into(),
                    prompt: "a ``` fenced\nbody with ```` four".into(),
                    created_at: created,
                    last_fired_at: None,
                    recurring: false,
                    permanent: false,
                    durable: None,
                    agent_id: None,
                },
            ],
            UTC,
        );
        assert_eq!(
            notification,
            "The following one-shot scheduled tasks were missed while Claude was not running. \
             They have already been removed from .codeness/scheduled_tasks.json.\n\n\
             Do NOT execute these prompts yet. First use the AskUserQuestion tool to ask whether to run each one now. \
             Only execute if the user confirms.\n\n\
             [Every day at 9:00 AM, created 2026/3/1 09:07:00]\n```\nrun the smoke test\n```\n\n\
             [Every 5 minutes, created 2026/3/1 09:07:00]\n`````\na ``` fenced\nbody with ```` four\n`````"
        );
        // Singular wording for one task.
        let single = build_missed_task_notification(
            &[CronTask {
                id: "one".into(),
                cron: "0 9 * * *".into(),
                prompt: "p".into(),
                created_at: created,
                last_fired_at: None,
                recurring: false,
                permanent: false,
                durable: None,
                agent_id: None,
            }],
            UTC,
        );
        assert!(single.contains("task was missed"));
        assert!(single.contains("It has already been removed"));
        assert!(single.contains("Do NOT execute this prompt yet"));
        assert!(single.contains("whether to run it now"));
    }

    #[test]
    fn a_recurring_task_ages_out_on_schedule_but_a_permanent_one_never_does() {
        let config = DEFAULT_CRON_JITTER_CONFIG;
        let task = |recurring: bool, permanent: bool, created_at: i64| CronTask {
            id: "x".into(),
            cron: "0 9 * * *".into(),
            prompt: "p".into(),
            created_at,
            last_fired_at: None,
            recurring,
            permanent,
            durable: None,
            agent_id: None,
        };
        let now = millis(2026, 3, 8, 9, 0);
        let seven_days_ago = millis(2026, 3, 1, 9, 0);
        assert!(is_recurring_task_aged(
            &task(true, false, seven_days_ago),
            now,
            config.recurring_max_age_ms
        ));
        // `permanent` is the assistant-mode escape hatch.
        assert!(!is_recurring_task_aged(
            &task(true, true, seven_days_ago),
            now,
            config.recurring_max_age_ms
        ));
        // Only recurring tasks age; a one-shot is removed by firing instead.
        assert!(!is_recurring_task_aged(
            &task(false, false, seven_days_ago),
            now,
            config.recurring_max_age_ms
        ));
        // The boundary is `>=`, and a younger task is not aged.
        assert!(is_recurring_task_aged(
            &task(true, false, now - config.recurring_max_age_ms),
            now,
            config.recurring_max_age_ms
        ));
        assert!(!is_recurring_task_aged(
            &task(true, false, now - config.recurring_max_age_ms + 1),
            now,
            config.recurring_max_age_ms
        ));
        // `0` means unlimited.
        assert!(!is_recurring_task_aged(&task(true, false, 0), now, 0));
    }

    // --- lastFiredAt write-back ---

    #[test]
    fn mark_fired_stamps_only_the_named_file_tasks_and_skips_the_session_store() {
        let (root, mut store) = dir();
        let now = 1_700_000_000_000;
        let durable_one = store.add("0 9 * * *", "a", true, true, None, now).unwrap();
        store.add("0 9 * * *", "b", true, true, None, now).unwrap();
        let session = store.add("0 9 * * *", "s", true, false, None, now).unwrap();

        assert!(
            store
                .mark_fired(std::slice::from_ref(&durable_one), now + 5)
                .unwrap()
        );
        let reopened = CronStore::for_root(root.path());
        let tasks = reopened.list_all().unwrap();
        assert_eq!(tasks[0].last_fired_at, Some(now + 5));
        assert_eq!(tasks[1].last_fired_at, None, "only the named id is stamped");
        // Session tasks are process-local; their fire time is never persisted,
        // and the session copy itself is untouched by the write-back.
        let session_task = store
            .session_tasks()
            .into_iter()
            .find(|task| task.id == session)
            .unwrap();
        assert_eq!(session_task.last_fired_at, None);
        // No id matched → no write, and the answer says so.
        assert!(!store.mark_fired(&["nope".to_owned()], now).unwrap());
        assert!(!store.mark_fired(&[], now).unwrap());
        // A corrupt store still fails closed rather than reporting "not fired".
        fs::write(store.path(), "garbage").unwrap();
        assert!(
            store
                .mark_fired(&[durable_one], now)
                .unwrap_err()
                .to_string()
                .contains("is corrupted")
        );
    }

    #[test]
    fn a_fired_task_reads_back_with_its_anchor_so_the_next_process_agrees() {
        // The scheduler anchors a fired recurring task from `last_fired_at`; the
        // write-back has to round-trip that exact value through legacy's bytes or
        // a restarted process would recompute a different next fire.
        let (root, mut store) = dir();
        let now = 1_700_000_000_000;
        let id = store
            .add("*/5 * * * *", "p", true, true, None, now)
            .unwrap();
        let fired_at = now + 123_456;
        store.mark_fired(&[id], fired_at).unwrap();
        let reopened = CronStore::for_root(root.path());
        let task = reopened.list_all().unwrap().remove(0);
        assert_eq!(task.last_fired_at, Some(fired_at));
        let text = fs::read_to_string(reopened.path()).unwrap();
        assert!(
            text.contains(&format!("\"lastFiredAt\": {fired_at}")),
            "{text}"
        );
        // The anchor the scheduler would use next is derived from that value.
        assert_eq!(
            jittered_next_cron_run_ms(
                &task.cron,
                task.last_fired_at.unwrap_or(task.created_at),
                &task.id,
                UTC,
                DEFAULT_CRON_JITTER_CONFIG
            ),
            jittered_next_cron_run_ms(
                &task.cron,
                fired_at,
                &task.id,
                UTC,
                DEFAULT_CRON_JITTER_CONFIG
            )
        );
    }

    // --- the scheduler ---

    /// Jitter is a fleet-load-shedding lever, and it is derived from the task id.
    /// `store.add` generates a random id, so a scheduler test that asserted exact
    /// instants would be asserting against 32 random bits. Zeroing both levers
    /// makes the tick a pure function of the cron string; the jitter itself has
    /// its own oracle-pinned tests above. `recurring_max_age_ms: 0` is legacy's
    /// "unlimited" so a fixture created weeks before its fire time does not age.
    fn no_jitter() -> CronJitterConfig {
        CronJitterConfig {
            recurring_frac: 0.0,
            recurring_cap_ms: 0,
            one_shot_max_ms: 0,
            one_shot_floor_ms: 0,
            one_shot_minute_mod: 30,
            recurring_max_age_ms: 0,
        }
    }

    fn task(id: &str, cron: &str, created_at: i64, recurring: bool) -> CronTask {
        CronTask {
            id: id.to_owned(),
            cron: cron.to_owned(),
            prompt: format!("prompt for {id}"),
            created_at,
            last_fired_at: None,
            recurring,
            permanent: false,
            durable: None,
            agent_id: None,
        }
    }

    #[test]
    fn a_session_one_shot_fires_once_and_is_removed_without_touching_the_file() {
        let (root, mut store) = dir();
        // Created at 08:00, so the next `0 9 * * *` match is 09:00 the same day.
        let created = millis(2026, 3, 5, 8, 0);
        let id = store
            .add("0 9 * * *", "remind me", false, false, None, created)
            .unwrap();
        // `is_owner` defaults false and session tasks fire anyway: they are
        // process-private, so no other session can see or double-fire them.
        let mut scheduler = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        let tick = scheduler.tick(created).unwrap();
        assert!(tick.fired.is_empty(), "not due yet");
        assert_eq!(
            scheduler.next_fire_time(),
            Some(millis(2026, 3, 5, 9, 0)),
            "the fire time is visible before it happens"
        );
        let tick = scheduler.tick(millis(2026, 3, 5, 9, 0)).unwrap();
        assert_eq!(tick.fired.len(), 1);
        assert_eq!(tick.fired[0].task.id, id);
        assert_eq!(tick.fired[0].task.prompt, "remind me");
        assert_eq!(tick.fired[0].fired_at, millis(2026, 3, 5, 9, 0));
        assert_eq!(tick.removed, vec![id.clone()]);
        assert!(!tick.is_empty());
        // Gone from the session store, never on disk.
        assert!(scheduler.store().session_task_ids().is_empty());
        assert!(
            !root
                .path()
                .join(CRON_CONFIG_DIR)
                .join(CRON_FILE_NAME)
                .exists()
        );
        // A second tick at the same instant does not re-fire it.
        assert!(
            scheduler
                .tick(millis(2026, 3, 5, 9, 0))
                .unwrap()
                .fired
                .is_empty()
        );
    }

    #[test]
    fn a_file_task_is_untouched_until_the_session_owns_the_lock() {
        let (root, mut store) = dir();
        let created = millis(2026, 3, 5, 8, 0);
        store
            .add("0 9 * * *", "lead job", false, true, None, created)
            .unwrap();
        let mut scheduler = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        assert!(!scheduler.is_owner(), "conservative default");
        let due = millis(2026, 3, 5, 9, 0);
        let tick = scheduler.tick(due).unwrap();
        assert!(tick.fired.is_empty(), "another session may own this task");
        assert!(tick.removed.is_empty());
        // Nothing was written: the task is still on disk, unfired.
        let reopened = CronStore::for_root(root.path());
        let task = reopened.list_all().unwrap().remove(0);
        assert_eq!(task.last_fired_at, None);

        // Taking the lock makes it fireable.
        scheduler.set_owner(true);
        let tick = scheduler.tick(due).unwrap();
        assert_eq!(tick.fired.len(), 1);
        assert_eq!(
            tick.removed.len(),
            1,
            "the one-shot is deleted after firing"
        );
        assert!(
            CronStore::for_root(root.path())
                .list_all()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_recurring_file_task_reschedules_and_persists_its_anchor() {
        let (root, mut store) = dir();
        let created = millis(2026, 3, 5, 8, 0);
        store
            .add("0 * * * *", "hourly", true, true, None, created)
            .unwrap();
        let mut scheduler = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        scheduler.set_owner(true);
        let fire_at = millis(2026, 3, 5, 9, 0);
        let tick = scheduler.tick(fire_at).unwrap();
        assert_eq!(tick.fired.len(), 1);
        assert!(
            tick.removed.is_empty(),
            "recurring tasks survive their fire"
        );
        // `lastFiredAt` was written back, so a fresh process agrees on the next
        // fire instead of re-anchoring from `createdAt` and firing immediately.
        let reopened = CronStore::for_root(root.path());
        let stored = reopened.list_all().unwrap().remove(0);
        assert_eq!(stored.last_fired_at, Some(fire_at));
        // Next fire is strictly after, one hour on.
        let next = scheduler.next_fire_time().unwrap();
        assert!(next > fire_at, "{next} must be after {fire_at}");
        assert_eq!(next - fire_at, 3_600_000);
        // …and the next tick at `next` fires, while one at `next - 1` does not.
        assert!(scheduler.tick(next - 1).unwrap().fired.is_empty());
        assert_eq!(scheduler.tick(next).unwrap().fired.len(), 1);
    }

    #[test]
    fn a_pinned_recurring_task_anchors_from_created_at_not_from_now() {
        // The defect `cronScheduler.ts:255-263` documents: anchoring a never-fired
        // pinned cron from `now` computes next *year*, so the task would never
        // fire. `30 14 27 2 *` created on Feb 1 is due later the same month.
        let (_root, mut store) = dir();
        let created = millis(2026, 2, 1, 0, 0);
        store
            .add("30 14 27 2 *", "pinned", true, true, None, created)
            .unwrap();
        let mut scheduler = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        scheduler.set_owner(true);
        assert_eq!(
            scheduler.tick(created).unwrap().fired.len(),
            0,
            "nothing fires at creation"
        );
        assert_eq!(
            scheduler.next_fire_time(),
            Some(millis(2026, 2, 27, 14, 30)),
            "the same year, not the next"
        );
        let tick = scheduler.tick(millis(2026, 2, 27, 14, 30)).unwrap();
        assert_eq!(tick.fired.len(), 1);
        assert!(tick.removed.is_empty(), "recurring, and never ages here");
        // The following match is a year out.
        assert_eq!(
            scheduler.next_fire_time(),
            Some(millis(2027, 2, 27, 14, 30))
        );
    }

    #[test]
    fn a_recurring_task_past_its_max_age_fires_one_last_time_then_is_deleted() {
        let (root, mut store) = dir();
        let created = millis(2026, 3, 1, 9, 0);
        let id = store
            .add("0 9 * * *", "aged", true, true, None, created)
            .unwrap();
        // The default max age (7 days), not `no_jitter`: this test is *about* the
        // expiry, so the real value has to be in play.
        let mut scheduler = CronScheduler::new(store).with_zone(UTC);
        scheduler.set_owner(true);
        // Exactly seven days after creation the task is at the boundary (`>=`).
        let tick = scheduler.tick(millis(2026, 3, 8, 9, 0)).unwrap();
        assert_eq!(tick.fired.len(), 1, "one final fire");
        assert_eq!(tick.removed, vec![id]);
        assert!(
            CronStore::for_root(root.path())
                .list_all()
                .unwrap()
                .is_empty()
        );
        assert_eq!(scheduler.next_fire_time(), None);
        // The next tick has nothing to do.
        assert!(scheduler.tick(millis(2026, 3, 8, 9, 1)).unwrap().is_empty());
    }

    #[test]
    fn a_permanent_recurring_task_never_ages_out() {
        let (root, mut store) = dir();
        let created = millis(2026, 3, 1, 9, 0);
        store
            .write(&[CronTask {
                permanent: true,
                ..task("perm", "0 9 * * *", created, true)
            }])
            .unwrap();
        let mut scheduler =
            CronScheduler::new(store)
                .with_zone(UTC)
                .with_jitter(CronJitterConfig {
                    // Real default max age, so expiry is live and `permanent` is what
                    // suppresses it.
                    recurring_frac: 0.0,
                    one_shot_max_ms: 0,
                    ..DEFAULT_CRON_JITTER_CONFIG
                });
        scheduler.set_owner(true);
        let tick = scheduler.tick(millis(2026, 4, 1, 9, 0)).unwrap();
        assert_eq!(tick.fired.len(), 1);
        assert!(tick.removed.is_empty(), "permanent tasks never age");
        assert_eq!(
            CronStore::for_root(root.path()).list_all().unwrap().len(),
            1
        );
    }

    #[test]
    fn missed_one_shots_are_surfaced_once_deleted_and_never_also_fired() {
        let (root, mut store) = dir();
        let created = millis(2026, 3, 1, 9, 7);
        let id = store
            .add("0 9 * * *", "missed job", false, true, None, created)
            .unwrap();
        let mut scheduler = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        scheduler.set_owner(true);
        let tick = scheduler.tick(millis(2026, 3, 6, 0, 0)).unwrap();
        assert_eq!(tick.missed.len(), 1);
        assert_eq!(tick.missed[0].id, id);
        assert!(
            tick.missed_notification
                .contains("missed while Claude was not running")
        );
        assert!(
            tick.fired.is_empty(),
            "a missed one-shot must not also deliver its raw prompt"
        );
        // Deleted before the model saw the notice.
        assert!(
            CronStore::for_root(root.path())
                .list_all()
                .unwrap()
                .is_empty()
        );
        // Asking twice is what `missed_asked` prevents.
        let again = scheduler.tick(millis(2026, 3, 6, 0, 1)).unwrap();
        assert!(again.missed.is_empty());
        assert!(again.fired.is_empty());
    }

    #[test]
    fn a_missed_recurring_task_is_fired_not_surfaced() {
        // Legacy filters the missed list to one-shots: a recurring task whose
        // window passed has only one sensible answer, so `check()` fires it and
        // reschedules forward.
        let (_root, mut store) = dir();
        let created = millis(2026, 3, 1, 9, 7);
        store
            .add("0 9 * * *", "recurring", true, true, None, created)
            .unwrap();
        let mut scheduler = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        scheduler.set_owner(true);
        let tick = scheduler.tick(millis(2026, 3, 6, 0, 0)).unwrap();
        assert!(tick.missed.is_empty());
        assert_eq!(tick.fired.len(), 1);
        assert!(tick.removed.is_empty());
    }

    #[test]
    fn a_corrupt_store_fails_the_first_tick_instead_of_silently_firing_nothing() {
        // Divergence 2 for the scheduler: legacy's `readCronTasks` answers `[]`
        // for a file it cannot parse, which would stop every durable job with no
        // signal at all.
        let (_root, store) = dir();
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        fs::write(store.path(), "{ not json").unwrap();
        let mut scheduler = CronScheduler::new(store).with_zone(UTC);
        let error = scheduler.tick(1_700_000_000_000).unwrap_err().to_string();
        assert!(error.contains("is corrupted"), "{error}");
    }

    #[test]
    fn reload_picks_up_a_file_task_added_after_the_scheduler_started() {
        // Stands in for chokidar's `add`/`change` handler: the tick loop does not
        // re-read the file itself, so an externally added task needs a reload.
        let (root, mut store) = dir();
        let created = millis(2026, 3, 5, 8, 0);
        let mut scheduler = CronScheduler::new(store.clone())
            .with_zone(UTC)
            .with_jitter(no_jitter());
        scheduler.set_owner(true);
        let due = millis(2026, 3, 5, 9, 0);
        assert!(scheduler.tick(due).unwrap().fired.is_empty());
        // Another process writes the task.
        store
            .add("0 9 * * *", "added later", false, true, None, created)
            .unwrap();
        assert_eq!(
            CronStore::for_root(root.path()).list_all().unwrap().len(),
            1
        );
        // Without the reload the tick loop still holds the old (empty) list.
        assert!(scheduler.tick(due).unwrap().fired.is_empty());
        scheduler.reload().unwrap();
        assert_eq!(scheduler.tick(due).unwrap().fired.len(), 1);
    }

    #[test]
    fn an_unschedulable_cron_is_never_fired_and_never_announced_as_next() {
        let (_root, mut store) = dir();
        let created = millis(2026, 3, 5, 9, 7);
        // `store.add` does not validate (legacy validates in the tool layer), so a
        // hand-edited file can carry one of these. Feb 28 exists; Feb 30 does not.
        store
            .write(&[task("impossible", "0 0 30 2 *", created, true)])
            .unwrap();
        let mut scheduler = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        scheduler.set_owner(true);
        let tick = scheduler.tick(created).unwrap();
        assert!(tick.fired.is_empty());
        assert_eq!(scheduler.next_fire_time(), None, "never is not a timestamp");
        // A year of ticks later it still has not fired.
        assert!(
            scheduler
                .tick(created + 366 * 86_400_000)
                .unwrap()
                .fired
                .is_empty()
        );
    }

    #[test]
    fn a_teammate_created_session_task_keeps_its_agent_id_through_a_fire() {
        // The caller routes the fire to the teammate's queue by `agent_id`
        // (`useScheduledTasks.ts:91-99`), so the id has to survive the tick.
        let (_root, mut store) = dir();
        let created = millis(2026, 3, 5, 8, 0);
        let id = store
            .add(
                "0 9 * * *",
                "teammate job",
                false,
                false,
                Some("agent-2".to_owned()),
                created,
            )
            .unwrap();
        let mut scheduler = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        let tick = scheduler.tick(millis(2026, 3, 5, 9, 0)).unwrap();
        assert_eq!(tick.fired.len(), 1);
        assert_eq!(tick.fired[0].task.id, id);
        assert_eq!(tick.fired[0].task.agent_id.as_deref(), Some("agent-2"));
    }

    #[test]
    fn a_duplicate_id_in_the_store_fires_once_per_tick() {
        let (_root, mut store) = dir();
        let created = millis(2026, 3, 5, 8, 0);
        let duplicate = task("duplicate", "0 9 * * *", created, false);
        store
            .write(&[duplicate.clone(), duplicate.clone()])
            .unwrap();
        let mut scheduler = CronScheduler::new(store)
            .with_zone(UTC)
            .with_jitter(no_jitter());
        scheduler.set_owner(true);

        let tick = scheduler.tick(millis(2026, 3, 5, 9, 0)).unwrap();
        assert_eq!(tick.fired.len(), 1, "{tick:?}");
        assert_eq!(tick.removed, vec![duplicate.id]);
        assert!(scheduler.store().list_all().unwrap().is_empty());
    }

    #[test]
    fn a_tick_that_fires_nothing_is_cheap_and_reports_nothing() {
        let (_root, store) = dir();
        let mut scheduler = CronScheduler::new(store).with_zone(UTC);
        let tick = scheduler.tick(millis(2026, 3, 5, 9, 7)).unwrap();
        assert!(tick.is_empty());
        assert_eq!(tick, CronTick::default());
        assert_eq!(scheduler.next_fire_time(), None);
    }
}
