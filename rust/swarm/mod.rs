//! Swarm / agent-team core, ported from `src/utils/swarm/` (6812 lines) and
//! `src/tools/shared/spawnMultiAgent.ts` (982 lines).
//!
//! The legacy tree splits this subsystem into
//!
//! | legacy file | Rust home |
//! | --- | --- |
//! | `swarm/constants.ts` | [`self`] (constants) + [`shell_quote`] |
//! | `swarm/teamHelpers.ts` | [`state`] |
//! | `swarm/permissionSync.ts` | [`permission_bridge`] |
//! | `swarm/leaderPermissionBridge.ts` | [`permission_bridge`] |
//! | `swarm/reconnection.ts` | [`permission_bridge`] |
//! | `swarm/teammateModel.ts` + `spawnUtils.ts` | [`teammate`] (model + flag/env builders) |
//! | `swarm/teammateLayoutManager.ts` | [`teammate`] (colour assignment) |
//! | `swarm/teammateInit.ts` | [`teammate`] (leader lookup + team-wide paths) |
//! | `swarm/teammatePromptAddendum.ts` | [`teammate`] (verbatim text) |
//! | `swarm/spawnInProcess.ts` | [`teammate`] (spawn/kill state machine) |
//! | `swarm/inProcessRunner.ts` | [`teammate`] (turn loop) |
//! | `tools/shared/spawnMultiAgent.ts` | [`spawn`] |
//!
//! ## What this lane deliberately does not include
//!
//! `src/utils/swarm/backends/` (tmux / iTerm2 / in-process pane backends,
//! ~2285 lines, plus `It2SetupPrompt.tsx`) is not ported here. Instead every
//! pane operation the spawn path needs goes through the [`spawn::PaneBackend`]
//! seam, so the command strings, team-file records and mailbox messages a spawn
//! produces are implemented and tested without ever launching a terminal, a
//! browser or another process (runbook rule: stub the spawn, assert what would
//! run). [`spawn::RecordingBackend`] is that stub.
//!
//! ## On-disk formats
//!
//! Team files and inboxes are shared with the legacy TypeScript tree and with
//! other processes, so they are written with `JSON.stringify(value, null, 2)`
//! over *literal* key order — see [`json_ordered`] for why an ordered model is
//! needed at all. Paths come from [`crate::tools::TeamStore`], which already
//! reproduces legacy's two different sanitizers.

pub mod permission_bridge;
pub mod runner;
pub mod spawn;
pub mod state;
pub mod teammate;

// The team config file and inbox entries must keep literal key order, which
// `serde_json::Map` (a `BTreeMap` without `preserve_order`) cannot do. That is the
// crate's one ordered-JSON implementation, in `tools/`, and `swarm` uses it by path
// rather than including a second copy.
//
// It used to be included by `#[path]`, which compiled ~23KB twice and made
// `swarm::Json` a DIFFERENT Rust type from `tools::Json`. That was never a design
// choice: it was forced by a single visibility edge. A control run (2026-10-12) of the
// real `rust/swarm/**` files against the `tools` copy showed a private `mod
// json_ordered;` yields `E0603 module is private` while `pub(crate)` gives one `Json`
// with a `swarm`-built value passing straight into a `tools::Json` parameter. Once
// `tools/mod.rs` was widened, the duplication had no reason left and was deleted.
// The `..tools\json_ordered.rs ... never used` warnings that went with it were the
// duplicate's own items — dead here, live under `tools`.
pub(crate) use crate::tools::json_ordered::Json;
pub(crate) use crate::tools::ordered_json::{Object, string_array, to_pretty_string};

// ---------------------------------------------------------------------------
// src/utils/swarm/constants.ts
// ---------------------------------------------------------------------------

/// `TEAM_LEAD_NAME` (`constants.ts:1`). Also re-exported by `tools/team.rs`;
/// both are the same literal, and the on-disk team file depends on it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAM_LEAD_NAME: &str = "team-lead";

/// `SWARM_SESSION_NAME` (`constants.ts:2`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SWARM_SESSION_NAME: &str = "claude-swarm";

