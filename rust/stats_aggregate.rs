//! Port of the legacy `src/utils/stats.ts` aggregation and the
//! `src/utils/statsCache.ts` v3 cache shape.
//!
//! Legacy anchors, in the order the code is laid out here:
//!
//! * [`process_session_files`] — `processSessionFiles`
//!   (`src/utils/stats.ts:117-368`): JSONL discovery result → daily activity,
//!   daily model tokens, model usage, session durations, hour counts.
//! * [`load_stats_cache`] / [`merge_cache_with_new_stats`] —
//!   `loadStatsCache` (`src/utils/statsCache.ts:147-208`) and
//!   `mergeCacheWithNewStats` (`:260-398`), including the v1/v2→v3 migration
//!   and the empty-cache fallback for an unreadable or invalid file.
//! * [`cache_to_stats`] — `cacheToStats` (`src/utils/stats.ts:440-634`):
//!   merge historical cache + today's live pass into `ClaudeCodeStats`.
//! * [`aggregate_claude_code_stats`] — `aggregateClaudeCodeStats`
//!   (`src/utils/stats.ts:640-710`): historical days come from the cache,
//!   today is always recomputed live.
//! * [`aggregate_claude_code_stats_for_range`] — the `'7d'`/`'30d'` half of
//!   `aggregateClaudeCodeStatsForRange` (`:718-743`).
//! * [`processed_stats_to_claude_code_stats`] — `processedStatsToClaudeCodeStats`
//!   (`:749-842`).
//! * [`calculate_streaks`] — `calculateStreaks` (`:853-931`).
//!
//! ## Data source
//!
//! Legacy reads `getClaudeConfigHomeDir()/projects` and
//! `getClaudeConfigHomeDir()/stats-cache.json`, where the config home is
//! `CLAUDE_CONFIG_DIR ?? ~/.doge` (`src/utils/envUtils.ts:7-14`). Rust models
//! that same read-only root as [`crate::session::legacy_config_home`]; the
//! native `~/.codeness` store is a different tree and is not mixed in here.
//!
//! ## Date and timezone assumptions (load-bearing; do not "fix")
//!
//! * A transcript's *date key* is `toDateString(timestamp)`, i.e. the **UTC**
//!   calendar date of the message timestamp (`statsCache.ts:403-410`). File
//!   mtimes use the same conversion.
//! * A session's contribution to `hourCounts` uses
//!   `firstTimestamp.getHours()`, the **local** wall-clock hour
//!   (`stats.ts:285`). UTC date + local hour is the legacy asymmetry.
//! * `getTodayDateString()` is the UTC date of *now*, while
//!   `getYesterdayDateString()` first subtracts one **local** calendar day and
//!   then converts to UTC (`statsCache.ts:415-426`). `fromDate`/`toDate`
//!   comparisons are plain string comparisons (`isDateBefore`, `:432-434`).
//! * `calculateStreaks` starts the current streak at **local midnight today**
//!   and converts that instant to a UTC date (`stats.ts:864-883`). On a
//!   UTC+08:00 host that anchor is the previous UTC day; the legacy screen
//!   therefore looks one UTC day behind the UTC "today" for positive offsets.
//!   This is reproduced rather than repaired, and is pinned by
//!   `current_streak_uses_the_local_midnight_utc_anchor_like_legacy`.
//! * The range selector subtracts local calendar days from *now* while
//!   retaining the wall-clock time (`stats.ts:731-735`), so `'7d'` can start
//!   one UTC day earlier than a plain date subtraction would.
//!
//! Those five rules live behind [`StatsClock`] so tests can pin them without
//! depending on the host timezone. [`SystemClock`] is the production
//! implementation and mirrors the JavaScript calls one-for-one.
//!
//! ## Deliberate gaps (recorded, not faked)
//!
//! * The ant-only `SHOT_STATS` feature is compiled out of external builds
//!   (`feature('SHOT_STATS')` is false there). The optional
//!   `shotDistribution`/`oneShotRate` fields are modelled and preserved when a
//!   cache carries them, but no extraction from `gh pr create` attribution is
//!   performed, so a freshly computed result leaves them `None`.
//! * Legacy writes the updated cache with `saveStatsCache`. This port is
//!   read-only: the legacy home is documented as read-only
//!   (`rust/config.rs:2617`), so the merged cache is kept in memory and the
//!   same `ClaudeCodeStats` is returned without the side effect.
//! * `tokensByModel` is a Rust `BTreeMap`, so JSON key iteration is
//!   lexicographic. JavaScript object insertion order only differs for ties;
//!   every legacy consumer that orders models sorts by token total first
//!   (`Stats.tsx:372`, `:1130`, `:1193`), which this port does too.
//! * Timestamps go through [`parse_legacy_timestamp`]: RFC 3339 (with `Z` or
//!   an offset), offset-less ISO local time, and date-only. Other shapes
//!   accepted by `Date.parse` are not guessed at; a session whose first/last
//!   timestamp does not parse is skipped, exactly as legacy skips
//!   `Invalid Date` (`stats.ts:241-253`).
//! * The mtime skip (`stats.ts:143-160`) is ported: a file whose UTC mtime date
//!   is before `fromDate` is never opened. The 4 KiB `readSessionStartDate`
//!   peek (`:162-175`) is not re-run; it exists only to avoid a full read, and
//!   the canonical date filter below rejects the same sessions after reading.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Days, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `STATS_CACHE_VERSION` (`src/utils/statsCache.ts:14`).
pub const STATS_CACHE_VERSION: u64 = 3;
/// `STATS_CACHE_FILENAME` (`src/utils/statsCache.ts:16`).
pub const STATS_CACHE_FILENAME: &str = "stats-cache.json";
/// `MAX_JSONL_READ_BYTES` (`src/utils/json.ts:192`). Above this legacy reads
/// the last 100 MiB and drops the first partial line.
const MAX_JSONL_READ_BYTES: u64 = 100 * 1024 * 1024;

/// One corrupt record must not force the stats pass to allocate and JSON-parse
/// an arbitrarily large line. Records above this bound are skipped while the
/// rest of the session still contributes.
const MAX_JSONL_LINE_BYTES: usize = 8 * 1024 * 1024;
/// `SYNTHETIC_MODEL` (`src/utils/messages.ts:300`).
pub const SYNTHETIC_MODEL: &str = "<synthetic>";

/// `DailyActivity` (`src/utils/stats.ts:26-31`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyActivity {
    /// `YYYY-MM-DD` — UTC date, see the module note.
    pub date: String,
    pub message_count: u64,
    pub session_count: u64,
    pub tool_call_count: u64,
}

/// `DailyModelTokens` (`src/utils/stats.ts:33-36`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyModelTokens {
    pub date: String,
    /// Total tokens (input + output) per model.
    pub tokens_by_model: BTreeMap<String, u64>,
}

/// `StreakInfo` (`src/utils/stats.ts:38-44`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreakInfo {
    pub current_streak: u64,
    pub longest_streak: u64,
    pub current_streak_start: Option<String>,
    pub longest_streak_start: Option<String>,
    pub longest_streak_end: Option<String>,
}

/// `SessionStats` (`src/utils/stats.ts:46-51`). `duration` is milliseconds and
/// can be negative when a transcript's first/last timestamps are out of order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    pub session_id: String,
    pub duration: i64,
    pub message_count: u64,
    pub timestamp: String,
}

/// `ModelUsage` (`src/entrypoints/agentSdkTypes.ts`, read in
/// `src/utils/stats.ts:318-336`). `webSearchRequests` and the two limits are
/// initialised to zero by the aggregator and never derived from `usage`, which
/// is the legacy behaviour.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub web_search_requests: u64,
    /// Legacy spells this `costUSD` (`ModelUsage`); plain `camelCase` would
    /// produce `costUsd` and silently drop the cache value.
    #[serde(rename = "costUSD")]
    pub cost_usd: f64,
    pub context_window: u64,
    pub max_output_tokens: u64,
}

/// `ClaudeCodeStats` (`src/utils/stats.ts:53-87`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeStats {
    pub total_sessions: u64,
    pub total_messages: u64,
    pub total_days: i64,
    pub active_days: u64,
    pub streaks: StreakInfo,
    pub daily_activity: Vec<DailyActivity>,
    pub daily_model_tokens: Vec<DailyModelTokens>,
    pub longest_session: Option<SessionStats>,
    pub model_usage: BTreeMap<String, ModelUsage>,
    pub first_session_date: Option<String>,
    pub last_session_date: Option<String>,
    pub peak_activity_day: Option<String>,
    pub peak_activity_hour: Option<u32>,
    pub total_speculation_time_saved_ms: u64,
    /// Ant-only (`SHOT_STATS`); left `None` in external builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shot_distribution: Option<BTreeMap<u32, u64>>,
    /// Ant-only (`SHOT_STATS`); left `None` in external builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub one_shot_rate: Option<u32>,
}

/// Intermediate mergeable output of [`process_session_files`]
/// (`ProcessedStats`, `src/utils/stats.ts:92-101`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcessedStats {
    pub daily_activity: Vec<DailyActivity>,
    pub daily_model_tokens: Vec<DailyModelTokens>,
    pub model_usage: BTreeMap<String, ModelUsage>,
    pub session_stats: Vec<SessionStats>,
    pub hour_counts: BTreeMap<u32, u64>,
    pub total_messages: u64,
    pub total_speculation_time_saved_ms: u64,
    /// Ant-only addition to the legacy type; always `None` here.
    pub shot_distribution: Option<BTreeMap<u32, u64>>,
}

/// `ProcessOptions` (`src/utils/stats.ts:106-111`). Both bounds are inclusive
/// `YYYY-MM-DD` strings compared lexicographically.
#[derive(Clone, Debug, Default)]
pub struct ProcessOptions {
    pub from_date: Option<String>,
    pub to_date: Option<String>,
}

/// `PersistedStatsCache` (`src/utils/statsCache.ts:53-75`). `version` is kept
/// as a number so an unknown version reaches the empty-cache fallback instead
/// of failing deserialization.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistedStatsCache {
    pub version: u64,
    pub last_computed_date: Option<String>,
    pub daily_activity: Vec<DailyActivity>,
    pub daily_model_tokens: Vec<DailyModelTokens>,
    pub model_usage: BTreeMap<String, ModelUsage>,
    pub total_sessions: u64,
    pub total_messages: u64,
    pub longest_session: Option<SessionStats>,
    pub first_session_date: Option<String>,
    pub hour_counts: BTreeMap<u32, u64>,
    pub total_speculation_time_saved_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shot_distribution: Option<BTreeMap<u32, u64>>,
}

