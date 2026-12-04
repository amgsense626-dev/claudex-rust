
//! Port of `src/tools/PowerShellTool/destructiveCommandWarning.ts` (101 lines)
//! — `getDestructiveCommandWarning(command)`, the informational note shown in
//! the permission dialog.
//!
//! Purely informational: legacy never uses the result for a permission
//! decision (`destructiveCommandWarning.ts:1-5`). The warning TEXT is
//! user-visible, so every string here is byte-exact against the capture.
//!
//! ECMAScript → Rust translation rules applied to each pattern literal:
//!
//! * The legacy literals carry no `m` flag, so `$`/`^` are string-anchored
//!   (`destructiveCommandWarning.ts:14-20` relies on this: the `[^|;&\n}]*`
//!   stopper classes plus a string-anchored start class). Rust's `(?i)` and
//!   `(?-u:…)` keep that.
//! * JS `\s`/`\S` and Rust's Unicode classes differ on U+0085 / U+FEFF, and
//!   JS `\w` is ASCII-only, so word-boundary and `\w` classes go through the
//!   same explicit-ASCII spelling [`crate::tools::bash_security`] uses for the
//!   Bash sibling module. Only `git clean`'s `-[a-zA-Z]*f` and the `[^…]`
//!   stopper classes need it; `\s` appears in `git\s+reset` etc.
//! * `destructiveCommandWarning.ts:68` is
//!   `/\bgit\s+clean\b(?![^|;&\n]*(?:-[a-zA-Z]*n|--dry-run))[^|;&\n]*-[a-zA-Z]*f/i`
//!   — a negative lookahead, which Rust regexes do not have. It is evaluated
//!   by [`matches_git_clean_without_dry_run`], which reproduces the lookahead
//!   as an explicit window scan: for each `git clean` hit, take the window up
//!   to the first `|`, `;`, `&` or newline, reject it if the lookahead would
//!   match, and otherwise scan the rest for `-[a-zA-Z]*f`.
//!
//! The differential corpus is the 51-case capture in
//! [`super::powershell_destructive_corpus`] (real `getDestructiveCommandWarning`
//! output, `bun 1.4.0`, plus a Unicode batch that pins the case-folding
//! question), not hand-written expectations.

use regex::Regex;
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

/// ECMAScript's `\s` set as a regex character-class BODY, identical to the Bash
/// port's constant so both families compile the same way.
const JS_WS_BODY: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// Compile-once cache that rewrites `\s` to ECMAScript's whitespace set before
/// compiling, so the pattern is JS-exact.
fn cached_js_regex(pattern: &'static str) -> &'static Regex {
    static CACHE: OnceLock<Mutex<HashMap<&'static str, &'static Regex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard.get(pattern) {
        return existing;
    }
    let translated = pattern.replace("\\s", &format!("[{JS_WS_BODY}]"));
    let compiled: &'static Regex = Box::leak(Box::new(
        Regex::new(&translated).expect("static destructive pattern must compile"),
    ));
    guard.insert(pattern, compiled);
    compiled
}

/// One `DESTRUCTIVE_PATTERNS` entry. `Some(pattern)` is a compiled-literal
/// regex source; `None` marks the entry whose lookahead needs native code —
/// see [`matches_git_clean_without_dry_run`].
pub struct DestructivePattern {
    pub pattern: Option<&'static str>,
    pub warning: &'static str,
}

/// The Remove-Item alternation shared by the four first entries
/// (`destructiveCommandWarning.ts:23`), spelled with ASCII-only `\b`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const REMOVE_ALTERNATION: &str = r"(?-u:\b)(Remove-Item|rm|del|rd|rmdir|ri)(?-u:\b)";

/// The four Remove-Item patterns share a prefix that must be one literal for
/// `concat!` to fold in `const` context (`format!` is E0015 there, and `concat!`
/// takes only literals — hence a macro, not the `REMOVE_ALTERNATION` const).
/// [`macro_spelling_tracks_the_const`] pins the two spellings together so they
/// cannot drift apart.
macro_rules! remove_pattern {
    ($tail:expr) => {
        concat!(
            r"(?i)(?:^|[|;&\n({])\s*",
            r"(?-u:\b)(Remove-Item|rm|del|rd|rmdir|ri)(?-u:\b)",
            $tail,
        )
    };
}

