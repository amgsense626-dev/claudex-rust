
//! Token-target parsing — the math behind the prompt input's `+500k` budget
//! shorthand and the continuation nudge.
//!
//! Port of `src/utils/tokenBudget.ts` (73 physical lines). Three exports:
//! [`parse_token_budget`], [`find_token_budget_positions`] and
//! [`get_budget_continuation_message`].
//!
//! # Consumers
//!
//! Legacy call sites:
//!
//! * `src/screens/REPL.tsx:2924` — `parseTokenBudget(input)` on submit.
//! * `src/components/PromptInput/PromptInput.tsx:531` —
//!   `findTokenBudgetPositions(displayedValue)` for highlighting, behind
//!   `feature('TOKEN_BUDGET')`.
//! * `src/query/tokenBudget.ts:70` — `getBudgetContinuationMessage(pct, …)`
//!   when the tracker decides to continue a turn.
//!
//! The Rust CLI has no token-budget prompt mode and no per-turn budget tracker
//! (`main.rs` documents `feature('TOKEN_BUDGET')` as off, with no
//! `getCurrentTurnTokenBudget` port), so no production caller exists yet. The
//! parsing and arithmetic are still pure and measurable, and are ported with
//! the legacy oracle so a future REPL/tracker can call them directly.
//!
//! # JS regex semantics
//!
//! Legacy uses three `/i` regexes. `\s` there is ECMAScript whitespace, which
//! includes U+FEFF and excludes U+0085; it is spelled [`JS_WS`] here. `\b` is
//! approximated with the regex crate's Unicode word boundary — the only
//! difference is adjacent non-ASCII letters, which no budget grammar accepts
//! anyway. Positions are **UTF-16 code units**, because that is what
//! `String.prototype.length` / `match.index` return in legacy; the prompt
//! highlighter and every offset comparison rely on those units.
//!
//! [`JS_WS`]: #const.JS_WS

use regex::Regex;
use std::sync::OnceLock;

/// ECMAScript `\s` (WhiteSpace ∪ LineTerminator), including U+FEFF.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const JS_WS: &str = r"[\t\n\u{000b}\u{000c}\r \u{00a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]";

/// `SHORTHAND_START_RE` (`tokenBudget.ts:3`) — `+500k` anchored at the start.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn shorthand_start_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(&format!(
            r"(?i)^{JS_WS}*\+([0-9]+(?:\.[0-9]+)?){JS_WS}*(k|m|b)\b"
        ))
        .expect("shorthand start regex")
    })
}

/// `SHORTHAND_END_RE` (`tokenBudget.ts:7`) — `+500k` anchored at the end.
///
/// The leading `\s` is captured as part of the match so callers can offset the
/// position by one whitespace character, exactly like legacy.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn shorthand_end_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(&format!(
            r"(?i){JS_WS}\+([0-9]+(?:\.[0-9]+)?){JS_WS}*(k|m|b){JS_WS}*[.!?]?{JS_WS}*$"
        ))
        .expect("shorthand end regex")
    })
}

/// `VERBOSE_RE` (`tokenBudget.ts:9`) — `use 2M tokens` anywhere.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn verbose_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(&format!(
            r"(?i)\b(?:use|spend){JS_WS}+([0-9]+(?:\.[0-9]+)?){JS_WS}*(k|m|b){JS_WS}*tokens?\b"
        ))
        .expect("verbose budget regex")
    })
}

/// `MULTIPLIERS` (`tokenBudget.ts:12-16`).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn multiplier(suffix: &str) -> f64 {
    match suffix.to_ascii_lowercase().as_str() {
        "k" => 1_000.0,
        "m" => 1_000_000.0,
        "b" => 1_000_000_000.0,
        _ => unreachable!("the regex only captures k, m or b"),
    }
}

/// `parseBudgetMatch` (`tokenBudget.ts:19-21`): `parseFloat(value) * MULTIPLIERS[suffix]`.
///
/// A syntactically valid but astronomically large literal overflows to
/// infinity in JavaScript. There is no useful budget above `f64::MAX`, and
/// letting infinity reach comparisons/multiplications only creates more
/// non-finite state, so this hardened wrapper reports "no usable budget".
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn parse_budget_match(value: &str, suffix: &str) -> Option<f64> {
    let parsed = value.parse::<f64>().ok()?;
    let budget = parsed * multiplier(suffix);
    (budget.is_finite() && budget >= 0.0).then_some(budget)
}