impl Default for PersistedStatsCache {
    fn default() -> Self {
        empty_stats_cache()
    }
}

/// `getEmptyCache` (`src/utils/statsCache.ts:81-96`).
pub fn empty_stats_cache() -> PersistedStatsCache {
    PersistedStatsCache {
        version: STATS_CACHE_VERSION,
        last_computed_date: None,
        daily_activity: Vec::new(),
        daily_model_tokens: Vec::new(),
        model_usage: BTreeMap::new(),
        total_sessions: 0,
        total_messages: 0,
        longest_session: None,
        first_session_date: None,
        hour_counts: BTreeMap::new(),
        total_speculation_time_saved_ms: 0,
        shot_distribution: None,
    }
}

/// `getEmptyStats` (`src/utils/stats.ts:1038-1061`).
pub fn empty_stats() -> ClaudeCodeStats {
    ClaudeCodeStats {
        streaks: StreakInfo::default(),
        ..ClaudeCodeStats::default()
    }
}

/// The clock seams legacy gets implicitly from `new Date()` / `Date#getHours`.
///
/// [`SystemClock`] calls the JavaScript-equivalent APIs. Tests inject a fixed
/// implementation so the UTC-date/local-hour rules are pinned on any host.
pub trait StatsClock {
    /// `getTodayDateString()`.
    fn today_date(&self) -> String;
    /// `getYesterdayDateString()`.
    fn yesterday_date(&self) -> String;
    /// `toDateString(local midnight today)` — the current-streak anchor.
    fn streak_anchor_date(&self) -> String;
    /// `toDateString(local now with its date moved back `days_back - 1`)`.
    fn range_start_date(&self, days_back: u32) -> String;
    /// `timestamp.getHours()`.
    fn local_hour(&self, timestamp: &DateTime<Utc>) -> u32;
}

/// Production clock. Every method mirrors one JavaScript expression; see the
/// module-level timezone note before changing any of them.
pub struct SystemClock;

impl StatsClock for SystemClock {
    fn today_date(&self) -> String {
        to_date_string(&Utc::now())
    }

    fn yesterday_date(&self) -> String {
        let now = Local::now();
        let Some(date) = now.date_naive().checked_sub_days(Days::new(1)) else {
            return self.today_date();
        };
        local_naive_to_utc_date(date.and_time(now.time())).unwrap_or_else(|| self.today_date())
    }

    fn streak_anchor_date(&self) -> String {
        let now = Local::now();
        let Some(midnight) = now.date_naive().and_hms_opt(0, 0, 0) else {
            return self.today_date();
        };
        local_naive_to_utc_date(midnight).unwrap_or_else(|| self.today_date())
    }

    fn range_start_date(&self, days_back: u32) -> String {
        let now = Local::now();
        // `fromDate.setDate(today.getDate() - daysBack + 1)`.
        let offset = u64::from(days_back.saturating_sub(1));
        let Some(date) = now.date_naive().checked_sub_days(Days::new(offset)) else {
            return self.today_date();
        };
        local_naive_to_utc_date(date.and_time(now.time())).unwrap_or_else(|| self.today_date())
    }

    fn local_hour(&self, timestamp: &DateTime<Utc>) -> u32 {
        timestamp.with_timezone(&Local).hour()
    }
}

fn local_naive_to_utc_date(naive: NaiveDateTime) -> Option<String> {
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|moment| to_date_string(&moment.with_timezone(&Utc)))
}

/// `toDateString` (`src/utils/statsCache.ts:403-410`): the UTC calendar date.
pub fn to_date_string(timestamp: &DateTime<Utc>) -> String {
    timestamp.format("%Y-%m-%d").to_string()
}

/// The subset of `Date.parse` that production transcripts actually use:
/// RFC 3339 (with `Z` or an offset), offset-less ISO local time, and
/// date-only (UTC, matching `new Date("YYYY-MM-DD")`).
pub fn parse_legacy_timestamp(value: &str) -> Option<DateTime<Utc>> {
    let value = value.trim();
    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        return Some(parsed.with_timezone(&Utc));
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(value, format) {
            return Local
                .from_local_datetime(&naive)
                .earliest()
                .map(|moment| moment.with_timezone(&Utc));
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return date.and_hms_opt(0, 0, 0).map(|naive| naive.and_utc());
    }
    None
}

fn is_transcript_entry(entry: &Value) -> bool {
    matches!(
        entry.get("type").and_then(Value::as_str),
        Some("user" | "assistant" | "attachment" | "system")
    )
}

fn is_sidechain(entry: &Value) -> bool {
    entry
        .get("isSidechain")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn json_u64(value: Option<&Value>) -> u64 {
    value.and_then(Value::as_u64).unwrap_or(0)
}

/// `readJSONLFile` (`src/utils/json.ts:201-226`) + `parseJSONLString`
/// (`:155-175`): strip one leading BOM, parse each non-empty line, skip
/// malformed lines. Above 100 MiB only the tail is read and the first partial
/// line is dropped.
fn read_jsonl_entries(path: &Path) -> std::io::Result<Vec<Value>> {
    let metadata = fs::metadata(path)?;
    let bytes = if metadata.len() <= MAX_JSONL_READ_BYTES {
        fs::read(path)?
    } else {
        let mut file = fs::File::open(path)?;
        let start = metadata.len() - MAX_JSONL_READ_BYTES;
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::with_capacity(MAX_JSONL_READ_BYTES as usize);
        file.read_to_end(&mut tail)?;
        if let Some(index) = tail.iter().position(|byte| *byte == b'\n')
            && index < tail.len() - 1
        {
            tail.drain(..=index);
        }
        tail
    };

    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);

    Ok(text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                None
            } else if line.len() > MAX_JSONL_LINE_BYTES {
                None
            } else {
                serde_json::from_str(line).ok()
            }
        })
        .collect())
}

/// `processSessionFiles` (`src/utils/stats.ts:117-368`).
pub fn process_session_files(
    session_files: &[PathBuf],
    options: &ProcessOptions,
    clock: &dyn StatsClock,
) -> ProcessedStats {
    let mut session_files = session_files.to_vec();
    session_files.sort();
    let mut daily_activity: BTreeMap<String, DailyActivity> = BTreeMap::new();
    let mut daily_model_tokens: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut session_stats = Vec::new();
    let mut hour_counts: BTreeMap<u32, u64> = BTreeMap::new();
    let mut total_messages = 0u64;
    let mut total_speculation_time_saved_ms = 0u64;
    let mut model_usage: BTreeMap<String, ModelUsage> = BTreeMap::new();

    for session_file in &session_files {
        // `stats.ts:143-160`: with a lower bound, skip files whose mtime date
        // is already before it. A failed stat falls through to the full read,
        // and the canonical date filter below still applies.
        if let Some(from_date) = options.from_date.as_deref()
            && let Ok(metadata) = fs::metadata(session_file)
            && let Ok(modified) = metadata.modified()
        {
            let modified = DateTime::<Utc>::from(modified);
            if to_date_string(&modified).as_str() < from_date {
                continue;
            }
        }

        let Ok(entries) = read_jsonl_entries(session_file) else {
            continue;
        };

        let session_id = session_file
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut messages: Vec<&Value> = Vec::new();
        for entry in &entries {
            if is_transcript_entry(entry) {
                messages.push(entry);
            } else if entry.get("type").and_then(Value::as_str) == Some("speculation-accept") {
                total_speculation_time_saved_ms = total_speculation_time_saved_ms
                    .saturating_add(json_u64(entry.get("timeSavedMs")));
            }
        }

        if messages.is_empty() {
            continue;
        }

        // `sessionFile.includes(`${sep}subagents${sep}`)`: a path component,
        // so this matches both `/` and `\` hosts.
        let is_subagent_file = session_file
            .components()
            .any(|component| component.as_os_str() == std::ffi::OsStr::new("subagents"));

        // Subagent transcripts mark every message as sidechain; they still
        // contribute tokens/tool calls but are not sessions.
        let main_messages: Vec<&Value> = if is_subagent_file {
            messages
        } else {
            messages
                .into_iter()
                .filter(|message| !is_sidechain(message))
                .collect()
        };
        if main_messages.is_empty() {
            continue;
        }

        let first_message = main_messages[0];
        let last_message = main_messages[main_messages.len() - 1];
        let Some(first_timestamp) = first_message
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_legacy_timestamp)
        else {
            continue;
        };
        let Some(last_timestamp) = last_message
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_legacy_timestamp)
        else {
            continue;
        };
        let first_timestamp_text = first_message
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();

        let date_key = to_date_string(&first_timestamp);

        if options
            .from_date
            .as_deref()
            .is_some_and(|from_date| date_key.as_str() < from_date)
        {
            continue;
        }
        if options
            .to_date
            .as_deref()
            .is_some_and(|to_date| to_date < date_key.as_str())
        {
            continue;
        }

        let mut activity =
            daily_activity
                .get(&date_key)
                .cloned()
                .unwrap_or_else(|| DailyActivity {
                    date: date_key.clone(),
                    message_count: 0,
                    session_count: 0,
                    tool_call_count: 0,
                });

        if !is_subagent_file {
            let duration = last_timestamp
                .signed_duration_since(first_timestamp)
                .num_milliseconds();
            session_stats.push(SessionStats {
                session_id: session_id.clone(),
                duration,
                message_count: main_messages.len() as u64,
                timestamp: first_timestamp_text,
            });
            total_messages = total_messages.saturating_add(main_messages.len() as u64);
            activity.session_count = activity.session_count.saturating_add(1);
            activity.message_count = activity
                .message_count
                .saturating_add(main_messages.len() as u64);
            let hour = hour_counts
                .entry(clock.local_hour(&first_timestamp))
                .or_default();
            *hour = hour.saturating_add(1);
        }

        if !is_subagent_file || daily_activity.contains_key(&date_key) {
            daily_activity.insert(date_key.clone(), activity);
        }

        for message in &main_messages {
            if message.get("type").and_then(Value::as_str) != Some("assistant") {
                continue;
            }

            if let Some(content) = message
                .pointer("/message/content")
                .and_then(Value::as_array)
            {
                for block in content {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use")
                        && let Some(activity) = daily_activity.get_mut(&date_key)
                    {
                        activity.tool_call_count = activity.tool_call_count.saturating_add(1);
                    }
                }
            }

            let Some(usage) = message.pointer("/message/usage") else {
                continue;
            };
            let model = message
                .pointer("/message/model")
                .and_then(Value::as_str)
                .filter(|model| !model.is_empty())
                .unwrap_or("unknown");
            if model == SYNTHETIC_MODEL {
                continue;
            }

            let input_tokens = json_u64(usage.get("input_tokens"));
            let output_tokens = json_u64(usage.get("output_tokens"));
            let model_entry = model_usage.entry(model.to_owned()).or_default();
            model_entry.input_tokens = model_entry.input_tokens.saturating_add(input_tokens);
            model_entry.output_tokens = model_entry.output_tokens.saturating_add(output_tokens);
            model_entry.cache_read_input_tokens = model_entry
                .cache_read_input_tokens
                .saturating_add(json_u64(usage.get("cache_read_input_tokens")));
            model_entry.cache_creation_input_tokens = model_entry
                .cache_creation_input_tokens
                .saturating_add(json_u64(usage.get("cache_creation_input_tokens")));

            let total_tokens = input_tokens.saturating_add(output_tokens);
            if total_tokens > 0 {
                let day_tokens = daily_model_tokens.entry(date_key.clone()).or_default();
                let entry = day_tokens.entry(model.to_owned()).or_default();
                *entry = entry.saturating_add(total_tokens);
            }
        }
    }

    let mut daily_activity: Vec<DailyActivity> = daily_activity.into_values().collect();
    daily_activity.sort_by(|left, right| left.date.cmp(&right.date));
    let mut daily_model_tokens: Vec<DailyModelTokens> = daily_model_tokens
        .into_iter()
        .map(|(date, tokens_by_model)| DailyModelTokens {
            date,
            tokens_by_model,
        })
        .collect();
    daily_model_tokens.sort_by(|left, right| left.date.cmp(&right.date));

    ProcessedStats {
        daily_activity,
        daily_model_tokens,
        model_usage,
        session_stats,
        hour_counts,
        total_messages,
        total_speculation_time_saved_ms,
        shot_distribution: None,
    }
}