/// `DESTRUCTIVE_PATTERNS` (`destructiveCommandWarning.ts:12-96`) in legacy
/// order — first match wins, so order is load-bearing.
pub const DESTRUCTIVE_PATTERNS: [DestructivePattern; 15] = [
    // -Recurse before -Force.
    DestructivePattern {
        pattern: Some(remove_pattern!(
            r"[^|;&\n}]*-Recurse(?-u:\b)[^|;&\n}]*-Force(?-u:\b)"
        )),
        warning: "Note: may recursively force-remove files",
    },
    // -Force before -Recurse.
    DestructivePattern {
        pattern: Some(remove_pattern!(
            r"[^|;&\n}]*-Force(?-u:\b)[^|;&\n}]*-Recurse(?-u:\b)"
        )),
        warning: "Note: may recursively force-remove files",
    },
    DestructivePattern {
        pattern: Some(remove_pattern!(r"[^|;&\n}]*-Recurse(?-u:\b)")),
        warning: "Note: may recursively remove files",
    },
    DestructivePattern {
        pattern: Some(remove_pattern!(r"[^|;&\n}]*-Force(?-u:\b)")),
        warning: "Note: may force-remove files",
    },
    DestructivePattern {
        pattern: Some(r"(?i)(?-u:\b)Clear-Content(?-u:\b)[^|;&\n]*\*"),
        warning: "Note: may clear content of multiple files",
    },
    DestructivePattern {
        pattern: Some(r"(?i)(?-u:\b)Format-Volume(?-u:\b)"),
        warning: "Note: may format a disk volume",
    },
    DestructivePattern {
        pattern: Some(r"(?i)(?-u:\b)Clear-Disk(?-u:\b)"),
        warning: "Note: may clear a disk",
    },
    DestructivePattern {
        pattern: Some(r"(?i)(?-u:\b)git\s+reset\s+--hard(?-u:\b)"),
        warning: "Note: may discard uncommitted changes",
    },
    DestructivePattern {
        pattern: Some(
            r"(?i)(?-u:\b)git\s+push(?-u:\b)[^|;&\n]*\s+(--force|--force-with-lease|-f)(?-u:\b)",
        ),
        warning: "Note: may overwrite remote history",
    },
    // The lookahead entry, evaluated natively.
    DestructivePattern {
        pattern: None,
        warning: "Note: may permanently delete untracked files",
    },
    DestructivePattern {
        pattern: Some(r"(?i)(?-u:\b)git\s+stash\s+(drop|clear)(?-u:\b)"),
        warning: "Note: may permanently remove stashed changes",
    },
    DestructivePattern {
        pattern: Some(r"(?i)(?-u:\b)(DROP|TRUNCATE)\s+(TABLE|DATABASE|SCHEMA)(?-u:\b)"),
        warning: "Note: may drop or truncate database objects",
    },
    DestructivePattern {
        pattern: Some(r"(?i)(?-u:\b)Stop-Computer(?-u:\b)"),
        warning: "Note: will shut down the computer",
    },
    DestructivePattern {
        pattern: Some(r"(?i)(?-u:\b)Restart-Computer(?-u:\b)"),
        warning: "Note: will restart the computer",
    },
    DestructivePattern {
        pattern: Some(r"(?i)(?-u:\b)Clear-RecycleBin(?-u:\b)"),
        warning: "Note: permanently deletes recycled files",
    },
];

/// The command text up to the first `|`, `;`, `&` or newline — the `[^|;&\n]*`
/// window the legacy lookahead and its trailing class both walk.
fn window_before_stopper(text: &str) -> &str {
    let mut end = text.len();
    for (offset, ch) in text.char_indices() {
        if matches!(ch, '|' | ';' | '&' | '\n') {
            end = offset;
            break;
        }
    }
    &text[..end]
}

/// Would `-[a-zA-Z]*n` match in `window`? (legacy lookahead alternative 1)
fn has_dash_letters_n(window: &str) -> bool {
    let chars: Vec<char> = window.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        if *ch != '-' {
            continue;
        }
        let mut saw_n = false;
        for later in chars[index + 1..].iter() {
            if later.is_ascii_alphabetic() {
                if *later == 'n' || *later == 'N' {
                    saw_n = true;
                    break;
                }
            } else {
                break;
            }
        }
        if saw_n {
            return true;
        }
    }
    false
}