/// `parseTokenBudget` (`tokenBudget.ts:23-30`).
///
/// Precedence is legacy's: start shorthand, then end shorthand, then verbose.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn parse_token_budget(text: &str) -> Option<f64> {
    if let Some(captures) = shorthand_start_re().captures(text) {
        return parse_budget_match(
            captures.get(1).expect("group 1").as_str(),
            captures.get(2).expect("group 2").as_str(),
        );
    }
    if let Some(captures) = shorthand_end_re().captures(text) {
        return parse_budget_match(
            captures.get(1).expect("group 1").as_str(),
            captures.get(2).expect("group 2").as_str(),
        );
    }
    verbose_re().captures(text).and_then(|captures| {
        parse_budget_match(
            captures.get(1).expect("group 1").as_str(),
            captures.get(2).expect("group 2").as_str(),
        )
    })
}

/// One `{start, end}` span, in **UTF-16 code units** (`match.index` units).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct TokenBudgetPosition {
    pub start: usize,
    pub end: usize,
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn utf16_offset(text: &str, byte_offset: usize) -> usize {
    utf16_len(&text[..byte_offset])
}

/// `findTokenBudgetPositions` (`tokenBudget.ts:32-64`).
///
/// The order is legacy's (start match, end match unless already covered,
/// verbose matches left-to-right), and so is the double-count rule: an end
/// shorthand whose `+` starts inside the start match is skipped.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn find_token_budget_positions(text: &str) -> Vec<TokenBudgetPosition> {
    let mut positions = Vec::new();

    if let Some(start_match) = shorthand_start_re().find(text) {
        let matched = start_match.as_str();
        let leading_whitespace = matched.len() - matched.trim_start_matches(is_js_whitespace).len();
        positions.push(TokenBudgetPosition {
            start: utf16_offset(text, start_match.start() + leading_whitespace),
            end: utf16_offset(text, start_match.end()),
        });
    }

    if let Some(end_match) = shorthand_end_re().find(text) {
        // `+1`: the regex includes one leading whitespace code unit.
        let end_start = utf16_offset(text, end_match.start()) + 1;
        let already_covered = positions
            .iter()
            .any(|position| end_start >= position.start && end_start < position.end);
        if !already_covered {
            positions.push(TokenBudgetPosition {
                start: end_start,
                end: utf16_offset(text, end_match.end()),
            });
        }
    }

    // Regex reports byte offsets; convert them with one forward UTF-16 cursor
    // instead of re-counting the whole prefix for every match. A long prompt
    // with many `use … tokens` phrases would otherwise be quadratic.
    let mut consumed_bytes = 0usize;
    let mut consumed_utf16 = 0usize;
    for verbose_match in verbose_re().find_iter(text) {
        consumed_utf16 += utf16_len(&text[consumed_bytes..verbose_match.start()]);
        let start = consumed_utf16;
        consumed_utf16 += utf16_len(verbose_match.as_str());
        positions.push(TokenBudgetPosition {
            start,
            end: consumed_utf16,
        });
        consumed_bytes = verbose_match.end();
    }

    positions
}

/// ECMAScript whitespace, the set `trimStart` removes.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{000b}' | '\u{000c}' | '\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `Intl.NumberFormat('en-US').format` for the token counts this message
/// carries.
///
/// Grouping with commas, up to three fraction digits, no trailing zeros.
/// Values are token counts, so negative input is not reachable in production;
/// the sign handling is present so the formatter is not silently wrong if a
/// caller passes one.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn format_en_us(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-∞".to_owned()
        } else {
            "∞".to_owned()
        };
    }
    let negative = value.is_sign_negative();
    let rounded = (value.abs() * 1_000.0).round() / 1_000.0;
    let mut text = format!("{rounded:.3}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    let (integer, fraction) = match text.split_once('.') {
        Some((integer, fraction)) => (integer, Some(fraction)),
        None => (text.as_str(), None),
    };
    let mut grouped = String::new();
    let digits: Vec<char> = integer.chars().collect();
    for (index, digit) in digits.iter().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(*digit);
    }
    if let Some(fraction) = fraction {
        grouped.push('.');
        grouped.push_str(fraction);
    }
    if negative {
        format!("-{grouped}")
    } else {
        grouped
    }
}

/// `String(number)` as used by the template literal for `pct`.
///
/// `f64::to_string` is the shortest round-trip representation, which matches
/// `Number.prototype.toString` for every non-exponential value. A percentage is
/// bounded well below 1e21 in practice; the exponent form is left as the one
/// documented divergence.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn format_js_number(value: f64) -> String {
    value.to_string()
}