/// `calculateStreaks` (`src/utils/stats.ts:853-931`).
pub fn calculate_streaks(daily_activity: &[DailyActivity], clock: &dyn StatsClock) -> StreakInfo {
    if daily_activity.is_empty() {
        return StreakInfo::default();
    }

    let active_dates: BTreeSet<&str> = daily_activity
        .iter()
        .map(|activity| activity.date.as_str())
        .collect();

    // Current streak: walk back from `toDateString(local midnight today)`.
    let mut current_streak = 0u64;
    let mut current_streak_start = None;
    let mut check_date = clock.streak_anchor_date();
    loop {
        if !active_dates.contains(check_date.as_str()) {
            break;
        }
        current_streak += 1;
        current_streak_start = Some(check_date.clone());
        let Some(previous) = previous_day(&check_date) else {
            break;
        };
        check_date = previous;
    }

    // Longest streak: consecutive runs over the sorted unique dates.
    let sorted_dates: Vec<&str> = active_dates.iter().copied().collect();
    let mut longest_streak = 0u64;
    let mut longest_streak_start = None;
    let mut longest_streak_end = None;
    let mut temp_streak = 1u64;
    let mut temp_start = sorted_dates[0];

    for index in 1..sorted_dates.len() {
        let previous = NaiveDate::parse_from_str(sorted_dates[index - 1], "%Y-%m-%d").ok();
        let current = NaiveDate::parse_from_str(sorted_dates[index], "%Y-%m-%d").ok();
        let day_diff = match (previous, current) {
            (Some(previous), Some(current)) => (current - previous).num_days(),
            _ => i64::MAX,
        };

        if day_diff == 1 {
            temp_streak += 1;
        } else {
            if temp_streak > longest_streak {
                longest_streak = temp_streak;
                longest_streak_start = Some(temp_start.to_owned());
                longest_streak_end = Some(sorted_dates[index - 1].to_owned());
            }
            temp_streak = 1;
            temp_start = sorted_dates[index];
        }
    }

    if temp_streak > longest_streak {
        longest_streak = temp_streak;
        longest_streak_start = Some(temp_start.to_owned());
        longest_streak_end = sorted_dates.last().map(|date| (*date).to_owned());
    }

    StreakInfo {
        current_streak,
        longest_streak,
        current_streak_start,
        longest_streak_start,
        longest_streak_end,
    }
}

/// `getNextDay` (`src/utils/stats.ts:847-851`).
fn next_day(date: &str) -> Option<String> {
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    Some(
        date.checked_add_days(Days::new(1))?
            .format("%Y-%m-%d")
            .to_string(),
    )
}

fn previous_day(date: &str) -> Option<String> {
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    Some(
        date.checked_sub_days(Days::new(1))?
            .format("%Y-%m-%d")
            .to_string(),
    )
}

/// `loadStatsCache` (`src/utils/statsCache.ts:147-208`).
///
/// Missing, unreadable, unparseable, structurally invalid, and unknown-version
/// files all return [`empty_stats_cache`]. v1/v2 files are migrated in memory
/// by `migrateStatsCache` (`:107-141`); the legacy migration write is not
/// performed because the legacy home is read-only for this port.
pub fn load_stats_cache(path: &Path) -> PersistedStatsCache {
    let Ok(contents) = fs::read_to_string(path) else {
        return empty_stats_cache();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&contents) else {
        return empty_stats_cache();
    };
    cache_from_value(&parsed)
}

fn cache_from_value(parsed: &Value) -> PersistedStatsCache {
    let Some(version) = parsed.get("version").and_then(Value::as_u64) else {
        return empty_stats_cache();
    };
    if !has_required_cache_shape(parsed) {
        return empty_stats_cache();
    }
    if version == STATS_CACHE_VERSION {
        serde_json::from_value(parsed.clone()).unwrap_or_else(|_| empty_stats_cache())
    } else if (1..STATS_CACHE_VERSION).contains(&version) {
        migrate_stats_cache(parsed)
    } else {
        empty_stats_cache()
    }
}

/// `migrateStatsCache` (`src/utils/statsCache.ts:107-141`).
fn migrate_stats_cache(parsed: &Value) -> PersistedStatsCache {
    let Ok(daily_activity) = serde_json::from_value(parsed["dailyActivity"].clone()) else {
        return empty_stats_cache();
    };
    let Ok(daily_model_tokens) = serde_json::from_value(parsed["dailyModelTokens"].clone()) else {
        return empty_stats_cache();
    };
    let Ok(model_usage) = serde_json::from_value(
        parsed
            .get("modelUsage")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({})),
    ) else {
        return empty_stats_cache();
    };
    let Ok(hour_counts) = serde_json::from_value(
        parsed
            .get("hourCounts")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({})),
    ) else {
        return empty_stats_cache();
    };
    let Ok(longest_session) =
        serde_json::from_value(parsed.get("longestSession").cloned().unwrap_or(Value::Null))
    else {
        return empty_stats_cache();
    };
    let shot_distribution = parsed
        .get("shotDistribution")
        .filter(|value| !value.is_null())
        .and_then(|value| serde_json::from_value(value.clone()).ok());

    PersistedStatsCache {
        version: STATS_CACHE_VERSION,
        last_computed_date: parsed
            .get("lastComputedDate")
            .and_then(Value::as_str)
            .map(str::to_owned),
        daily_activity,
        daily_model_tokens,
        model_usage,
        total_sessions: json_u64(parsed.get("totalSessions")),
        total_messages: json_u64(parsed.get("totalMessages")),
        longest_session,
        first_session_date: parsed
            .get("firstSessionDate")
            .and_then(Value::as_str)
            .map(str::to_owned),
        hour_counts,
        total_speculation_time_saved_ms: json_u64(parsed.get("totalSpeculationTimeSavedMs")),
        shot_distribution,
    }
}

fn has_required_cache_shape(value: &Value) -> bool {
    value.get("dailyActivity").is_some_and(Value::is_array)
        && value.get("dailyModelTokens").is_some_and(Value::is_array)
        && value.get("totalSessions").is_some_and(Value::is_number)
        && value.get("totalMessages").is_some_and(Value::is_number)
}

/// `mergeCacheWithNewStats` (`src/utils/statsCache.ts:260-398`).
pub fn merge_cache_with_new_stats(
    existing_cache: &PersistedStatsCache,
    new_stats: &ProcessedStats,
    new_last_computed_date: &str,
) -> PersistedStatsCache {
    let mut daily_activity: BTreeMap<String, DailyActivity> = existing_cache
        .daily_activity
        .iter()
        .map(|day| (day.date.clone(), day.clone()))
        .collect();
    for day in &new_stats.daily_activity {
        match daily_activity.get_mut(&day.date) {
            Some(entry) => {
                entry.message_count = entry.message_count.saturating_add(day.message_count);
                entry.session_count = entry.session_count.saturating_add(day.session_count);
                entry.tool_call_count = entry.tool_call_count.saturating_add(day.tool_call_count);
            }
            None => {
                daily_activity.insert(day.date.clone(), day.clone());
            }
        }
    }

    let mut daily_model_tokens: BTreeMap<String, BTreeMap<String, u64>> = existing_cache
        .daily_model_tokens
        .iter()
        .map(|day| (day.date.clone(), day.tokens_by_model.clone()))
        .collect();
    for day in &new_stats.daily_model_tokens {
        match daily_model_tokens.get_mut(&day.date) {
            Some(entry) => {
                for (model, tokens) in &day.tokens_by_model {
                    let total = entry.entry(model.clone()).or_default();
                    *total = total.saturating_add(*tokens);
                }
            }
            None => {
                daily_model_tokens.insert(day.date.clone(), day.tokens_by_model.clone());
            }
        }
    }

    let model_usage = merge_model_usage(&existing_cache.model_usage, &new_stats.model_usage);
    let hour_counts = merge_hour_counts(&existing_cache.hour_counts, &new_stats.hour_counts);

    let total_sessions = existing_cache
        .total_sessions
        .saturating_add(new_stats.session_stats.len() as u64);
    let new_messages = new_stats.session_stats.iter().fold(0u64, |total, session| {
        total.saturating_add(session.message_count)
    });
    let total_messages = existing_cache.total_messages.saturating_add(new_messages);

    let longest_session = pick_longest_session(
        existing_cache.longest_session.as_ref(),
        &new_stats.session_stats,
    );

    let mut first_session_date = existing_cache.first_session_date.clone();
    for session in &new_stats.session_stats {
        if first_session_date
            .as_deref()
            .map_or(true, |first| session.timestamp.as_str() < first)
        {
            first_session_date = Some(session.timestamp.clone());
        }
    }

    let shot_distribution = merge_shot_distribution(
        existing_cache.shot_distribution.as_ref(),
        new_stats.shot_distribution.as_ref(),
    );

    let mut daily_activity: Vec<DailyActivity> = daily_activity.into_values().collect();
    daily_activity.sort_by(|left, right| left.date.cmp(&right.date));
    let mut daily_model_tokens: Vec<DailyModelTokens> = daily_model_tokens
        .into_iter()
        .map(|(date, tokens_by_model)| DailyModelTokens {
            date,
            tokens_by_model,
        })
        .collect();
    daily_model_tokens.sort_by(|left, right| left.date.cmp(&right.date));

    PersistedStatsCache {
        version: STATS_CACHE_VERSION,
        last_computed_date: Some(new_last_computed_date.to_owned()),
        daily_activity,
        daily_model_tokens,
        model_usage,
        total_sessions,
        total_messages,
        longest_session,
        first_session_date,
        hour_counts,
        total_speculation_time_saved_ms: existing_cache
            .total_speculation_time_saved_ms
            .saturating_add(new_stats.total_speculation_time_saved_ms),
        shot_distribution,
    }
}