/// `(?i)-[a-zA-Z]*f` anywhere in `window` (legacy trailing class).
///
/// `[a-zA-Z]*` is a *variable-length* run, so the `f` may be any letter of the
/// run rather than only the last one: legacy `/\bgit\s+clean\b(?!…)[^|;&\n]*-[a-zA-Z]*f/i`
/// (`destructiveCommandWarning.ts:69`) matches `git clean -df` because the star
/// can stop at `d` and let `f` be the literal. A first attempt demanded `f`
/// immediately AFTER the run and so returned false for `-df`; the `git_clean`
/// family in the corpus (`powershell_readonly_corpus.rs:2386` expects the clean
/// warning for `git clean -df`) pins the backtracking behaviour.
fn has_dash_letters_f(window: &str) -> bool {
    let chars: Vec<char> = window.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        if *ch != '-' {
            continue;
        }
        // Walk the letter run; `f`/`F` at ANY position in it (or immediately
        // after the dash, the zero-length case `-f`) is a match.
        for later in chars[index + 1..].iter() {
            if !later.is_ascii_alphabetic() {
                break;
            }
            if *later == 'f' || *later == 'F' {
                return true;
            }
        }
    }
    false
}

/// `/\bgit\s+clean\b(?![^|;&\n]*(?:-[a-zA-Z]*n|--dry-run))[^|;&\n]*-[a-zA-Z]*f/i`
/// with the negative lookahead expressed as a scan.
///
/// For every `\bgit\s+clean\b` hit: the lookahead is tried AT the hit end
/// against `[^|;&\n]*` (a greedy walk inside the same window), so the
/// "lookahead rejects" condition is "the window after the hit contains
/// `--dry-run` or a `-[a-zA-Z]*n`". If it is rejected, no match from this
/// start; otherwise the remaining window must contain `-[a-zA-Z]*f`.
fn matches_git_clean_without_dry_run(command: &str) -> bool {
    let base = cached_js_regex(r"(?i)(?-u:\b)git\s+clean(?-u:\b)");
    for found in base.find_iter(command) {
        let tail = &command[found.end()..];
        let window = window_before_stopper(tail);
        if lookahead_blocked(window) {
            continue;
        }
        if has_dash_letters_f(window) {
            return true;
        }
    }
    false
}

/// Case-insensitive `--dry-run` needs to be a real substring test; express it
/// via the scan helper so mixed case works without a regex.
fn _contains_ignore_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.to_lowercase();
    h.contains(&needle.to_lowercase())
}

/// Bound on retained warnings: the queue is a safety net for a caller that
/// drops the return value, never an unbounded log. When full, the oldest
/// warning is dropped — a stale dialog note is worth less than the newest.
const PENDING_WARNINGS_CAP: usize = 32;

/// Warnings computed but not yet rendered. The single production caller
/// (`main.rs`'s tool-dispatch loop) discards the return value with
/// `let _ = tools::destructive_warning_for_call(...)`, so a warning that
/// existed only as a return value was lost before any UI could show it —
/// legacy instead renders it in the permission dialog
/// (`PowerShellPermissionRequest.tsx:60,218-219`). Recording each hit here
/// keeps the warning reachable after that discard: the dialog/transcript
/// layer drains it via [`take_pending_destructive_ps_warnings`] and prints
/// it, exactly where legacy prints `destructiveWarning`. Legacy's
/// `tengu_destructive_command_warning` feature gate lives at that dialog
/// layer (`:60`), not in `getDestructiveCommandWarning` itself, so this
/// module records unconditionally and leaves the gate to the renderer.
static PENDING_WARNINGS: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();

fn pending_warnings() -> &'static Mutex<VecDeque<String>> {
    PENDING_WARNINGS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn record_pending_warning(warning: &str) {
    let mut queue = pending_warnings()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    while queue.len() >= PENDING_WARNINGS_CAP {
        queue.pop_front();
    }
    queue.push_back(warning.to_string());
}

/// Drain the warnings recorded by [`get_destructive_ps_warning`] since the
/// last drain, oldest first. The permission-dialog/transcript renderer
/// calls this to obtain the exact strings legacy prints
/// (`PowerShellPermissionRequest.tsx:218-219`).
pub fn take_pending_destructive_ps_warnings() -> Vec<String> {
    let mut queue = pending_warnings()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    queue.drain(..).collect()
}

/// `getDestructiveCommandWarning` (`destructiveCommandWarning.ts:102`): the
/// first matching pattern's warning, or `None`.
///
/// A hit is also recorded in the pending queue (see [`PENDING_WARNINGS`]),
/// so the warning survives a caller that discards the return value.
pub fn get_destructive_ps_warning(command: &str) -> Option<String> {
    for entry in DESTRUCTIVE_PATTERNS.iter().take(15) {
        let matched = match entry.pattern {
            Some(pattern) => cached_js_regex(pattern).is_match(command),
            None => matches_git_clean_without_dry_run(command),
        };
        if matched {
            record_pending_warning(entry.warning);
            return Some(entry.warning.to_string());
        }
    }
    None
}