/// `SWARM_VIEW_WINDOW_NAME` (`constants.ts:3`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SWARM_VIEW_WINDOW_NAME: &str = "swarm-view";

/// `TMUX_COMMAND` (`constants.ts:4`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TMUX_COMMAND: &str = "tmux";

/// `HIDDEN_SESSION_NAME` (`constants.ts:5`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const HIDDEN_SESSION_NAME: &str = "claude-hidden";

/// `TEAMMATE_COMMAND_ENV_VAR` (`constants.ts:21`): overrides the binary used to
/// spawn teammates.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAMMATE_COMMAND_ENV_VAR: &str = "CLAUDE_CODE_TEAMMATE_COMMAND";

/// `TEAMMATE_COLOR_ENV_VAR` (`constants.ts:27`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAMMATE_COLOR_ENV_VAR: &str = "CLAUDE_CODE_AGENT_COLOR";

/// `PLAN_MODE_REQUIRED_ENV_VAR` (`constants.ts:33`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const PLAN_MODE_REQUIRED_ENV_VAR: &str = "CLAUDE_CODE_PLAN_MODE_REQUIRED";

/// Identity env vars the spawn path writes and `src/utils/teammate.ts` reads.
pub const AGENT_ID_ENV_VAR: &str = "CLAUDE_CODE_AGENT_ID";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const AGENT_NAME_ENV_VAR: &str = "CLAUDE_CODE_AGENT_NAME";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAM_NAME_ENV_VAR: &str = "CLAUDE_CODE_TEAM_NAME";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const PARENT_SESSION_ID_ENV_VAR: &str = "CLAUDE_CODE_PARENT_SESSION_ID";
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TASK_LIST_ID_ENV_VAR: &str = "CLAUDE_CODE_TASK_LIST_ID";

/// `getSwarmSocketName()` (`constants.ts:12-14`) — `claude-swarm-${process.pid}`.
/// A separate socket keeps swarm tmux work away from the user's own sessions.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_swarm_socket_name() -> String {
    format!("{SWARM_SESSION_NAME}-{}", std::process::id())
}

/// `AGENT_COLORS` (`src/tools/AgentTool/agentColorManager.ts`, the eight names
/// in declaration order — order is load-bearing because
/// `assignTeammateColor` walks it round-robin).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const AGENT_COLORS: [&str; 8] = [
    "red", "blue", "green", "yellow", "purple", "orange", "pink", "cyan",
];

/// `TEAM_LEAD_NAME`'s counterpart in the `<teammate-message>` XML tag
/// (`src/constants/xml.ts:TEAMMATE_MESSAGE_TAG`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAMMATE_MESSAGE_TAG: &str = "teammate-message";

/// `TEAMMATE_SYSTEM_PROMPT_ADDENDUM` (`teammatePromptAddendum.ts:8-18`),
/// byte-for-byte: it is model-facing text.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const TEAMMATE_SYSTEM_PROMPT_ADDENDUM: &str = "
# Agent Teammate Communication

IMPORTANT: You are running as an agent in a team. To communicate with anyone on your team:
- Use the SendMessage tool with `to: \"<name>\"` to send messages to specific teammates
- Use the SendMessage tool with `to: \"*\"` sparingly for team-wide broadcasts

Just writing a response in text is not visible to others on your team - you MUST use the SendMessage tool.

The user interacts primarily with the team lead. Your work is coordinated through the task system and teammate messaging.
";

/// `SUBAGENT_REJECT_MESSAGE` (`src/utils/messages.ts:216-217`) — the text a
/// teammate's tool loop sees when the resolver denies or aborts.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SUBAGENT_REJECT_MESSAGE: &str = "Permission for this tool use was denied. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). Try a different approach or report the limitation to complete your task.";

/// `SUBAGENT_REJECT_MESSAGE_WITH_REASON_PREFIX` (`messages.ts:218-219`). The
/// caller concatenates the feedback straight after it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const SUBAGENT_REJECT_MESSAGE_WITH_REASON_PREFIX: &str = "Permission for this tool use was denied. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). The user said:\n";