fn merge_model_usage(
    existing: &BTreeMap<String, ModelUsage>,
    incoming: &BTreeMap<String, ModelUsage>,
) -> BTreeMap<String, ModelUsage> {
    let mut merged = existing.clone();
    for (model, usage) in incoming {
        match merged.get_mut(model) {
            Some(current) => {
                current.input_tokens = current.input_tokens.saturating_add(usage.input_tokens);
                current.output_tokens = current.output_tokens.saturating_add(usage.output_tokens);
                current.cache_read_input_tokens = current
                    .cache_read_input_tokens
                    .saturating_add(usage.cache_read_input_tokens);
                current.cache_creation_input_tokens = current
                    .cache_creation_input_tokens
                    .saturating_add(usage.cache_creation_input_tokens);
                current.web_search_requests = current
                    .web_search_requests
                    .saturating_add(usage.web_search_requests);
                current.cost_usd += usage.cost_usd;
                current.context_window = current.context_window.max(usage.context_window);
                current.max_output_tokens = current.max_output_tokens.max(usage.max_output_tokens);
            }
            None => {
                merged.insert(model.clone(), usage.clone());
            }
        }
    }
    merged
}

fn merge_hour_counts(
    existing: &BTreeMap<u32, u64>,
    incoming: &BTreeMap<u32, u64>,
) -> BTreeMap<u32, u64> {
    let mut merged = existing.clone();
    for (hour, count) in incoming {
        let total = merged.entry(*hour).or_default();
        *total = total.saturating_add(*count);
    }
    merged
}

fn merge_shot_distribution(
    existing: Option<&BTreeMap<u32, u64>>,
    incoming: Option<&BTreeMap<u32, u64>>,
) -> Option<BTreeMap<u32, u64>> {
    if existing.is_none() && incoming.is_none() {
        return None;
    }
    let mut merged = existing.cloned().unwrap_or_default();
    for (count, sessions) in incoming.into_iter().flatten() {
        let total = merged.entry(*count).or_default();
        *total = total.saturating_add(*sessions);
    }
    Some(merged)
}

fn pick_longest_session(
    existing: Option<&SessionStats>,
    sessions: &[SessionStats],
) -> Option<SessionStats> {
    let mut longest = existing.cloned();
    for session in sessions {
        if longest
            .as_ref()
            .map_or(true, |current| session.duration > current.duration)
        {
            longest = Some(session.clone());
        }
    }
    longest
}

/// `cacheToStats` (`src/utils/stats.ts:440-634`).
fn cache_to_stats(
    cache: &PersistedStatsCache,
    today_stats: Option<&ProcessedStats>,
    clock: &dyn StatsClock,
) -> ClaudeCodeStats {
    let mut daily_activity: BTreeMap<String, DailyActivity> = cache
        .daily_activity
        .iter()
        .map(|day| (day.date.clone(), day.clone()))
        .collect();
    let mut daily_model_tokens: BTreeMap<String, BTreeMap<String, u64>> = cache
        .daily_model_tokens
        .iter()
        .map(|day| (day.date.clone(), day.tokens_by_model.clone()))
        .collect();
    let mut model_usage = cache.model_usage.clone();
    let mut hour_counts = cache.hour_counts.clone();
    let mut total_sessions = cache.total_sessions;
    let mut total_messages = cache.total_messages;
    let mut total_speculation_time_saved_ms = cache.total_speculation_time_saved_ms;
    let mut longest_session = cache.longest_session.clone();
    let mut first_session_date = cache.first_session_date.clone();
    let mut last_session_date: Option<String> = None;

    if let Some(today_stats) = today_stats {
        for day in &today_stats.daily_activity {
            match daily_activity.get_mut(&day.date) {
                Some(entry) => {
                    entry.message_count = entry.message_count.saturating_add(day.message_count);
                    entry.session_count = entry.session_count.saturating_add(day.session_count);
                    entry.tool_call_count =
                        entry.tool_call_count.saturating_add(day.tool_call_count);
                }
                None => {
                    daily_activity.insert(day.date.clone(), day.clone());
                }
            }
        }
        for day in &today_stats.daily_model_tokens {
            match daily_model_tokens.get_mut(&day.date) {
                Some(entry) => {
                    for (model, tokens) in &day.tokens_by_model {
                        let total = entry.entry(model.clone()).or_default();
                        *total = total.saturating_add(*tokens);
                    }
                }
                None => {
                    daily_model_tokens.insert(day.date.clone(), day.tokens_by_model.clone());
                }
            }
        }
        model_usage = merge_model_usage(&model_usage, &today_stats.model_usage);
        hour_counts = merge_hour_counts(&hour_counts, &today_stats.hour_counts);
        total_sessions = total_sessions.saturating_add(today_stats.session_stats.len() as u64);
        total_messages = total_messages.saturating_add(today_stats.total_messages);
        longest_session =
            pick_longest_session(longest_session.as_ref(), &today_stats.session_stats);
        total_speculation_time_saved_ms = total_speculation_time_saved_ms
            .saturating_add(today_stats.total_speculation_time_saved_ms);

        for session in &today_stats.session_stats {
            if first_session_date
                .as_deref()
                .map_or(true, |first| session.timestamp.as_str() < first)
            {
                first_session_date = Some(session.timestamp.clone());
            }
            if last_session_date
                .as_deref()
                .map_or(true, |last| session.timestamp.as_str() > last)
            {
                last_session_date = Some(session.timestamp.clone());
            }
        }
    }

    let mut daily_activity: Vec<DailyActivity> = daily_activity.into_values().collect();
    daily_activity.sort_by(|left, right| left.date.cmp(&right.date));
    let mut daily_model_tokens: Vec<DailyModelTokens> = daily_model_tokens
        .into_iter()
        .map(|(date, tokens_by_model)| DailyModelTokens {
            date,
            tokens_by_model,
        })
        .collect();
    daily_model_tokens.sort_by(|left, right| left.date.cmp(&right.date));

    if last_session_date.is_none() {
        last_session_date = daily_activity.last().map(|day| day.date.clone());
    }

    let streaks = calculate_streaks(&daily_activity, clock);
    let peak_activity_day = daily_activity
        .iter()
        .fold(None::<&DailyActivity>, |max, day| match max {
            Some(max) if day.message_count <= max.message_count => Some(max),
            _ => Some(day),
        })
        .map(|day| day.date.clone());
    let peak_activity_hour = hour_counts
        .iter()
        .fold(None::<(u32, u64)>, |max, (hour, count)| match max {
            Some((_, max_count)) if *count <= max_count => max,
            _ => Some((*hour, *count)),
        })
        .map(|(hour, _)| hour);
    let total_days = total_days(first_session_date.as_deref(), last_session_date.as_deref());

    ClaudeCodeStats {
        total_sessions,
        total_messages,
        total_days,
        active_days: daily_activity.len() as u64,
        streaks,
        daily_activity,
        daily_model_tokens,
        longest_session,
        model_usage,
        first_session_date,
        last_session_date,
        peak_activity_day,
        peak_activity_hour,
        total_speculation_time_saved_ms,
        shot_distribution: None,
        one_shot_rate: None,
    }
}

/// `processedStatsToClaudeCodeStats` (`src/utils/stats.ts:749-842`).
pub fn processed_stats_to_claude_code_stats(
    stats: &ProcessedStats,
    clock: &dyn StatsClock,
) -> ClaudeCodeStats {
    let mut daily_activity = stats.daily_activity.clone();
    daily_activity.sort_by(|left, right| left.date.cmp(&right.date));
    let mut daily_model_tokens = stats.daily_model_tokens.clone();
    daily_model_tokens.sort_by(|left, right| left.date.cmp(&right.date));

    let streaks = calculate_streaks(&daily_activity, clock);
    let longest_session = pick_longest_session(None, &stats.session_stats);

    let mut first_session_date = None;
    let mut last_session_date: Option<String> = None;
    for session in &stats.session_stats {
        if first_session_date
            .as_deref()
            .map_or(true, |first| session.timestamp.as_str() < first)
        {
            first_session_date = Some(session.timestamp.clone());
        }
        if last_session_date
            .as_deref()
            .map_or(true, |last| session.timestamp.as_str() > last)
        {
            last_session_date = Some(session.timestamp.clone());
        }
    }

    let peak_activity_day = daily_activity
        .iter()
        .fold(None::<&DailyActivity>, |max, day| match max {
            Some(max) if day.message_count <= max.message_count => Some(max),
            _ => Some(day),
        })
        .map(|day| day.date.clone());
    let peak_activity_hour = stats
        .hour_counts
        .iter()
        .fold(None::<(u32, u64)>, |max, (hour, count)| match max {
            Some((_, max_count)) if *count <= max_count => max,
            _ => Some((*hour, *count)),
        })
        .map(|(hour, _)| hour);
    let total_days = total_days(first_session_date.as_deref(), last_session_date.as_deref());

    let mut result = ClaudeCodeStats {
        total_sessions: stats.session_stats.len() as u64,
        total_messages: stats.total_messages,
        total_days,
        active_days: stats.daily_activity.len() as u64,
        streaks,
        daily_activity,
        daily_model_tokens,
        longest_session,
        model_usage: stats.model_usage.clone(),
        first_session_date,
        last_session_date,
        peak_activity_day,
        peak_activity_hour,
        total_speculation_time_saved_ms: stats.total_speculation_time_saved_ms,
        shot_distribution: None,
        one_shot_rate: None,
    };

    if let Some(distribution) = &stats.shot_distribution {
        let total_with_shots = distribution
            .values()
            .fold(0u64, |total, count| total.saturating_add(*count));
        result.shot_distribution = Some(distribution.clone());
        result.one_shot_rate = Some(if total_with_shots > 0 {
            ((distribution.get(&1).copied().unwrap_or(0) as f64 / total_with_shots as f64) * 100.0)
                .round() as u32
        } else {
            0
        });
    }

    result
}

