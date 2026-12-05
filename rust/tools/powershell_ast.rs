//! Port of the PowerShell **parser value layer** that
//! [`super::powershell_security`] and the sibling PowerShell validators consume:
//! the `ParsedPowerShellCommand` / `ParsedCommandElement` / `ParsedStatement`
//! shapes from `src/utils/powershell/parser.ts`, plus the pure helpers
//! `getAllCommands`, `getAllCommandNames`, `hasCommandNamed`,
//! `getVariablesByScope`, `deriveSecurityFlags`, `commandHasArg`,
//! `commandHasArgAbbreviation`, `isPowerShellParameter`, `classifyCommandName`,
//! `stripModulePrefix`, `isNullRedirectionTarget` and the two constant tables
//! (`COMMON_ALIASES`, `PS_TOKENIZER_DASH_CHARS`).
//!
//! The parser seam (`parse_power_shell_command`) spawns PowerShell and runs a
//! bounded embedded script that walks the native AST and emits the same JSON
//! shape as the legacy `PARSE_SCRIPT_BODY` (`parser.ts:315`). This module owns
//! both that process seam and the **JSON → typed AST** transform
//! (`transformRawOutput` / `transformCommandAst` / `transformStatement` /
//! `mapElementType`) and every pure predicate downstream code runs over it.
//! Deserializing the pwsh JSON into [`PsParsed`] is therefore the integration
//! point: the shape is field-for-field the legacy `ParsedPowerShellCommand`.
//!
//! Faithfulness notes:
//!
//! * `COMMON_ALIASES` is built on `Object.create(null)` in TS (`parser.ts:1326`)
//!   specifically so names like `constructor` or `__toString` cannot resolve
//!   through the prototype chain. A Rust `HashMap` gives that property for
//!   free; the corpus pins it anyway.
//! * The TS map's *values* are canonical-case (`"Get-ChildItem"`); every caller
//!   lowercases after lookup. [`common_aliases`] stores them as written and
//!   [`resolve_alias`] returns the lowercased form, which is what the callers
//!   actually use.
//! * `deriveSecurityFlags` (`parser.ts:1728`) reads `parsed.variables`
//!   unconditionally — a parse-failed result still carries `variables: []`, so
//!   the flags are computable for every result.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use std::{env, thread};

// ============================================================================
// Value types — `parser.ts:17-197`
// ============================================================================

/// `PipelineElementType` (`parser.ts:17`) — the AST node kind of a pipeline
/// element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum PipelineElementType {
    CommandAst,
    CommandExpressionAst,
    ParenExpressionAst,
}

/// `CommandElementType` (`parser.ts:27`) — the AST node kind of one command
/// element (name or argument).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum CommandElementType {
    ScriptBlock,
    SubExpression,
    ExpandableString,
    MemberInvocation,
    Variable,
    StringConstant,
    Parameter,
    Other,
}

/// `CommandElementChild` (`parser.ts:43`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PsCommandElementChild {
    pub r#type: CommandElementType,
    pub text: String,
}

/// `StatementType` (`parser.ts:52`). Unmapped raw types become
/// `UnknownStatementAst` — see [`map_statement_type`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum StatementType {
    PipelineAst,
    PipelineChainAst,
    AssignmentStatementAst,
    IfStatementAst,
    ForStatementAst,
    ForEachStatementAst,
    WhileStatementAst,
    DoWhileStatementAst,
    DoUntilStatementAst,
    SwitchStatementAst,
    TryStatementAst,
    TrapStatementAst,
    FunctionDefinitionAst,
    DataStatementAst,
    UnknownStatementAst,
}

/// `ParsedRedirection` (`parser.ts:100`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PsRedirection {
    pub operator: String,
    pub target: String,
    pub is_merging: bool,
}

/// `ParsedCommandElement` (`parser.ts:72`) — one command invocation inside a
/// pipeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PsCommandElement {
    pub name: String,
    pub name_type: String,
    pub element_type: PipelineElementType,
    pub args: Vec<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_types: Option<Vec<CommandElementType>>,
    /// Aligned with `args` (`children[i]` ↔ `args[i]` ↔ `elementTypes[i+1]`).
    /// `Some(vec![])` means "no children", which the legacy code represents as
    /// an absent key — see [`PsCommandElement::children_for`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<Option<Vec<PsCommandElementChild>>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirections: Option<Vec<PsRedirection>>,
}

impl PsCommandElement {
    /// The legacy optional `children` key: `None` when absent, otherwise the
    /// per-arg child lists (each possibly `None`).
    pub fn children_for(&self, index: usize) -> Option<&[PsCommandElementChild]> {
        self.children.as_ref()?.get(index)?.as_deref()
    }

    /// `elementTypes[i]` when present.
    pub fn element_type_at(&self, index: usize) -> Option<CommandElementType> {
        self.element_types.as_ref()?.get(index).copied()
    }
}

/// `ParsedStatement.securityPatterns` (`parser.ts:135`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PsSecurityPatterns {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_member_invocations: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_sub_expressions: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_expandable_strings: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_script_blocks: Option<bool>,
}

/// `ParsedStatement` (`parser.ts:113`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PsStatement {
    pub statement_type: StatementType,
    pub commands: Vec<PsCommandElement>,
    pub redirections: Vec<PsRedirection>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_commands: Option<Vec<PsCommandElement>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_patterns: Option<PsSecurityPatterns>,
}

/// `ParsedVariable` (`parser.ts:146`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PsVariable {
    pub path: String,
    pub is_splatted: bool,
}

/// `ParseError` (`parser.ts:156`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PsParseError {
    pub message: String,
    #[serde(rename = "errorId")]
    pub error_id: String,
}

/// `ParsedPowerShellCommand` (`parser.ts:164`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PsParsed {
    pub valid: bool,
    pub errors: Vec<PsParseError>,
    pub statements: Vec<PsStatement>,
    pub variables: Vec<PsVariable>,
    pub has_stop_parsing: bool,
    pub original_command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_literals: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_using_statements: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_script_requirements: Option<bool>,
}

impl PsParsed {
    /// The `valid: false` shape `makeInvalidResult` (`parser.ts:653`) builds:
    /// no statements, no variables, one error.
    pub fn invalid(command: &str, message: &str, error_id: &str) -> Self {
        Self {
            valid: false,
            errors: vec![PsParseError {
                message: message.to_string(),
                error_id: error_id.to_string(),
            }],
            statements: Vec::new(),
            variables: Vec::new(),
            has_stop_parsing: false,
            original_command: command.to_string(),
            type_literals: None,
            has_using_statements: None,
            has_script_requirements: None,
        }
    }
}

/// Parse a command with PowerShell's native `System.Management.Automation`
/// parser and return the same value shape as the legacy `parsePowerShellCommand`
/// helper.  The TypeScript implementation shells out to the same parser; doing
/// that here keeps the permission path AST backed on Windows while retaining a
/// conservative fallback on hosts without PowerShell.
///
/// The command is UTF-8/base64 encoded before it is embedded in the parser
/// script and the complete script is passed through `-EncodedCommand`.  This
/// prevents command text from becoming PowerShell source and avoids quoting
/// differences between PowerShell 5.1 and pwsh 7.  A bounded wait keeps a
/// broken host from stalling the permission loop indefinitely; the bound is
/// measured, not guessed — see [`DEFAULT_PARSE_TIMEOUT_MS`].
static POWERSHELL_PARSE_CACHE: OnceLock<std::sync::Mutex<HashMap<String, Option<PsParsed>>>> =
    OnceLock::new();

/// Concurrent parser spawns are capped at this.
///
/// Measured on this 20-core host, spawning N parses at once:
///
/// | N | slowest |
/// |---|---------|
/// | 2 | 5.8 s |
/// | 4 | 6.1 s |
/// | 8 | 10.4 s (re-measured warm: 25.2 s under sibling-process contention) |
/// | 16 | 21.5 s |
///
/// PowerShell 5.1 cold start is dominated by work the OS serialises (image
/// load, .NET JIT, the assembly/NGEN path), so past ~4 the spawns queue inside
/// the machine and *every* one gets slower — a fixed bound then starts killing
/// parses that would have succeeded.  Capping at the measured knee keeps the
/// queue from becoming the thing that overruns the bound; [`DEFAULT_PARSE_TIMEOUT_MS`]
/// is sized separately, for a cold *single* parse.
///
/// Past the knee the caller waits for a slot, and if none frees up within the
/// overall ceiling it gets `None`: the permission path then falls back to the
/// narrow lexical gate, which can only ever auto-allow *fewer* commands.  A
/// queue with no ceiling is the wrong shape here — it would stall the turn, and
/// raising the timeout instead would let one burst of 16 eat 20 s each.
const MAX_CONCURRENT_PARSERS: usize = 4;

/// Slot counter for [`MAX_CONCURRENT_PARSERS`].  `std::sync::Semaphore` is
/// still unstable on this toolchain (1.98), so this is the same thing built on
/// an atomic counter: decrement-to-take, restore-on-drop.  A take only happens
/// when the count is `> 0`, so it can never underflow past the cap.
static PARSER_SLOTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(MAX_CONCURRENT_PARSERS);

/// A held parser slot.  Release lives in `Drop`, so a panic anywhere in the
/// parse path cannot leak the slot and permanently starve the gate.
struct ParserPermit;

impl Drop for ParserPermit {
    fn drop(&mut self) {
        PARSER_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

/// Take a parser slot, waiting up to `budget` for one.  Polls rather than
/// blocking: the wait has to stay interruptible by the caller's overall
/// deadline, which is shared with the spawn attempts.
fn acquire_parser_slot(budget: Duration) -> Option<ParserPermit> {
    use std::sync::atomic::Ordering;
    let until = Instant::now() + budget;
    loop {
        // Decrement only when the count is provably non-zero, so the counter can
        // never wrap to a huge value and let an unbounded number of spawns in.
        // `fetch_update` is the 1.98-compatible spelling of the method renamed
        // to `try_update` in 1.100; this crate's MSRV is 1.98.
        #[allow(deprecated)]
        let taken = PARSER_SLOTS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            if n > 0 { Some(n - 1) } else { None }
        });
        if taken.is_ok() {
            return Some(ParserPermit);
        }
        if Instant::now() >= until {
            return None;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// One parser invocation may not exceed this.
///
/// Measured on this host (Windows PowerShell 5.1.26100.1882, no pwsh 7
/// installed — `where pwsh.exe` fails, so `candidate_executables` always falls
/// through to 5.1) with the SHIPPED script, extracted from this file and
/// spawned exactly as [`run_parser`] does:
///
/// | condition | samples | result |
/// |---|---|---|
/// | sequential, host recently used | 12 | 5097-5341 ms (median 5210) |
/// | first parse after 120 s idle | 1 | **10410 ms**, then 5699/5173/5213 |
/// | first parse after 90 s idle, 5 rounds | 5 | 9854 / 5198 / 5247 / 6597 / 5689 |
/// | 4 concurrent (the [`MAX_CONCURRENT_PARSERS`] cap) | 4 | slowest 5854 ms |
/// | 8 concurrent (past the cap, i.e. other processes contending) | 8 | slowest **25190 ms** |
/// | bare `powershell.exe -Command 1+1`, no script | 16 | 4956-12090 ms |
///
/// **Why 10 s was wrong, and why the value moved.** The previous calibration
/// ("10_000 ms is the measured worst case (7.2 s) with ~40% headroom") was taken
/// from the *sequential-after-use* row — a warm host. It was never checked
/// against a cold one. The idle-start rows above are the cold case, and of six
/// cold observations one exceeded 10 s outright (10410 ms) and one came within
/// 146 ms of it (9854 ms) — the bound sat *at* the observed worst cold start
/// instead of above it, so a healthy first parse after an idle gap was a coin
/// toss. That is not a parser failure and fail-closed was never meant to describe
/// one; a bound that rejects correct behaviour just trains everyone to read the
/// red as weather. The `cargo seam test` row is the same experiment through the
/// real binary: 2 of 10 alone-runs red, each with the timeout kind, none with a
/// parser error.
///
/// 15_000 ms is the cold p-max (10.4 s) plus a 44% margin — the same margin the
/// old comment claimed, applied to the number that was actually the worst case.
/// Two things keep this fail-closed rather than loose:
///
/// * the ceiling is unchanged in SHAPE — one bound per attempt, two attempts, and
///   a slot wait sharing that same `bound * 2` deadline (see `overall_deadline`
///   below), so a caller can still never wait more than two bounds. Its VALUE
///   moves with the bound, though, and that is the real cost of this change: the
///   worst case on the permission path goes from 20 s to **30 s**. It is a worst
///   case reachable only by a host that spends two full bounds failing, and the
///   alternative was a 20 s ceiling that cut off healthy parses at 10 s; say so
///   if this bound is ever revisited upward again.
/// * the cap stays at 4, because the 25 s row is what happens PAST the cap. The
///   bound is sized for a cold single parse, not for a stampede; raising it to
///   cover 8-at-once would put the permission path 25 s from an answer, which is
///   the failure the cap exists to prevent.
///
/// Legacy's default is 5_000 ms (`parser.ts:207`) because its reference host has
/// a warm pwsh 7 at ~450 ms (`parser.ts:201`).  On a 5.1-only host that default
/// sits *below* the cold start — every parse times out, `None` comes back, and
/// the gate silently degrades to the argument-free lexical fallback.
///
/// The value is pinned by `documented_bound_clears_the_measured_cold_start`,
/// which fails if the bound is ever moved back below the cold p-max it was set
/// from.
const DEFAULT_PARSE_TIMEOUT_MS: u64 = 15_000;
/// The worst cold-start parse measured on this host (first real parse after a
/// 120 s idle gap, shipped script). The bound above is this number plus 44%; the
/// pin test compares the two so a future edit has to beat the measurement, not
/// just pick a smaller constant.
const MEASURED_COLD_START_P_MAX_MS: u64 = 10_410;

// The same pin as `documented_bound_clears_the_measured_cold_start`, at compile
// time: lowering the bound below what was actually measured now breaks the build
// rather than rotating reds through the next twelve gates.  This also serves as
// the production use of the measured constant.
const _: () = assert!(DEFAULT_PARSE_TIMEOUT_MS > MEASURED_COLD_START_P_MAX_MS);

/// Legacy reads `CLAUDE_CODE_PWSH_PARSE_TIMEOUT_MS` the same way
/// (`parser.ts:208-215`): a positive integer wins, anything else falls back.
fn parse_timeout() -> Duration {
    let raw = env::var("CODENESS_PWSH_PARSE_TIMEOUT_MS")
        .ok()
        .or_else(|| env::var("CLAUDE_CODE_PWSH_PARSE_TIMEOUT_MS").ok());
    if let Some(ms) = raw.and_then(|v| v.trim().parse::<u64>().ok())
        && ms > 0
    {
        return Duration::from_millis(ms);
    }
    Duration::from_millis(DEFAULT_PARSE_TIMEOUT_MS)
}

/// What the most recent failed parse attempt actually was, as a one-line
/// diagnosis.
///
/// This exists because `parse_power_shell_command` answers `None` to FIVE
/// different situations — no slot freed, the spawn failed, the host exited
/// non-zero, the host answered with nothing usable, and the host took too long
/// — and a single red seam test cannot be triaged from the word `None`.  On this
/// box the timeout kind was firing for ordinary Windows PowerShell COLD START, so
/// every real parser failure was reported in the same voice as host startup
/// noise.  Recording the kind makes the two distinguishable at a glance WITHOUT
/// changing what any caller sees: the value semantics, the retry policy and the
/// fail-closed `None` are all exactly as they were.
///
/// Last-failure (not first), because the seam makes up to two attempts per
/// candidate and it is the final one that produced the answer.
static LAST_PARSE_FAILURE: OnceLock<std::sync::Mutex<String>> = OnceLock::new();

fn record_parse_failure(detail: impl Into<String>) {
    let slot = LAST_PARSE_FAILURE.get_or_init(|| std::sync::Mutex::new(String::new()));
    // A poisoned lock here means a test panicked mid-write; the diagnosis is
    // diagnostic only, so take the value rather than lose it.
    if let Ok(mut guard) = slot.lock() {
        *guard = detail.into();
    }
}

/// The last recorded parse failure, or `"no failed attempt recorded"` before
/// anything has failed.  Read by the seam's own debug line and by the
/// fail-closed test panic.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn last_parse_failure() -> String {
    LAST_PARSE_FAILURE
        .get()
        .and_then(|slot| slot.lock().ok().map(|guard| guard.clone()))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "no failed attempt recorded".to_owned())
}

/// The executable that produced a usable parse, resolved at most once per
/// process.  `Some(path)` is the parser-backed verdict; `None` means no
/// candidate could even be spawned, so the process stops paying a failed spawn
/// per command.  Legacy memoizes exactly this decision
/// (`getCachedPowerShellPath`, `parser.ts:1156`; `powershellDetection.ts:65`),
/// including the negative one.
///
/// A candidate that spawns but times out or emits unusable JSON deliberately
/// leaves the verdict *unset*: legacy treats spawn/timeout/JSON failures as
/// transient and evicts them so a later call retries
/// (`TRANSIENT_ERROR_IDS`, `parser.ts:1267-1273`).
static PARSER_EXE: OnceLock<Option<String>> = OnceLock::new();

pub fn parse_power_shell_command(command: &str) -> Option<PsParsed> {
    let cache = POWERSHELL_PARSE_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(cached) = guard.get(command) {
            return cached.clone();
        }
    }
    let parsed = parse_power_shell_command_uncached(command);
    // Legacy evicts transient failures and keeps deterministic ones
    // (`TRANSIENT_ERROR_IDS` + the post-resolve delete, `parser.ts:1263-1293`).
    // `None` here conflates two cases: "this host has no usable parser at all"
    // (`PARSER_EXE` settled to `None`, deterministic — caching it is the point)
    // and "this spawn timed out or answered unusably" (transient).  Caching the
    // transient kind would let one load spike degrade that command for the whole
    // process, and degrading to the argument-free lexical fallback is exactly
    // the silent failure this lane exists to make loud.
    let transient_none = parsed.is_none() && !matches!(PARSER_EXE.get(), Some(None));
    if !transient_none {
        if let Ok(mut guard) = cache.lock() {
            if guard.len() >= 256 {
                guard.clear();
            }
            guard.insert(command.to_owned(), parsed.clone());
        }
    }
    parsed
}