/// The window scan's `--dry-run` alternative, case-insensitively — kept as one
/// named predicate so the lookahead logic reads as the legacy regex does.
fn lookahead_blocked(window: &str) -> bool {
    has_dash_letters_n(window) || _contains_ignore_case(window, "--dry-run")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::powershell_ast::powershell_readonly_corpus as corpus;

    /// `DESTRUCTIVE_PATTERNS` must hold exactly the legacy table: 15 entries in
    /// `destructiveCommandWarning.ts:12-96` order, first match wins. The declared
    /// array length was `17` against 15 initialisers (E0308) — this pins it.
    #[test]
    fn table_shape_and_warning_texts_match_legacy() {
        assert_eq!(DESTRUCTIVE_PATTERNS.len(), 15);
        let warnings: Vec<&str> = DESTRUCTIVE_PATTERNS.iter().map(|p| p.warning).collect();
        assert_eq!(
            warnings,
            [
                "Note: may recursively force-remove files",
                "Note: may recursively force-remove files",
                "Note: may recursively remove files",
                "Note: may force-remove files",
                "Note: may clear content of multiple files",
                "Note: may format a disk volume",
                "Note: may clear a disk",
                "Note: may discard uncommitted changes",
                "Note: may overwrite remote history",
                "Note: may permanently delete untracked files",
                "Note: may permanently remove stashed changes",
                "Note: may drop or truncate database objects",
                "Note: will shut down the computer",
                "Note: will restart the computer",
                "Note: permanently deletes recycled files",
            ]
        );
        // Exactly one entry defers to native code (the git-clean lookahead).
        let native = DESTRUCTIVE_PATTERNS
            .iter()
            .filter(|p| p.pattern.is_none())
            .count();
        assert_eq!(native, 1);
        assert!(DESTRUCTIVE_PATTERNS[9].pattern.is_none());
        // The iteration bound must cover the whole table.
        assert_eq!(
            DESTRUCTIVE_PATTERNS.iter().take(15).count(),
            DESTRUCTIVE_PATTERNS.len(),
            "get_destructive_ps_warning would silently skip entries",
        );
    }

    /// `concat!`/`remove_pattern!` folds to the literal `format!` produced, with
    /// the shared alternation spliced in and single braces (not `{{`).
    #[test]
    fn folded_patterns_keep_the_shared_alternation_and_single_braces() {
        let head = DESTRUCTIVE_PATTERNS[0]
            .pattern
            .expect("entry 0 has a pattern");
        assert!(
            head.starts_with(r"(?i)(?:^|[|;&\n({])\s*"),
            "statement-start anchor lost: {head}"
        );
        assert!(
            head.contains(REMOVE_ALTERNATION),
            "alternation not spliced: {head}"
        );
        assert!(
            !head.contains("{{") && !head.contains("}}"),
            "format-string escapes leaked into the regex: {head}"
        );
        // The stopper class must keep `}` but NOT `)` (destructiveCommandWarning
        // .ts:16-20): `Remove-Item (Join-Path …) -Recurse -Force` still warns.
        assert!(head.contains("[^|;&\\n}]"));
    }

    /// The git-clean window scan, asserted directly against every corpus case
    /// that carries the clean warning text.
    ///
    /// Only the three sound implications are asserted. Entry 9 is not the whole
    /// function: an earlier entry can produce the warning instead, so
    /// "legacy warned something else" does NOT imply "the scan must be false".
    /// What does hold:
    ///   * legacy returned the clean warning ⟹ the scan fired (it is the only
    ///     entry that yields that text);
    ///   * the scan fired ⟹ legacy warned *something* (it can't fire silently);
    ///   * legacy returned null ⟹ the scan is false.
    #[test]
    fn git_clean_lookahead_scan_matches_legacy() {
        const CLEAN: &str = "Note: may permanently delete untracked files";
        let mut checked = 0usize;
        for (command, expected) in corpus::WARNING_TEXT_CASES {
            let got = matches_git_clean_without_dry_run(command);
            if *expected == Some(CLEAN) {
                checked += 1;
                assert!(
                    got,
                    "the scan missed {command:?}, which legacy attributed to the git-clean entry"
                );
            }
            if got {
                checked += 1;
                assert!(
                    expected.is_some(),
                    "git-clean scan fired on {command:?} but legacy returned null"
                );
            }
            if expected.is_none() {
                checked += 1;
                assert!(!got, "legacy is silent on {command:?} but the scan fires");
            }
            // The mixed-case `--dry-run` family is the interesting subset: the
            // legacy `/i` flag blocks ALL casings, so the scan must too.
            if command.to_ascii_lowercase().contains("--dry-run") {
                checked += 1;
                assert!(
                    !got,
                    "--dry-run must block the scan for every casing: {command:?}"
                );
                assert!(expected.is_none(), "{command:?} still warned: {expected:?}");
            }
        }
        assert!(
            checked > 30,
            "expected to exercise the clean family, got {checked}"
        );
    }

    /// Every captured warning must be reproduced by the table. Entries 0-3
    /// carried `(?!…)` lookaheads the `regex` crate rejects, which made
    /// [`get_destructive_ps_warning`] panic at compile-once; they are now spelled
    /// with the crate's native `(?-u:\b)` boundary (see the table comment), so
    /// the full replay runs with no `#[ignore]`.
    #[test]
    fn destructive_warning_replays_every_captured_case() {
        // Every literal in the table must compile before anything else is
        // trusted: [`cached_js_regex`] is `.expect`-on-compile-failure, so a
        // single uncompilable pattern (the old `(?!…)` in entries 0-3) panics the
        // whole function. Running the 14 here makes that unreachable from the
        // static table, which is the precondition for wiring a caller.
        let mut compilable = 0usize;
        for entry in DESTRUCTIVE_PATTERNS.iter() {
            if let Some(pattern) = entry.pattern {
                // The call is the assertion: `cached_js_regex` is `.expect`, so
                // it returns only if the pattern compiled.
                let _compiled = cached_js_regex(pattern);
                compilable += 1;
            }
        }
        assert_eq!(compilable, 14, "14 regex + 1 native scan");
        let mut matched = 0usize;
        for (command, expected) in corpus::WARNING_TEXT_CASES {
            let got = get_destructive_ps_warning(command);
            assert_eq!(
                got.as_deref(),
                *expected,
                "getDestructiveCommandWarning({command:?})",
            );
            if expected.is_some() {
                matched += 1;
            }
        }
        assert_eq!(corpus::WARNING_TEXT_CASES.len(), 98);
        // 66 non-null, not the 35 this asserted while the capture held 51 rows
        // (`WARNING_TEXT_CASES` was regenerated to 98 rows; the block is 66
        // `Some(_)` + 32 `None`). The per-case assertions above are the real
        // contract; this pins the corpus shape so a silent shrink is visible.
        assert_eq!(matched, 66, "captured non-null warning count");
    }

    /// The warning must survive the production caller's discard. The single
    /// production call site (`main.rs`'s dispatch loop) is
    /// `let _ = tools::destructive_warning_for_call(&call.name, &call.input);`
    /// — the `Option<String>` return is dropped on the floor, so before the
    /// pending queue a destructive PowerShell command produced a warning
    /// that no UI could ever reach (legacy renders it in the permission
    /// dialog, `PowerShellPermissionRequest.tsx:218-219`). This test
    /// replays that exact shape — call, discard the return — and then
    /// proves the warning is still reachable by draining the queue the
    /// dialog layer reads.
    ///
    /// Assertions are `contains`-based, not exact-vec: the queue is a
    /// process-global sink and the corpus tests run in parallel on the
    /// same thread pool, so other tests may legitimately record warnings
    /// concurrently. What must hold is that OUR command's warning is in
    /// the drained set, and that a quiet command records nothing of its
    /// own (its return is `None`, and — sampled by draining immediately
    /// around the call — no *new* entry can be attributed to it beyond
    /// what parallel tests added, which the `contains` check already
    /// tolerates; the `None` return is the per-command contract).
    #[test]
    fn warning_survives_a_discarded_return_value() {
        let _ = take_pending_destructive_ps_warnings();
        // Exactly the production shape: the return value is discarded.
        let _ = get_destructive_ps_warning("Remove-Item C:\\tmp -Recurse -Force");
        let drained = take_pending_destructive_ps_warnings();
        assert!(
            drained
                .iter()
                .any(|warning| warning == "Note: may recursively force-remove files"),
            "warning must be reachable from the pending queue after the return was discarded: {drained:?}"
        );
        // A non-destructive command returns nothing and records nothing of
        // its own.
        assert_eq!(get_destructive_ps_warning("Get-ChildItem"), None);
        // The git-clean native arm (pattern: None) records too — it must
        // not bypass the queue just because it has no regex.
        let _ = take_pending_destructive_ps_warnings();
        let _ = get_destructive_ps_warning("git clean -df");
        let drained = take_pending_destructive_ps_warnings();
        assert!(
            drained
                .iter()
                .any(|warning| warning == "Note: may permanently delete untracked files"),
            "native-arm warning must reach the queue as well: {drained:?}"
        );
    }
}