/// `ERROR_MESSAGE_USER_ABORT` (`src/services/compact/compact.ts`), used for the
/// interrupt message a work-abort appends to the teammate transcript.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const ERROR_MESSAGE_USER_ABORT: &str = "API Error: Request was aborted.";

/// `isEnvTruthy` (`src/utils/envUtils.ts:32-37`): only `1|true|yes|on`
/// (trimmed, lowercased) count as true. An allowlist, not a denylist.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_env_truthy(value: Option<&str>) -> bool {
    match value {
        None => false,
        Some(value) => {
            let normalized = value.trim().to_ascii_lowercase();
            matches!(normalized.as_str(), "1" | "true" | "yes" | "on")
        }
    }
}

// ---------------------------------------------------------------------------
// shell quoting — `quote()` from the `shell-quote` package, as
// `spawnUtils.ts:5` / `spawnMultiAgent.ts:20` use it
// ---------------------------------------------------------------------------

/// The characters `shell-quote`'s `quote()` escapes in its final fallback
/// branch (`node_modules/shell-quote/quote.js:16`), i.e.
/// `[#!"$&'()*,:;<=>?@[\\\]^` + backtick + `{|}]`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn shell_quote_needs_escape(ch: char) -> bool {
    matches!(
        ch,
        '#' | '!'
            | '"'
            | '$'
            | '&'
            | '\''
            | '('
            | ')'
            | '*'
            | ','
            | ':'
            | ';'
            | '<'
            | '='
            | '>'
            | '?'
            | '@'
            | '['
            | '\\'
            | ']'
            | '^'
            | '`'
            | '{'
            | '|'
            | '}'
    )
}