/// Candidate order matches legacy: an explicit override, then `pwsh` (PowerShell
/// 7+, which is the fast path), then `powershell` (5.1).
fn candidate_executables() -> Vec<String> {
    let mut candidates = Vec::new();
    if let Ok(path) = env::var("CODENESS_POWERSHELL_PATH")
        && !path.trim().is_empty()
    {
        candidates.push(path);
    }
    if cfg!(windows) {
        candidates.extend(["pwsh.exe".to_owned(), "powershell.exe".to_owned()]);
    } else {
        candidates.extend(["pwsh".to_owned(), "powershell".to_owned()]);
    }
    candidates
}

/// `WINDOWS_ARGV_CAP`/`FIXED_ARGV_OVERHEAD`/`ENCODED_CMD_WRAPPER`/
/// `SAFETY_MARGIN` (`parser.ts:611-621`) and the two derived budgets
/// (`:622-641`). The unit on BOTH platforms is UTF-8 BYTES of the command
/// (`:626`, `:637`), which is the point of the gate: `command.chars().count()`
/// under-reports a CJK command by up to 3x and a too-long `-EncodedCommand`
/// overflows `CreateProcess`, yielding `valid:false` and silently degrading
/// every AST-based deny rule to ask (legacy "Finding #36", `:1140-1143`).
///
/// The Windows number is DERIVED, not hardcoded, and it is derived from *this
/// port's* script body (`POWERSHELL_PARSE_SCRIPT.chars().count()`), not from
/// legacy's literal `WINDOWS_MAX_COMMAND_LENGTH`. Legacy exports its own value
/// "for drift-guard tests" precisely because the subtraction of
/// `PARSE_SCRIPT_BODY.length` is body-dependent; this build ships a different
/// body, so copying legacy's constant would guard against the wrong drift. The
/// formula, the 200/100 margins and the 3/8·3/4 base64+UTF-16 arithmetic are
/// verbatim; the input is the one this spawn actually uses.
///
/// The derivation is also what a 4,500-byte hardcoded Windows limit gets wrong
/// in the other direction: legacy records (`:594-597`) that the old 4,500
/// assumed a ~6K body while the real body is ~11K, so the true ceiling was
/// ~1,850 and commands between those sizes passed the gate and then died in
/// `CreateProcess`.
const WINDOWS_ARGV_CAP: usize = 32_767;
const FIXED_ARGV_OVERHEAD: usize = 200;
/// `$EncodedCommand = ''` plus the newline the wrapper adds around the user
/// command's base64 (`ENCODED_CMD_WRAPPER`, `parser.ts:617`).
const ENCODED_CMD_WRAPPER: usize = "$EncodedCommand = ''\n".len();
const SAFETY_MARGIN: usize = 100;

/// The parse-script body length in JS `.length` terms (UTF-16 code units),
/// approximated by chars: the shipped script is ASCII, so the two agree, and
/// `debug_assert` below keeps that honest in tests.
fn parse_script_body_len() -> usize {
    static LEN: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LEN.get_or_init(|| {
        let chars = POWERSHELL_PARSE_SCRIPT.chars().count();
        debug_assert_eq!(
            chars,
            POWERSHELL_PARSE_SCRIPT.encode_utf16().count(),
            "POWERSHELL_PARSE_SCRIPT gained a non-BMP character: JS \
             `body.length` counts UTF-16 units and would diverge from chars"
        );
        chars
    })
}

/// `MAX_COMMAND_LENGTH` (`parser.ts:638-641`) in UTF-8 bytes. This is legacy's
/// Windows branch; its non-Windows 4,500-byte constant is not ported.
pub fn max_command_length() -> usize {
    let script_chars_budget = (WINDOWS_ARGV_CAP.saturating_sub(FIXED_ARGV_OVERHEAD)) * 3 / 8;
    let cmd_b64_budget = script_chars_budget
        .saturating_sub(parse_script_body_len())
        .saturating_sub(ENCODED_CMD_WRAPPER);
    cmd_b64_budget * 3 / 4 - SAFETY_MARGIN
}

/// The pre-spawn length gate of `parseAndVerify` (`parser.ts:1144-1154`),
/// including its `CommandTooLong` payload. Kept as its own function so the
/// boundary is testable without a parser: a too-long command must be answered
/// deterministically BEFORE any candidate is spawned, and must NOT be
/// conflated with a spawn timeout — `parse_power_shell_command` caches
/// `Some(invalid)` (deterministic, like legacy's non-evicted `CommandTooLong`,
/// `parser.ts:1265`) while a timeout returns `None` and is deliberately not
/// cached.
fn command_too_long(command: &str) -> Option<PsParsed> {
    let max = max_command_length();
    let command_bytes = command.len();
    if command_bytes > max {
        return Some(PsParsed::invalid(
            command,
            &format!(
                "Command too long for parsing ({command_bytes} bytes). Maximum supported length is {max} bytes."
            ),
            "CommandTooLong",
        ));
    }
    None
}

#[cfg(test)]
mod command_length_tests {
    use super::*;

    #[test]
    fn a_command_one_byte_over_the_cap_is_too_long_before_any_spawn() {
        let max = max_command_length();
        let command = "a".repeat(max + 1);
        let invalid = command_too_long(&command).expect("over-cap command must be rejected");
        assert!(!invalid.valid);
        assert_eq!(invalid.errors[0].error_id, "CommandTooLong");
        let message = &invalid.errors[0].message;
        assert!(
            message.starts_with(&format!("Command too long for parsing ({} bytes)", max + 1)),
            "{message}"
        );
        assert!(
            message.contains(&format!("Maximum supported length is {max} bytes")),
            "{message}"
        );
        // Deterministic, unlike a timeout: the caller caches this verdict.
        assert_eq!(invalid.original_command, command);
        assert!(invalid.statements.is_empty() && invalid.variables.is_empty());
    }

    #[test]
    fn the_gate_measures_utf8_bytes_not_characters() {
        // Legacy Finding #36 (`parser.ts:1140-1143`): a CJK char is 1 UTF-16
        // unit but 3 UTF-8 bytes, so a char-count gate under-reports by 3x and
        // lets an argv-overflowing spawn through. Same fixture, two encodings:
        // rejected as bytes, allowed as the equivalent short ASCII.
        let max = max_command_length();
        let chars = max / 3 + 1;
        let cjk = "\u{4e00}".repeat(chars);
        assert!(cjk.len() > max, "fixture must exceed the byte cap");
        assert!(
            command_too_long(&cjk).is_some(),
            "bytes must gate, not chars"
        );
        let ascii = "a".repeat(chars);
        assert!(ascii.len() <= max);
        assert!(command_too_long(&ascii).is_none());
    }

    #[test]
    fn the_cap_is_derived_from_the_shipped_script_body() {
        // Drift guard for the derivation itself (legacy exports its constant
        // for exactly this): the body subtraction must leave real headroom.
        let max = max_command_length();
        assert!(max > 0, "derived cap floored at 0 — script body too large?");
        let body = POWERSHELL_PARSE_SCRIPT.chars().count();
        let script_chars_budget = (WINDOWS_ARGV_CAP - FIXED_ARGV_OVERHEAD) * 3 / 8;
        assert!(
            body < script_chars_budget - ENCODED_CMD_WRAPPER,
            "script body {body} must fit the argv budget {script_chars_budget}"
        );
    }
}

fn parse_power_shell_command_uncached(command: &str) -> Option<PsParsed> {
    if command.trim().is_empty() {
        return Some(PsParsed::invalid(command, "No command provided", "NoInput"));
    }
    // Before encoding or spawning anything (legacy's order,
    // `parser.ts:1144` precedes `getCachedPowerShellPath()` at `:1156`).
    if let Some(too_long) = command_too_long(command) {
        return Some(too_long);
    }
    let encoded_command = BASE64.encode(command.as_bytes());
    let script = format!("$EncodedCommand = '{encoded_command}'\n{POWERSHELL_PARSE_SCRIPT}");
    let encoded_script = encode_utf16le_base64(&script);

    // Once a parser is known good, go straight to it; once the host is known
    // unable to spawn one at all, stop paying the cost.
    let list: Vec<String> = match PARSER_EXE.get() {
        Some(Some(exe)) => vec![exe.clone()],
        Some(None) => {
            record_parse_failure("NoParser: no candidate executable ever spawned");
            return None;
        }
        None => candidate_executables(),
    };

    let bound = parse_timeout();
    // ONE ceiling covers waiting for a slot *and* the spawn attempts, so the
    // total stall on the permission path is bounded at two `bound`s no matter
    // how many candidates or how much queueing is involved — legacy's worst case
    // is two attempts of one bound (`parser.ts:1193`) and this keeps that.
    // Queueing inside the same budget (rather than failing fast) is what makes
    // six seam tests, or a six-command turn, able to share four slots: the
    // stragglers get a slot when the leaders finish instead of returning `None`
    // and being read as a dead parser.
    let overall_deadline = Instant::now() + bound * 2;
    let budget_left = || overall_deadline.saturating_duration_since(Instant::now());
    let Some(_permit) = acquire_parser_slot(budget_left()) else {
        record_parse_failure(format!(
            "NoSlot: no free parser slot within {}ms ({} slots, {} candidates pending)",
            (bound * 2).as_millis(),
            MAX_CONCURRENT_PARSERS,
            list.len()
        ));
        if env::var("CODENESS_PWSH_PARSE_DEBUG").is_ok() {
            eprintln!(
                "[ps-parse] no free parser slot within {}ms",
                (bound * 2).as_millis()
            );
        }
        return None;
    };
    let mut any_spawned = false;
    // `list` is consumed by the loop below; the count is what the diagnosis says.
    let candidate_count = list.len();
    for executable in list {
        // Legacy spawns with one retry on timeout for exactly the reason the
        // numbers here show: a cold 5.1 spawn is ~4s and the parse work on top
        // is ~1.5-2.5s, so several concurrent parses sit near any bound and a
        // single load spike would otherwise lose the AST (`parser.ts:1182-1217`,
        // "A single retry absorbs transient load spikes").  Only a timeout is
        // retried — a clean non-zero exit is deterministic and repeating it just
        // doubles the stall.
        for _attempt in 0..2 {
            // No budget left under the overall ceiling: stop rather than spawn a
            // child that is killed on its first poll.
            let left = budget_left();
            if left.is_zero() {
                break;
            }
            let outcome = run_parser(&executable, &encoded_script, bound.min(left));
            if outcome.spawned {
                any_spawned = true;
            }
            if let Some(parsed) = outcome.parsed {
                let _ = PARSER_EXE.set(Some(executable));
                return Some(parsed);
            }
            record_parse_failure(format!(
                "{}: {executable} after {}ms (bound {}ms, {} candidate(s) tried)",
                if outcome.failure.is_empty() {
                    "Failed"
                } else {
                    outcome.failure
                },
                outcome.elapsed_ms,
                bound.min(left).as_millis(),
                candidate_count,
            ));
            if !outcome.timed_out {
                break;
            }
        }
    }
    if !any_spawned {
        record_parse_failure(format!(
            "NoCandidateSpawned: none of {candidate_count} candidate executable(s) could be \
             launched"
        ));
        let _ = PARSER_EXE.set(None);
    }
    None
}

/// What one attempt against one executable produced.  `spawned` separates "this
/// host has no such binary" (structural, cacheable) from "it ran and we could
/// not use the result" (transient, retryable).  `timed_out` drives legacy's
/// retry-once policy.
///
/// `failure` names the kind for every path that did NOT produce a parse, and
/// `elapsed_ms` is what the attempt actually took.  Neither changes the value
/// semantics — they exist so the caller can say which of the four `None` kinds
/// it got.  Before this, a cold-start timeout and a broken parse script were
/// byte-identical to the caller, and on a 5.1-only host the cold-start kind was
/// the common one, so the loud fail-closed panic in the seam tests was spent on
/// host startup and real parser failures passed unnoticed.
struct ParserAttempt {
    spawned: bool,
    timed_out: bool,
    parsed: Option<PsParsed>,
    failure: &'static str,
    elapsed_ms: u64,
}

fn run_parser(executable: &str, encoded_script: &str, bound: Duration) -> ParserAttempt {
    let started = Instant::now();
    let mut child = match Command::new(executable)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-NoLogo",
            "-EncodedCommand",
            encoded_script,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            return ParserAttempt {
                spawned: false,
                timed_out: false,
                parsed: None,
                failure: "SpawnFailed",
                elapsed_ms: elapsed_ms(started),
            };
        }
    };
    let deadline = Instant::now() + bound;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let Ok(output) = child.wait_with_output() else {
                    return ParserAttempt {
                        spawned: true,
                        timed_out: false,
                        parsed: None,
                        failure: "NoOutput",
                        elapsed_ms: elapsed_ms(started),
                    };
                };
                if !status.success() {
                    // A script that cannot even parse exits non-zero.  Without a
                    // diagnostic this is indistinguishable from "no parser",
                    // which is how the broken `Trim` line stayed invisible for
                    // three rounds: report it when the operator asks.
                    if env::var("CODENESS_PWSH_PARSE_DEBUG").is_ok() {
                        eprintln!(
                            "[ps-parse] {executable} exited {}; stderr: {}",
                            code_of(&status),
                            String::from_utf8_lossy(&output.stderr).trim()
                        );
                    }
                    return ParserAttempt {
                        spawned: true,
                        timed_out: false,
                        parsed: None,
                        failure: "NonZeroExit",
                        elapsed_ms: elapsed_ms(started),
                    };
                }
                let text = String::from_utf8_lossy(&output.stdout);
                let json = match text.lines().rev().find(|line| !line.trim().is_empty()) {
                    Some(json) => json,
                    None => {
                        return ParserAttempt {
                            spawned: true,
                            timed_out: false,
                            parsed: None,
                            failure: "EmptyOutput",
                            elapsed_ms: elapsed_ms(started),
                        };
                    }
                };
                return match serde_json::from_str::<PsParsed>(json.trim()) {
                    Ok(parsed) => ParserAttempt {
                        spawned: true,
                        timed_out: false,
                        parsed: Some(parsed),
                        failure: "",
                        elapsed_ms: elapsed_ms(started),
                    },
                    Err(err) => {
                        if env::var("CODENESS_PWSH_PARSE_DEBUG").is_ok() {
                            eprintln!(
                                "[ps-parse] {executable} output did not match PsParsed: {err}; head: {}",
                                json.trim().chars().take(240).collect::<String>()
                            );
                        }
                        ParserAttempt {
                            spawned: true,
                            timed_out: false,
                            parsed: None,
                            failure: "InvalidJson",
                            elapsed_ms: elapsed_ms(started),
                        }
                    }
                };
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let waited = elapsed_ms(started);
                if env::var("CODENESS_PWSH_PARSE_DEBUG").is_ok() {
                    eprintln!(
                        "[ps-parse] {executable} timed out after {}ms (waited {waited}ms; \
                         the bound is DEFAULT_PARSE_TIMEOUT_MS unless overridden)",
                        bound.as_millis()
                    );
                }
                return ParserAttempt {
                    spawned: true,
                    timed_out: true,
                    parsed: None,
                    failure: "Timeout",
                    elapsed_ms: waited,
                };
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return ParserAttempt {
                    spawned: true,
                    timed_out: false,
                    parsed: None,
                    failure: "WaitFailed",
                    elapsed_ms: elapsed_ms(started),
                };
            }
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

fn code_of(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => code.to_string(),
        None => format!("signal {:?}", status),
    }
}

fn encode_utf16le_base64(value: &str) -> String {
    let mut bytes = Vec::with_capacity(value.encode_utf16().count() * 2);
    for unit in value.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    BASE64.encode(bytes)
}