/// `(new Date(last) - new Date(first)) / 86_400_000`, `Math.ceil`, `+ 1`
/// (`src/utils/stats.ts:580-587`).
fn total_days(first_session_date: Option<&str>, last_session_date: Option<&str>) -> i64 {
    let (Some(first), Some(last)) = (first_session_date, last_session_date) else {
        return 0;
    };
    let (Some(first), Some(last)) = (parse_legacy_timestamp(first), parse_legacy_timestamp(last))
    else {
        return 0;
    };
    let milliseconds = last.signed_duration_since(first).num_milliseconds();
    let days = milliseconds as f64 / (1000.0 * 60.0 * 60.0 * 24.0);
    days.ceil() as i64 + 1
}

/// `aggregateClaudeCodeStats` (`src/utils/stats.ts:640-710`).
///
/// Reads the legacy projects tree and cache read-only. If there are no session
/// files the cache is not consulted at all, matching the early return at
/// `stats.ts:643-645`.
pub fn aggregate_claude_code_stats(
    projects_dir: &Path,
    cache_path: &Path,
    clock: &dyn StatsClock,
) -> ClaudeCodeStats {
    let session_files = get_all_session_files(projects_dir);
    aggregate_session_files(&session_files, cache_path, clock)
}

fn aggregate_session_files(
    session_files: &[PathBuf],
    cache_path: &Path,
    clock: &dyn StatsClock,
) -> ClaudeCodeStats {
    if session_files.is_empty() {
        return empty_stats();
    }

    let cache = load_stats_cache(cache_path);
    let yesterday = clock.yesterday_date();
    let mut result = cache.clone();

    let mut process_full_history = || {
        let historical = process_session_files(
            session_files,
            &ProcessOptions {
                from_date: None,
                to_date: Some(yesterday.clone()),
            },
            clock,
        );
        if !historical.session_stats.is_empty() || !historical.daily_activity.is_empty() {
            result = merge_cache_with_new_stats(&cache, &historical, &yesterday);
        }
    };

    match cache.last_computed_date.as_deref() {
        None => process_full_history(),
        Some(last_computed_date) if last_computed_date < yesterday.as_str() => {
            match next_day(last_computed_date) {
                Some(next_day) => {
                    let new_stats = process_session_files(
                        session_files,
                        &ProcessOptions {
                            from_date: Some(next_day),
                            to_date: Some(yesterday.clone()),
                        },
                        clock,
                    );
                    if !new_stats.session_stats.is_empty() || !new_stats.daily_activity.is_empty() {
                        result = merge_cache_with_new_stats(&cache, &new_stats, &yesterday);
                    } else {
                        // Legacy updates `lastComputedDate` and saves; no
                        // `ClaudeCodeStats` field observes that write.
                        result.last_computed_date = Some(yesterday);
                    }
                }
                // Malformed `lastComputedDate`: legacy's `getNextDay` would
                // throw. Recompute all history rather than fail `/stats`.
                None => process_full_history(),
            }
        }
        Some(_) => {}
    }

    let today = clock.today_date();
    let today_stats = process_session_files(
        session_files,
        &ProcessOptions {
            from_date: Some(today.clone()),
            to_date: Some(today),
        },
        clock,
    );
    cache_to_stats(&result, Some(&today_stats), clock)
}

/// `StatsDateRange` (`src/utils/stats.ts:712`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatsDateRange {
    SevenDays,
    ThirtyDays,
    All,
}

/// `aggregateClaudeCodeStatsForRange` (`src/utils/stats.ts:718-743`).
pub fn aggregate_claude_code_stats_for_range(
    projects_dir: &Path,
    cache_path: &Path,
    range: StatsDateRange,
    clock: &dyn StatsClock,
) -> ClaudeCodeStats {
    if range == StatsDateRange::All {
        return aggregate_claude_code_stats(projects_dir, cache_path, clock);
    }

    let session_files = get_all_session_files(projects_dir);
    if session_files.is_empty() {
        return empty_stats();
    }

    let days_back = match range {
        StatsDateRange::SevenDays => 7,
        StatsDateRange::ThirtyDays => 30,
        StatsDateRange::All => unreachable!(),
    };
    let from_date = clock.range_start_date(days_back);
    let stats = process_session_files(
        &session_files,
        &ProcessOptions {
            from_date: Some(from_date),
            to_date: None,
        },
        clock,
    );
    processed_stats_to_claude_code_stats(&stats, clock)
}