/// `getBudgetContinuationMessage` (`tokenBudget.ts:66-73`), verbatim including
/// the U+2014 em dash.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_budget_continuation_message(pct: f64, turn_tokens: f64, budget: f64) -> String {
    format!(
        "Stopped at {}% of token target ({} / {}). Keep working \u{2014} do not summarize.",
        format_js_number(pct),
        format_en_us(turn_tokens),
        format_en_us(budget)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn fixture() -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/r139_token_budget.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        serde_json::from_str(&text).expect("token budget fixture is JSON")
    }

    #[test]
    fn parse_matches_the_legacy_oracle() {
        let fixture = fixture();
        let cases = fixture["parse"].as_array().expect("parse cases");
        assert_eq!(cases.len(), 22);
        for case in cases {
            let input = case["input"].as_str().expect("input string");
            let expected = case["expected"].as_f64();
            assert_eq!(parse_token_budget(input), expected, "input {input:?}");
        }
    }

    #[test]
    fn positions_match_the_legacy_oracle_in_utf16_units() {
        let fixture = fixture();
        let cases = fixture["positions"].as_array().expect("position cases");
        assert_eq!(cases.len(), 22);
        for case in cases {
            let input = case["input"].as_str().expect("input string");
            let expected: Vec<TokenBudgetPosition> = case["expected"]
                .as_array()
                .expect("expected positions")
                .iter()
                .map(|position| TokenBudgetPosition {
                    start: position["start"].as_u64().expect("start") as usize,
                    end: position["end"].as_u64().expect("end") as usize,
                })
                .collect();
            assert_eq!(
                find_token_budget_positions(input),
                expected,
                "input {input:?}"
            );
        }
    }

    #[test]
    fn continuation_messages_match_the_legacy_oracle() {
        let fixture = fixture();
        let cases = fixture["messages"].as_array().expect("message cases");
        assert_eq!(cases.len(), 6);
        for case in cases {
            let input = case["input"].as_array().expect("three numbers");
            let pct = input[0].as_f64().expect("pct");
            let turn_tokens = input[1].as_f64().expect("turn tokens");
            let budget = input[2].as_f64().expect("budget");
            let expected = case["expected"].as_str().expect("expected message");
            assert_eq!(
                get_budget_continuation_message(pct, turn_tokens, budget),
                expected,
                "input {input:?}"
            );
        }
    }

    #[test]
    fn shorthand_inside_a_verbose_phrase_is_still_a_verbose_match() {
        // The verbose regex runs globally and its start is reported as the
        // `use`/`spend`, not the number.
        assert_eq!(
            find_token_budget_positions("prefix +500k, use 2M tokens suffix"),
            vec![TokenBudgetPosition { start: 14, end: 27 }]
        );
    }

    #[test]
    fn a_start_match_with_leading_whitespace_reports_the_plus_not_the_space() {
        assert_eq!(
            find_token_budget_positions("  +500k "),
            vec![TokenBudgetPosition { start: 2, end: 7 }]
        );
    }

    #[test]
    fn unicode_surrounding_text_keeps_utf16_offsets() {
        // The emoji is two UTF-16 code units, so the verbose match starts at 3
        // even though it is one Rust char later than the space.
        assert_eq!(
            find_token_budget_positions("😀 use 2M tokens"),
            vec![TokenBudgetPosition { start: 3, end: 16 }]
        );
    }

    #[test]
    fn js_whitespace_includes_the_bom_and_excludes_next_line() {
        assert_eq!(parse_token_budget("\u{feff}+500k"), Some(500_000.0));
        // U+0085 is not ECMAScript whitespace, so the start anchor does not
        // skip it; the verbose arm does not apply either.
        assert_eq!(parse_token_budget("\u{0085}+500k"), None);
    }

    #[test]
    fn number_formatting_rounds_like_intl_and_groups_every_three_digits() {
        assert_eq!(format_en_us(0.0), "0");
        assert_eq!(format_en_us(999.0), "999");
        assert_eq!(format_en_us(1_000.0), "1,000");
        assert_eq!(format_en_us(1_234_567.0), "1,234,567");
        assert_eq!(format_en_us(1.5), "1.5");
        assert_eq!(format_en_us(2.25), "2.25");
        assert_eq!(format_en_us(1.23456), "1.235");
        assert_eq!(format_en_us(-1_000.0), "-1,000");
    }

    #[test]
    fn non_finite_budget_literals_are_rejected() {
        let huge = format!("+{}k", "9".repeat(400));
        assert_eq!(parse_token_budget(&huge), None);
        assert_eq!(
            parse_token_budget(&format!("use {}M tokens", "9".repeat(400))),
            None
        );
        assert_eq!(parse_token_budget("+1.5k"), Some(1_500.0));
    }

    #[test]
    fn verbose_positions_remain_utf16_offsets_after_the_linear_cursor() {
        assert_eq!(
            find_token_budget_positions("😀 use 1k tokens then use 2m tokens"),
            vec![
                TokenBudgetPosition { start: 3, end: 16 },
                TokenBudgetPosition { start: 22, end: 35 },
            ]
        );
    }
}