// Keep this script deliberately data-only: it walks the native AST and emits
// the already-transformed PsParsed shape.  All security decisions remain in
// Rust (`derive_security_flags`, `powershell_security`, and the read-only
// allowlist), so parser output cannot grant permission by itself.
const POWERSHELL_PARSE_SCRIPT: &str = r#"
$Command = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($EncodedCommand))
$tokens = $null; $parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseInput($Command, [ref]$tokens, [ref]$parseErrors)
function ElementType($e) {
  if ($e -is [System.Management.Automation.Language.ScriptBlockExpressionAst]) { return 'ScriptBlock' }
  if ($e -is [System.Management.Automation.Language.SubExpressionAst] -or $e -is [System.Management.Automation.Language.ArrayExpressionAst] -or $e -is [System.Management.Automation.Language.ParenExpressionAst]) { return 'SubExpression' }
  if ($e -is [System.Management.Automation.Language.ExpandableStringExpressionAst]) { return 'ExpandableString' }
  if ($e -is [System.Management.Automation.Language.MemberExpressionAst] -or $e -is [System.Management.Automation.Language.InvokeMemberExpressionAst]) { return 'MemberInvocation' }
  if ($e -is [System.Management.Automation.Language.VariableExpressionAst]) { return 'Variable' }
  if ($e -is [System.Management.Automation.Language.StringConstantExpressionAst] -or $e -is [System.Management.Automation.Language.ConstantExpressionAst]) { return 'StringConstant' }
  if ($e -is [System.Management.Automation.Language.CommandParameterAst]) { return 'Parameter' }
  return 'Other'
}
function NameType($name) {
  if ($name -match '^[A-Za-z]+-[A-Za-z][A-Za-z0-9_]*$') { return 'cmdlet' }
  if ($name.Contains('.') -or $name.Contains('\') -or $name.Contains('/')) { return 'application' }
  return 'unknown'
}
function Children($e) {
  if ($null -ne $e.Argument) { return ,@(@{ type = (ElementType $e.Argument); text = $e.Argument.Extent.Text }) }
  return $null
}
function Redirections($rs) {
  $out = @()
  foreach ($r in @($rs)) {
    if ($r -is [System.Management.Automation.Language.FileRedirectionAst]) {
      $stream = [string]$r.FromStream
      $prefix = if ($stream -eq 'Error') { '2' } elseif ($stream -eq 'All') { '*' } else { '' }
      $op = $prefix + $(if ($r.Append) { '>>' } else { '>' })
      $out += [ordered]@{ operator = $op; target = $r.Location.Extent.Text; isMerging = $false }
    } elseif ($r -is [System.Management.Automation.Language.MergingRedirectionAst]) {
      $out += [ordered]@{ operator = '2>&1'; target = ''; isMerging = $true }
    }
  }
  return @($out)
}
function Command($c) {
  $elements = @($c.CommandElements)
  $name = if ($elements.Count -gt 0) { if ($null -ne $elements[0].Value -and ($elements[0] -is [System.Management.Automation.Language.StringConstantExpressionAst] -or $elements[0] -is [System.Management.Automation.Language.ExpandableStringExpressionAst])) { [string]$elements[0].Value } else { $elements[0].Extent.Text } } else { '' }
  $q = @([char]39, [char]34)
  if ($name.Length -gt 0 -and ($q -contains $name[0])) { $name = $name.Substring(1) }
  if ($name.Length -gt 0) { $z = $name.Length - 1; if ($q -contains $name[$z]) { $name = $name.Substring(0, $z) } }
  $args = @(); $types = @(); $children = @()
  foreach ($e in $elements) { $types += (ElementType $e) }
  if ($elements.Count -gt 1) {
    foreach ($e in $elements[1..($elements.Count - 1)]) {
      $args += if ($null -ne $e.Value) { [string]$e.Value } else { $e.Extent.Text }
      $children += ,(Children $e)
    }
  }
  $nameType = if ($name -match '[^\x00-\x7F]') { 'application' } else { NameType $name }
  [ordered]@{ name = $name; nameType = $nameType; elementType = 'CommandAst'; args = @($args); text = $c.Extent.Text; elementTypes = @($types); children = @($children); redirections = @(Redirections $c.Redirections) }
}
function Nested($node, $parent) {
  $out = @()
  foreach ($c in @($node.FindAll({ param($n) $n -is [System.Management.Automation.Language.CommandAst] }, $true))) {
    if ($null -ne $parent -and $c.Parent -eq $parent) { continue }
    $out += ,(Command $c)
  }
  return @($out)
}
function SecurityPatterns($node) {
  $p = [ordered]@{}
  foreach ($n in @($node.FindAll({ param($x) $x -is [System.Management.Automation.Language.MemberExpressionAst] -or $x -is [System.Management.Automation.Language.InvokeMemberExpressionAst] -or $x -is [System.Management.Automation.Language.SubExpressionAst] -or $x -is [System.Management.Automation.Language.ArrayExpressionAst] -or $x -is [System.Management.Automation.Language.ParenExpressionAst] -or $x -is [System.Management.Automation.Language.ExpandableStringExpressionAst] -or $x -is [System.Management.Automation.Language.ScriptBlockExpressionAst] }, $true))) {
    if ($n -is [System.Management.Automation.Language.MemberExpressionAst] -or $n -is [System.Management.Automation.Language.InvokeMemberExpressionAst]) { $p.hasMemberInvocations = $true }
    elseif ($n -is [System.Management.Automation.Language.SubExpressionAst] -or $n -is [System.Management.Automation.Language.ArrayExpressionAst] -or $n -is [System.Management.Automation.Language.ParenExpressionAst]) { $p.hasSubExpressions = $true }
    elseif ($n -is [System.Management.Automation.Language.ExpandableStringExpressionAst]) { $p.hasExpandableStrings = $true }
    elseif ($n -is [System.Management.Automation.Language.ScriptBlockExpressionAst]) { $p.hasScriptBlocks = $true }
  }
  if ($p.Count -gt 0) { return $p }
  return $null
}
function ExprCommand($e) {
  $elementType = if ($e -is [System.Management.Automation.Language.ParenExpressionAst]) { 'ParenExpressionAst' } else { 'CommandExpressionAst' }
  $inner = if ($e -is [System.Management.Automation.Language.CommandExpressionAst]) { $e.Expression } else { $e }
  [ordered]@{ name = $e.Extent.Text; nameType = 'unknown'; elementType = $elementType; args = @(); text = $e.Extent.Text; elementTypes = @((ElementType $inner)) }
}
function StatementCommand($s) {
  [ordered]@{ name = $s.Extent.Text; nameType = 'unknown'; elementType = 'CommandExpressionAst'; args = @(); text = $s.Extent.Text }
}
function StatementType($s) {
  $t = $s.GetType().Name
  $known = @('PipelineAst', 'PipelineChainAst', 'AssignmentStatementAst', 'IfStatementAst', 'ForStatementAst', 'ForEachStatementAst', 'WhileStatementAst', 'DoWhileStatementAst', 'DoUntilStatementAst', 'SwitchStatementAst', 'TryStatementAst', 'TrapStatementAst', 'FunctionDefinitionAst', 'DataStatementAst')
  if ($known -contains $t) { return $t }
  return 'UnknownStatementAst'
}
$statements = @()
$blocks = @($ast.BeginBlock, $ast.ProcessBlock, $ast.EndBlock, $ast.CleanBlock, $ast.DynamicParamBlock)
foreach ($block in $blocks) {
  if ($null -eq $block) { continue }
  foreach ($stmt in @($block.Statements)) {
    $commands = @(); $redirs = @(); $nested = @()
    if ($stmt -is [System.Management.Automation.Language.PipelineAst]) {
      foreach ($element in @($stmt.PipelineElements)) {
        if ($element -is [System.Management.Automation.Language.CommandAst]) { $commands += ,(Command $element) } else { $commands += ,(ExprCommand $element) }
        if ($element.Redirections) { $redirs += Redirections $element.Redirections }
      }
      $nested = Nested $stmt $stmt
      $redirs += Redirections ($stmt.FindAll({ param($n) $n -is [System.Management.Automation.Language.FileRedirectionAst] }, $true))
    } else {
      $commands += ,(StatementCommand $stmt)
      $nested = Nested $stmt $null
      $redirs = Redirections ($stmt.FindAll({ param($n) $n -is [System.Management.Automation.Language.FileRedirectionAst] }, $true))
    }
    $s = [ordered]@{ statementType = (StatementType $stmt); commands = @($commands); redirections = @($redirs); text = $stmt.Extent.Text }
    if ($nested.Count -gt 0) { $s.nestedCommands = @($nested) }
    $sp = SecurityPatterns $stmt; if ($null -ne $sp) { $s.securityPatterns = $sp }
    $statements += ,$s
  }
  if ($block.Traps) {
    foreach ($trap in $block.Traps) {
      $trapCommands = @(); $trapCommands += ,(StatementCommand $trap)
      $nested = Nested $trap $null
      $redirs = Redirections ($trap.FindAll({ param($n) $n -is [System.Management.Automation.Language.FileRedirectionAst] }, $true))
      $s = [ordered]@{ statementType = 'TrapStatementAst'; commands = @($trapCommands); redirections = @($redirs); text = $trap.Extent.Text }
      if ($nested.Count -gt 0) { $s.nestedCommands = @($nested) }
      $sp = SecurityPatterns $trap; if ($null -ne $sp) { $s.securityPatterns = $sp }
      $statements += ,$s
    }
  }
}
if ($ast.ParamBlock) {
  $pb = $ast.ParamBlock
  $pn = @()
  foreach ($c in @($pb.FindAll({ param($n) $n -is [System.Management.Automation.Language.CommandAst] }, $true))) { $pn += ,(Command $c) }
  $pr = Redirections ($pb.FindAll({ param($n) $n -is [System.Management.Automation.Language.FileRedirectionAst] }, $true))
  $ps = SecurityPatterns $pb
  if ($pn.Count -gt 0 -or $pr.Count -gt 0 -or $null -ne $ps) {
    $pbCommands = @(); $pbCommands += ,(StatementCommand $pb)
    $s = [ordered]@{ statementType = 'UnknownStatementAst'; commands = @($pbCommands); redirections = @($pr); text = $pb.Extent.Text }
    if ($pn.Count -gt 0) { $s.nestedCommands = @($pn) }
    if ($null -ne $ps) { $s.securityPatterns = $ps }
    $statements += ,$s
  }
}
$vars = @(); foreach ($v in @($ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.VariableExpressionAst] }, $true))) { $vars += ,@{ path = $v.VariablePath.ToString(); isSplatted = [bool]$v.Splatted } }
$types = @(); foreach ($t in @($ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.TypeExpressionAst] -or $n -is [System.Management.Automation.Language.TypeConstraintAst] }, $true))) { $types += ,$t.TypeName.FullName }
$stop = $false; foreach ($tok in @($tokens)) { if ($tok.Kind.ToString() -eq 'MinusMinus' -or ($tok.Kind.ToString() -eq 'Generic' -and ($tok.Text -replace '[–—―]','-') -eq '--%')) { $stop = $true; break } }
[ordered]@{ valid = ($parseErrors.Count -eq 0); errors = @($parseErrors | ForEach-Object { @{ message = $_.Message; errorId = $_.ErrorId } }); statements = @($statements); variables = @($vars); hasStopParsing = $stop; originalCommand = $Command; typeLiterals = @($types); hasUsingStatements = [bool]($ast.UsingStatements -and $ast.UsingStatements.Count -gt 0); hasScriptRequirements = [bool]($ast.ScriptRequirements) } | ConvertTo-Json -Depth 20 -Compress
"#;

/// `SecurityFlags` (`parser.ts:1303`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PsSecurityFlags {
    pub has_sub_expressions: bool,
    pub has_script_blocks: bool,
    pub has_splatting: bool,
    pub has_expandable_strings: bool,
    pub has_member_invocations: bool,
    pub has_assignments: bool,
    pub has_stop_parsing: bool,
}

// ============================================================================
// `mapStatementType` / `mapElementType` (`parser.ts:712`, `parser.ts:749`)
// ============================================================================

/// `mapStatementType`: the 15 named statement types, everything else
/// `UnknownStatementAst`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn map_statement_type(raw_type: &str) -> StatementType {
    match raw_type {
        "PipelineAst" => StatementType::PipelineAst,
        "PipelineChainAst" => StatementType::PipelineChainAst,
        "AssignmentStatementAst" => StatementType::AssignmentStatementAst,
        "IfStatementAst" => StatementType::IfStatementAst,
        "ForStatementAst" => StatementType::ForStatementAst,
        "ForEachStatementAst" => StatementType::ForEachStatementAst,
        "WhileStatementAst" => StatementType::WhileStatementAst,
        "DoWhileStatementAst" => StatementType::DoWhileStatementAst,
        "DoUntilStatementAst" => StatementType::DoUntilStatementAst,
        "SwitchStatementAst" => StatementType::SwitchStatementAst,
        "TryStatementAst" => StatementType::TryStatementAst,
        "TrapStatementAst" => StatementType::TrapStatementAst,
        "FunctionDefinitionAst" => StatementType::FunctionDefinitionAst,
        "DataStatementAst" => StatementType::DataStatementAst,
        _ => StatementType::UnknownStatementAst,
    }
}

/// `mapElementType`: raw .NET AST type name → our union. `expressionType`
/// re-dispatches `CommandExpressionAst` onto the wrapped expression.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn map_element_type(raw_type: &str, expression_type: Option<&str>) -> CommandElementType {
    match raw_type {
        "ScriptBlockExpressionAst" => CommandElementType::ScriptBlock,
        // ArrayExpressionAst is a sibling of SubExpressionAst, not a subclass;
        // both run arbitrary pipelines, so both map to SubExpression
        // (parser.ts:758).
        "SubExpressionAst" | "ArrayExpressionAst" | "ParenExpressionAst" => {
            CommandElementType::SubExpression
        }
        "ExpandableStringExpressionAst" => CommandElementType::ExpandableString,
        "InvokeMemberExpressionAst" | "MemberExpressionAst" => CommandElementType::MemberInvocation,
        "VariableExpressionAst" => CommandElementType::Variable,
        // ConstantExpressionAst covers numeric literals — inert, like a string.
        "StringConstantExpressionAst" | "ConstantExpressionAst" => {
            CommandElementType::StringConstant
        }
        "CommandParameterAst" => CommandElementType::Parameter,
        "CommandExpressionAst" => match expression_type {
            Some(inner) => map_element_type(inner, None),
            None => CommandElementType::Other,
        },
        _ => CommandElementType::Other,
    }
}

// ============================================================================
// `classifyCommandName` / `stripModulePrefix` (`parser.ts:800`, `parser.ts:814`)
// ============================================================================

/// `classifyCommandName` (`parser.ts:800`).
///
/// `/^[A-Za-z]+-[A-Za-z][A-Za-z0-9_]*$/` → cmdlet; otherwise any `.` `\` `/`
/// → application; otherwise unknown.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn classify_command_name(name: &str) -> String {
    let bytes: Vec<char> = name.chars().collect();
    if is_cmdlet_shape(&bytes) {
        return "cmdlet".to_string();
    }
    if bytes.iter().any(|c| *c == '.' || *c == '\\' || *c == '/') {
        return "application".to_string();
    }
    "unknown".to_string()
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_cmdlet_shape(chars: &[char]) -> bool {
    // ^[A-Za-z]+-        one or more ASCII letters, then a hyphen
    // [A-Za-z]           then a letter
    // [A-Za-z0-9_]*$     then letters / digits / underscores
    let mut i = 0usize;
    while i < chars.len() && chars[i].is_ascii_alphabetic() {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    if i >= chars.len() || chars[i] != '-' {
        return false;
    }
    i += 1;
    if i >= chars.len() || !chars[i].is_ascii_alphabetic() {
        return false;
    }
    i += 1;
    while i < chars.len() {
        let c = chars[i];
        if !(c.is_ascii_alphabetic() || c.is_ascii_digit() || c == '_') {
            return false;
        }
        i += 1;
    }
    true
}

/// `stripModulePrefix` (`parser.ts:814`): `Microsoft.PowerShell.Utility\X` →
/// `X`, but file paths (drive letters, UNC, `.\`, `..\`) are left alone.
pub fn strip_module_prefix(name: &str) -> String {
    let idx = match name.rfind('\\') {
        Some(idx) => idx,
        None => return name.to_string(),
    };
    let chars: Vec<char> = name.chars().collect();
    let is_drive = chars.len() >= 2 && chars[0].is_ascii_alphabetic() && chars[1] == ':';
    if is_drive || name.starts_with("\\\\") || name.starts_with(".\\") || name.starts_with("..\\") {
        return name.to_string();
    }
    // substring(idx + 1) on the byte string.
    name[idx + 1..].to_string()
}

// ============================================================================
// `COMMON_ALIASES` (`parser.ts:1326`) and `PS_TOKENIZER_DASH_CHARS`
// (`parser.ts:1627`)
// ============================================================================

/// The alias table, stored exactly as the legacy object literal spells it:
/// lowercase alias key, canonical-case cmdlet value.
pub fn common_aliases() -> &'static HashMap<&'static str, &'static str> {
    static ALIASES: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    ALIASES.get_or_init(|| {
        let entries: &[(&str, &str)] = &[
            ("ls", "Get-ChildItem"),
            ("dir", "Get-ChildItem"),
            ("gci", "Get-ChildItem"),
            ("cat", "Get-Content"),
            ("type", "Get-Content"),
            ("gc", "Get-Content"),
            ("cd", "Set-Location"),
            ("sl", "Set-Location"),
            ("chdir", "Set-Location"),
            ("pushd", "Push-Location"),
            ("popd", "Pop-Location"),
            ("pwd", "Get-Location"),
            ("gl", "Get-Location"),
            ("gi", "Get-Item"),
            ("gp", "Get-ItemProperty"),
            ("ni", "New-Item"),
            ("mkdir", "New-Item"),
            // `md` is its own alias for mkdir; resolveToCanonical is single-hop.
            ("md", "New-Item"),
            ("ri", "Remove-Item"),
            ("del", "Remove-Item"),
            ("rd", "Remove-Item"),
            ("rmdir", "Remove-Item"),
            ("rm", "Remove-Item"),
            ("erase", "Remove-Item"),
            ("mi", "Move-Item"),
            ("mv", "Move-Item"),
            ("move", "Move-Item"),
            ("ci", "Copy-Item"),
            ("cp", "Copy-Item"),
            ("copy", "Copy-Item"),
            ("cpi", "Copy-Item"),
            ("si", "Set-Item"),
            ("rni", "Rename-Item"),
            ("ren", "Rename-Item"),
            ("ps", "Get-Process"),
            ("gps", "Get-Process"),
            ("kill", "Stop-Process"),
            ("spps", "Stop-Process"),
            ("start", "Start-Process"),
            ("saps", "Start-Process"),
            ("sajb", "Start-Job"),
            ("ipmo", "Import-Module"),
            ("echo", "Write-Output"),
            ("write", "Write-Output"),
            ("sleep", "Start-Sleep"),
            ("help", "Get-Help"),
            ("man", "Get-Help"),
            ("gcm", "Get-Command"),
            ("gsv", "Get-Service"),
            ("gv", "Get-Variable"),
            ("sv", "Set-Variable"),
            ("h", "Get-History"),
            ("history", "Get-History"),
            ("iex", "Invoke-Expression"),
            ("iwr", "Invoke-WebRequest"),
            ("irm", "Invoke-RestMethod"),
            ("icm", "Invoke-Command"),
            ("ii", "Invoke-Item"),
            ("nsn", "New-PSSession"),
            ("etsn", "Enter-PSSession"),
            ("exsn", "Exit-PSSession"),
            ("gsn", "Get-PSSession"),
            ("rsn", "Remove-PSSession"),
            ("cls", "Clear-Host"),
            ("clear", "Clear-Host"),
            ("select", "Select-Object"),
            ("where", "Where-Object"),
            ("foreach", "ForEach-Object"),
            ("%", "ForEach-Object"),
            ("?", "Where-Object"),
            ("measure", "Measure-Object"),
            ("ft", "Format-Table"),
            ("fl", "Format-List"),
            ("fw", "Format-Wide"),
            ("oh", "Out-Host"),
            ("ogv", "Out-GridView"),
            // Deliberately omitted (native-exe collisions on PS Core): sc, sort,
            // curl, wget — parser.ts:1421.
            ("ac", "Add-Content"),
            ("clc", "Clear-Content"),
            ("tee", "Tee-Object"),
            ("epcsv", "Export-Csv"),
            ("sp", "Set-ItemProperty"),
            ("rp", "Remove-ItemProperty"),
            ("cli", "Clear-Item"),
            ("epal", "Export-Alias"),
            ("sls", "Select-String"),
        ];
        entries.iter().copied().collect()
    })
}