/// The characters JavaScript's `\s` class matches in `quote.js` (`[
/// \f\n\r\t\v   -     　﻿]`).
///
/// Reproduced as an explicit set rather than [`char::is_whitespace`], because
/// Rust's White_Space property also covers U+001C..U+001F and U+0085, which
/// `\s` does not — so the two predicates do pick different branches for those
/// five characters.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `quote([value])` from `shell-quote` — one argument, shell-safe.
///
/// The four branches of `quote.js` are reproduced in order, because the spawn
/// command the leader builds is pasted into a tmux pane verbatim: a quoting
/// difference there is a broken teammate, not a cosmetic one.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn shell_quote_arg(value: &str) -> String {
    if value.is_empty() {
        // `if (s === '') return "''"`
        return "''".to_owned();
    }
    let has_double_quote = value.contains('"');
    let has_single_quote = value.contains('\'');
    let has_space = value.chars().any(is_js_whitespace);
    let has_backslash = value.contains('\\');
    if (has_double_quote || has_space || has_backslash) && !has_single_quote {
        // Single-quote form. The guard means no `'` is inside, so nothing needs
        // escaping; the literal stays literal.
        return format!("'{value}'");
    }
    if has_double_quote || has_single_quote || has_space {
        // Double-quote form: escape the five characters that are live inside
        // double quotes (`["\\$`!]`).
        let mut out = String::from("\"");
        for ch in value.chars() {
            if matches!(ch, '"' | '\\' | '$' | '`' | '!') {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('"');
        return out;
    }
    // Fallback: backslash-escape each special character, keeping a Windows-style
    // `X:` drive prefix intact (`([A-Za-z]:)?` in the source regex).
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len() + 4);
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        // The regex needs `[A-Za-z]:` *followed by* a special character for the
        // optional prefix to participate in the match, so a trailing `X:` with
        // nothing special after it never forms a match at that position.
        let drive_prefix = index + 2 < chars.len()
            && ch.is_ascii_alphabetic()
            && chars[index + 1] == ':'
            && shell_quote_needs_escape(chars[index + 2]);
        if drive_prefix {
            out.push(ch);
            out.push(':');
            out.push('\\');
            out.push(chars[index + 2]);
            index += 3;
            continue;
        }
        if shell_quote_needs_escape(ch) {
            out.push('\\');
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// `quote(array)` — every element quoted and joined with a single space, which
/// is how every legacy call site uses it.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn shell_quote(args: &[&str]) -> String {
    args.iter()
        .map(|arg| shell_quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_the_typescript_literals() {
        assert_eq!(TEAM_LEAD_NAME, "team-lead");
        assert_eq!(SWARM_SESSION_NAME, "claude-swarm");
        assert_eq!(SWARM_VIEW_WINDOW_NAME, "swarm-view");
        assert_eq!(HIDDEN_SESSION_NAME, "claude-hidden");
        assert_eq!(TEAMMATE_COMMAND_ENV_VAR, "CLAUDE_CODE_TEAMMATE_COMMAND");
        assert_eq!(TEAMMATE_COLOR_ENV_VAR, "CLAUDE_CODE_AGENT_COLOR");
        assert_eq!(PLAN_MODE_REQUIRED_ENV_VAR, "CLAUDE_CODE_PLAN_MODE_REQUIRED");
        assert_eq!(TEAMMATE_MESSAGE_TAG, "teammate-message");
        // `constants.ts:13` — `claude-swarm-${pid}`
        assert_eq!(
            get_swarm_socket_name(),
            format!("claude-swarm-{}", std::process::id())
        );
    }

    #[test]
    fn teammate_mode_order_is_the_agent_color_manager_order() {
        assert_eq!(
            AGENT_COLORS,
            [
                "red", "blue", "green", "yellow", "purple", "orange", "pink", "cyan"
            ]
        );
    }

    #[test]
    fn prompt_addendum_keeps_the_legacy_newlines_and_backticks() {
        // `teammatePromptAddendum.ts` starts with a newline and ends with one;
        // the addendum is appended to the system prompt verbatim.
        assert!(TEAMMATE_SYSTEM_PROMPT_ADDENDUM.starts_with('\n'));
        assert!(TEAMMATE_SYSTEM_PROMPT_ADDENDUM.ends_with('\n'));
        assert!(
            TEAMMATE_SYSTEM_PROMPT_ADDENDUM
                .contains("- Use the SendMessage tool with `to: \"<name>\"` to send messages to specific teammates")
        );
        assert!(
            TEAMMATE_SYSTEM_PROMPT_ADDENDUM
                .contains("Just writing a response in text is not visible to others on your team - you MUST use the SendMessage tool.")
        );
    }

    #[test]
    fn rejection_texts_are_verbatim() {
        assert!(
            SUBAGENT_REJECT_MESSAGE
                .starts_with("Permission for this tool use was denied. The tool use was rejected")
        );
        assert!(SUBAGENT_REJECT_MESSAGE.ends_with("report the limitation to complete your task."));
        assert!(SUBAGENT_REJECT_MESSAGE_WITH_REASON_PREFIX.ends_with("The user said:\n"));
        assert_eq!(ERROR_MESSAGE_USER_ABORT, "API Error: Request was aborted.");
    }

    #[test]
    fn env_truthy_is_an_allowlist() {
        for value in ["1", "true", "TRUE", " yes ", "On"] {
            assert!(is_env_truthy(Some(value)), "{value} should be truthy");
        }
        for value in ["", "0", "false", "maybe", "no"] {
            assert!(!is_env_truthy(Some(value)), "{value} should be falsy");
        }
        assert!(!is_env_truthy(None));
    }

    #[test]
    fn shell_quote_reproduces_the_four_source_branches() {
        // Plain tokens pass through untouched.
        assert_eq!(shell_quote_arg("researcher"), "researcher");
        assert_eq!(shell_quote_arg("my-team"), "my-team");
        // Empty string becomes a pair of single quotes.
        assert_eq!(shell_quote_arg(""), "''");
        // Space/backslash/double-quote (and no single quote) -> single quotes.
        assert_eq!(shell_quote_arg("team lead"), "'team lead'");
        assert_eq!(shell_quote_arg("a\"b"), "'a\"b'");
        assert_eq!(shell_quote_arg("C:\\repo"), "'C:\\repo'");
        // A single quote defeats the single-quote form, so the double-quote form
        // escapes the five characters that are live inside double quotes ($ ` ! " \).
        assert_eq!(shell_quote_arg("it's $x"), "\"it's \\$x\"");
        assert_eq!(shell_quote_arg("a's"), "\"a's\"");
        // Fallback branch escapes the special set.
        assert_eq!(shell_quote_arg("a&b"), "a\\&b");
        assert_eq!(shell_quote_arg("x;y"), "x\\;y");
        assert_eq!(shell_quote_arg("pct%keep"), "pct%keep");
        assert_eq!(shell_quote_arg("a:b"), "a\\:b");
        // A Windows drive prefix keeps its colon unescaped only when a special
        // character follows immediately (`C:!x` -> `C:\!x`).
        assert_eq!(shell_quote_arg("C:!x"), "C:\\!x");
        assert_eq!(shell_quote_arg("C:/path"), "C\\:/path");
        // Joined form is one space between quoted arguments.
        assert_eq!(shell_quote(&["a b", "c"]), "'a b' c");
    }

    /// Differential corpus: every expected string is the literal
    /// `quote([input])` printed by `bun .tmp-swarm-probe/quote-probe.ts`, which
    /// runs the same `shell-quote` package the legacy tree imports
    /// (`src/utils/bash/shellQuote.ts`, re-exported as `quote`). Captured
    /// 2026-10-11; the port is compared against real output, not inference.
    #[test]
    fn shell_quote_matches_the_bun_captured_corpus() {
        const CORPUS: &[(&str, &str)] = &[
            ("", "''"),
            ("researcher", "researcher"),
            ("my-team", "my-team"),
            ("team lead", "'team lead'"),
            ("a\"b", "'a\"b'"),
            ("C:\\repo", "'C:\\repo'"),
            ("it's", "\"it's\""),
            ("it's $x", "\"it's \\$x\""),
            ("a $b `c` !d", "'a $b `c` !d'"),
            ("a&b", "a\\&b"),
            ("x;y", "x\\;y"),
            ("pct%keep", "pct%keep"),
            ("a:b", "a\\:b"),
            ("C:!x", "C:\\!x"),
            ("C:\\Users\\a", "'C:\\Users\\a'"),
            ("agent-name@team", "agent-name\\@team"),
            (
                "spaced \"double\" and 'single'",
                "\"spaced \\\"double\\\" and 'single'\"",
            ),
            ("tab\there", "'tab\there'"),
            ("nl\nhere", "'nl\nhere'"),
            ("bang!there", "bang\\!there"),
            ("dollar$here", "dollar\\$here"),
            ("back`tick", "back\\`tick"),
            ("star*here", "star\\*here"),
            ("paren(1)", "paren\\(1\\)"),
            ("brace{a}", "brace\\{a\\}"),
            ("pipe|here", "pipe\\|here"),
            ("angle<a>", "angle\\<a\\>"),
            ("comma,list", "comma\\,list"),
            ("eq=a", "eq\\=a"),
            ("hash#tag", "hash\\#tag"),
            ("tilde~here", "tilde~here"),
            ("caret^here", "caret\\^here"),
            ("slash/a\\b", "'slash/a\\b'"),
            ("C:/path/to", "C\\:/path/to"),
            ("ünïcödé here", "'ünïcödé here'"),
            ("no\u{a0}break", "'no\u{a0}break'"),
            ("z:one", "z\\:one"),
            ("Z:one", "Z\\:one"),
            ("1:two", "1\\:two"),
            (":three", "\\:three"),
            ("a:b:c", "a\\:b\\:c"),
            ("%foo%", "%foo%"),
            ("foo@bar", "foo\\@bar"),
            ("[bracket]", "\\[bracket\\]"),
            ("sq-\\-dash", "'sq-\\-dash'"),
        ];
        for (input, expected) in CORPUS {
            assert_eq!(
                shell_quote_arg(input),
                *expected,
                "quote([{:?}]) mismatch",
                input
            );
        }
        // Multi-argument form, also from the probe's JOIN line.
        assert_eq!(shell_quote(&["a b", "c", "d'e"]), "'a b' c \"d'e\"");
    }
}