/// `getAllSessionFiles` (`src/utils/stats.ts:374-435`). Main session files are
/// any `*.jsonl` directly in a project directory; subagent transcripts are
/// `agent-*.jsonl` under `<project>/<session>/subagents/`. Project entries that
/// are neither directories nor JSONL files are ignored.
pub(crate) fn get_all_session_files(projects_dir: &Path) -> Vec<PathBuf> {
    let Ok(project_entries) = fs::read_dir(projects_dir) else {
        return Vec::new();
    };

    let mut session_files = Vec::new();
    for project_entry in project_entries.flatten() {
        let Ok(file_type) = project_entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let project_dir = project_entry.path();
        let Ok(entries) = fs::read_dir(&project_dir) else {
            continue;
        };

        let mut main_files = Vec::new();
        let mut session_dirs = Vec::new();
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".jsonl"))
            {
                main_files.push(path);
            } else if file_type.is_dir() {
                session_dirs.push(path);
            }
        }

        session_files.extend(main_files);
        for session_dir in session_dirs {
            let subagents_dir = session_dir.join("subagents");
            let Ok(subagent_entries) = fs::read_dir(subagents_dir) else {
                continue;
            };
            for entry in subagent_entries.flatten() {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                let name = entry.file_name().to_string_lossy().into_owned();
                if file_type.is_file() && name.ends_with(".jsonl") && name.starts_with("agent-") {
                    session_files.push(entry.path());
                }
            }
        }
    }
    session_files
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The timezone seam pinned for every fixture: UTC dates and local hours
    /// are supplied instead of read from the host.
    struct FixedClock {
        today: &'static str,
        yesterday: &'static str,
        anchor: &'static str,
        hour_offset: i32,
    }

    impl FixedClock {
        fn utc() -> Self {
            Self {
                today: "2026-08-05",
                yesterday: "2026-08-04",
                anchor: "2026-08-05",
                hour_offset: 0,
            }
        }
    }

    impl StatsClock for FixedClock {
        fn today_date(&self) -> String {
            self.today.to_owned()
        }

        fn yesterday_date(&self) -> String {
            self.yesterday.to_owned()
        }

        fn streak_anchor_date(&self) -> String {
            self.anchor.to_owned()
        }

        fn range_start_date(&self, days_back: u32) -> String {
            let today = NaiveDate::parse_from_str(self.today, "%Y-%m-%d").unwrap();
            today
                .checked_sub_days(Days::new(u64::from(days_back.saturating_sub(1))))
                .unwrap()
                .format("%Y-%m-%d")
                .to_string()
        }

        fn local_hour(&self, timestamp: &DateTime<Utc>) -> u32 {
            (timestamp.hour() as i32 + self.hour_offset).rem_euclid(24) as u32
        }
    }

    fn user(timestamp: &str) -> Value {
        json!({
            "type": "user",
            "timestamp": timestamp,
            "isSidechain": false,
            "message": { "role": "user", "content": "hi" }
        })
    }

    fn assistant(timestamp: &str, model: &str, input: u64, output: u64) -> Value {
        json!({
            "type": "assistant",
            "timestamp": timestamp,
            "isSidechain": false,
            "message": {
                "role": "assistant",
                "model": model,
                "usage": { "input_tokens": input, "output_tokens": output },
                "content": [{ "type": "text", "text": "ok" }]
            }
        })
    }

    fn write_session(
        projects_dir: &Path,
        project: &str,
        session_id: &str,
        entries: &[Value],
    ) -> PathBuf {
        let project_dir = projects_dir.join(project);
        fs::create_dir_all(&project_dir).unwrap();
        let path = project_dir.join(format!("{session_id}.jsonl"));
        let body = entries
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&path, body).unwrap();
        path
    }

    fn write_subagent_session(
        projects_dir: &Path,
        project: &str,
        parent_session_id: &str,
        agent_id: &str,
        entries: &[Value],
    ) -> PathBuf {
        let subagents_dir = projects_dir
            .join(project)
            .join(parent_session_id)
            .join("subagents");
        fs::create_dir_all(&subagents_dir).unwrap();
        let path = subagents_dir.join(format!("agent-{agent_id}.jsonl"));
        let body = entries
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&path, body).unwrap();
        path
    }

    fn write_cache(path: &Path, cache: Value) {
        fs::write(path, serde_json::to_string_pretty(&cache).unwrap()).unwrap();
    }

    fn activity(date: &str) -> DailyActivity {
        DailyActivity {
            date: date.to_owned(),
            message_count: 1,
            session_count: 1,
            tool_call_count: 0,
        }
    }

    /// `stats.ts:643-645` returns `getEmptyStats()` before reading the cache
    /// when the projects tree yields no session files.
    #[test]
    fn empty_projects_directory_returns_empty_stats_without_reading_the_cache() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        write_cache(
            &cache_path,
            json!({
                "version": 3,
                "lastComputedDate": "2026-08-04",
                "dailyActivity": [{ "date": "2026-08-04", "messageCount": 9, "sessionCount": 9, "toolCallCount": 9 }],
                "dailyModelTokens": [],
                "modelUsage": {},
                "totalSessions": 9,
                "totalMessages": 9,
                "longestSession": null,
                "firstSessionDate": "2026-08-04T00:00:00.000Z",
                "hourCounts": { "1": 9 },
                "totalSpeculationTimeSavedMs": 9
            }),
        );

        let stats = aggregate_claude_code_stats(&projects, &cache_path, &FixedClock::utc());
        assert_eq!(stats, empty_stats());
    }

    /// One real JSONL file drives the full intermediate and final shape:
    /// UTC date key, local hour bucket, session duration, tool_use counts,
    /// model token aggregation, synthetic-model skip, and sidechain filtering
    /// (`stats.ts:194-348`).
    #[test]
    fn one_day_activity_counts_messages_tools_and_tokens() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        let session_file = write_session(
            &projects,
            "project-a",
            "session-1",
            &[
                user("2026-08-05T10:00:00.000Z"),
                json!({
                    "type": "assistant",
                    "timestamp": "2026-08-05T10:05:00.000Z",
                    "isSidechain": false,
                    "message": {
                        "role": "assistant",
                        "model": "model-a",
                        "usage": {
                            "input_tokens": 100,
                            "output_tokens": 50,
                            "cache_read_input_tokens": 10,
                            "cache_creation_input_tokens": 5
                        },
                        "content": [{ "type": "tool_use", "id": "tool-1", "name": "Read", "input": {} }]
                    }
                }),
                json!({
                    "type": "assistant",
                    "timestamp": "2026-08-05T10:07:00.000Z",
                    "isSidechain": false,
                    "message": {
                        "role": "assistant",
                        "model": SYNTHETIC_MODEL,
                        "usage": { "input_tokens": 999, "output_tokens": 999 },
                        "content": [{ "type": "tool_use", "id": "tool-2", "name": "Bash", "input": {} }]
                    }
                }),
                json!({
                    "type": "assistant",
                    "timestamp": "2026-08-05T10:10:00.000Z",
                    "isSidechain": false,
                    "message": {
                        "role": "assistant",
                        "model": "model-a",
                        "usage": { "input_tokens": 20, "output_tokens": 5 },
                        "content": [{ "type": "text", "text": "done" }]
                    }
                }),
                json!({
                    "type": "assistant",
                    "timestamp": "2026-08-05T10:20:00.000Z",
                    "isSidechain": true,
                    "message": {
                        "role": "assistant",
                        "model": "side-model",
                        "usage": { "input_tokens": 5000, "output_tokens": 5000 },
                        "content": []
                    }
                }),
                user("2026-08-05T10:30:00.000Z"),
            ],
        );
        let clock = FixedClock::utc();

        let processed = process_session_files(
            std::slice::from_ref(&session_file),
            &ProcessOptions::default(),
            &clock,
        );
        assert_eq!(processed.total_messages, 5, "sidechain is filtered");
        assert_eq!(processed.session_stats.len(), 1);
        assert_eq!(processed.session_stats[0].message_count, 5);
        assert_eq!(processed.session_stats[0].duration, 1_800_000);
        assert_eq!(
            processed.session_stats[0].timestamp,
            "2026-08-05T10:00:00.000Z"
        );
        assert_eq!(processed.hour_counts.get(&10), Some(&1));
        assert_eq!(
            processed.daily_activity,
            vec![DailyActivity {
                date: "2026-08-05".into(),
                message_count: 5,
                session_count: 1,
                tool_call_count: 2,
            }]
        );
        assert_eq!(processed.daily_model_tokens.len(), 1);
        assert_eq!(processed.daily_model_tokens[0].date, "2026-08-05");
        assert_eq!(
            processed.daily_model_tokens[0]
                .tokens_by_model
                .get("model-a"),
            Some(&175)
        );
        assert!(
            !processed.daily_model_tokens[0]
                .tokens_by_model
                .contains_key(SYNTHETIC_MODEL),
            "synthetic usage is skipped"
        );
        let usage = processed.model_usage.get("model-a").unwrap();
        assert_eq!(usage.input_tokens, 120);
        assert_eq!(usage.output_tokens, 55);
        assert_eq!(usage.cache_read_input_tokens, 10);
        assert_eq!(usage.cache_creation_input_tokens, 5);
        assert!(!processed.model_usage.contains_key("side-model"));

        let stats = aggregate_claude_code_stats(&projects, &cache_path, &clock);
        assert_eq!(stats.total_sessions, 1);
        assert_eq!(stats.total_messages, 5);
        assert_eq!(stats.active_days, 1);
        assert_eq!(stats.total_days, 1);
        assert_eq!(stats.daily_activity, processed.daily_activity);
        assert_eq!(stats.daily_model_tokens, processed.daily_model_tokens);
        assert_eq!(
            stats
                .longest_session
                .as_ref()
                .map(|session| session.duration),
            Some(1_800_000)
        );
        assert_eq!(
            stats.first_session_date.as_deref(),
            Some("2026-08-05T10:00:00.000Z")
        );
        assert_eq!(
            stats.last_session_date.as_deref(),
            Some("2026-08-05T10:00:00.000Z")
        );
        assert_eq!(stats.peak_activity_day.as_deref(), Some("2026-08-05"));
        assert_eq!(stats.peak_activity_hour, Some(10));
        assert_eq!(stats.streaks.current_streak, 1);
        assert_eq!(stats.streaks.longest_streak, 1);
        assert_eq!(
            stats.streaks.current_streak_start.as_deref(),
            Some("2026-08-05")
        );
    }

    #[test]
    fn missing_files_and_oversized_records_do_not_abort_the_stats_pass() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let valid = write_session(
            &projects,
            "project-a",
            "valid",
            &[
                user("2026-08-05T10:00:00.000Z"),
                assistant("2026-08-05T10:05:00.000Z", "model-a", 10, 5),
            ],
        );
        let mixed = projects.join("project-a").join("mixed.jsonl");
        let huge = "x".repeat(MAX_JSONL_LINE_BYTES + 64);
        let body = format!(
            "{}\n{huge}\n{}\n",
            user("2026-08-05T11:00:00.000Z"),
            assistant("2026-08-05T11:05:00.000Z", "model-a", 7, 3)
        );
        fs::write(&mixed, body).unwrap();
        let missing = projects.join("project-a").join("missing.jsonl");

        let clock = FixedClock::utc();
        let processed = process_session_files(
            &[missing, mixed.clone(), valid],
            &ProcessOptions::default(),
            &clock,
        );
        assert_eq!(processed.total_messages, 4);
        assert_eq!(processed.session_stats.len(), 2);
        assert_eq!(
            processed
                .model_usage
                .get("model-a")
                .map(|usage| (usage.input_tokens, usage.output_tokens)),
            Some((17, 8))
        );
    }

    #[test]
    fn session_processing_order_is_deterministic_for_equal_timestamps() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let b = write_session(
            &projects,
            "project-a",
            "session-b",
            &[user("2026-08-05T10:00:00.000Z")],
        );
        let a = write_session(
            &projects,
            "project-a",
            "session-a",
            &[user("2026-08-05T10:00:00.000Z")],
        );
        let clock = FixedClock::utc();

        let forward =
            process_session_files(&[a.clone(), b.clone()], &ProcessOptions::default(), &clock);
        let reverse = process_session_files(&[b, a], &ProcessOptions::default(), &clock);
        let ids = |stats: &ProcessedStats| {
            stats
                .session_stats
                .iter()
                .map(|session| session.session_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&forward), ids(&reverse));
        assert_eq!(ids(&forward), ["session-a", "session-b"]);
    }

    /// `calculateStreaks` (`stats.ts:853-931`): the current run is counted
    /// backwards from the anchor; the longest run keeps the first maximum on a
    /// tie because the legacy reducer only replaces on strict `>`.
    #[test]
    fn multi_day_streak_breaks_and_keeps_the_first_longest_run() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        for (session, timestamp) in [
            ("day-1", "2026-08-01T12:00:00.000Z"),
            ("day-2", "2026-08-02T12:00:00.000Z"),
            ("day-4", "2026-08-04T12:00:00.000Z"),
            ("day-5", "2026-08-05T12:00:00.000Z"),
        ] {
            write_session(&projects, "project-a", session, &[user(timestamp)]);
        }

        let stats = aggregate_claude_code_stats(&projects, &cache_path, &FixedClock::utc());
        assert_eq!(stats.total_sessions, 4);
        assert_eq!(stats.total_messages, 4);
        assert_eq!(stats.active_days, 4);
        assert_eq!(stats.total_days, 5);
        assert_eq!(
            stats
                .daily_activity
                .iter()
                .map(|day| day.date.as_str())
                .collect::<Vec<_>>(),
            ["2026-08-01", "2026-08-02", "2026-08-04", "2026-08-05"]
        );
        assert_eq!(stats.streaks.current_streak, 2);
        assert_eq!(
            stats.streaks.current_streak_start.as_deref(),
            Some("2026-08-04")
        );
        assert_eq!(stats.streaks.longest_streak, 2);
        assert_eq!(
            stats.streaks.longest_streak_start.as_deref(),
            Some("2026-08-01")
        );
        assert_eq!(
            stats.streaks.longest_streak_end.as_deref(),
            Some("2026-08-02")
        );
        assert_eq!(stats.peak_activity_day.as_deref(), Some("2026-08-01"));
        assert_eq!(stats.peak_activity_hour, Some(12));
    }

    /// `DailyModelTokens` is sorted by date and sums input+output per model;
    /// `modelUsage` keeps the per-model totals that `Stats.tsx:372` orders by
    /// input+output descending.
    #[test]
    fn daily_model_tokens_sort_by_date_and_aggregate_per_model() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        write_session(
            &projects,
            "project-a",
            "day-3",
            &[
                user("2026-08-03T08:00:00.000Z"),
                assistant("2026-08-03T08:05:00.000Z", "model-b", 30, 0),
                assistant("2026-08-03T08:10:00.000Z", "model-a", 10, 0),
            ],
        );
        write_session(
            &projects,
            "project-b",
            "day-2",
            &[
                user("2026-08-02T08:00:00.000Z"),
                assistant("2026-08-02T08:05:00.000Z", "model-b", 20, 0),
            ],
        );
        write_session(
            &projects,
            "project-c",
            "day-1",
            &[
                user("2026-08-01T08:00:00.000Z"),
                assistant("2026-08-01T08:05:00.000Z", "model-a", 5, 0),
            ],
        );

        let stats = aggregate_claude_code_stats(&projects, &cache_path, &FixedClock::utc());
        assert_eq!(
            stats
                .daily_model_tokens
                .iter()
                .map(|day| day.date.as_str())
                .collect::<Vec<_>>(),
            ["2026-08-01", "2026-08-02", "2026-08-03"]
        );
        let day_three = &stats.daily_model_tokens[2];
        assert_eq!(day_three.tokens_by_model.get("model-a"), Some(&10));
        assert_eq!(day_three.tokens_by_model.get("model-b"), Some(&30));
        assert_eq!(
            day_three
                .tokens_by_model
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["model-a", "model-b"],
            "deterministic map ordering; legacy consumers sort by total"
        );

        assert_eq!(stats.model_usage.get("model-a").unwrap().input_tokens, 15);
        assert_eq!(stats.model_usage.get("model-b").unwrap().input_tokens, 50);
        let mut model_entries = stats.model_usage.iter().collect::<Vec<_>>();
        model_entries.sort_by(|left, right| {
            (right.1.input_tokens + right.1.output_tokens)
                .cmp(&(left.1.input_tokens + left.1.output_tokens))
        });
        assert_eq!(model_entries[0].0, "model-b");
        assert_eq!(model_entries[1].0, "model-a");
    }

    /// `getAllSessionFiles` (`stats.ts:374-435`): every project directory is
    /// aggregated, non-directory entries at the projects root are ignored, and
    /// subagent transcripts contribute tokens but neither a session nor a new
    /// daily-activity row. Their tool calls count only when a main session
    /// already created that day's row (`stats.ts:269-291`).
    #[test]
    fn project_discovery_includes_all_projects_and_treats_subagents_as_token_only() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        write_session(
            &projects,
            "project-a",
            "session-a",
            &[user("2026-08-01T09:00:00.000Z")],
        );
        write_session(
            &projects,
            "project-b",
            "session-b",
            &[user("2026-08-02T09:00:00.000Z")],
        );
        // A file at the projects root is not inside a project directory.
        fs::create_dir_all(&projects).unwrap();
        fs::write(
            projects.join("stray.jsonl"),
            user("2026-08-03T09:00:00.000Z").to_string(),
        )
        .unwrap();
        // A non-JSONL file inside a project directory is not a session.
        fs::write(projects.join("project-a").join("notes.txt"), "ignore me").unwrap();

        write_subagent_session(
            &projects,
            "project-a",
            "parent-session",
            "agent-1",
            &[
                json!({
                    "type": "user",
                    "timestamp": "2026-08-03T09:00:00.000Z",
                    "isSidechain": true,
                    "message": { "role": "user", "content": "task" }
                }),
                json!({
                    "type": "assistant",
                    "timestamp": "2026-08-03T09:05:00.000Z",
                    "isSidechain": true,
                    "message": {
                        "role": "assistant",
                        "model": "model-sub",
                        "usage": { "input_tokens": 7, "output_tokens": 3 },
                        "content": [{ "type": "tool_use", "id": "tool-1", "name": "Bash", "input": {} }]
                    }
                }),
            ],
        );

        let stats = aggregate_claude_code_stats(&projects, &cache_path, &FixedClock::utc());
        assert_eq!(
            stats.total_sessions, 2,
            "stray root file is ignored; subagent is not a session"
        );
        assert_eq!(stats.total_messages, 2);
        assert_eq!(
            stats
                .daily_activity
                .iter()
                .map(|day| day.date.as_str())
                .collect::<Vec<_>>(),
            ["2026-08-01", "2026-08-02"],
            "a subagent does not create a new day's activity row"
        );
        assert_eq!(
            stats.daily_model_tokens.last().unwrap().date,
            "2026-08-03",
            "subagent tokens are still counted"
        );
        assert_eq!(
            stats
                .daily_model_tokens
                .last()
                .unwrap()
                .tokens_by_model
                .get("model-sub"),
            Some(&10)
        );
        assert_eq!(stats.model_usage.get("model-sub").unwrap().input_tokens, 7);
    }

    /// Missing/corrupt/unknown-version caches fall back to `getEmptyCache`
    /// (`statsCache.ts:147-208`) and the files are still aggregated. Each
    /// malformed body deliberately carries totals that would show up if a
    /// partial parse leaked through.
    #[test]
    fn malformed_cache_recovers_to_empty_and_still_aggregates_files() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        write_session(
            &projects,
            "project-a",
            "session-1",
            &[user("2026-08-04T09:00:00.000Z")],
        );

        let malformed = [
            "not json at all".to_owned(),
            json!({
                "version": 99,
                "dailyActivity": [],
                "dailyModelTokens": [],
                "totalSessions": 99,
                "totalMessages": 99
            })
            .to_string(),
            json!({
                "version": 3,
                "totalSessions": 99,
                "totalMessages": 99
            })
            .to_string(),
        ];

        for body in malformed {
            fs::write(&cache_path, body).unwrap();
            let stats = aggregate_claude_code_stats(&projects, &cache_path, &FixedClock::utc());
            assert_eq!(
                stats.total_sessions, 1,
                "a malformed cache must not leak its totals"
            );
            assert_eq!(stats.total_messages, 1);
            assert_eq!(stats.active_days, 1);
        }
    }

    /// `migrateStatsCache` (`statsCache.ts:107-141`): v1/v2 caches keep their
    /// historical aggregates and are promoted to v3 in memory.
    #[test]
    fn v1_v2_cache_is_migrated_in_memory() {
        let root = tempfile::tempdir().unwrap();
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        write_cache(
            &cache_path,
            json!({
                "version": 2,
                "lastComputedDate": "2026-08-01",
                "dailyActivity": [{ "date": "2026-08-01", "messageCount": 2, "sessionCount": 1, "toolCallCount": 1 }],
                "dailyModelTokens": [{ "date": "2026-08-01", "tokensByModel": { "model-a": 40 } }],
                "modelUsage": {},
                "totalSessions": 1,
                "totalMessages": 2,
                "longestSession": null,
                "firstSessionDate": "2026-08-01T09:00:00.000Z",
                "hourCounts": { "9": 1 },
                "totalSpeculationTimeSavedMs": 0
            }),
        );

        let cache = load_stats_cache(&cache_path);
        assert_eq!(cache.version, STATS_CACHE_VERSION);
        assert_eq!(cache.last_computed_date.as_deref(), Some("2026-08-01"));
        assert_eq!(cache.daily_activity.len(), 1);
        assert_eq!(
            cache.daily_model_tokens[0].tokens_by_model.get("model-a"),
            Some(&40)
        );
        assert_eq!(cache.hour_counts.get(&9), Some(&1));
    }

    /// The v3 cache shape is read field-for-field and merged with today's live
    /// pass exactly as `cacheToStats` does (`stats.ts:440-634`): sums for
    /// tokens/counts, `max` for the two limits, strict `>` for the longest
    /// session (a tie keeps the cache entry), and first-maximum for hour/day
    /// peaks.
    #[test]
    fn v3_cache_merges_historical_days_with_today() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        write_cache(
            &cache_path,
            json!({
                "version": 3,
                "lastComputedDate": "2026-08-03",
                "dailyActivity": [
                    { "date": "2026-08-03", "messageCount": 2, "sessionCount": 1, "toolCallCount": 1 }
                ],
                "dailyModelTokens": [
                    { "date": "2026-08-03", "tokensByModel": { "model-a": 50 } }
                ],
                "modelUsage": {
                    "model-a": {
                        "inputTokens": 10,
                        "outputTokens": 5,
                        "cacheReadInputTokens": 1,
                        "cacheCreationInputTokens": 2,
                        "webSearchRequests": 0,
                        "costUSD": 0.25,
                        "contextWindow": 1000,
                        "maxOutputTokens": 100
                    }
                },
                "totalSessions": 1,
                "totalMessages": 2,
                "longestSession": {
                    "sessionId": "old",
                    "duration": 600000,
                    "messageCount": 2,
                    "timestamp": "2026-08-03T09:00:00.000Z"
                },
                "firstSessionDate": "2026-08-03T09:00:00.000Z",
                "hourCounts": { "9": 1 },
                "totalSpeculationTimeSavedMs": 1234
            }),
        );
        write_session(
            &projects,
            "project-a",
            "today",
            &[
                user("2026-08-05T10:00:00.000Z"),
                json!({
                    "type": "assistant",
                    "timestamp": "2026-08-05T10:05:00.000Z",
                    "isSidechain": false,
                    "message": {
                        "role": "assistant",
                        "model": "model-a",
                        "usage": {
                            "input_tokens": 20,
                            "output_tokens": 10,
                            "cache_read_input_tokens": 3,
                            "cache_creation_input_tokens": 4
                        },
                        "content": []
                    }
                }),
                user("2026-08-05T10:10:00.000Z"),
            ],
        );

        let stats = aggregate_claude_code_stats(&projects, &cache_path, &FixedClock::utc());
        assert_eq!(stats.total_sessions, 2);
        assert_eq!(stats.total_messages, 5);
        assert_eq!(stats.active_days, 2);
        assert_eq!(stats.total_days, 4);
        assert_eq!(
            stats
                .daily_activity
                .iter()
                .map(|day| (
                    day.date.as_str(),
                    day.message_count,
                    day.session_count,
                    day.tool_call_count
                ))
                .collect::<Vec<_>>(),
            [("2026-08-03", 2, 1, 1), ("2026-08-05", 3, 1, 0)]
        );
        assert_eq!(stats.daily_model_tokens.len(), 2);
        assert_eq!(
            stats.daily_model_tokens[0].tokens_by_model.get("model-a"),
            Some(&50)
        );
        assert_eq!(
            stats.daily_model_tokens[1].tokens_by_model.get("model-a"),
            Some(&30)
        );

        let usage = stats.model_usage.get("model-a").unwrap();
        assert_eq!(usage.input_tokens, 30);
        assert_eq!(usage.output_tokens, 15);
        assert_eq!(usage.cache_read_input_tokens, 4);
        assert_eq!(usage.cache_creation_input_tokens, 6);
        assert_eq!(usage.cost_usd, 0.25);
        assert_eq!(usage.context_window, 1000);
        assert_eq!(usage.max_output_tokens, 100);
        assert_eq!(usage.web_search_requests, 0);

        assert_eq!(
            stats
                .longest_session
                .as_ref()
                .map(|session| session.session_id.as_str()),
            Some("old"),
            "strict > keeps the cache session on a duration tie"
        );
        assert_eq!(
            stats.first_session_date.as_deref(),
            Some("2026-08-03T09:00:00.000Z")
        );
        assert_eq!(
            stats.last_session_date.as_deref(),
            Some("2026-08-05T10:00:00.000Z")
        );
        assert_eq!(stats.peak_activity_day.as_deref(), Some("2026-08-05"));
        assert_eq!(
            stats.peak_activity_hour,
            Some(9),
            "first hour wins a count tie (numeric key order)"
        );
        assert_eq!(stats.total_speculation_time_saved_ms, 1234);
    }

    #[test]
    fn cache_merges_saturate_instead_of_overflowing() {
        let mut cache = empty_stats_cache();
        cache.total_sessions = u64::MAX;
        cache.total_messages = u64::MAX;
        cache.total_speculation_time_saved_ms = u64::MAX;
        cache.hour_counts.insert(9, u64::MAX);
        cache.daily_activity.push(DailyActivity {
            date: "2026-08-05".into(),
            message_count: u64::MAX,
            session_count: u64::MAX,
            tool_call_count: u64::MAX,
        });
        cache.daily_model_tokens.push(DailyModelTokens {
            date: "2026-08-05".into(),
            tokens_by_model: BTreeMap::from([("model-a".into(), u64::MAX)]),
        });
        cache.model_usage.insert(
            "model-a".into(),
            ModelUsage {
                input_tokens: u64::MAX,
                output_tokens: u64::MAX,
                cache_read_input_tokens: u64::MAX,
                cache_creation_input_tokens: u64::MAX,
                web_search_requests: u64::MAX,
                ..ModelUsage::default()
            },
        );

        let mut incoming = ProcessedStats::default();
        incoming.total_messages = 5;
        incoming.total_speculation_time_saved_ms = 5;
        incoming.hour_counts.insert(9, 5);
        incoming.session_stats.push(SessionStats {
            session_id: "new".into(),
            duration: 1,
            message_count: 5,
            timestamp: "2026-08-05T10:00:00.000Z".into(),
        });
        incoming.daily_activity.push(DailyActivity {
            date: "2026-08-05".into(),
            message_count: 5,
            session_count: 5,
            tool_call_count: 5,
        });
        incoming.daily_model_tokens.push(DailyModelTokens {
            date: "2026-08-05".into(),
            tokens_by_model: BTreeMap::from([("model-a".into(), 5)]),
        });
        incoming.model_usage.insert(
            "model-a".into(),
            ModelUsage {
                input_tokens: 5,
                output_tokens: 5,
                cache_read_input_tokens: 5,
                cache_creation_input_tokens: 5,
                web_search_requests: 5,
                ..ModelUsage::default()
            },
        );

        let merged = merge_cache_with_new_stats(&cache, &incoming, "2026-08-05");
        assert_eq!(merged.total_sessions, u64::MAX);
        assert_eq!(merged.total_messages, u64::MAX);
        assert_eq!(merged.total_speculation_time_saved_ms, u64::MAX);
        assert_eq!(merged.hour_counts[&9], u64::MAX);
        assert_eq!(merged.daily_activity[0].message_count, u64::MAX);
        assert_eq!(merged.daily_activity[0].session_count, u64::MAX);
        assert_eq!(merged.daily_activity[0].tool_call_count, u64::MAX);
        assert_eq!(
            merged.daily_model_tokens[0].tokens_by_model["model-a"],
            u64::MAX
        );
        let usage = &merged.model_usage["model-a"];
        assert_eq!(usage.input_tokens, u64::MAX);
        assert_eq!(usage.output_tokens, u64::MAX);
        assert_eq!(usage.cache_read_input_tokens, u64::MAX);
        assert_eq!(usage.cache_creation_input_tokens, u64::MAX);
        assert_eq!(usage.web_search_requests, u64::MAX);
    }

    #[test]
    fn token_totals_saturate_with_extreme_usage_numbers() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        write_session(
            &projects,
            "project-a",
            "extreme",
            &[
                user("2026-08-05T10:00:00.000Z"),
                assistant("2026-08-05T10:01:00.000Z", "model-a", u64::MAX, u64::MAX),
            ],
        );
        let processed = process_session_files(
            &[projects.join("project-a").join("extreme.jsonl")],
            &ProcessOptions {
                from_date: Some("2026-08-05".into()),
                to_date: Some("2026-08-05".into()),
            },
            &FixedClock::utc(),
        );
        assert_eq!(
            processed.daily_model_tokens[0].tokens_by_model["model-a"],
            u64::MAX
        );
        let usage = &processed.model_usage["model-a"];
        assert_eq!(usage.input_tokens, u64::MAX);
        assert_eq!(usage.output_tokens, u64::MAX);
    }

    /// A cache whose `lastComputedDate` is already yesterday is current: the
    /// historical files are not reprocessed, only today's live pass runs
    /// (`stats.ts:672-695`).
    #[test]
    fn current_cache_does_not_reprocess_historical_files() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        write_cache(
            &cache_path,
            json!({
                "version": 3,
                "lastComputedDate": "2026-08-04",
                "dailyActivity": [
                    { "date": "2026-08-04", "messageCount": 2, "sessionCount": 1, "toolCallCount": 1 }
                ],
                "dailyModelTokens": [],
                "modelUsage": {},
                "totalSessions": 5,
                "totalMessages": 10,
                "longestSession": null,
                "firstSessionDate": "2026-08-04T09:00:00.000Z",
                "hourCounts": { "9": 1 },
                "totalSpeculationTimeSavedMs": 0
            }),
        );
        write_session(
            &projects,
            "project-a",
            "historical",
            &[user("2026-08-04T09:00:00.000Z")],
        );
        write_session(
            &projects,
            "project-a",
            "today",
            &[user("2026-08-05T09:00:00.000Z")],
        );

        let stats = aggregate_claude_code_stats(&projects, &cache_path, &FixedClock::utc());
        assert_eq!(stats.total_sessions, 6);
        assert_eq!(stats.total_messages, 11);
        assert_eq!(
            stats
                .daily_activity
                .iter()
                .map(|day| (day.date.as_str(), day.message_count))
                .collect::<Vec<_>>(),
            [("2026-08-04", 2), ("2026-08-05", 1)],
            "the 08-04 file must not be added on top of the cache"
        );
    }

    /// The current-streak anchor is `toDateString(local midnight today)`, not
    /// the UTC "today" (`stats.ts:864-883`). On UTC+08:00 those differ, and the
    /// legacy screen counts from the previous UTC day.
    #[test]
    fn current_streak_uses_the_local_midnight_utc_anchor_like_legacy() {
        let days = vec![activity("2026-08-03"), activity("2026-08-04")];
        let shanghai_like = FixedClock {
            anchor: "2026-08-04",
            ..FixedClock::utc()
        };
        let streaks = calculate_streaks(&days, &shanghai_like);
        assert_eq!(
            streaks.current_streak, 2,
            "the anchor is 08-04 even though UTC today is 08-05"
        );
        assert_eq!(streaks.current_streak_start.as_deref(), Some("2026-08-03"));

        let utc_like = FixedClock::utc();
        let streaks = calculate_streaks(&days, &utc_like);
        assert_eq!(
            streaks.current_streak, 0,
            "with a UTC anchor, 08-05 is absent and the run stops immediately"
        );
    }

    /// The `'7d'`/`'30d'` branches bypass the cache and start at the date
    /// derived from the selected window; older files are excluded by
    /// `processSessionFiles`' filter (`stats.ts:718-743`).
    #[test]
    fn range_aggregation_uses_the_selected_window() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        write_session(
            &projects,
            "project-a",
            "too-old",
            &[user("2026-07-29T09:00:00.000Z")],
        );
        write_session(
            &projects,
            "project-a",
            "range-start",
            &[user("2026-07-30T09:00:00.000Z")],
        );
        write_session(
            &projects,
            "project-a",
            "today",
            &[user("2026-08-05T09:00:00.000Z")],
        );

        let clock = FixedClock::utc();
        let seven_days = aggregate_claude_code_stats_for_range(
            &projects,
            &cache_path,
            StatsDateRange::SevenDays,
            &clock,
        );
        assert_eq!(seven_days.total_sessions, 2);
        assert_eq!(seven_days.total_messages, 2);
        assert_eq!(
            seven_days
                .daily_activity
                .iter()
                .map(|day| day.date.as_str())
                .collect::<Vec<_>>(),
            ["2026-07-30", "2026-08-05"]
        );
        assert_eq!(seven_days.total_days, 7);

        let thirty_days = aggregate_claude_code_stats_for_range(
            &projects,
            &cache_path,
            StatsDateRange::ThirtyDays,
            &clock,
        );
        assert_eq!(thirty_days.total_sessions, 3);
        assert_eq!(
            thirty_days
                .daily_activity
                .iter()
                .map(|day| day.date.as_str())
                .collect::<Vec<_>>(),
            ["2026-07-29", "2026-07-30", "2026-08-05"]
        );
        assert_eq!(thirty_days.total_days, 8);
    }

    /// `speculation-accept` is accumulated before the empty-message guard
    /// (`stats.ts:197-205`), so a file with no transcript messages still adds
    /// to `totalSpeculationTimeSavedMs`.
    #[test]
    fn speculation_accept_counts_even_without_transcript_messages() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let cache_path = root.path().join(STATS_CACHE_FILENAME);
        write_session(
            &projects,
            "project-a",
            "speculation",
            &[json!({
                "type": "speculation-accept",
                "timestamp": "2026-08-05T09:00:00.000Z",
                "timeSavedMs": 500
            })],
        );
        write_session(
            &projects,
            "project-a",
            "session",
            &[user("2026-08-05T10:00:00.000Z")],
        );

        let stats = aggregate_claude_code_stats(&projects, &cache_path, &FixedClock::utc());
        assert_eq!(stats.total_sessions, 1);
        assert_eq!(stats.total_speculation_time_saved_ms, 500);
    }

    /// `stats.ts:143-160`: a bounded pass drops a file whose **mtime** date is
    /// before `fromDate` without reading it, even when the file's first message
    /// timestamp would pass the later date filter.
    #[test]
    fn from_date_mtime_filter_skips_untouched_files() {
        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join("projects");
        let path = write_session(
            &projects,
            "project-a",
            "clock-skewed",
            &[user("2026-08-05T10:00:00.000Z")],
        );
        let mtime = parse_legacy_timestamp("2026-08-01T00:00:00.000Z")
            .unwrap()
            .timestamp();
        filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(mtime, 0)).unwrap();

        let clock = FixedClock::utc();
        let filtered = process_session_files(
            std::slice::from_ref(&path),
            &ProcessOptions {
                from_date: Some("2026-08-04".into()),
                to_date: None,
            },
            &clock,
        );
        assert!(
            filtered.session_stats.is_empty(),
            "the old mtime must skip the file before its 08-05 message date is read"
        );
        assert!(filtered.daily_activity.is_empty());

        let unfiltered = process_session_files(
            std::slice::from_ref(&path),
            &ProcessOptions::default(),
            &clock,
        );
        assert_eq!(unfiltered.session_stats.len(), 1);
    }
}