/// `COMMON_ALIASES[lower]` — the canonical cmdlet name, lowercased the way
/// every legacy caller does it. `None` for an unknown key (never a
/// prototype-chain hit: `parser.ts:1323` uses `Object.create(null)`).
pub fn resolve_alias(lower_name: &str) -> Option<String> {
    common_aliases()
        .get(lower_name)
        .map(|target| target.to_lowercase())
}

/// `PS_TOKENIZER_DASH_CHARS` (`parser.ts:1627`) — the four characters
/// PowerShell's tokenizer treats as a parameter dash.
pub fn ps_tokenizer_dash_chars() -> [char; 4] {
    ['-', '\u{2013}', '\u{2014}', '\u{2015}']
}

/// `PS_TOKENIZER_DASH_CHARS.has(char)`.
pub fn is_tokenizer_dash(c: char) -> bool {
    ps_tokenizer_dash_chars().contains(&c)
}

// ============================================================================
// Command walkers (`parser.ts:1467`-`parser.ts:1602`)
// ============================================================================

/// `getAllCommandNames` (`parser.ts:1467`) — lowercased names of every command
/// and nested command in every statement, in walk order.
pub fn get_all_command_names(parsed: &PsParsed) -> Vec<String> {
    let mut names = Vec::new();
    for statement in &parsed.statements {
        for cmd in &statement.commands {
            names.push(cmd.name.to_lowercase());
        }
        if let Some(nested) = &statement.nested_commands {
            for cmd in nested {
                names.push(cmd.name.to_lowercase());
            }
        }
    }
    names
}

/// `getAllCommands` (`parser.ts:1486`).
pub fn get_all_commands(parsed: &PsParsed) -> Vec<&PsCommandElement> {
    let mut commands = Vec::new();
    for statement in &parsed.statements {
        for cmd in &statement.commands {
            commands.push(cmd);
        }
        if let Some(nested) = &statement.nested_commands {
            for cmd in nested {
                commands.push(cmd);
            }
        }
    }
    commands
}

/// `getAllRedirections` (`parser.ts:1507`) — statement-level plus the
/// redirections attached to nested commands.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_all_redirections(parsed: &PsParsed) -> Vec<&PsRedirection> {
    let mut out = Vec::new();
    for statement in &parsed.statements {
        for redir in &statement.redirections {
            out.push(redir);
        }
        if let Some(nested) = &statement.nested_commands {
            for cmd in nested {
                for redir in cmd.redirections.as_deref().unwrap_or(&[]) {
                    out.push(redir);
                }
            }
        }
    }
    out
}

/// `getVariablesByScope` (`parser.ts:1533`) — case-insensitive `scope:` prefix
/// filter on variable paths.
pub fn get_variables_by_scope<'a>(parsed: &'a PsParsed, scope: &str) -> Vec<&'a PsVariable> {
    let prefix = format!("{}:", scope.to_lowercase());
    parsed
        .variables
        .iter()
        .filter(|v| v.path.to_lowercase().starts_with(&prefix))
        .collect()
}

/// `hasCommandNamed` (`parser.ts:1545`) — the four-way match: same literal
/// name, command-is-alias-of-name, name-is-alias-of-command, or both resolve
/// to the same canonical cmdlet.
pub fn has_command_named(parsed: &PsParsed, name: &str) -> bool {
    let lower_name = name.to_lowercase();
    let canonical_from_alias = resolve_alias(&lower_name);

    for cmd_name in get_all_command_names(parsed) {
        if cmd_name == lower_name {
            return true;
        }
        let canonical = resolve_alias(&cmd_name);
        if canonical.as_deref() == Some(lower_name.as_str()) {
            return true;
        }
        if let Some(from_alias) = &canonical_from_alias {
            if &cmd_name == from_alias {
                return true;
            }
        }
        if let (Some(a), Some(b)) = (&canonical, &canonical_from_alias) {
            if a == b {
                return true;
            }
        }
    }
    false
}

/// `isSingleCommand` (`parser.ts:1594`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_single_command(parsed: &PsParsed) -> bool {
    match parsed.statements.first() {
        Some(stmt) if parsed.statements.len() == 1 => {
            stmt.commands.len() == 1
                && stmt
                    .nested_commands
                    .as_ref()
                    .is_none_or(|nested| nested.is_empty())
        }
        _ => false,
    }
}

/// `getPipelineSegments` (`parser.ts:1690`) — the identity: statements *are*
/// the segments.
pub fn get_pipeline_segments(parsed: &PsParsed) -> &[PsStatement] {
    &parsed.statements
}

/// `isNullRedirectionTarget` (`parser.ts:1703`).
pub fn is_null_redirection_target(target: &str) -> bool {
    let t = target.trim().to_lowercase();
    t == "$null" || t == "${null}"
}

/// `getFileRedirections` (`parser.ts:1713`) — non-merging, non-`$null` targets.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_file_redirections(parsed: &PsParsed) -> Vec<&PsRedirection> {
    get_all_redirections(parsed)
        .into_iter()
        .filter(|r| !r.is_merging && !is_null_redirection_target(&r.target))
        .collect()
}

// ============================================================================
// Argument predicates (`parser.ts:1608`, `parser.ts:1647`, `parser.ts:1663`)
// ============================================================================

/// `commandHasArg` (`parser.ts:1608`) — exact, case-insensitive arg match.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn command_has_arg(command: &PsCommandElement, arg: &str) -> bool {
    let lower_arg = arg.to_lowercase();
    command.args.iter().any(|a| a.to_lowercase() == lower_arg)
}

/// `isPowerShellParameter` (`parser.ts:1647`) — the AST element type wins when
/// present; otherwise a first-char check against the tokenizer dashes.
pub fn is_power_shell_parameter(arg: &str, element_type: Option<CommandElementType>) -> bool {
    match element_type {
        Some(t) => t == CommandElementType::Parameter,
        None => arg.chars().next().is_some_and(|c| is_tokenizer_dash(c)),
    }
}

/// `commandHasArgAbbreviation` (`parser.ts:1663`).
///
/// For each arg: strip a colon-bound value (`indexOf(':', 1)`, so a leading
/// colon is not a split point), strip backtick escapes, lowercase, then accept
/// when the arg is an unambiguous prefix — `lower.startsWith(min) &&
/// full.startsWith(lower) && lower.len() <= full.len()`.
pub fn command_has_arg_abbreviation(
    command: &PsCommandElement,
    full_param: &str,
    min_prefix: &str,
) -> bool {
    let lower_full = full_param.to_lowercase();
    let lower_min = min_prefix.to_lowercase();
    command.args.iter().any(|a| {
        let param_part = split_colon_bound(a);
        let lower = strip_backticks(&param_part).to_lowercase();
        char_len(&lower) >= char_len(&lower_min)
            && lower.starts_with(&lower_min)
            && lower_full.starts_with(&lower)
            && char_len(&lower) <= char_len(&lower_full)
    })
}

/// `a.indexOf(':', 1)` then `a.slice(0, colonIndex)` when the index is > 0.
///
/// The search must skip one CHARACTER, not one byte. PowerShell's tokenizer
/// accepts `–`/`—`/`―` (U+2013/2014/2015, 3 UTF-8 bytes each) and `/` as a
/// parameter prefix (`powershellSecurity.ts:67-72`), so an arg routinely opens
/// with a multi-byte character; `&arg[1..]` panics inside it. Verified against
/// legacy: `commandHasArgAbbreviation(["–e:abc"], "-encodedcommand", "-e")`
/// returns `false` without throwing (`.tmp-ps-corpus-probe/l17-multibyte.ts`).
fn split_colon_bound(arg: &str) -> String {
    match arg.char_indices().skip(1).find(|(_, c)| *c == ':') {
        // `idx` is a byte offset of an ASCII `:`, so `arg[..idx]` is a boundary.
        Some((idx, _)) => arg[..idx].to_string(),
        None => arg.to_string(),
    }
}

fn strip_backticks(text: &str) -> String {
    text.replace('`', "")
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

// ============================================================================
// `deriveSecurityFlags` (`parser.ts:1728`)
// ============================================================================

/// `deriveSecurityFlags`: element types of every command and nested command,
/// the `securityPatterns` belt-and-suspenders flags, `AssignmentStatementAst`
/// statement types, splatted variables, and the token-level stop-parsing flag.
pub fn derive_security_flags(parsed: &PsParsed) -> PsSecurityFlags {
    let mut flags = PsSecurityFlags {
        has_stop_parsing: parsed.has_stop_parsing,
        ..PsSecurityFlags::default()
    };

    for stmt in &parsed.statements {
        if stmt.statement_type == StatementType::AssignmentStatementAst {
            flags.has_assignments = true;
        }
        for cmd in &stmt.commands {
            check_elements(cmd, &mut flags);
        }
        if let Some(nested) = &stmt.nested_commands {
            for cmd in nested {
                check_elements(cmd, &mut flags);
            }
        }
        if let Some(patterns) = &stmt.security_patterns {
            if patterns.has_member_invocations == Some(true) {
                flags.has_member_invocations = true;
            }
            if patterns.has_sub_expressions == Some(true) {
                flags.has_sub_expressions = true;
            }
            if patterns.has_expandable_strings == Some(true) {
                flags.has_expandable_strings = true;
            }
            if patterns.has_script_blocks == Some(true) {
                flags.has_script_blocks = true;
            }
        }
    }

    if parsed.variables.iter().any(|v| v.is_splatted) {
        flags.has_splatting = true;
    }

    flags
}

fn check_elements(cmd: &PsCommandElement, flags: &mut PsSecurityFlags) {
    let types = match &cmd.element_types {
        Some(types) => types,
        None => return,
    };
    for et in types {
        match et {
            CommandElementType::ScriptBlock => flags.has_script_blocks = true,
            CommandElementType::SubExpression => flags.has_sub_expressions = true,
            CommandElementType::ExpandableString => flags.has_expandable_strings = true,
            CommandElementType::MemberInvocation => flags.has_member_invocations = true,
            _ => {}
        }
    }
}

// ============================================================================
// `staticPrefix.ts` — permission-dialog suggestion prefixes
// ============================================================================

/// `DEPTH_RULES` (`src/utils/shell/specPrefix.ts:22`). Legacy asks the bundled
/// fig registry first; native builds have no registry, so this table is the
/// whole depth oracle there — and therefore here.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const DEPTH_RULES: &[(&str, usize)] = &[
    ("rg", 2),
    ("pre-commit", 2),
    ("gcloud", 4),
    ("gcloud compute", 6),
    ("gcloud beta", 6),
    ("aws", 4),
    ("az", 4),
    ("kubectl", 3),
    ("docker", 3),
    ("dotnet", 3),
    ("git push", 2),
];

/// Roots whose fig spec declares subcommands. The spec registry is absent
/// here, so without this set the bare-root guard would suggest `git` — a
/// wildcard that auto-allows `git push --force`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const SUBCOMMAND_ROOTS: &[&str] = &[
    "git",
    "npm",
    "yarn",
    "pnpm",
    "bun",
    "cargo",
    "go",
    "docker",
    "kubectl",
    "aws",
    "gcloud",
    "az",
    "dotnet",
    "gh",
    "rg",
    "helm",
    "terraform",
];

/// `NEVER_SUGGEST` (`src/utils/powershell/dangerousCmdlets.ts:158`), expanded
/// from the validator lists in the same file. Aliases are added below from
/// [`common_aliases`], matching `aliasesOf`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const NEVER_SUGGEST_CORE: &[&str] = &[
    // SHELLS_AND_SPAWNERS
    "pwsh",
    "powershell",
    "cmd",
    "bash",
    "wsl",
    "sh",
    "start-process",
    "start",
    "add-type",
    "new-object",
    // FILEPATH_EXECUTION_CMDLETS
    "invoke-command",
    "start-job",
    "start-threadjob",
    "register-scheduledjob",
    // DANGEROUS_SCRIPT_BLOCK_CMDLETS
    "invoke-expression",
    "register-engineevent",
    "register-objectevent",
    "register-wmievent",
    "new-pssession",
    "enter-pssession",
    // MODULE_LOADING_CMDLETS
    "import-module",
    "ipmo",
    "install-module",
    "save-module",
    "update-module",
    "install-script",
    "save-script",
    // NETWORK_CMDLETS
    "invoke-webrequest",
    "invoke-restmethod",
    // ALIAS_HIJACK_CMDLETS
    "set-alias",
    "sal",
    "new-alias",
    "nal",
    "set-variable",
    "sv",
    "new-variable",
    "nv",
    // WMI_CIM_CMDLETS
    "invoke-wmimethod",
    "iwmi",
    "invoke-cimmethod",
    // ARG_GATED_CMDLETS
    "select-object",
    "sort-object",
    "group-object",
    "where-object",
    "measure-object",
    "write-output",
    "write-host",
    "start-sleep",
    "format-table",
    "format-list",
    "format-wide",
    "format-custom",
    "out-string",
    "out-host",
    "ipconfig",
    "hostname",
    "route",
    "foreach-object",
    // CROSS_PLATFORM_CODE_EXEC, multi-word entries filtered like legacy
    "python",
    "python3",
    "python2",
    "node",
    "deno",
    "tsx",
    "ruby",
    "perl",
    "php",
    "lua",
    "npx",
    "bunx",
    "ssh",
];

/// [`NEVER_SUGGEST_CORE`] plus every alias whose canonical target is in the
/// set (`dangerousCmdlets.ts:184`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn never_suggest() -> &'static HashMap<&'static str, ()> {
    static SET: OnceLock<HashMap<&'static str, ()>> = OnceLock::new();
    SET.get_or_init(|| {
        let mut set: HashMap<&'static str, ()> =
            NEVER_SUGGEST_CORE.iter().map(|name| (*name, ())).collect();
        let targets: Vec<String> = set.keys().map(|name| name.to_string()).collect();
        for (alias, target) in common_aliases() {
            if targets.iter().any(|name| name.eq_ignore_ascii_case(target)) {
                set.insert(alias, ());
            }
        }
        set
    })
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_never_suggested(name: &str) -> bool {
    never_suggest().contains_key(name.to_ascii_lowercase().as_str())
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn depth_rule(key: &str) -> Option<usize> {
    DEPTH_RULES
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, depth)| *depth)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_subcommand_root(name: &str) -> bool {
    SUBCOMMAND_ROOTS.iter().any(|root| *root == name)
}

/// `findFirstSubcommand` (`specPrefix.ts:71`) without a spec: the first
/// non-flag argument. Flag values are indistinguishable from positionals here,
/// so a value is treated as the subcommand just as legacy does with a null spec.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn first_subcommand(args: &[String]) -> Option<&str> {
    args.iter()
        .find(|arg| !arg.is_empty() && !arg.starts_with('-'))
        .map(String::as_str)
}

/// `calculateDepth` (`specPrefix.ts:150`) on the null-spec path: the
/// (command, first subcommand) rule, then the command rule, then 2.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn static_max_depth(command_lower: &str, args: &[String]) -> usize {
    if let Some(subcommand) = first_subcommand(args) {
        let key = format!("{command_lower} {}", subcommand.to_ascii_lowercase());
        if let Some(depth) = depth_rule(&key) {
            return depth;
        }
    }
    depth_rule(command_lower).unwrap_or(2)
}

/// `shouldStopAtArg` (`specPrefix.ts:222`): paths, dotted filenames and URLs
/// end the prefix.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn stops_at_arg(arg: &str) -> bool {
    if arg.starts_with("http://") || arg.starts_with("https://") || arg.starts_with("ftp://") {
        return true;
    }
    let has_extension = arg
        .rfind('.')
        .is_some_and(|index| index > 0 && index < arg.len() - 1 && !arg[index + 1..].contains(':'));
    arg.contains('/') || has_extension
}

/// `buildPrefix` (`specPrefix.ts:101`) on the null-spec path: the command plus
/// literal args up to the depth, stopping at the first flag.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn build_static_prefix(name: &str, args: &[String]) -> String {
    let command_lower = name.to_ascii_lowercase();
    let max_depth = static_max_depth(&command_lower, args);
    let mut parts = vec![name.to_string()];
    for arg in args {
        if arg.is_empty() || parts.len() >= max_depth {
            break;
        }
        if arg.starts_with('-') {
            break;
        }
        if stops_at_arg(arg) {
            break;
        }
        parts.push(arg.clone());
    }
    parts.join(" ")
}

/// `extractPrefixFromElement` (`staticPrefix.ts:25`): cmdlets suggest their
/// name; external commands suggest command plus literal args; anything dynamic
/// or never-suggested has no prefix.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn extract_prefix_from_element(cmd: &PsCommandElement) -> Option<String> {
    if cmd.name_type == "application" {
        return None;
    }
    let name = cmd.name.as_str();
    if name.is_empty() || is_never_suggested(name) {
        return None;
    }
    if cmd.name_type == "cmdlet" {
        return Some(name.to_string());
    }
    if cmd.element_types.as_ref().and_then(|types| types.first())
        != Some(&CommandElementType::StringConstant)
    {
        return None;
    }
    for index in 0..cmd.args.len() {
        match cmd.element_type_at(index + 1) {
            Some(CommandElementType::StringConstant) | Some(CommandElementType::Parameter) => {}
            _ => return None,
        }
    }
    let prefix = build_static_prefix(name, &cmd.args);
    if prefix.split(' ').skip(1).any(|word| word.contains('\\')) {
        return None;
    }
    if !prefix.contains(' ') && is_subcommand_root(&name.to_ascii_lowercase()) {
        return None;
    }
    Some(prefix)
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn first_command_ast(parsed: &PsParsed) -> Option<&PsCommandElement> {
    get_all_commands(parsed)
        .into_iter()
        .find(|cmd| cmd.element_type == PipelineElementType::CommandAst)
}

/// `getCommandPrefixStatic` (`staticPrefix.ts:153`) over an already-parsed
/// command. `None` means no safe suggestion; the outer `Option` of the
/// public seam means the parse itself failed.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn command_prefix_from_parsed(parsed: &PsParsed) -> Option<String> {
    extract_prefix_from_element(first_command_ast(parsed)?)
}

/// `getCommandPrefixStatic` (`staticPrefix.ts:153`). `None` when the parse
/// failed, mirroring legacy's `null` for an invalid AST; `Some(None)` when the
/// command parsed but no safe prefix exists.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_command_prefix_static(command: &str) -> Option<Option<String>> {
    let parsed = parse_power_shell_command(command)?;
    if !parsed.valid {
        return None;
    }
    Some(command_prefix_from_parsed(&parsed))
}

/// `wordAlignedLCP` (`staticPrefix.ts:275`): common leading words,
/// case-insensitive comparison, first string's casing.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn word_aligned_lcp(strings: &[String]) -> String {
    let Some(first) = strings.first() else {
        return String::new();
    };
    let first_words: Vec<&str> = first.split(' ').collect();
    let mut common = first_words.len();
    for other in &strings[1..] {
        let words: Vec<&str> = other.split(' ').collect();
        let mut matched = 0;
        while matched < common
            && matched < words.len()
            && words[matched].eq_ignore_ascii_case(first_words[matched])
        {
            matched += 1;
        }
        common = matched;
        if common == 0 {
            break;
        }
    }
    first_words[..common].join(" ")
}

/// `getCompoundCommandPrefixesStatic` (`staticPrefix.ts:183`) over an
/// already-parsed command: per-subcommand prefixes collapsed by word-aligned
/// LCP within each root group.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn compound_command_prefixes_from_parsed<F>(
    parsed: &PsParsed,
    exclude_subcommand: F,
) -> Vec<String>
where
    F: Fn(&PsCommandElement) -> bool,
{
    let commands: Vec<&PsCommandElement> = get_all_commands(parsed)
        .into_iter()
        .filter(|cmd| cmd.element_type == PipelineElementType::CommandAst)
        .collect();
    if commands.len() <= 1 {
        return commands
            .first()
            .and_then(|cmd| extract_prefix_from_element(cmd))
            .into_iter()
            .collect();
    }
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for cmd in commands {
        if exclude_subcommand(cmd) {
            continue;
        }
        let Some(prefix) = extract_prefix_from_element(cmd) else {
            continue;
        };
        let root = prefix
            .split(' ')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match groups.iter_mut().find(|(key, _)| *key == root) {
            Some((_, group)) => group.push(prefix),
            None => groups.push((root, vec![prefix])),
        }
    }
    let mut collapsed = Vec::new();
    for (root, group) in groups {
        let lcp = word_aligned_lcp(&group);
        let words = if lcp.is_empty() {
            0
        } else {
            lcp.split(' ').count()
        };
        if words <= 1 && is_subcommand_root(&root) {
            continue;
        }
        collapsed.push(lcp);
    }
    collapsed
}

/// `getCompoundCommandPrefixesStatic` (`staticPrefix.ts:183`). A failed parse
/// yields no suggestions.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_compound_command_prefixes_static<F>(command: &str, exclude_subcommand: F) -> Vec<String>
where
    F: Fn(&PsCommandElement) -> bool,
{
    let Some(parsed) = parse_power_shell_command(command) else {
        return Vec::new();
    };
    if !parsed.valid {
        return Vec::new();
    }
    compound_command_prefixes_from_parsed(&parsed, exclude_subcommand)
}

/// The differential corpus, **test-only**.
///
/// `readonly_corpus` and `bash_security_corpus` are registered in
/// `tools/mod.rs` (`#[cfg(test)] mod …`), which is the canonical home for a
/// sibling. This lane may not edit that file, so the table self-registers here
/// with `#[path]` instead — same `#[cfg(test)]` gating, same visibility
/// (`pub(crate)` inside), and it means `cargo test` works without an
/// orchestrator round-trip. If you prefer the canonical path, delete this
/// 4-line block, add `#[cfg(test)] mod powershell_readonly_corpus;` to
/// `tools/mod.rs`, and change the two test imports from
/// `crate::tools::powershell_ast::powershell_readonly_corpus` to
/// `crate::tools::powershell_readonly_corpus`. Registering it *without*
/// deleting this block also works, but compiles the 2,300-line table twice.
#[cfg(test)]
#[path = "powershell_readonly_corpus.rs"]
pub(crate) mod powershell_readonly_corpus;

#[cfg(test)]
mod tests {
    use super::powershell_readonly_corpus as corpus;
    use super::*;
    use crate::tools::powershell_readonly_validation::{
        has_sync_security_concerns, is_read_only_command,
    };
    use crate::tools::powershell_security::{PsSecurityBehavior, powershell_command_is_safe};

    /// Serializes this module's LIVE-parser tests.
    ///
    /// Not a product concern — a measurement artifact of this host.  A cold 5.1
    /// parse is 5.4-6.2 s alone, 6.9-7.2 s at five at once, and 10.4 s at eight,
    /// so several seam tests spawning simultaneously push each other past the
    /// bound and fail *each other*.  Serialized, each test gets the single-parse
    /// timing it was calibrated for.  Production is unaffected: it has its own
    /// [`MAX_CONCURRENT_PARSERS`] cap and does not take this lock.
    static LIVE_SEAM_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Force the parser-backed seam.
    ///
    /// The original three seam tests did `let Some(parsed) = ... else { return; }`,
    /// so a seam that silently returned `None` passed green without asserting
    /// anything — which is how a parse script that could not parse at all
    /// survived three rounds of "native parser tests 2/2 PASS".  On Windows a
    /// `None` here is a **regression**, not a skip, because every Windows host
    /// ships `powershell.exe`: this panics and names the diagnosis.  Only a
    /// non-Windows host (where PowerShell may genuinely be absent) skips, and it
    /// prints why so the skip is visible in the output.
    fn parsed_or_skip_on_windows(command: &str, label: &str) -> Option<PsParsed> {
        let _guard = match LIVE_SEAM_TEST_LOCK.lock() {
            Ok(guard) => guard,
            // A previous live test panicking must not cascade into every later
            // one; the lock guards timing only, not shared state.
            Err(poisoned) => poisoned.into_inner(),
        };
        match parse_power_shell_command(command) {
            Some(parsed) => Some(parsed),
            None => {
                if cfg!(windows) {
                    let last = last_parse_failure();
                    panic!(
                        "{label}: parse seam returned None for {command:?} on Windows — the \
                         parser-backed permission path is DEAD. Last failure was: {last}; re-run \
                         with CODENESS_PWSH_PARSE_DEBUG=1 for the stderr, and probe the host \
                         directly (powershell.exe -NoProfile -NonInteractive -EncodedCommand \
                         ...). The bound is {DEFAULT_PARSE_TIMEOUT_MS}ms."
                    );
                }
                eprintln!("[SKIP] {label}: no PowerShell parser on this host ({command:?})");
                None
            }
        }
    }

    /// The non-skippable guard: on Windows the seam must actually work. This is
    /// the single test that fails if the parser-backed path goes dead, so the
    /// richer assertions below can stay readable without becoming vacuous.
    /// Reuses `Get-ChildItem` so the per-process parse cache makes it free after
    /// the first seam test warms it.
    #[test]
    fn windows_parse_seam_is_alive_not_silently_dead() {
        if !cfg!(windows) {
            eprintln!("[SKIP] seam-alive guard: Windows-only");
            return;
        }
        // The panic inside the helper is the assertion: on Windows `None` means
        // the parser-backed path is dead. Asserting on the value as well keeps
        // the failure message about what is at stake.
        let parsed = parsed_or_skip_on_windows("Get-ChildItem", "seam-alive guard").unwrap();
        assert!(
            parsed.valid,
            "the live parser answered but reported the command invalid: {:?}",
            parsed.errors
        );
    }

    #[test]
    fn embedded_parse_script_has_no_backslash_quote_hazard() {
        // The script lives in an `r#"..."#` raw string, so a backslash reaches
        // PowerShell *literally* — PS 5.1 does not treat `\` as an escape inside
        // `"..."`.  The original `$name.Trim("'"\")` line was therefore an
        // unterminated string: the whole script exited 1 with "The string is
        // missing the terminator", which is invisible to a caller that swallows
        // the exit code and returns None.  Pin the hazard lexically so it cannot
        // come back.  Quote-only spellings that work are `[char]39`/`[char]34`
        // or a single-quoted `-replace` pattern.
        let bytes: Vec<char> = POWERSHELL_PARSE_SCRIPT.chars().collect();
        let hazard = bytes.windows(2).any(|w| w[0] == '\\' && w[1] == '"');
        assert!(
            !hazard,
            "POWERSHELL_PARSE_SCRIPT contains a backslash before a double quote; inside \
             r#\"...\"# PowerShell sees the backslash literally and the string never terminates"
        );
        assert!(
            !POWERSHELL_PARSE_SCRIPT.contains(".Trim(\""),
            "Trim with a quoted argument cannot be spelled safely in this raw string; use \
             [char]39/[char]34 as the quote-strip does"
        );
    }

    #[test]
    fn native_parser_seam_returns_typed_ast_when_power_shell_available() {
        let Some(parsed) = parsed_or_skip_on_windows("Get-ChildItem", "native parser seam") else {
            return;
        };
        assert!(parsed.valid, "native parser errors: {:?}", parsed.errors);
        assert_eq!(get_all_command_names(&parsed), vec!["get-childitem"]);
        assert!(parsed.statements.iter().all(|s| s.redirections.is_empty()));
    }

    #[test]
    fn native_parser_marks_nested_script_blocks() {
        let Some(parsed) = parsed_or_skip_on_windows(
            "Get-Process | ForEach-Object { Remove-Item x }",
            "nested script blocks",
        ) else {
            return;
        };
        assert!(parsed.valid);
        assert!(derive_security_flags(&parsed).has_script_blocks);
        assert!(!get_pipeline_segments(&parsed).is_empty());
        // The danger this gate exists for: the write inside the block must be
        // surfaced, not just the allowlisted `Get-Process` at the head.
        let names = get_all_command_names(&parsed);
        assert!(
            names.contains(&"remove-item".to_string()),
            "Remove-Item inside ForEach-Object must reach the validators, got {names:?}"
        );
    }

    #[test]
    fn native_parser_aligns_argument_children_without_command_name_slot() {
        let Some(parsed) =
            parsed_or_skip_on_windows("Get-Process -Name:(Get-Date)", "argument children")
        else {
            return;
        };
        let cmd = &parsed.statements[0].commands[0];
        assert_eq!(cmd.args.len(), 1);
        assert_eq!(cmd.children.as_ref().map(Vec::len), Some(1));
        assert!(derive_security_flags(&parsed).has_sub_expressions);
        // `children[i]` must be the CHILD LIST for `args[i]`, i.e. nested one
        // level — a flat `[{type,text}]` (which is what PowerShell's array
        // unrolling emits for `,@(...)` mistakes) cannot deserialize at all.
        let children = cmd
            .children_for(0)
            .expect("arg 0 carries its bound argument");
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].r#type, CommandElementType::SubExpression);
    }

    /// Recorded real parser output, loaded from
    /// `rust/tools/powershell_ast_fixtures.json`.
    ///
    /// Those bytes are the stdout of the SHIPPED `POWERSHELL_PARSE_SCRIPT` under
    /// Windows PowerShell 5.1.26100.1882 via `-EncodedCommand`, written into the
    /// file by a capture script that re-extracted the script from this source
    /// file — nothing here was typed by hand, which matters because a
    /// hand-"tidied" fixture (for example one that unescaped the ampersand and
    /// quote escapes `ConvertTo-Json` emits) would silently stop being evidence.
    ///
    /// This is the host-independent replay: it pins the JSON → [`PsParsed`]
    /// contract even where no PowerShell exists, so a shape change in the script
    /// cannot pass the seam tests unnoticed.
    fn recorded_fixtures() -> Vec<(String, String)> {
        #[derive(serde::Deserialize)]
        struct FixtureFile {
            cases: Vec<FixtureCase>,
        }
        #[derive(serde::Deserialize)]
        struct FixtureCase {
            command: String,
            stdout: String,
        }
        let raw = include_str!("powershell_ast_fixtures.json");
        let file: FixtureFile = serde_json::from_str(raw).expect("fixture file must deserialize");
        assert!(
            file.cases.len() >= 5,
            "fixture file lost cases: {}",
            file.cases.len()
        );
        file.cases
            .into_iter()
            .map(|c| (c.command, c.stdout))
            .collect()
    }

    /// The recorded output must land in [`PsParsed`] with the security-relevant
    /// fields intact.  This is the test that would have caught both latent shape
    /// bugs: the flat `children` array (a serde error → `None` → silent fallback)
    /// and the unterminated string (exit 1 → `None` → same).
    #[test]
    fn recorded_parser_output_deserializes_and_drives_validators() {
        let fixtures = recorded_fixtures();
        for (command, stdout) in &fixtures {
            let parsed: PsParsed = serde_json::from_str(stdout).unwrap_or_else(|e| {
                panic!("recorded parser output for {command:?} must deserialize: {e}")
            });
            assert_eq!(*command, parsed.original_command, "fixture pairing");
            assert!(parsed.valid, "{command:?} errors: {:?}", parsed.errors);
            assert!(
                !get_all_command_names(&parsed).is_empty(),
                "{command:?} surfaced no commands at all"
            );
            for cmd in get_all_commands(&parsed) {
                assert_ne!(cmd.name, "", "{command:?} emitted an empty command name");
                assert_eq!(
                    cmd.name_type,
                    classify_command_name(&cmd.name),
                    "nameType must agree with the Rust classifier for {command:?}"
                );
                // `children` is the aligned-per-arg slot list, so it is either
                // absent or exactly as long as `args` (`parser.ts:904-914`).
                if let Some(children) = &cmd.children {
                    assert_eq!(
                        children.len(),
                        cmd.args.len(),
                        "children must align 1:1 with args for {command:?}"
                    );
                }
            }
        }

        let find = |cmd: &str| -> PsParsed {
            let (_, raw) = fixtures
                .iter()
                .find(|(c, _)| c == cmd)
                .unwrap_or_else(|| panic!("missing recorded fixture for {cmd:?}"));
            serde_json::from_str(raw).expect("recorded fixture deserializes")
        };

        // --- the write hidden inside a block must reach the gate ---------------
        let nested = find("Get-Process | ForEach-Object { Remove-Item x }");
        let flags = derive_security_flags(&nested);
        assert!(flags.has_script_blocks, "ForEach-Object block must flag");
        assert!(
            get_all_command_names(&nested).contains(&"remove-item".to_string()),
            "Remove-Item inside the block must be visible to the gate"
        );

        // --- `-Name:(Get-Date)`: children[i] is the CHILD LIST for args[i] ----
        let bound = find("Get-Process -Name:(Get-Date)");
        let cmd = &bound.statements[0].commands[0];
        let child = cmd
            .children_for(0)
            .expect("`-Name:(Get-Date)` must expose its bound argument as a child LIST");
        assert_eq!(child.len(), 1);
        assert_eq!(child[0].r#type, CommandElementType::SubExpression);
        assert!(derive_security_flags(&bound).has_sub_expressions);

        // --- a two-arg command keeps null/list slots aligned to args ----------
        let mixed = find("Get-Process foo -Name:(Get-Date)");
        let cmd = &mixed.statements[0].commands[0];
        assert_eq!(cmd.args.len(), 2);
        let children = cmd.children.as_ref().expect("children present");
        assert_eq!(children.len(), 2);
        assert!(
            children[0].is_none(),
            "a plain string arg has no child list, got {:?}",
            children[0]
        );
        assert_eq!(children[1].as_ref().map(Vec::len), Some(1));

        // --- the allegation-1 behaviour: surrounding quotes are stripped ------
        let quoted = find("& 'Invoke-Expression' 'x'");
        assert_eq!(
            get_all_command_names(&quoted),
            vec!["invoke-expression"],
            "surrounding quotes must be stripped from the command name (parser.ts:869)"
        );
        assert_eq!(quoted.statements[0].commands[0].name_type, "cmdlet");
    }

    /// The fixtures that matter for security are outside the argument-free
    /// lexical fallback's reach, so "the fallback covers it anyway" is not
    /// available as an excuse for a dead parser.  `is_simple_read_only_command`
    /// (`powershell_readonly_validation.rs:1592`) rejects any command containing
    /// `; | & > < { } $ ( )` or more than one token, and accepts exactly one
    /// bare allowlisted read cmdlet — which is why the single-token
    /// `Get-ChildItem` case *is* in its class and the others are not.
    #[test]
    fn risky_recorded_fixtures_are_outside_the_fallback_class() {
        for command in [
            "Get-Process | ForEach-Object { Remove-Item x }",
            "Get-Process -Name:(Get-Date)",
            "Get-Process foo -Name:(Get-Date)",
            "& 'Invoke-Expression' 'x'",
        ] {
            assert!(
                !crate::tools::powershell_readonly_validation::is_simple_read_only_command(command),
                "{command:?} carries a pipeline, an argument or a quote, so the \
                 argument-free lexical fallback cannot classify it — the parser is the \
                 only thing that answers for it"
            );
        }
    }

    /// Synthetic SHAPE probes (hand-written on purpose — these are not claimed
    /// host captures) proving the `,@(...)` in `Children()` is load-bearing
    /// rather than cosmetic.  PowerShell unrolls a single-element array returned
    /// from a function, so without the comma the aligned slot list arrives flat;
    /// that shape must be REJECTED, because a rejected parse is what silently
    /// turns the parser-backed gate into the lexical fallback.
    #[test]
    fn nested_children_shape_is_required_and_flat_is_rejected() {
        let nested = r#"{"valid":true,"errors":[],"statements":[{"statementType":"PipelineAst","commands":[{"name":"Get-Process","nameType":"cmdlet","elementType":"CommandAst","args":["-Name:(Get-Date)"],"text":"t","elementTypes":["StringConstant","Parameter"],"children":[[{"type":"SubExpression","text":"(Get-Date)"}]],"redirections":[]}],"redirections":[],"text":"t"}],"variables":[],"hasStopParsing":false,"originalCommand":"x"}"#;
        let parsed: PsParsed = serde_json::from_str(nested)
            .expect("nested children (what the fixed script emits) must deserialize");
        assert_eq!(
            parsed.statements[0].commands[0]
                .children_for(0)
                .map(|c| c.len()),
            Some(1),
            "children[0] is the child LIST for args[0]"
        );

        let flat = nested
            .replace("\"children\":[[{", "\"children\":[{")
            .replace("\"}]]", "\"}]");
        assert_ne!(flat, nested, "the flat variant must actually differ");
        let err = serde_json::from_str::<PsParsed>(&flat)
            .expect_err("flat children MUST fail, otherwise this test proves nothing");
        // And that failure is exactly what the seam turns into `None`.
        assert!(
            err.to_string().contains("sequence"),
            "expected a shape error mentioning a sequence, got {err}"
        );
    }

    /// A command the parser cannot parse must come back as `valid: false` with
    /// the error attached — NOT as `None`.  `None` means "no AST at all", which
    /// is what pushes a command into the argument-free lexical fallback, so the
    /// distinction is load-bearing for how the gate classifies broken input.
    #[test]
    fn live_parser_reports_invalid_instead_of_returning_none() {
        let Some(parsed) = parsed_or_skip_on_windows("Get-ChildItem ((", "invalid report") else {
            return;
        };
        assert!(
            !parsed.valid,
            "unbalanced parens must be reported invalid, got valid with {:?}",
            parsed.statements
        );
        assert!(
            !parsed.errors.is_empty(),
            "an invalid parse must carry the parser error"
        );
        assert_eq!(parsed.original_command, "Get-ChildItem ((");
        // The host's `ParseInput` returns an ERROR-RECOVERY AST, so a broken
        // command is flagged invalid *and* still carries the construct that
        // makes it dangerous.  Measured on this host: `has_sub_expressions`
        // comes back true for `Get-ChildItem ((`.  Pinning this matters —
        // `valid: false` alone does not make a command safe, and the flags are
        // what the validators read.
        let flags = derive_security_flags(&parsed);
        assert!(
            flags.has_sub_expressions,
            "the recovered AST must still surface the sub-expression, got {flags:?}"
        );
    }

    /// On a host with a working parser, quote stripping must be exercised
    /// against LIVE output, not just the recorded bytes.  Non-Windows hosts skip
    /// visibly.
    #[test]
    fn live_parser_strips_quotes_from_a_quoted_command_name() {
        let Some(parsed) =
            parsed_or_skip_on_windows("& 'Invoke-Expression' 'x'", "quoted command name")
        else {
            return;
        };
        assert_eq!(
            get_all_command_names(&parsed),
            vec!["invoke-expression"],
            "live parser must strip the quotes so deny rules and the allowlist see the bare name"
        );
    }

    /// Script-level `param(...)` was invisible to the walker until this lane:
    /// the block's commands live in `ScriptBlockAst.ParamBlock`, a SIBLING of
    /// the named blocks, so `Process-BlockStatements` never reaches them. Legacy
    /// calls this out with the PoC `param($x = (Remove-Item /)); Get-Process`
    /// (`parser.ts:282-295`); without the ParamBlock walk the AST holds only
    /// `Get-Process`, the read-only gate allows it, and the battery passes.
    #[test]
    fn param_block_commands_reach_the_security_and_read_only_gates() {
        let command = "param($x = (Remove-Item x)); Get-Process";
        let Some(parsed) = parsed_or_skip_on_windows(command, "param block") else {
            return;
        };
        assert!(
            parsed.valid,
            "param block parse errors: {:?}",
            parsed.errors
        );
        assert!(
            get_all_command_names(&parsed).contains(&"remove-item".to_string()),
            "Remove-Item in the ParamBlock must be surfaced, got {:?}",
            get_all_command_names(&parsed)
        );
        assert!(
            parsed
                .statements
                .iter()
                .any(|stmt| stmt.statement_type == StatementType::UnknownStatementAst),
            "legacy emits the ParamBlockAst then maps it to UnknownStatementAst"
        );
        assert!(derive_security_flags(&parsed).has_sub_expressions);
        assert!(!is_read_only_command(command, Some(&parsed), true, false));
        assert_eq!(
            powershell_command_is_safe(command, &parsed).behavior,
            PsSecurityBehavior::Ask,
            "legacy asks on the ParamBlock's subexpression"
        );
    }

    /// `trap { ... }` bodies hang off `ScriptBlockAst.Traps`, which the walker
    /// never visited. Legacy emits a `TrapStatementAst` with a synthetic
    /// command, its nested commands, redirections and security patterns.
    #[test]
    fn trap_blocks_reach_the_security_and_read_only_gates() {
        let command = "trap { Remove-Item x } Get-Process";
        let Some(parsed) = parsed_or_skip_on_windows(command, "trap block") else {
            return;
        };
        assert!(parsed.valid, "trap parse errors: {:?}", parsed.errors);
        let trap = parsed
            .statements
            .iter()
            .find(|stmt| stmt.statement_type == StatementType::TrapStatementAst)
            .expect("a trap statement must be emitted");
        assert_eq!(trap.commands.len(), 1, "legacy's synthetic trap command");
        assert_eq!(trap.commands[0].name, "trap { Remove-Item x }");
        assert!(
            trap.nested_commands
                .as_ref()
                .is_some_and(|nested| nested.iter().any(|cmd| cmd.name == "Remove-Item")),
            "the trap body's command must be a nested command, got {:?}",
            trap.nested_commands
        );
        assert!(!is_read_only_command(command, Some(&parsed), true, false));
        // The battery itself passes (a trap body has no script-block AST node);
        // the read-only allowlist is the gate that must reject this compound.
        assert_eq!(
            powershell_command_is_safe(command, &parsed).behavior,
            PsSecurityBehavior::Passthrough,
            "legacy's battery passes a trap and relies on isReadOnlyCommand to reject it"
        );
    }

    /// Two shapes the walker used to under-report: a non-`CommandAst` pipeline
    /// element (`$x | Get-Process`) is a command element in legacy's
    /// `transformExpressionElement`, and a non-pipeline statement carries the
    /// synthetic expression command `transformStatement` adds (`parser.ts:1047`).
    #[test]
    fn expression_pipeline_elements_and_statement_synthetics_are_visible() {
        let command = "$x | Get-Process";
        let Some(parsed) = parsed_or_skip_on_windows(command, "expression pipeline element") else {
            return;
        };
        let stmt = &parsed.statements[0];
        assert_eq!(
            stmt.commands
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["$x", "Get-Process"],
            "the expression element is a command, not a skipped slot"
        );
        assert_eq!(
            stmt.commands[0].element_type,
            PipelineElementType::CommandExpressionAst
        );
        assert_eq!(stmt.commands[0].name_type, "unknown");
        assert!(
            !is_read_only_command(command, Some(&parsed), true, false),
            "legacy's first command is the unallowlisted expression"
        );

        let command = "if ($true) { Get-Process }";
        let Some(parsed) = parsed_or_skip_on_windows(command, "non-pipeline synthetic") else {
            return;
        };
        let stmt = parsed
            .statements
            .iter()
            .find(|stmt| stmt.statement_type == StatementType::IfStatementAst)
            .expect("the if statement must be emitted");
        assert_eq!(stmt.commands.len(), 1);
        assert_eq!(stmt.commands[0].name, "if ($true) { Get-Process }");
        assert_eq!(
            stmt.commands[0].element_type,
            PipelineElementType::CommandExpressionAst
        );
        assert!(
            stmt.nested_commands
                .as_ref()
                .is_some_and(|nested| nested.iter().any(|cmd| cmd.name == "Get-Process")),
            "the body's command stays a nested command"
        );
    }

    /// `mapStatementType` (`parser.ts:712`) maps every type outside its 14-name
    /// union to `UnknownStatementAst`. The script used to emit
    /// `$stmt.GetType().Name` verbatim, so a `return`/`throw`/`break`/`continue`/
    /// `exit` statement produced a type the Rust enum cannot deserialize: the
    /// WHOLE parse came back `None` and every AST-backed check was skipped.
    #[test]
    fn unmapped_statement_types_stay_visible_as_unknown() {
        let command = "Get-Process; return; Remove-Item x";
        let Some(parsed) = parsed_or_skip_on_windows(command, "unmapped statement type") else {
            return;
        };
        assert!(
            parsed.valid,
            "unmapped-type parse errors: {:?}",
            parsed.errors
        );
        let ret = parsed
            .statements
            .iter()
            .find(|stmt| stmt.text == "return")
            .expect("legacy emits the ReturnStatementAst mapped to UnknownStatementAst");
        assert_eq!(ret.statement_type, StatementType::UnknownStatementAst);
        assert_eq!(ret.commands.len(), 1);
        assert_eq!(ret.commands[0].name, "return");
        assert!(
            get_all_command_names(&parsed).contains(&"remove-item".to_string()),
            "the trailing Remove-Item must survive the unknown statement, got {:?}",
            get_all_command_names(&parsed)
        );
        assert!(!is_read_only_command(command, Some(&parsed), true, false));
    }

    /// One row per construct the PowerShell read-only decision has to classify.
    ///
    /// `read_only` / `security_asks` / `sync_concern` / `auto_allow` are the
    /// LEGACY functions' output, captured under bun 1.3.5 against the host
    /// parser (PowerShell 5.1) by running
    /// `parsePowerShellCommand`, `isReadOnlyCommand`, `powershellCommandIsSafe`
    /// and `hasSyncSecurityConcerns` from the TypeScript tree. `auto_allow` is
    /// the production composition (`!sync && read_only && passthrough`, with
    /// `using`/`#Requires` absent). The Rust side is driven through the SAME
    /// live seam the permission path uses, so a walker gap shows up as a
    /// decision mismatch, not just a shape mismatch.
    #[test]
    fn legacy_read_only_decisions_replay_on_the_live_parser() {
        #[derive(Clone, Copy)]
        struct Case {
            command: &'static str,
            read_only: bool,
            security_asks: bool,
            sync_concern: bool,
            auto_allow: bool,
        }
        const CASES: &[Case] = &[
            // argument-free safe cmdlets + aliases
            Case {
                command: "Get-ChildItem",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            Case {
                command: "gci",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            Case {
                command: "ls",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            Case {
                command: "Get-Date",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            Case {
                command: "Get-Location",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            // `;` chains
            Case {
                command: "Get-Process; Get-Date",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            Case {
                command: "Get-Process; Remove-Item x",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            // pipes
            Case {
                command: "Get-Process | Out-Null",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            Case {
                command: "Get-Process | Where-Object { $_.Name -eq \"x\" }",
                read_only: false,
                security_asks: true,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "Get-Process | foreach { Remove-Item x }",
                read_only: false,
                security_asks: true,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "Get-Process | Out-String -InputObject:(Remove-Item x)",
                read_only: false,
                security_asks: true,
                sync_concern: false,
                auto_allow: false,
            },
            // subexpressions
            Case {
                command: "Get-ChildItem $(Get-Date)",
                read_only: false,
                security_asks: true,
                sync_concern: true,
                auto_allow: false,
            },
            Case {
                command: "Get-ChildItem \"$(whoami)\"",
                read_only: false,
                security_asks: true,
                sync_concern: true,
                auto_allow: false,
            },
            Case {
                command: "(Get-Process)",
                read_only: false,
                security_asks: true,
                sync_concern: false,
                auto_allow: false,
            },
            // redirections
            Case {
                command: "Get-ChildItem > out.txt",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "Get-ChildItem *> out.txt",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "Get-ChildItem 2>$null",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            Case {
                command: "Get-ChildItem 2>&1",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            // quoted strings containing metacharacters
            Case {
                command: "Get-ChildItem \"a;b\"",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            Case {
                command: "Get-ChildItem \"a|b\"",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            Case {
                command: "Get-ChildItem '$(whoami)'",
                read_only: true,
                security_asks: false,
                sync_concern: true,
                auto_allow: false,
            },
            // Invoke-Expression and its alias
            Case {
                command: "Invoke-Expression \"Write-Host hi\"",
                read_only: false,
                security_asks: true,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "iex \"Write-Host hi\"",
                read_only: false,
                security_asks: true,
                sync_concern: false,
                auto_allow: false,
            },
            // expression pipeline elements (regression: used to be skipped)
            Case {
                command: "$x | Get-Process",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "'literal' | Get-Process",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            // script-level param() (regression: used to be invisible)
            Case {
                command: "param($x = (Remove-Item x)); Get-Process",
                read_only: false,
                security_asks: true,
                sync_concern: true,
                auto_allow: false,
            },
            Case {
                command: "param([ValidateScript({Remove-Item x})]$Foo); Get-Process",
                read_only: false,
                security_asks: true,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "param([ValidateScript({Remove-Item x})]$x=\"t\"); Get-Process",
                read_only: false,
                security_asks: true,
                sync_concern: true,
                auto_allow: false,
            },
            // trap (regression: used to be invisible)
            Case {
                command: "trap { Remove-Item x } Get-Process",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            // cwd compound and the plain read it is scoped against
            Case {
                command: "Set-Location ~; Get-Content ./.ssh/id_rsa",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "Get-Content ./.ssh/id_rsa",
                read_only: true,
                security_asks: false,
                sync_concern: false,
                auto_allow: true,
            },
            // variable arguments leak (allowlist argument-type gate)
            Case {
                command: "Get-ChildItem -Path $env:SECRET",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "Write-Output $env:SECRET",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            // non-pipeline synthetic command
            Case {
                command: "if ($true) { Get-Process }",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "$x = Get-Process",
                read_only: false,
                security_asks: false,
                sync_concern: true,
                auto_allow: false,
            },
            // statement types outside mapStatementType's union (UnknownStatementAst)
            Case {
                command: "Get-Process; return; Remove-Item x",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
            Case {
                command: "throw \"x\"",
                read_only: false,
                security_asks: false,
                sync_concern: false,
                auto_allow: false,
            },
        ];

        let mut allowed = 0usize;
        for case in CASES {
            let label = format!("legacy decision: {:?}", case.command);
            let Some(parsed) = parsed_or_skip_on_windows(case.command, &label) else {
                return;
            };
            assert!(
                parsed.valid,
                "{:?} must parse: {:?}",
                case.command, parsed.errors
            );
            let read_only = is_read_only_command(case.command, Some(&parsed), true, false);
            let security = powershell_command_is_safe(case.command, &parsed);
            let sync = has_sync_security_concerns(case.command);
            let auto_allow = !sync
                && read_only
                && security.behavior == PsSecurityBehavior::Passthrough
                && !parsed.has_using_statements.unwrap_or(false)
                && !parsed.has_script_requirements.unwrap_or(false);
            assert_eq!(
                read_only, case.read_only,
                "isReadOnlyCommand({:?}) — Rust {read_only} vs legacy {}",
                case.command, case.read_only
            );
            assert_eq!(
                security.behavior == PsSecurityBehavior::Ask,
                case.security_asks,
                "powershellCommandIsSafe({:?}) — Rust {:?}",
                case.command,
                security.behavior
            );
            assert_eq!(
                sync, case.sync_concern,
                "hasSyncSecurityConcerns({:?})",
                case.command
            );
            assert_eq!(
                auto_allow, case.auto_allow,
                "composed auto-allow({:?}) — Rust {auto_allow} vs legacy {}",
                case.command, case.auto_allow
            );
            if auto_allow {
                allowed += 1;
            }
        }
        assert!(
            allowed > 0 && allowed < CASES.len(),
            "the table must exercise both outcomes, got {allowed}/{}",
            CASES.len()
        );
        // Pin the regression rows' command extraction separately, so a walker
        // change fails with the missing name rather than a boolean flip.
        for (command, needle) in [
            ("param($x = (Remove-Item x)); Get-Process", "remove-item"),
            (
                "param([ValidateScript({Remove-Item x})]$Foo); Get-Process",
                "remove-item",
            ),
            ("trap { Remove-Item x } Get-Process", "remove-item"),
            ("$x | Get-Process", "$x"),
            ("'literal' | Get-Process", "'literal'"),
        ] {
            let Some(parsed) = parsed_or_skip_on_windows(command, "decision-table names") else {
                return;
            };
            assert!(
                get_all_command_names(&parsed).contains(&needle.to_string()),
                "{command:?} must surface {needle:?}, got {:?}",
                get_all_command_names(&parsed)
            );
        }
    }

    /// Deserialize a captured `parsed_json` through the *real* Rust types — the
    /// corpus is only worth having if the JSON the legacy host emitted actually
    /// lands in [`PsParsed`] with every field intact.
    pub(crate) fn parse_captured(json: &str) -> PsParsed {
        serde_json::from_str(json).expect("captured PsParsed JSON must deserialize")
    }

    /// fallthrough. Captured: `MAP_STATEMENT_TYPE_CASES`.
    /// `mapStatementType` (`parser.ts:712`) over the 15 named types plus the
    /// fallthrough. Captured: `MAP_STATEMENT_TYPE_CASES`.
    #[test]
    fn map_statement_type_matches_legacy() {
        for (raw, expected) in corpus::MAP_STATEMENT_TYPE_CASES {
            let mapped = map_statement_type(raw);
            assert_eq!(
                serde_json::to_string(&mapped).unwrap().trim_matches('"'),
                *expected,
                "mapStatementType({raw:?})",
            );
        }
        assert_eq!(corpus::MAP_STATEMENT_TYPE_CASES.len(), 21);
    }

    /// `mapElementType` (`parser.ts:749`), including the `CommandExpressionAst`
    /// re-dispatch on `expressionType` and the recursion guard.
    #[test]
    fn map_element_type_matches_legacy() {
        for (raw, expression_type, expected) in corpus::MAP_ELEMENT_TYPE_CASES {
            let mapped = map_element_type(raw, *expression_type);
            assert_eq!(
                serde_json::to_string(&mapped).unwrap().trim_matches('"'),
                *expected,
                "mapElementType({raw:?}, {expression_type:?})",
            );
        }
        // The dispatch must recurse exactly one level: a CommandExpressionAst
        // wrapping another CommandExpressionAst has no expressionType of its own
        // left to read, so it bottoms out at Other (legacy passes `undefined`).
        assert_eq!(
            map_element_type("CommandExpressionAst", Some("CommandExpressionAst")),
            CommandElementType::Other
        );
    }

    #[test]
    fn classify_command_name_matches_legacy() {
        for (name, expected) in corpus::CLASSIFY_NAME_CASES {
            assert_eq!(classify_command_name(name), *expected, "{name:?}");
        }
    }

    #[test]
    fn strip_module_prefix_matches_legacy() {
        for (name, expected) in corpus::STRIP_MODULE_PREFIX_CASES {
            assert_eq!(strip_module_prefix(name), *expected, "{name:?}");
        }
    }

    /// The prototype-pollution defence `parser.ts:1323` buys with
    /// `Object.create(null)`: these names must miss, not resolve to something
    /// inherited off `Object.prototype`.
    #[test]
    fn common_aliases_match_legacy_including_pollution_names() {
        for (name, exact, folded) in corpus::COMMON_ALIAS_CASES {
            let got = common_aliases().get(*name).map(|s| s.to_string());
            assert_eq!(got.as_deref(), *exact, "COMMON_ALIASES[{name:?}]");
            let lower = name.to_lowercase();
            let got_folded = common_aliases().get(lower.as_str()).map(|s| s.to_string());
            assert_eq!(got_folded.as_deref(), *folded, "COMMON_ALIASES[{lower:?}]");
        }
    }

    /// The whole alias object, entry for entry, in legacy key order count.
    #[test]
    fn alias_table_is_the_complete_legacy_object() {
        let live = common_aliases();
        assert_eq!(live.len(), corpus::ALIAS_TABLE.len());
        assert_eq!(
            live.len(),
            85,
            "captured Object.keys(COMMON_ALIASES).length"
        );
        for (alias, target) in corpus::ALIAS_TABLE {
            assert_eq!(live.get(*alias).copied(), Some(*target), "{alias}");
        }
        // The four deliberate omissions (native-exe collisions, parser.ts:1421).
        for omitted in ["sc", "sort", "curl", "wget"] {
            assert!(
                !live.contains_key(omitted),
                "{omitted} must stay out of COMMON_ALIASES"
            );
        }
    }

    /// `resolve_alias` returns the *lowercased* target, which is what every
    /// legacy caller does by hand after the lookup.
    #[test]
    fn resolve_alias_lowercases_like_the_callers() {
        assert_eq!(resolve_alias("ls").as_deref(), Some("get-childitem"));
        assert_eq!(resolve_alias("iex").as_deref(), Some("invoke-expression"));
        assert_eq!(resolve_alias("%").as_deref(), Some("foreach-object"));
        assert_eq!(resolve_alias("?").as_deref(), Some("where-object"));
        assert_eq!(resolve_alias("constructor"), None);
        assert_eq!(resolve_alias("__proto__"), None);
        assert_eq!(
            resolve_alias("LS"),
            None,
            "lookup is on the already-lowercased key"
        );
    }

    #[test]
    fn tokenizer_dash_chars_match_legacy_codepoints() {
        let chars = ps_tokenizer_dash_chars();
        let got: Vec<u32> = chars.iter().map(|c| *c as u32).collect();
        assert_eq!(got, corpus::PS_TOKENIZER_DASH_CODEPOINTS);
        assert!(chars.contains(&'-'));
        for c in ['\u{2013}', '\u{2014}', '\u{2015}'] {
            assert!(is_tokenizer_dash(c), "U+{:X}", c as u32);
        }
        assert!(
            !is_tokenizer_dash('\u{2212}'),
            "U+2212 minus sign is not a PS dash"
        );
        assert!(!is_tokenizer_dash('_'));
        assert!(
            !is_tokenizer_dash('/'),
            "'/' is an argv quirk, not a tokenizer dash"
        );
    }

    #[test]
    fn is_power_shell_parameter_matches_legacy() {
        for (arg, element_type, expected) in corpus::IS_PARAMETER_CASES {
            let parsed_type = element_type.map(|t| {
                serde_json::from_value::<CommandElementType>(serde_json::Value::String(
                    t.to_string(),
                ))
                .unwrap_or_else(|_| panic!("captured element type {t:?} must map"))
            });
            assert_eq!(
                is_power_shell_parameter(arg, parsed_type),
                *expected,
                "isPowerShellParameter({arg:?}, {element_type:?})",
            );
        }
    }

    #[test]
    fn command_has_arg_and_abbreviation_match_legacy() {
        for (args, full, min, expected) in corpus::ARG_ABBREVIATION_CASES {
            let cmd = PsCommandElement {
                name: "x".to_string(),
                name_type: "unknown".to_string(),
                element_type: PipelineElementType::CommandAst,
                args: args.iter().map(|s| s.to_string()).collect(),
                text: "x".to_string(),
                element_types: None,
                children: None,
                redirections: None,
            };
            assert_eq!(
                command_has_arg_abbreviation(&cmd, full, min),
                *expected,
                "commandHasArgAbbreviation({args:?}, {full:?}, {min:?})",
            );
        }
        for (args, full, expected) in corpus::COMMAND_HAS_ARG_CASES {
            let cmd = PsCommandElement {
                name: "x".to_string(),
                name_type: "unknown".to_string(),
                element_type: PipelineElementType::CommandAst,
                args: args.iter().map(|s| s.to_string()).collect(),
                text: "x".to_string(),
                element_types: None,
                children: None,
                redirections: None,
            };
            assert_eq!(
                command_has_arg(&cmd, full),
                *expected,
                "commandHasArg({args:?}, {full:?})",
            );
        }
    }

    #[test]
    fn is_null_redirection_target_matches_legacy() {
        for (target, expected) in corpus::IS_NULL_REDIRECTION_CASES {
            assert_eq!(is_null_redirection_target(target), *expected, "{target:?}");
        }
    }

    /// The JSON→AST transform: every captured `parsed_json` must deserialize,
    /// and the Rust walkers must reproduce the legacy helper outputs exactly.
    /// This is the replay that [`super::powershell_readonly_corpus`] exists for.
    #[test]
    fn ast_walkers_replay_every_captured_case() {
        let mut names_checked = 0usize;
        let mut flags_checked = 0usize;
        for case in corpus::PS_CASES {
            let parsed = parse_captured(case.parsed_json);
            // The raw host JSON (`PARSE_SCRIPT_BODY` stdout) and the legacy
            // transform must agree on the top-level scalars, and on how many
            // statements came back. Compared as `Value`s because the raw shape
            // is `RawParsedOutput` (`parser.ts:264`) — `type`/`elements`, not
            // `statementType`/`commands` — which is precisely what
            // `transformRawOutput` exists to translate.
            let raw: serde_json::Value =
                serde_json::from_str(case.raw_json).expect("captured raw JSON must deserialize");
            assert_eq!(raw["valid"], parsed.valid, "{}", case.command);
            assert_eq!(
                raw["statements"].as_array().map(|v| v.len()).unwrap_or(0),
                parsed.statements.len(),
                "raw vs transformed statement count: {}",
                case.command
            );
            assert_eq!(
                raw["originalCommand"], case.command,
                "originalCommand round trip"
            );
            assert_eq!(
                raw["hasStopParsing"], parsed.has_stop_parsing,
                "{}",
                case.command
            );

            assert_eq!(
                get_all_command_names(&parsed),
                serde_json::from_str::<Vec<String>>(case.names_json).unwrap(),
                "getAllCommandNames: {}",
                case.command
            );
            names_checked += 1;

            assert_eq!(
                get_all_redirections(&parsed).len(),
                case.redirect_count,
                "getAllRedirections: {}",
                case.command
            );
            assert_eq!(
                is_single_command(&parsed),
                case.single,
                "isSingleCommand: {}",
                case.command
            );
            let file_redirects = serde_json::to_value(
                get_file_redirections(&parsed)
                    .into_iter()
                    .map(|r| {
                        vec![
                            r.operator.clone(),
                            r.target.clone(),
                            r.is_merging.to_string(),
                        ]
                    })
                    .collect::<Vec<Vec<String>>>(),
            )
            .unwrap();
            assert_eq!(
                normalise_redirects(&file_redirects),
                normalise_redirects_from_raw(case.file_redirects_json),
                "getFileRedirections: {}",
                case.command
            );

            let flags = derive_security_flags(&parsed);
            let expected: PsSecurityFlags =
                serde_json::from_str(case.flags_json).expect("captured flags must deserialize");
            assert_eq!(flags, expected, "deriveSecurityFlags: {}", case.command);
            flags_checked += 1;
        }
        assert_eq!(names_checked, corpus::PS_CASES.len());
        assert_eq!(flags_checked, corpus::PS_CASES.len());
    }

    /// Legacy emits `[operator, target, isMerging]` with a real bool; the Rust
    /// side of the comparison stringifies. Normalise both to strings.
    fn normalise_redirects(value: &serde_json::Value) -> Vec<Vec<String>> {
        value
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|row| {
                row.as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(cell_to_string)
                    .collect()
            })
            .collect()
    }

    fn normalise_redirects_from_raw(json: &str) -> Vec<Vec<String>> {
        let value: serde_json::Value =
            serde_json::from_str(json).expect("captured file redirections must deserialize");
        normalise_redirects(&value)
    }

    fn cell_to_string(v: serde_json::Value) -> String {
        match v {
            serde_json::Value::String(s) => s,
            serde_json::Value::Bool(b) => b.to_string(),
            other => other.to_string(),
        }
    }

    /// `getVariablesByScope` / `hasCommandNamed` over the captured ASTs that
    /// carry variables — the walk those two are written for.
    #[test]
    fn variable_scope_and_named_command_lookups_replay() {
        for case in corpus::PS_SCOPE_CASES {
            let parsed = parse_captured(case.parsed_json);
            let expected: Vec<(String, Vec<String>)> =
                serde_json::from_str(case.by_scope_json).unwrap();
            for (scope, paths) in &expected {
                let got: Vec<String> = get_variables_by_scope(&parsed, scope)
                    .into_iter()
                    .map(|v| v.path.clone())
                    .collect();
                assert_eq!(
                    &got, paths,
                    "getVariablesByScope({scope:?}): {}",
                    case.command
                );
            }
            let named: Vec<(String, bool)> = serde_json::from_str(case.named_json).unwrap();
            for (name, expected_hit) in &named {
                assert_eq!(
                    has_command_named(&parsed, name),
                    *expected_hit,
                    "hasCommandNamed({name:?}): {}",
                    case.command
                );
            }
        }
        assert!(!corpus::PS_SCOPE_CASES.is_empty());
    }

    /// `hasCommandNamed`'s four-way match, exercised through the alias table
    /// rather than a specific capture: literal, alias-of, canonical-of, and
    /// the both-resolve-the-same case.
    #[test]
    fn has_command_named_matches_through_aliases() {
        let parsed = parse_captured(corpus::PS_CASES[0].parsed_json); // `Get-ChildItem`
        assert!(has_command_named(&parsed, "Get-ChildItem"));
        assert!(has_command_named(&parsed, "get-childitem"));
        assert!(has_command_named(&parsed, "ls"), "ls → Get-ChildItem");
        assert!(has_command_named(&parsed, "gci"), "gci → Get-ChildItem");
        assert!(!has_command_named(&parsed, "Get-Process"));
        assert!(!has_command_named(&parsed, "constructor"));
    }

    /// The `children` / `elementTypes` alignment contract the whole security
    /// layer indexes against: `elementTypes[0]` is the command name, so arg `i`
    /// is type `i + 1`.
    #[test]
    fn element_type_indexing_is_offset_by_the_command_name() {
        let cmd = PsCommandElement {
            name: "Get-ChildItem".to_string(),
            name_type: "cmdlet".to_string(),
            element_type: PipelineElementType::CommandAst,
            args: vec!["-Recurse".to_string(), "x".to_string()],
            text: "Get-ChildItem -Recurse x".to_string(),
            element_types: Some(vec![
                CommandElementType::StringConstant,
                CommandElementType::Parameter,
                CommandElementType::StringConstant,
            ]),
            children: None,
            redirections: None,
        };
        assert_eq!(
            cmd.element_type_at(0),
            Some(CommandElementType::StringConstant),
            "index 0 is the NAME, not the first arg"
        );
        assert_eq!(
            cmd.element_type_at(1),
            Some(CommandElementType::Parameter),
            "args[0] ↔ elementTypes[1]"
        );
        assert_eq!(cmd.element_type_at(3), None, "out of range is None");
        let no_types = PsCommandElement {
            element_types: None,
            ..cmd.clone()
        };
        assert_eq!(no_types.element_type_at(0), None);
        // `children_for` treats Some(vec![]) as "no children", legacy's absent key.
        assert_eq!(cmd.children_for(0), None);
        let empty_children = PsCommandElement {
            children: Some(vec![]),
            ..cmd.clone()
        };
        assert_eq!(empty_children.children_for(0), None);
        let null_child = PsCommandElement {
            children: Some(vec![None]),
            ..cmd
        };
        assert_eq!(null_child.children_for(0), None);
    }

    /// `makeInvalidResult` (`parser.ts:653`) shape, which is what a failed host
    /// parse hands the validators.
    #[test]
    fn invalid_result_shape_is_the_legacy_make_invalid_result() {
        let parsed = PsParsed::invalid("Get-ChildItem (", "boom", "ParserError");
        assert!(!parsed.valid);
        assert_eq!(parsed.statements.len(), 0);
        assert_eq!(parsed.variables.len(), 0);
        assert!(!parsed.has_stop_parsing);
        assert_eq!(parsed.errors.len(), 1);
        assert_eq!(parsed.errors[0].error_id, "ParserError");
        assert_eq!(parsed.original_command, "Get-ChildItem (");
        assert!(parsed.type_literals.is_none());
        assert!(parsed.has_using_statements.is_none());
        assert!(parsed.has_script_requirements.is_none());
        // Flags are still computable for a failed result (`deriveSecurityFlags`
        // reads `variables` unconditionally) and are all-false.
        let flags = derive_security_flags(&parsed);
        assert_eq!(flags, PsSecurityFlags::default());
    }

    /// The one deserialisation property the corpus depends on: legacy's
    /// optional keys may be absent, and must default cleanly.
    #[test]
    fn optional_ast_keys_default_when_absent() {
        let minimal: PsParsed = serde_json::from_str(
            r#"{"valid":true,"errors":[],"statements":[],"variables":[],"hasStopParsing":false,"originalCommand":"x"}"#,
        )
        .expect("a result without the three optional keys must deserialize");
        assert!(minimal.type_literals.is_none());
        assert!(minimal.has_using_statements.is_none());
        assert!(minimal.has_script_requirements.is_none());
        let with_optionals: PsParsed = serde_json::from_str(
            r#"{"valid":true,"errors":[],"statements":[],"variables":[],"hasStopParsing":false,"originalCommand":"x","typeLiterals":["int"],"hasUsingStatements":true,"hasScriptRequirements":true}"#,
        )
        .unwrap();
        assert_eq!(
            with_optionals.type_literals.as_deref(),
            Some(&["int".to_string()][..])
        );
        assert_eq!(with_optionals.has_using_statements, Some(true));
        assert_eq!(with_optionals.has_script_requirements, Some(true));
    }

    /// ---------------------------------------------------------------------
    /// The parse-bound decision (r59-pwshbound), pinned.
    /// ---------------------------------------------------------------------
    ///
    /// Serializes the tests below that edit the parse-bound env.  Production
    /// reads the same variables, so an edit here is process-global; every
    /// caller must hold this for the whole scope of its own restore guard.
    static BOUND_TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Save-and-restore for one env name.  Declared *after* the lock guard and
    /// *before* any `set_var`, so it restores the host value first and the lock
    /// releases last.
    struct SavedEnv {
        name: &'static str,
        value: Option<std::ffi::OsString>,
    }

    impl SavedEnv {
        fn set(name: &'static str, value: &str) -> Self {
            let saved = Self {
                name,
                value: env::var_os(name),
            };
            // SAFETY: process-global mutation, serialized by BOUND_TEST_ENV_LOCK
            // for the whole scope of the returned guard.
            unsafe { env::set_var(name, value) };
            saved
        }
    }

    impl Drop for SavedEnv {
        fn drop(&mut self) {
            // SAFETY: same serialization argument; runs on unwind too, so a
            // panicking test cannot leave the bound edited for its siblings.
            unsafe {
                match &self.value {
                    Some(value) => env::set_var(self.name, value),
                    None => env::remove_var(self.name),
                }
            }
        }
    }

    /// The bound must stay ABOVE the cold start it was calibrated on, or the
    /// fail-closed panic fires for ordinary Windows PowerShell startup — which is
    /// what rotated 1-7 reds in every gate on this host and masked real parser
    /// failures behind noise.  This is the regression guard for the value: the
    /// assertion is against the measured p-max, so lowering the bound below what
    /// was actually observed cannot pass by also "re-measuring" a smaller number
    /// in one's head.
    #[test]
    fn documented_bound_clears_the_measured_cold_start() {
        assert!(
            DEFAULT_PARSE_TIMEOUT_MS > MEASURED_COLD_START_P_MAX_MS,
            "the parse bound ({DEFAULT_PARSE_TIMEOUT_MS}ms) must exceed the measured cold-start \
             p-max ({MEASURED_COLD_START_P_MAX_MS}ms); a bound at or below it rejects healthy \
             cold parses and the fail-closed seam panic fires for host startup"
        );
        let margin = DEFAULT_PARSE_TIMEOUT_MS - MEASURED_COLD_START_P_MAX_MS;
        assert!(
            margin * 100 >= MEASURED_COLD_START_P_MAX_MS * 40,
            "the bound keeps at least ~40% margin over the cold p-max, got {margin}ms"
        );
    }

    /// The bound is one attempt's ceiling and the total stall is two attempts —
    /// the shape legacy pins (`parser.ts:1193`, a two-iteration retry loop under
    /// one `getParseTimeoutMs()`).  Pinning the ratio here means a future edit
    /// that raises the bound can't silently quadruple the worst-case stall on the
    /// permission path.
    ///
    /// Note the override values used below are all *at or above* the shipped
    /// bound: this edits process-global env, and cargo runs a target's tests on
    /// threads in one process, so a smaller value could be read by an unrelated
    /// parse spawning concurrently in another module and manufacture a timeout
    /// there.  `parse_timeout()` is pure, so the fallback arms are re-checked by
    /// the direct test below rather than by driving the seam.
    #[test]
    fn the_override_plumbing_matches_legacy() {
        let _guard = match BOUND_TEST_ENV_LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        // Legacy reads CLAUDE_CODE_PWSH_PARSE_TIMEOUT_MS, a positive integer wins
        // and anything else falls back (`parser.ts:208-215`); the port answers
        // both names.
        let _codeness = SavedEnv::set("CODENESS_PWSH_PARSE_TIMEOUT_MS", "18000");
        assert_eq!(parse_timeout(), Duration::from_millis(18_000));
        let _garbage = SavedEnv::set("CODENESS_PWSH_PARSE_TIMEOUT_MS", "not-a-number");
        assert_eq!(
            parse_timeout(),
            Duration::from_millis(DEFAULT_PARSE_TIMEOUT_MS),
            "a non-numeric override must fall back to the documented bound, not to zero"
        );
        let _zero = SavedEnv::set("CODENESS_PWSH_PARSE_TIMEOUT_MS", "0");
        assert_eq!(
            parse_timeout(),
            Duration::from_millis(DEFAULT_PARSE_TIMEOUT_MS),
            "zero is not a bound: legacy requires parsed > 0"
        );
        // The port-specific name wins when both are present, so an operator can
        // set one without fighting the other.
        let _legacy_name = SavedEnv::set("CLAUDE_CODE_PWSH_PARSE_TIMEOUT_MS", "19000");
        let _mine = SavedEnv::set("CODENESS_PWSH_PARSE_TIMEOUT_MS", "20000");
        assert_eq!(parse_timeout(), Duration::from_millis(20_000));
    }

    /// The other half of the decision: a bound breach must be *diagnosable*, and
    /// it must still fail closed.  With an impossible bound the attempt reports
    /// `timed_out` and no AST (it does not fall open to a made-up parse) and the
    /// KIND is recorded — so an operator reading a red seam test sees `Timeout`
    /// rather than the bare word `None`.  Before this there was one
    /// indistinguishable `None` for five different failures, which is exactly why
    /// cold-start noise and a genuinely dead parser looked the same.
    ///
    /// Drives [`run_parser`] directly with a 1 ms bound rather than editing the
    /// process-global override env: the seam itself would honour the tiny bound
    /// for any *other* module's parse running concurrently on another thread,
    /// which is precisely the cross-test interference this family has been
    /// rostered for.
    #[test]
    fn over_bound_attempt_reports_the_timeout_kind_not_a_bare_none() {
        if !cfg!(windows) {
            eprintln!("[SKIP] over-bound kind test: needs a live powershell.exe");
            return;
        }
        let command = "Get-Service | Where-Object { $_.Name -eq 'spooler' }";
        let encoded = encode_utf16le_base64(&format!(
            "$EncodedCommand = '{}'\n{POWERSHELL_PARSE_SCRIPT}",
            BASE64.encode(command.as_bytes())
        ));
        let started = Instant::now();
        let outcome = run_parser("powershell.exe", &encoded, Duration::from_millis(1));
        let waited = started.elapsed();
        assert!(
            outcome.spawned,
            "powershell.exe must be launchable on a Windows host; a false here is an env \
             problem, not a parser problem"
        );
        assert!(
            outcome.timed_out,
            "an attempt killed at its bound must be reported as a TIMEOUT — that flag is what \
             drives legacy's retry-once policy (`parser.ts:1182-1217`), so losing it would stop \
             the retry from firing"
        );
        assert_eq!(
            outcome.failure, "Timeout",
            "the attempt must carry the kind, not just a bare None"
        );
        assert!(
            outcome.parsed.is_none(),
            "a parse that cannot finish inside its bound must NOT produce an AST \
             (fail-closed): the gate would be deciding on a guess"
        );
        assert!(
            waited < Duration::from_secs(5),
            "the 1ms bound was honoured, not the default: the attempt waited {waited:?}"
        );
    }

    fn command_element(
        name: &str,
        name_type: &str,
        args: &[&str],
        types: Vec<CommandElementType>,
    ) -> PsCommandElement {
        PsCommandElement {
            name: name.to_string(),
            name_type: name_type.to_string(),
            element_type: PipelineElementType::CommandAst,
            args: args.iter().map(|arg| arg.to_string()).collect(),
            text: String::new(),
            element_types: Some(types),
            children: None,
            redirections: None,
        }
    }

    fn literal(name: &str, args: &[&str]) -> PsCommandElement {
        let mut types = vec![CommandElementType::StringConstant];
        types.extend(vec![CommandElementType::StringConstant; args.len()]);
        command_element(name, "command", args, types)
    }

    fn parsed_with(commands: Vec<PsCommandElement>) -> PsParsed {
        PsParsed {
            valid: true,
            errors: Vec::new(),
            statements: vec![PsStatement {
                statement_type: StatementType::PipelineAst,
                commands,
                redirections: Vec::new(),
                text: String::new(),
                nested_commands: None,
                security_patterns: None,
            }],
            variables: Vec::new(),
            has_stop_parsing: false,
            original_command: String::new(),
            type_literals: None,
            has_using_statements: None,
            has_script_requirements: None,
        }
    }

    #[test]
    fn cmdlets_suggest_their_own_name() {
        let parsed = parsed_with(vec![command_element(
            "Get-Process",
            "cmdlet",
            &["-Name", "pwsh"],
            vec![
                CommandElementType::StringConstant,
                CommandElementType::Parameter,
                CommandElementType::StringConstant,
            ],
        )]);
        assert_eq!(
            command_prefix_from_parsed(&parsed).as_deref(),
            Some("Get-Process")
        );
    }

    #[test]
    fn application_and_dynamic_names_have_no_prefix() {
        let application = parsed_with(vec![command_element(
            "./script.ps1",
            "application",
            &[],
            vec![CommandElementType::StringConstant],
        )]);
        assert_eq!(command_prefix_from_parsed(&application), None);

        let dynamic = parsed_with(vec![command_element(
            "$cmd",
            "unknown",
            &[],
            vec![CommandElementType::Variable],
        )]);
        assert_eq!(command_prefix_from_parsed(&dynamic), None);
    }

    #[test]
    fn never_suggested_names_and_their_aliases_have_no_prefix() {
        for name in ["Invoke-WebRequest", "Invoke-Expression", "iex", "start"] {
            let parsed = parsed_with(vec![literal(name, &[])]);
            assert_eq!(
                command_prefix_from_parsed(&parsed),
                None,
                "{name} must never be suggested as a wildcard"
            );
        }
        let select = parsed_with(vec![literal("select", &["Name"])]);
        assert_eq!(
            command_prefix_from_parsed(&select),
            None,
            "an alias of a never-suggested cmdlet is never-suggested too"
        );
    }

    #[test]
    fn external_commands_suggest_command_plus_literal_args() {
        let parsed = parsed_with(vec![command_element(
            "git",
            "command",
            &["status", "--short"],
            vec![
                CommandElementType::StringConstant,
                CommandElementType::StringConstant,
                CommandElementType::Parameter,
            ],
        )]);
        assert_eq!(
            command_prefix_from_parsed(&parsed).as_deref(),
            Some("git status")
        );
    }

    #[test]
    fn dynamic_arguments_block_the_suggestion() {
        let parsed = parsed_with(vec![command_element(
            "git",
            "command",
            &["status", "$branch"],
            vec![
                CommandElementType::StringConstant,
                CommandElementType::StringConstant,
                CommandElementType::Variable,
            ],
        )]);
        assert_eq!(command_prefix_from_parsed(&parsed), None);
    }

    #[test]
    fn flags_stop_the_prefix_without_a_spec() {
        let parsed = parsed_with(vec![literal("git", &["-C", "/repo", "status"])]);
        assert_eq!(
            command_prefix_from_parsed(&parsed),
            None,
            "stopping at -C leaves the bare root, which is too broad"
        );
    }

    #[test]
    fn depth_rules_extend_the_prefix() {
        let kubectl = parsed_with(vec![literal("kubectl", &["get", "pods"])]);
        assert_eq!(
            command_prefix_from_parsed(&kubectl).as_deref(),
            Some("kubectl get pods")
        );
        let rg = parsed_with(vec![literal("rg", &["pattern", "src/"])]);
        assert_eq!(
            command_prefix_from_parsed(&rg).as_deref(),
            Some("rg pattern"),
            "the depth rule caps rg at pattern, before the path"
        );
    }

    #[test]
    fn bare_subcommand_roots_are_refused() {
        let git = parsed_with(vec![literal("git", &[])]);
        assert_eq!(command_prefix_from_parsed(&git), None);
        let cmdlet = parsed_with(vec![literal("Get-ChildItem", &[])]);
        assert_eq!(
            command_prefix_from_parsed(&cmdlet).as_deref(),
            Some("Get-ChildItem"),
            "a cmdlet's own name is the right granularity"
        );
    }

    #[test]
    fn a_backslash_argument_is_rejected() {
        let parsed = parsed_with(vec![literal("git", &["C:\\repo"])]);
        assert_eq!(command_prefix_from_parsed(&parsed), None);
    }

    #[test]
    fn a_file_argument_ends_the_prefix() {
        let parsed = parsed_with(vec![literal("docker", &["build", "./ctx"])]);
        assert_eq!(
            command_prefix_from_parsed(&parsed).as_deref(),
            Some("docker build")
        );
    }

    #[test]
    fn compound_prefixes_collapse_by_word_aligned_lcp() {
        let parsed = parsed_with(vec![
            literal("npm", &["run", "test"]),
            literal("npm", &["run", "lint"]),
        ]);
        assert_eq!(
            compound_command_prefixes_from_parsed(&parsed, |_| false),
            vec!["npm run".to_string()]
        );
    }

    #[test]
    fn compound_prefixes_drop_collapsed_bare_roots() {
        let parsed = parsed_with(vec![
            literal("Get-Process", &[]),
            literal("git", &["add", "."]),
            literal("git", &["commit"]),
        ]);
        assert_eq!(
            compound_command_prefixes_from_parsed(&parsed, |_| false),
            vec!["Get-Process".to_string()],
            "git add + git commit collapse to the too-broad bare root and are dropped"
        );
    }

    #[test]
    fn compound_prefixes_honour_the_exclusion_filter() {
        let parsed = parsed_with(vec![
            literal("Get-Process", &[]),
            literal("git", &["status"]),
        ]);
        assert_eq!(
            compound_command_prefixes_from_parsed(&parsed, |cmd| cmd.name == "git"),
            vec!["Get-Process".to_string()]
        );
    }

    #[test]
    fn a_single_command_is_its_own_prefix_list() {
        let parsed = parsed_with(vec![literal("git", &["status"])]);
        assert_eq!(
            compound_command_prefixes_from_parsed(&parsed, |_| false),
            vec!["git status".to_string()]
        );
    }

    #[test]
    fn a_failed_parse_yields_no_prefix() {
        let invalid = PsParsed::invalid("git status", "boom", "ParseError");
        assert_eq!(command_prefix_from_parsed(&invalid), None);
        assert!(compound_command_prefixes_from_parsed(&invalid, |_| false).is_empty());
    }

    /// The record side of the same split: `record_parse_failure` / `last_parse_failure`
    /// is what the fail-closed panic reads, so a kind that never reaches it is
    /// worth nothing.  This asserts the plumbing without spawning anything, so it
    /// runs on every host.
    #[test]
    fn the_recorded_kind_survives_to_the_diagnosis() {
        record_parse_failure("Timeout: powershell.exe after 15000ms (bound 15000ms, 1 candidate)");
        let recorded = last_parse_failure();
        assert!(
            recorded.starts_with("Timeout"),
            "the seam's fail-closed panic must be able to name the kind, got {recorded:?}"
        );
        assert!(
            recorded.contains("15000ms"),
            "the record must state the bound that was in force, got {recorded:?}"
        );
    }
}
