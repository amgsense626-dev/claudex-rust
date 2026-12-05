//! Assistant-message markdown styling for the transcript rows.
//!
//! Wave-6's open list recorded "no markdown styling"; this closes it. The
//! legacy render path is `AssistantTextMessage.tsx:241` (`<Markdown>{text}</Markdown>`)
//! and `AssistantThinkingMessage.tsx:69` (`<Markdown dimColor>`), which lexes
//! through `marked` and emits ANSI strings via `formatToken`
//! (`src/utils/markdown.ts:49-280`). This module is the port of `formatToken`
//! onto ratatui `Style`: every rule pinned in the tests is cited to
//! `.tmp-vim-probe/markdown-ansi-oracle.ts` (and `markdown-ansi-oracle2/3/4.ts`),
//! which run the REAL legacy `applyMarkdown` under bun with `chalk.level = 1`
//! against the `dark-ansi` theme and print the exact bytes it emits.
//!
//! - Tables — `Markdown.tsx:144-146` routes a top-level `table` token away
//!   from `formatToken` into `MarkdownTable.tsx`, a box-drawing grid with
//!   column sizing, cell wrapping, a vertical key-value fallback and a
//!   post-layout resize check. [`styled_rows`] recognises the same token and
//!   emits those lines as plain rows (see [`table_lines`]). The geometry below
//!   was DERIVED from `.tmp-vim-probe/markdown-table-oracle2.json` and
//!   `oracle4/5`, which drive the REAL `<MarkdownTable>` through the repo's
//!   own in-process Ink pipeline (reconciler + yoga + `Output` → `Screen`) and
//!   dump the screen cells back to ANSI.
//!
//!   **HONEST STATUS — the geometry is PINNED AGAINST THE ORACLE for all 26
//!   cases.** `table_geometry_matches_the_legacy_oracle` reads
//!   `tests/golden/markdown_table_oracle2.json` (the driver's verbatim stdout,
//!   copied into the tracked tree because `.tmp-vim-probe/` is untracked) and
//!   compares every case's composed geometry, and
//!   `markdown_token_split_matches_the_legacy_oracle` compares the baseline's
//!   `md:*` family, which is the only place the TOP-LEVEL split
//!   (`Markdown.tsx:143-151`) is exercised — see "Which renderer a table token
//!   gets" below for why that split needs exercising at all. Both keep a
//!   `KNOWN_*_DIVERGENCES` list that the test
//!   asserts equals the set of cases that actually diverge — in either direction —
//!   so a new divergence fails and a repair fails until its name is removed.
//!   `KNOWN_TABLE_ORACLE_DIVERGENCES` is empty, and so is
//!   `KNOWN_MD_ORACLE_DIVERGENCES` — `quote_then_table`, the last case in either
//!   list, is repaired (see the nested-table rule below).
//!   Reaching 26/26 on the table cases also fixed two genuine bugs the comparison
//!   exposed: [`wrap_styled`] truncated over-long tokens instead of breaking them,
//!   and [`parse_link_destination`] was more permissive than `marked`, swallowing
//!   a link title into the URL on ordinary valid markdown.
//!   See `docs/rust-rewrite/DEFECT-markdown-table-geometry.md`.
//!   NOT compared: ANSI bytes. Geometry is what this module's logic decides; the
//!   styles come from the lexer paths `format_token`'s own tests cover.
//!   Two limits, each measured:
//!   * **Terminal width.** The message renderer passes its body width to
//!     [`styled_rows_at_width`]. Only [`styled_rows`], for callers without a
//!     viewport, assumes [`TABLE_ASSUMED_TERMINAL_WIDTH`].
//!   * **Cell wrapping is npm `wrap-ansi`, not `Bun.wrapAnsi`.** The pinned bun
//!     (`.loop/tools/bun-v1.3.5`) reports no `Bun.wrapAnsi`, so `wrapAnsi.ts:18`
//!     always selects the npm implementation — the one [`TableCell::wrap`]
//!     ports. It uses ratatui's extended grapheme clusters for the cell widths
//!     and break positions, including clusters that cross inline style runs.
//!
//! ### Which renderer a table token gets
//!
//! There are two, and which one applies is decided by the token's DEPTH, not by
//! the source. `Markdown.tsx:143-151` routes only TOP-LEVEL `table` tokens to
//! `<MarkdownTable>` — the box-drawing grid in [`table_lines`]. A `table` token
//! that `marked` nested inside another block never reaches that split, so it
//! falls through to `formatToken`'s own `table` branch (`markdown.ts:203-257`),
//! which is a different renderer: padded pipe rows, no borders, no wrapping, no
//! vertical fallback, and it inherits its enclosing block's styling. That branch
//! is [`format_token_table_lines`].
//!
//! `> q \`x\`\n| a |\n|---|\n| 1 |` is the case that separates them. marked does
//! NOT refuse to lex that table — it lexes one and nests it inside the
//! blockquote token (probe: `blockquote > [paragraph, table]`) — so legacy emits
//! the pipe rows *behind* the dim `▎`, italic (oracle2 `md:quote_then_table`).
//! An earlier note here claimed "the table lexer never runs" for this shape;
//! that is wrong, and reading the divergence as intentional cost a round. The
//! rule: a `>` line with content, followed immediately (no blank line) by a
//! table header, keeps the table nested; a blank line, or a bare `>` marker, ends
//! the quote and the table becomes top-level, so it gets the grid. A heading,
//! `hr` or fence between them also yields a top-level table — legacy cuts the
//! quote there, and this port's quote branch stops at those shapes because it
//! consumes one `>` line per row. Each side of that boundary is pinned by the
//! tests `a_table_right_after_a_quote_line_is_nested_and_gets_no_grid` and
//! `a_blank_or_bare_marker_line_makes_the_table_top_level_again`.
//!
//! **DIVERGENCE, recorded not fixed — a table whose own lines carry the quote
//! marker is not padded.** `> q\n> | a |\n> |---|\n> | 1 |` is nested in legacy
//! too (marked strips each line's `>` before lexing), so legacy pads it to cell
//! width — `▎ | a   |`, `▎ |-----|`, `▎ | 1   |` — while this port emits those
//! source lines verbatim behind the bar (`▎ | a |`). Every one of those lines
//! starts with `>`, so the quote branch claims it before the table branch can,
//! and the row is the inline styling of the marker's own body. No oracle case
//! covers the shape; the test
//! `quote_marker_prefixed_table_rows_are_not_padded` pins what the port does
//! today, so a change here is at least visible.
//!
//! **ONE NESTED SHAPE IS STILL OPEN — a table inside a list item.** marked nests
//! that too (`list > [text, table]`), and legacy renders it through the same
//! [`format_token_table_lines`] branch, unbarred — `- item` followed by
//! `| a |`/`|---|`/`| 1 |` renders as `| a   |`, `|-----|`, `| 1   |`, with no bar
//! and no grid. This port still draws the grid there, so `- item` followed by a
//! table is a divergence not covered by any oracle case (`MD_ORACLE_CASES` has no
//! list-then-table entry). It is recorded here rather than fixed, because the
//! brief scopes this lane to the quoted case and the list scanner owns a separate
//! run/looseness model; the test `a_table_in_a_list_item_still_draws_a_grid` pins
//! what the port does today, so the gap cannot be silently widened.
//!
//! The oracle paths below describe the preview/compatibility renderer. Chat rows
//! use [`message_rows`]: fenced code additionally receives per-language coloring,
//! loose items keep their markers and rules do not join the next paragraph.
//!
//! What the compatibility renderer deliberately does NOT port, and why:
//! - Syntax highlighting of fenced code — with `highlight = null` (the
//!   fallback `<Markdown>` uses until cli-highlight resolves, `Markdown.tsx:94`,
//!   and the only shape this port can reach) legacy emits the code text
//!   verbatim: `markdown.ts:73-74` returns `token.text + EOL`. The oracle's
//!   `code_fenced` case confirms: no escape bytes at all. Verbatim is the
//!   faithful branch, not a stub.
//! - OSC 8 hyperlinks (`hyperlink.ts:24-39`) — `createHyperlink` falls back to
//!   the bare URL when `supportsHyperlinks()` is false, and the oracle (a
//!   non-TTY bun run, the environment parity is measured against) shows
//!   `[label](url)` rendering as just the `url`. That is the no-OSC8 branch,
//!   and it is what this ports; a hyperlinked-terminal branch needs an OSC 8
//!   emitter the port does not have yet.
//! - `linkifyIssueReferences` (`markdown.ts:289-308`) — gated on the same
//!   `supportsHyperlinks()`, so `owner/repo#123` stays plain text in the oracle
//!   environment too.
//! - strikethrough — `configureMarked` (`markdown.ts:27-33`) DISABLES the
//!   `del` tokenizer ("the model often uses ~ for approximate"), and the
//!   oracle pins `~~keep literal~~` emitting verbatim. Not parsing it is the
//!   parity choice, not an omission.
//! - Loose lists: a blank line between two items makes marked render the whole
//!   list loose, which drops ALL markers (oracle `loose_only_last`:
//!   `- a\n- b\n\n- c` → `"a\nb\nc"`) but KEEPS inline styling of each body
//!   (oracle5 `loose_with_bold`: `- a\n\n- **b**` → `"a\n<b>"`, bold present).
//!   One blank between items emits no separator row (marked swallows it into
//!   the item's raw); two or more collapse to exactly one (oracle5
//!   `list_then_blank_list`). A trailing blank before a following block emits
//!   one blank row like any other `space` token (oracle5
//!   `blank_inside_list_then_para`).
//! - Nested list indent: legacy COMPOUNDS it. `formatToken`'s `list_item`
//!   prefixes an item with `2×listDepth`, and then its PARENT item prefixes the
//!   child list's whole result with `2×(listDepth−1)` more — only the immediate
//!   parent's prefix lands on the item's first line. So depth `d` renders at
//!   `2d + 2(d−1)` = `0,2,6,10,14…`, NOT `2d` (oracle `deep_nested`: source
//!   `0,2,4,6` → output `0,2,6,10`; `tests/tty_residual_indent_probe.ts`
//!   confirms `0,2,6,10,14` for five levels). This port reproduces that formula
//!   ([`styled_rows`]); depth is `marked`'s list-nesting depth (`(source indent
//!   ÷ 2)`, floored and capped at 3 by [`list_item`]).

mod code_ink;
pub(in crate::tty) mod stream_fence;
mod table_cell;

use code_ink::CodeInk;
use stream_fence::{FirstLine, Lead};

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use table_cell::{Cell as TableCell, CellLine};

pub(in crate::tty) fn file_code_line(
    ext: &str,
    line: &str,
    theme: &super::theme::Theme,
) -> Vec<Span<'static>> {
    let line = sanitize_markdown_text(line);
    match CodeInk::new(ext, theme) {
        Some(ink) => ink.line(&line),
        None => vec![Span::raw(line.into_owned())],
    }
}

/// The block-level shapes `formatToken` branches on, as far as this port
/// distinguishes them: everything ends as a row of styled spans, and the
/// enum carries only the block facts that change a row's chrome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Block {
    /// Paragraph or text with no block chrome.
    Plain,
    /// Literal fenced code; retain whitespace when wrapping.
    Code,
    /// ATX or setext heading. `depth` is marked's own 1..=6. Legacy renders
    /// h1 `bold.italic.underline` (`markdown.ts:107-115`) and h2..h6 `bold`
    /// (`:116-135`) — the style is already baked into the spans; the kind is
    /// recorded for the tests and for the blank row the token's second EOL
    /// puts after it.
    Heading(usize),
    /// Blockquote line (`markdown.ts:58-71`): the dim `▎ ` bar prefixes a row
    /// whose stripped content is non-blank (`:68`); a blank inner line
    /// passes through unstyled, so `bar` is false there.
    Quote { bar: bool },
    /// List line. `Some(marker)` is the `- `/`N. ` text with its `2×depth`
    /// indent prefix already applied (`markdown.ts:176-204`); `None` is a
    /// loose-list or continuation line, which legacy leaves unmarked (oracle
    /// `loose_only_last` → `"a\nb\nc"`, `tight_multiline_item` →
    /// `"- a\nb\n- c"`).
    Item(Option<String>),
}

/// One block row: the block kind plus the styled spans of its body, with
/// heading/quote/emphasis styling already resolved but no list/quote chrome
/// prefix. `spans` never contains a `\n` — one row is one terminal row
/// before the message renderer fits it to the available columns.
#[derive(Clone, Debug)]
pub(crate) struct StyledRow {
    pub block: Block,
    pub spans: Vec<Span<'static>>,
}

/// `MD_SYNTAX_RE` / `hasMarkdownSyntax` (`Markdown.tsx:31-36`):
/// `[#*`|[>\-_~]|\n\n|^\d+\. |\n\d+\. `. Legacy skips the lexer entirely when
/// the text contains none of `#*`|[>-_~`, no blank line, and no `N. ` list
/// opener — a plain sentence then renders as one paragraph with zero parsing.
/// The transcript's fast path keeps every pre-existing plain-text byte path
/// untouched.
///
/// The two differences from a literal transcription, both stated rather than
/// hidden:
/// * the `N. ` arm requires BOTH the dot AND the following space (legacy's
///   pattern is `\d+\. `), so `1)` and `1.` are NOT syntax and a bare
///   `1) paren` fast-paths to itself. An earlier version accepted `N)` and
///   omitted the space, which lexed `1) paren` and rewrote it to `1. paren`
///   (legacy shows `1) paren` — the r99 composed comparison caught it).
/// * this port scans the WHOLE text, whereas the component samples the first
///   500 characters (`Markdown.tsx:35`). The full scan is a strict superset,
///   so it only ever routes MORE text through the lexer, never less; the
///   paragraph output is identical for both, so the superset is safe.
pub(crate) fn message_has_syntax(text: &str) -> bool {
    text.lines().any(|line| {
        let trimmed = line.trim();
        has_markdown_syntax(line)
            || trimmed.starts_with("+ ")
            || trimmed.starts_with('=') && trimmed.bytes().all(|b| b == b'=')
    })
}

pub(crate) fn has_markdown_syntax(text: &str) -> bool {
    if text.contains(['#', '*', '`', '|', '[', '>', '-', '_', '~']) {
        return true;
    }
    if text.contains("\n\n") {
        return true;
    }
    let bytes = text.as_bytes();
    // `^\d+\. ` at offset 0 or `\n\d+\. ` at any line start.
    std::iter::once(0)
        .chain(
            bytes
                .iter()
                .enumerate()
                .filter(|(_, b)| **b == b'\n')
                .map(|(i, _)| i + 1),
        )
        .any(|start| {
            let digits = bytes[start..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            digits > 0
                && bytes.get(start + digits) == Some(&b'.')
                && bytes.get(start + digits + 1) == Some(&b' ')
        })
}

/// The `codespan` colour: theme key `permission` (`markdown.ts:90` →
/// `color('permission', theme)`).
///
/// The scanner also serves previews and tests that carry no `Theme`; for those
/// the fallback resolves the same token from the `dark-ansi` palette the SGR-94
/// oracle measured, rather than hardcoding a ratatui [`Color`]. The themed chat
/// path passes the session theme through so a light or extended palette paints
/// its own `permission` value.
pub(crate) fn codespan_style() -> Style {
    codespan_style_for(None)
}

fn codespan_style_for(theme: Option<&super::theme::Theme>) -> Style {
    theme
        .and_then(|theme| theme.style("permission"))
        .unwrap_or_else(codespan_fallback)
}

fn codespan_fallback() -> Style {
    static FALLBACK: std::sync::OnceLock<Style> = std::sync::OnceLock::new();
    *FALLBACK.get_or_init(|| {
        super::theme::Theme::from_name("dark-ansi")
            .style("permission")
            .unwrap_or_default()
    })
}

/// The blockquote bar's style: `chalk.dim(BLOCKQUOTE_BAR)`
/// (`markdown.ts:64`), the character U+258E from
/// `src/constants/figures.ts:34`. The bar is the theme's `subtle` token plus
/// `DIM`, matching the chat decorator in `ui/messages.rs`.
pub(crate) const QUOTE_BAR: char = '\u{258e}';

pub(crate) fn quote_bar_style(theme: &super::theme::Theme) -> Style {
    theme
        .style("subtle")
        .unwrap_or_default()
        .add_modifier(Modifier::DIM)
}

/// Inline pass over one logical line: escapes, codespans, links/images,
/// `***`/`**`/`*` emphasis. Mirrors the emission the oracle pinned; marked's
/// own inline tokenizer is a fixed-priority regex loop (`inlineTokens`) and
/// this scanner reproduces that priority for the styling shapes (codespan
/// before link before strong before em).
pub(crate) fn style_inline(text: &str) -> Vec<Span<'static>> {
    style_inline_with(text, None)
}

/// [`style_inline`] with the palette the codespan token resolves against. The
/// chat path passes the session theme; previews and the width-probe callers
/// pass `None` and get the preserved ANSI fallback.
fn style_inline_with(text: &str, theme: Option<&super::theme::Theme>) -> Vec<Span<'static>> {
    let text = sanitize_markdown_text(text);
    let characters: Vec<char> = text.chars().collect();
    style_inline_at(
        &characters,
        0,
        characters.len(),
        Style::default(),
        codespan_style_for(theme),
    )
}

fn style_inline_at(
    characters: &[char],
    start: usize,
    end: usize,
    inherited: Style,
    codespan: Style,
) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut current = String::new();
    let mut index = start;
    while index < end {
        let character = characters[index];
        // Markdown escape: `\)` → `)` (`markdown.ts:270-272`; oracle
        // `escaped_stars`, `escape_bracket`).
        if character == '\\' && index + 1 < end && characters[index + 1].is_ascii_punctuation() {
            current.push(characters[index + 1]);
            index += 2;
            continue;
        }
        // Codespan: N backticks open, N close; content is literal and
        // whitespace-trimmed (`markdown.ts:88-91`; oracle `codespan` and the
        // double-backtick form keeping its inner backtick).
        if character == '`' {
            let run = count_run(characters, index, end);
            if let Some(close) = find_run(characters, index + run, end, '`', run) {
                let inner: String = characters[index + run..close].iter().collect();
                push_plain(&mut current, &mut spans, inherited);
                spans.push(Span::styled(
                    inner.trim().to_owned(),
                    inherited.patch(codespan),
                ));
                index = close + run;
                continue;
            }
        }
        // Link / image: `[label](url)` renders the URL through the no-OSC8
        // fallback (`markdown.ts:141-161` + `hyperlink.ts:30-32`; oracle
        // `link_label`, `link_bare_url`), `![alt](url)` renders the URL
        // (`markdown.ts:139-140`; oracle `image`), and `mailto:` renders just
        // the address (`markdown.ts:143-147`).
        if character == '[' || (character == '!' && characters.get(index + 1) == Some(&'[')) {
            let label_start = if character == '!' {
                index + 2
            } else {
                index + 1
            };
            if let Some(close) = find_char(characters, label_start, end, ']')
                && characters.get(close + 1) == Some(&'(')
                && let Some((url, url_end)) = parse_link_destination(characters, close + 2, end)
            {
                let shown = match url.strip_prefix("mailto:") {
                    Some(address) => address.to_owned(),
                    None => url,
                };
                push_plain(&mut current, &mut spans, inherited);
                spans.push(Span::styled(shown, inherited));
                index = url_end + 1;
                continue;
            }
        }
        // `***x***`: strong wrapped in em. The oracle's `bold_italic_star3`
        // emits `\u001b[3m\u001b[1m…\u001b[22m\u001b[23m`; ratatui styles are
        // an attribute set, so this lands as one `1;3` SGR run — the same
        // attributes, one byte order instead of chalk's nested pairs.
        if characters[index..end].starts_with(&['*', '*', '*']) {
            if let Some(close) = find_run(characters, index + 3, end, '*', 3) {
                push_plain(&mut current, &mut spans, inherited);
                let inner = style_inline_at(
                    characters,
                    index + 3,
                    close,
                    inherited
                        .patch(Style::default().add_modifier(Modifier::ITALIC))
                        .add_modifier(Modifier::BOLD),
                    codespan,
                );
                spans.extend(inner);
                index = close + 3;
                continue;
            }
        }
        // Strong: `**x**` / `__x__` (`markdown.ts:98-103`; oracle
        // `bold_italic_mixed`, `strong_underscore` — the `__` form requires
        // word boundaries, since `snake_case_word` and `a_b_c` emit plain).
        if (character == '*' || character == '_')
            && characters.get(index + 1) == Some(&character)
            && !(character == '_' && !word_boundary_at(characters, index))
        {
            let delimiter = character;
            let open = index + 2;
            if let Some(close) = find_run(characters, open, end, delimiter, 2)
                && close > open
                // `__` closes only before a non-word character: `a__b__c` is
                // not strong (marked's `___`-lookarounds).
                && (delimiter == '*'
                    || characters
                        .get(close + 2)
                        .is_none_or(|c| !c.is_alphanumeric()))
            {
                push_plain(&mut current, &mut spans, inherited);
                let inner = style_inline_at(
                    characters,
                    open,
                    close,
                    inherited.add_modifier(Modifier::BOLD),
                    codespan,
                );
                spans.extend(inner);
                index = close + 2;
                continue;
            }
        }
        // Em: `*x*` / `_x_` (`markdown.ts:92-97`; oracle `em_inside_word`
        // keeps `un_like_this` plain, `heading_with_em` styles inside a
        // heading; `snake_case_plain` pins the leading-boundary rule).
        if (character == '*' || character == '_')
            && !(character == '_' && !word_boundary_at(characters, index))
        {
            let delimiter = character;
            let open = index + 1;
            if let Some(close) = find_char(characters, open, end, delimiter)
                // The close must also sit at a word boundary for `_`.
                && (delimiter == '*'
                    || characters
                        .get(close + 1)
                        .is_none_or(|c| !c.is_alphanumeric()))
            {
                let inner_slice = &characters[open..close];
                // No empty content, and a lone delimiter never pairs with
                // the first character of a stronger run (`**`/`***` above).
                if !inner_slice.is_empty() && inner_slice[0] != delimiter {
                    push_plain(&mut current, &mut spans, inherited);
                    let inner = style_inline_at(
                        characters,
                        open,
                        close,
                        inherited.add_modifier(Modifier::ITALIC),
                        codespan,
                    );
                    spans.extend(inner);
                    index = close + 1;
                    continue;
                }
            }
        }
        current.push(character);
        index += 1;
    }
    push_plain(&mut current, &mut spans, inherited);
    spans
}

fn push_plain(current: &mut String, spans: &mut Vec<Span<'static>>, style: Style) {
    if !current.is_empty() {
        spans.push(Span::styled(std::mem::take(current), style));
    }
}

/// marked's `_` rules are word-boundary based (`_` must not have a word
/// character before/after it); `*` has no such restriction (`a*b*c` does
/// split — but that shape never occurs in the oracle corpus and marked's own
/// regex requires the opening `*` not to be followed by whitespace, which
/// this port enforces via the non-empty content rule).
fn word_boundary_at(characters: &[char], index: usize) -> bool {
    index == 0 || !characters[index - 1].is_alphanumeric()
}

fn count_run(characters: &[char], start: usize, end: usize) -> usize {
    let marker = characters[start];
    let mut count = 0;
    while start + count < end && characters[start + count] == marker {
        count += 1;
    }
    count
}

/// First position `>= from` at which `count` copies of `marker` start.
fn find_run(
    characters: &[char],
    from: usize,
    end: usize,
    marker: char,
    count: usize,
) -> Option<usize> {
    let mut index = from;
    while index + count <= end {
        if characters[index..index + count]
            .iter()
            .all(|c| *c == marker)
        {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn find_char(characters: &[char], from: usize, end: usize, marker: char) -> Option<usize> {
    (from..end).find(|&i| characters[i] == marker)
}

/// `marked`'s inline-link destination, measured rather than recalled.
///
/// Returns the destination and the index of the `)` that closes the link, or
/// `None` when the construct is not a link at all. The rule below was derived by
/// probing the bundled bun directly (`/tmp-r26-probe/link-title.ts` and
/// `link-boundary.ts`), because the previous rule — "everything up to the first
/// `)`" — is strictly more permissive than marked and diverges on ordinary valid
/// markdown. Measured:
///
/// | source | marked |
/// |---|---|
/// | `[a](https://x.test)` | link, href `https://x.test` |
/// | `[a](https://x.test "Title")` | link, href `https://x.test`, title `Title` |
/// | `[a](<https://x.test/a b>)` | link, href `https://x.test/a b` |
/// | `[m](mailto:[email protected])` | **text** — not a link |
/// | `[m](http://x.test/a b)` | **text** for the `[...](` part; the `link` token marked reports there comes from GFM autolinking the bare URL, which this port deliberately does not do |
///
/// So: an angle-bracketed destination may contain spaces; otherwise the
/// destination ends at the first whitespace or `)`; an optional title (`"..."`,
/// `'...'` or `(...)`) may follow after whitespace; and `)` must close the link
/// there or there is no link.
///
/// Two consequences worth naming, both of which the old rule got wrong:
/// `[a](url "Title")` rendered as `url "Title"` — a title swallowed into the URL
/// on ordinary valid markdown — and a destination containing a space was treated
/// as a link, which is exactly the `link_mailto_image` oracle case.
fn parse_link_destination(
    characters: &[char],
    start: usize,
    end: usize,
) -> Option<(String, usize)> {
    if characters.get(start) == Some(&'<') {
        let close = find_char(characters, start + 1, end, '>')?;
        if characters.get(close + 1) != Some(&')') {
            return None;
        }
        return Some((characters[start + 1..close].iter().collect(), close + 1));
    }
    let mut cursor = start;
    while cursor < end && !characters[cursor].is_whitespace() && characters[cursor] != ')' {
        cursor += 1;
    }
    let url: String = characters[start..cursor].iter().collect();
    while cursor < end && characters[cursor].is_whitespace() {
        cursor += 1;
    }
    // A title is recognised only from its opener, so the gap needs no trimming
    // and `)` reaching here simply means "no title".
    let closer = match characters.get(cursor) {
        Some('"') => Some('"'),
        Some('\'') => Some('\''),
        Some('(') => Some(')'),
        _ => None,
    };
    if let Some(closer) = closer {
        let close = find_char(characters, cursor + 1, end, closer)?;
        cursor = close + 1;
        while cursor < end && characters[cursor].is_whitespace() {
            cursor += 1;
        }
    }
    if characters.get(cursor) != Some(&')') {
        return None;
    }
    Some((url, cursor))
}

/// `getListNumber` (`markdown.ts:347-359`), in the port's own depth units:
/// one nesting level of markdown (2 source columns) is one `listDepth` step
/// up in legacy, so depth 0 digits, depth 1 letters, depth 2 roman, depth 3+
/// digits again (legacy's `default` arm is reached at its `listDepth` 4,
/// which is source indent 6 = this port's depth 3 — oracle3 `deep_nested`
/// shows a bullet at that level, and ordered lists there print digits).
fn list_number(depth: usize, number: u32) -> String {
    match depth {
        0 => number.to_string(),
        1 => number_to_letter(number),
        2 => number_to_roman(number),
        _ => number.to_string(),
    }
}

fn number_to_letter(mut n: u32) -> String {
    let mut result = String::new();
    while n > 0 {
        n -= 1;
        result.insert(0, char::from(b'a' + (n % 26) as u8));
        n /= 26;
    }
    result
}

fn number_to_roman(mut n: u32) -> String {
    const VALUES: [(u32, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut result = String::new();
    for (value, numeral) in VALUES {
        while n >= value {
            result.push_str(numeral);
            n -= value;
        }
    }
    result
}

/// Lex one assistant/thinking entry body into block rows — the same shapes
/// `Markdown.tsx` + `formatToken` produce, with styles carried as ratatui
/// `Style` instead of chalk's ANSI. Wrapping and viewport fitting stay in
/// `ui::transcript_rows`; this function is pure text-in, styled-rows-out.
///
/// Tables lay out against [`TABLE_ASSUMED_TERMINAL_WIDTH`]; a caller that knows
/// the real room uses [`styled_rows_at_width`] (see the module header).
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) fn styled_rows(text: &str) -> Vec<StyledRow> {
    styled_rows_at_width(text, TABLE_ASSUMED_TERMINAL_WIDTH)
}

#[cfg(test)]
thread_local! {
    pub(super) static PARSER_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`styled_rows`] with the terminal width a table's column geometry is
/// computed against — `MarkdownTable.tsx:81` reads it from `useTerminalSize()`.
/// Every non-table row is width-independent, so the width only changes where a
/// table's cells wrap and whether it falls back to the vertical format.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub(crate) fn styled_rows_at_width(text: &str, terminal_width: usize) -> Vec<StyledRow> {
    parse_rows(text, terminal_width, None, Lead::default())
}

/// Chat presentation shares the block scanner with previews, but uses theme colors
/// and keeps list and rule boundaries intact instead of emulating ANSI token glue.
pub(crate) fn message_rows(
    text: &str,
    terminal_width: usize,
    theme: &super::theme::Theme,
) -> Vec<StyledRow> {
    message_tail_rows(text, terminal_width, theme, Lead::default())
}

pub(in crate::tty) fn message_tail_rows(
    text: &str,
    terminal_width: usize,
    theme: &super::theme::Theme,
    lead: Lead,
) -> Vec<StyledRow> {
    parse_rows(text, terminal_width, Some(theme), lead)
}

fn parse_rows(
    text: &str,
    terminal_width: usize,
    theme: Option<&super::theme::Theme>,
    lead: Lead,
) -> Vec<StyledRow> {
    let text = sanitize_markdown_text(text);
    let text = text.as_ref();
    let mut rows: Vec<StyledRow> = Vec::new();
    if lead.first.is_none()
        && lead.fence.is_none()
        && !has_markdown_syntax(text)
        && !(theme.is_some() && message_has_syntax(text))
    {
        // Legacy fast path (`Markdown.tsx:42-53`): a single plain paragraph,
        // zero inline scanning — which is also what keeps every existing
        // plain-text transcript assertion byte-identical through this module.
        // The component then renders the paragraph `nonTableContent.trim()`
        // (`Markdown.tsx:139`): the whole block's EDGE whitespace goes, but
        // mid-text whitespace survives (so `"one  \ntwo"` keeps its two
        // trailing spaces, oracle-free property of the skip-marked branch).
        for line in text.trim().split('\n') {
            rows.push(StyledRow {
                block: Block::Plain,
                spans: if line.is_empty() {
                    Vec::new()
                } else {
                    vec![Span::styled(line.to_owned(), Style::default())]
                },
            });
        }
        trim_edge_blanks(&mut rows);
        return rows;
    }
    #[cfg(test)]
    PARSER_CALLS.with(|calls| calls.set(calls.get() + 1));
    let lines: Vec<&str> = text.split('\n').collect();
    let mut index = 0usize;
    let mut previous_blank = true;
    // A cut inside a source line must not turn its retained suffix into a new block marker.
    if let (Some(first), Some(&fragment)) = (lead.first, lines.first()) {
        index = 1;
        match first {
            FirstLine::Plain if !fragment.is_empty() => {
                rows.push(StyledRow {
                    block: Block::Plain,
                    spans: style_inline_with(fragment, theme),
                });
                previous_blank = false;
            }
            FirstLine::Code(fence) if !fragment.is_empty() => {
                let ink = theme.and_then(|t| CodeInk::new(fence.lang, t));
                rows.push(fenced_row(fragment, ink.as_ref()));
            }
            _ => {}
        }
    }
    if let Some(fence) = lead.fence {
        let ink = theme.and_then(|t| CodeInk::new(fence.lang, t));
        index = fenced_body(
            &lines,
            index,
            fence.marker,
            fence.len,
            ink.as_ref(),
            &mut rows,
        );
        previous_blank = true;
    }
    // An `hr` emitted its `---` without a terminating EOL, so the next
    // paragraph's text glues onto the hr row and a blank run after the hr is
    // consumed as its terminator (`markdown.ts:137-138`; oracles
    // `hr_then_text`, `horizontal_rule`).
    let mut hr_open = false;
    while index < lines.len() {
        let line = lines[index];
        let blank = line.trim().is_empty();
        // marked's `table` block token — and the sequence of `space` tokens a
        // table is separated from its neighbours by — is only ever a TOP-LEVEL
        // element here (`Markdown.tsx:143-151`). Parsing up front keeps the
        // open-`hr` glue below from swallowing a table's header line: an `hr`
        // token emits `---` with no EOL, which joins *text*, and a table is not
        // text — it flushes the pending string first (oracle2 `md:hr_then_table`
        // shows the blank row the flush leaves).
        let table = parse_table(&lines, index);
        if hr_open {
            if blank {
                // This blank run IS the hr's line terminator.
                hr_open = false;
                index += 1;
                previous_blank = true;
                continue;
            }
            // Only a plain paragraph line glues onto the open hr. A heading,
            // fence, quote or list opens its own block in marked — legacy
            // would still glue raw text there, and that divergence is
            // recorded in the module header, not hidden in code.
            let paragraph_successor = atx_heading(line).is_none()
                && fence_marker(line).is_none()
                && html_block_start(line).is_none()
                && !line.trim_start().starts_with('>')
                && list_item(line).is_none();
            if table.is_none()
                && paragraph_successor
                && let Some(last) = rows.last_mut()
                && matches!(last.block, Block::Plain)
                && last.spans.len() == 1
                && last.spans[0].content == "---"
            {
                last.spans.extend(style_inline_with(line.trim(), theme));
                hr_open = false;
                index += 1;
                previous_blank = false;
                continue;
            }
            hr_open = false;
        }
        // Fenced code: verbatim until a matching fence at least as long;
        // an unclosed fence runs to the block's end (`Markdown.tsx:179`,
        // oracle `fence_unclosed`, `code_fenced` — no SGR bytes, and
        // `code_no_lang` pins the two-space hard-break trailing whitespace
        // surviving inside code).
        if let Some((marker, length)) = fence_marker(line) {
            let lang = line.trim_start()[length..].trim();
            let ink = theme.and_then(|t| CodeInk::new(lang, t));
            // Chat path: show language label as a separate row for discoverability
            if theme.is_some()
                && let Some(lang) = code_ink::canonical_language(lang)
            {
                let label_style = theme
                    .and_then(|t| t.style("subtle"))
                    .unwrap_or_default()
                    .add_modifier(Modifier::ITALIC);
                // A descriptive label is chrome, not content: on a narrow
                // frame it must not wrap into a column of stray `┌`, `─`, and
                // language letters. One truncated row keeps the opener's
                // height stable for the live band and the committed view.
                let label = super::truncate_to_width(&format!("┌─ {lang}"), terminal_width.max(1));
                rows.push(StyledRow {
                    block: Block::Plain,
                    spans: vec![Span::styled(label, label_style)],
                });
            }
            index = fenced_body(&lines, index + 1, marker, length, ink.as_ref(), &mut rows);
            previous_blank = true;
            continue;
        }
        // HTML block: marked emits the block's raw text as one token, so none
        // of the Markdown-looking lines inside it (headings, emphasis, table
        // delimiters, fences) are interpreted. Type-1/2/3/4/5 blocks run to
        // their own terminator; type-6 block tags run to the next blank line.
        if let Some(end) = html_block_start(line) {
            loop {
                let raw = lines[index];
                rows.push(StyledRow {
                    block: Block::Plain,
                    spans: vec![Span::raw(raw.to_owned())],
                });
                index += 1;
                if html_block_ends(raw, end) {
                    break;
                }
                if index >= lines.len() {
                    break;
                }
                if end == HtmlBlockEnd::BlankLine
                    && lines.get(index).is_none_or(|next| next.trim().is_empty())
                {
                    break;
                }
            }
            previous_blank = true;
            continue;
        }
        // ATX heading.
        if let Some(depth) = atx_heading(line) {
            let body = line
                .trim_start_matches(' ')
                .trim_start_matches('#')
                .trim_start_matches(' ')
                .trim_end_matches([' ', '#'])
                .to_owned();
            let style = heading_style(depth);
            rows.push(StyledRow {
                block: Block::Heading(depth),
                spans: patch_all(style_inline_with(&body, theme), style),
            });
            rows.push(blank_row());
            index += 1;
            previous_blank = true;
            continue;
        }
        // Setext heading: a `===` run converts the paragraph row built
        // directly above it (`markdown.ts` marked tokenizer; oracle
        // `setext_h1`), and a `--` run of 2+ does the same for h2 (oracle
        // `setext_h2`) — but only when that above-line is a non-blank
        // paragraph line, and for `-` only when the *previous source line*
        // was not blank (a blank above makes it an hr: oracle
        // `text_then_hr` → `"text\n\n---"`).
        if let Some(depth) = setext_depth(line, &rows, previous_blank) {
            if let Some(previous) = rows.last_mut() {
                let style = heading_style(depth);
                previous.spans = patch_all(std::mem::take(&mut previous.spans), style);
                previous.block = Block::Heading(depth);
            }
            rows.push(blank_row());
            index += 1;
            previous_blank = true;
            continue;
        }
        if is_hr(line) {
            // The `hr` token returns the literal `---` with NO trailing EOL
            // (`markdown.ts:137-138`), so it JOINS whatever follows
            // (oracle `hr_then_text`: `---\ntext` → `"---text"`), and a blank
            // line after it merely supplies the terminating newline — the
            // row that follows lands on the NEXT line, not one below it
            // (oracle `horizontal_rule`: `before\n\n---\n\nafter` →
            // `"before\n\n---\nafter"`, one gap, not two). Both effects are
            // carried by `hr_open`: the next paragraph merges into the hr
            // row, the next blank closes it without emitting.
            // A non-paragraph construct after an hr (list, quote) terminates
            // the open hr on its own row — legacy would glue text there too
            // (`---` + `- a` → `---- a`), and replicating the glue for
            // block-level successors is recorded as a simplification in the
            // module header, not hidden.
            let (rule, style) = theme.map_or_else(
                || ("---".to_owned(), Style::default()),
                |theme| {
                    (
                        "─".repeat(terminal_width.clamp(1, 32)),
                        theme.style("subtle").unwrap_or_default(),
                    )
                },
            );
            rows.push(StyledRow {
                block: Block::Plain,
                spans: vec![Span::styled(rule, style)],
            });
            hr_open = theme.is_none();
            index += 1;
            previous_blank = false;
            continue;
        }
        // Blockquote (`markdown.ts:58-71`): the inner paragraph renders
        // italic, the `▎ ` bar is dim, and a blank inner line passes through
        // with no bar (oracle `blockquote`, `quote_lazy`). A lazy continuation
        // line (no `>` marker) is folded into this quote's paragraph by the
        // run below.
        if let Some((quote_depth, body)) = quote_body(line) {
            let body = body.to_owned();
            if body.trim().is_empty() {
                rows.push(StyledRow {
                    block: Block::Quote { bar: false },
                    spans: Vec::new(),
                });
            } else {
                let italic = Style::default().add_modifier(Modifier::ITALIC);
                let mut spans = patch_all(style_inline_with(&body, theme), italic);
                if let Some(bar) = nested_quote_bar(quote_depth, theme) {
                    spans.insert(0, bar);
                }
                rows.push(StyledRow {
                    block: Block::Quote { bar: true },
                    spans,
                });
            }
            index += 1;
            previous_blank = false;
            // A table whose header line comes IMMEDIATELY after a quoted line
            // with content belongs to the blockquote's own token: `marked`
            // nests it (`blockquote > [paragraph, table]`), so
            // `Markdown.tsx:143-151` — which routes only TOP-LEVEL `table`
            // tokens — cannot hand it to `<MarkdownTable>` and it falls through
            // to [`format_token_table_lines`] behind the bar. A bare `>` line
            // or a blank before the header ends the quote instead, and marked
            // then lexes a top-level table, pinned by the test
            // `a_blank_or_bare_marker_line_makes_the_table_top_level_again`.
            if !body.trim().is_empty()
                && !lines[index..]
                    .first()
                    .is_some_and(|next| next.trim().is_empty())
            {
                if let Some((token, next)) = parse_table(&lines, index) {
                    let italic = Style::default().add_modifier(Modifier::ITALIC);
                    for cells in format_token_table_lines(&token) {
                        let mut spans = patch_all(cells, italic);
                        if let Some(bar) = nested_quote_bar(quote_depth, theme) {
                            spans.insert(0, bar);
                        }
                        rows.push(StyledRow {
                            block: Block::Quote { bar: true },
                            spans,
                        });
                    }
                    index = next;
                }
            }
            // LAZY CONTINUATION. marked's blockquote tokenizer (`Le` in marked
            // 17.0.5) is `^( {0,3}> ?(paragraph|[^\n]*)(?:\n|$))+` — once the
            // quote is open, a following non-blank line that is NOT itself a
            // block start is folded into the quote's own paragraph with its `>`
            // optional. So `> quoted line\nsecond line` is ONE blockquote whose
            // paragraph text is `quoted line\nsecond line`, and legacy bars +
            // italicises BOTH rows (composed oracle `blockquote`: `▎ quoted
            // line`, `▎ second line of the quote`). `Markdown.tsx`'s shared
            // `Ansi` renders the paragraph's `\n` as a hard wrap, so each folded
            // source line is its own barred row. The run ends at a blank line or
            // EOF; a `> ` line, and every other block start (fence, hr, heading,
            // list, indented code), is excluded by the helper and handled by its
            // own branch on the next loop pass. Only a `>` line that CARRIED
            // text opens a paragraph to continue — a bare `>` line closes the
            // paragraph (matches `[^\n]*` matched empty), so no lazy run follows
            // it (`>\nb` must leave `b` a plain paragraph).
            if !body.trim().is_empty() {
                while index < lines.len() && is_lazy_quote_continuation(lines[index]) {
                    let italic = Style::default().add_modifier(Modifier::ITALIC);
                    let cont = lines[index].trim_start();
                    let mut spans = patch_all(style_inline_with(cont, theme), italic);
                    if let Some(bar) = nested_quote_bar(quote_depth, theme) {
                        spans.insert(0, bar);
                    }
                    rows.push(StyledRow {
                        block: Block::Quote { bar: true },
                        spans,
                    });
                    index += 1;
                }
            }
            continue;
        }
        // List block: collect the run of item lines plus blank lines
        // *between* items, then decide loose once. A list with any blank line
        // between two items is loose: every marker drops (oracle
        // `loose_only_last`) while bodies keep their inline styling (oracle5
        // `loose_with_bold`). Blank runs between items emit one separator row
        // only at 2+ blanks (oracle5 `list_then_blank_list` vs
        // `loose_only_last`); a trailing blank run emits one row, like the
        // `space` token that stands before the block that follows it (oracle5
        // `blank_inside_list_then_para`). Tight items keep markers and
        // styling (oracle `list_with_bold`).
        if list_item(line).is_some() {
            let mut block: Vec<(usize, ItemMarker, String, usize)> = Vec::new();
            let mut loose = false;
            let mut blank_run = 0usize;
            while index < lines.len() {
                if lines[index].trim().is_empty() {
                    if block.is_empty() {
                        break;
                    }
                    blank_run += 1;
                    index += 1;
                    continue;
                }
                match parse_list_marker(
                    lines[index],
                    lines[index].len() - lines[index].trim_start().len(),
                ) {
                    Some((indent, marker, body)) => {
                        if blank_run > 0 && !block.is_empty() {
                            loose = true;
                        }
                        block.push((indent, marker, body, blank_run));
                        blank_run = 0;
                        index += 1;
                    }
                    None => break,
                }
            }
            let mut counters: Vec<u32> = Vec::new();
            for (indent, marker, body, gap_before) in block.iter() {
                if *gap_before >= 2 || (theme.is_some() && *gap_before != 0) {
                    rows.push(blank_row());
                }
                let depth = (indent / 2).min(3);
                let marker_text = if loose && theme.is_none() {
                    None
                } else {
                    let shown = match marker {
                        ItemMarker::Bullet => "- ".to_owned(),
                        ItemMarker::Ordered(first) => {
                            // Per-depth numbering, like marked's own
                            // `token.start + index` per list token: the first
                            // item at a fresh depth seeds its counter with
                            // the author's number, a repeat increments, and
                            // dropping back a level truncates the deeper
                            // levels away.
                            let number = if depth >= counters.len() {
                                while counters.len() < depth {
                                    counters.push(1);
                                }
                                counters.push(*first);
                                *first
                            } else {
                                counters.truncate(depth + 1);
                                counters[depth] += 1;
                                counters[depth]
                            };
                            format!("{}. ", list_number(depth, number))
                        }
                    };
                    // Legacy's indent COMPOUNDS, it does not scale linearly.
                    // `formatToken(list_item)` (`markdown.ts:176-182`) prefixes
                    // the item with `2*listDepth` spaces, then its PARENT item
                    // (depth-1) puts the child list's whole result into its own
                    // `.map`, prefixing it with `2*(listDepth-1)` more. Only the
                    // immediate parent's prefix lands on the item's first line,
                    // so item depth d renders at `2d + 2(d-1)` = `0,2,6,10,14…`
                    // — NOT `2d` (`0,2,4,6`). Measured directly against the real
                    // `formatToken` on a hand-built `a>b>c>d` token tree
                    // (`tests/tty_residual_indent_probe.ts`: `four_deep` =
                    // `0,2,6,10,14`, and `multi_d2` shows the depth-2 sibling
                    // back at 4 when the depth-3 item is gone).
                    let mut lead = "  ".repeat(depth);
                    if theme.is_none() {
                        lead.push_str(&"  ".repeat(depth.saturating_sub(1)));
                    }
                    Some(format!("{lead}{shown}"))
                };
                rows.push(StyledRow {
                    block: Block::Item(marker_text),
                    spans: style_inline_with(body, theme),
                });
            }
            // The blank run that ended the block (if any) still needs its
            // separator before whatever line comes next.
            previous_blank = blank_run > 0;
            if blank_run >= 1 {
                rows.push(blank_row());
            }
            continue;
        }
        // marked's `table` token: `Markdown.tsx:144-146` pulls it out of the
        // running text and renders `MarkdownTable` in its own element. Elements
        // sit in a `gap: 1` column (`Markdown.tsx:164`) and the text either
        // side is flushed through `.trim()` (`:139`), so exactly one blank row
        // separates the grid from its neighbours however many blank source
        // lines the table's `raw` swallowed (oracle2 `md:para_notable`,
        // `md:table_then_table`, `md:table_many_blanks`).
        if let Some((token, next)) = table {
            if !rows.is_empty() && !rows.last().is_some_and(is_blank_row) {
                rows.push(blank_row());
            }
            rows.extend(table_rows(&token, terminal_width));
            rows.push(blank_row());
            index = next;
            previous_blank = true;
            continue;
        }
        if blank {
            // marked lexes a run of blank lines as ONE `space` token, and
            // `space` emits one EOL (`markdown.ts:189-190`) — oracle
            // `two_blank_para`: four newlines between `a` and `b` render as
            // `"a\n\nb"`. So consecutive blanks collapse to one blank row;
            // the heading's own trailing blank row stays separate because
            // the heading pushed it before this run began.
            if !rows
                .last()
                .is_some_and(|row| row.spans.is_empty() && row.block == Block::Plain)
            {
                rows.push(blank_row());
            }
            index += 1;
            previous_blank = true;
            continue;
        }
        // Indented code block: 4+ spaces (or a tab) at a block boundary,
        // where the line is not a quote marker, list item, or fence — the
        // checks above already consumed those. The run continues over
        // blank/indented lines and ends at the first unindented non-blank
        // line; bodies emit verbatim with the indent shaved, and NO inline
        // styling (oracle `tabs_line`: the tab does not survive as markup).
        if previous_blank && is_indented_code(line) {
            while index < lines.len() {
                let code_line = lines[index];
                if code_line.trim().is_empty() {
                    // Blank lines inside the code block would be trimmed by
                    // the token's own `.trim()` in marked; stop if the next
                    // real line is unindented, else keep the run's blank.
                    let next = lines[index + 1..]
                        .iter()
                        .find(|next| !next.trim().is_empty());
                    if next.is_some_and(|next| !is_indented_code(next)) {
                        break;
                    }
                    index += 1;
                    continue;
                }
                if !is_indented_code(code_line) {
                    break;
                }
                let body = indented_code_body(code_line);
                rows.push(StyledRow {
                    block: Block::Plain,
                    spans: if body.is_empty() {
                        Vec::new()
                    } else {
                        vec![Span::styled(body.to_owned(), Style::default())]
                    },
                });
                index += 1;
            }
            previous_blank = true;
            continue;
        }
        // Paragraph line. Legacy joins a paragraph's tokens with soft breaks
        // as plain newlines (oracle `para_hardbreak`: the two-space hard
        // break collapses to `one\ntwo`), and marked trims the paragraph's
        // leading indentation (`tabs_line`). Each source line is its own row
        // here; the row builder's wrapping is the terminal-side equivalent of
        // Ink's own wrapping of the joined paragraph.
        rows.push(StyledRow {
            block: Block::Plain,
            spans: style_inline_with(line.trim(), theme),
        });
        index += 1;
        previous_blank = false;
    }
    trim_edge_blanks(&mut rows);
    rows
}

fn fenced_body(
    lines: &[&str],
    mut index: usize,
    marker: u8,
    length: usize,
    ink: Option<&CodeInk<'_>>,
    rows: &mut Vec<StyledRow>,
) -> usize {
    while let Some(&line) = lines.get(index) {
        index += 1;
        if closes_fence(line, marker, length) || (line.is_empty() && index == lines.len()) {
            break;
        }
        rows.push(fenced_row(line, ink));
    }
    index
}

fn fenced_row(line: &str, ink: Option<&CodeInk<'_>>) -> StyledRow {
    StyledRow {
        block: Block::Code,
        spans: if let Some(ink) = ink {
            ink.line(line)
        } else if line.is_empty() {
            Vec::new()
        } else {
            vec![Span::raw(line.to_owned())]
        },
    }
}

fn blank_row() -> StyledRow {
    StyledRow {
        block: Block::Plain,
        spans: Vec::new(),
    }
}

/// `applyMarkdown` ends with `.trim()` (`markdown.ts:46`): blank rows at
/// either end of the whole block are dropped (oracle `"\ntext\n"` → `"text"`;
/// `empty_text`/`spaces_only` → `""`).
fn trim_edge_blanks(rows: &mut Vec<StyledRow>) {
    while rows
        .last()
        .is_some_and(|row| row.spans.is_empty() && row.block == Block::Plain)
    {
        rows.pop();
    }
    while rows
        .first()
        .is_some_and(|row| row.spans.is_empty() && row.block == Block::Plain)
    {
        rows.remove(0);
    }
}

enum ItemMarker {
    Bullet,
    /// marked's `token.start` — the author's own first number (`3. x` starts
    /// at 3; oracle `ordered_start_5`; `nested_ordered` pins depth-2 letters).
    Ordered(u32),
}

fn list_item(line: &str) -> Option<(usize, ItemMarker, String)> {
    let indent = line.len() - line.trim_start().len();
    // 4+ spaces of indent is an indented code block, not a list item, when
    // no list is already open (marked's block tokenizer order). This guard is
    // only for the BOUNDARY check that decides whether a list opens here; once
    // a list is open the block loop uses [`parse_list_marker`] directly, so an
    // over-indented item line is absorbed rather than breaking the list (legacy
    // nests it — see the block loop).
    if indent >= 4 {
        return None;
    }
    parse_list_marker(line, indent)
}

/// The marker match itself, without the 4-space boundary guard.
fn parse_list_marker(line: &str, indent: usize) -> Option<(usize, ItemMarker, String)> {
    let rest = line.trim_start();
    // `*` and `+` open lists in marked (oracle `asterisk_list`, `plus_list` —
    // the rendered marker is always `- `). The `?` operator must NOT be used
    // here: it would return from the whole function on the first non-matching
    // bullet and leave `*`/`+` unrecognised.
    for bullet in ['-', '*', '+'] {
        if let Some(after) = rest.strip_prefix(bullet)
            && let Some(body) = after.strip_prefix(' ')
        {
            return Some((
                indent,
                ItemMarker::Bullet,
                strip_task_prefix(body).to_owned(),
            ));
        }
    }
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty()
        && let Some(after) = rest.get(digits.len()..digits.len() + 2)
        && (after == ". " || after == ") ")
    {
        let first = digits.parse::<u32>().unwrap_or(1).max(1);
        return Some((
            indent,
            ItemMarker::Ordered(first),
            strip_task_prefix(&rest[digits.len() + 2..]).to_owned(),
        ));
    }
    None
}

/// marked's task-list checkbox (`listIsTask` / `listReplaceTask`, marked
/// 17.0.5): a leading `[ ]` / `[x]` / `[X]` followed by one or more spaces and
/// a non-space is stripped from the item's content BEFORE its inline tokens are
/// lexed, so `- [ ] todo` renders as `- todo` — not `- [ ] todo` (composed
/// oracle `task_list`). A `[ ]` with no following non-space is NOT a task
/// (`\S` in the pattern) and stays literal.
fn strip_task_prefix(body: &str) -> &str {
    let bytes = body.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'[' || bytes[2] != b']' {
        return body;
    }
    if !matches!(bytes[1], b' ' | b'x' | b'X') {
        return body;
    }
    let after = &body[3..];
    let spaces = after.len() - after.trim_start_matches(' ').len();
    if spaces == 0 {
        return body;
    }
    let rest = &after[spaces..];
    // marked's `listIsTask` requires a following non-space (`\S`), so `[ ]`
    // with trailing spaces but NO content is not a task and stays literal. (In
    // practice marked `trimEnd`s the item text first, so `- [ ] ` never reaches
    // here with `rest` empty, but keep the guard so the port cannot strip a
    // checkbox marked would leave.)
    if rest.is_empty() {
        return body;
    }
    rest
}

fn heading_style(depth: usize) -> Style {
    if depth <= 1 {
        Style::default()
            .add_modifier(Modifier::BOLD)
            .add_modifier(Modifier::ITALIC)
            .add_modifier(Modifier::UNDERLINED)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    }
}

fn patch_all(spans: Vec<Span<'static>>, style: Style) -> Vec<Span<'static>> {
    spans
        .into_iter()
        .map(|span| {
            let content = span.content.into_owned();
            Span::styled(content, span.style.patch(style))
        })
        .collect()
}

/// `#{1,6}` + a space; up to three leading spaces are allowed (oracle
/// `heading indented`). A run of 7+ `#` is not a heading.
fn atx_heading(line: &str) -> Option<usize> {
    let trimmed = line.strip_prefix(' ').unwrap_or(line);
    let trimmed = trimmed.strip_prefix(' ').unwrap_or(trimmed);
    let trimmed = trimmed.strip_prefix(' ').unwrap_or(trimmed);
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
        Some(hashes)
    } else {
        None
    }
}

fn fence_line(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    (line.len() - trimmed.len() <= 3).then_some(trimmed)
}

fn fence_marker(line: &str) -> Option<(u8, usize)> {
    let trimmed = fence_line(line)?;
    let marker = *trimmed.as_bytes().first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let length = trimmed.bytes().take_while(|byte| *byte == marker).count();
    (length >= 3 && (marker != b'`' || !trimmed[length..].contains('`')))
        .then_some((marker, length))
}

fn closes_fence(line: &str, marker: u8, minimum_length: usize) -> bool {
    fence_line(line).is_some_and(|line| {
        let fence = line.trim_end_matches([' ', '\t']);
        fence.len() >= minimum_length && fence.bytes().all(|byte| byte == marker)
    })
}

/// A `===`/`---` underline converts the paragraph row built directly above
/// it into a heading, marked's rule as the oracle pins it (`setext_h1`:
/// `Title\n=====`; `setext_h2`: `Title\n-----`). A single `-` is the list
/// tokenizer's empty-list marker, so the underline needs at least two; a
/// three-dash line after a blank is an hr, which `previous_blank` distinguishes
/// from the paragraph case. `=` under anything renders nothing in the oracle's path
/// except under text, and `---` under a *blank* line is an hr, which the
/// caller checks next — `previous_blank` distinguishes them.
fn setext_depth(line: &str, rows: &[StyledRow], previous_blank: bool) -> Option<usize> {
    let trimmed = line.trim();
    let marker = trimmed.chars().next()?;
    if !matches!(marker, '=' | '-')
        || trimmed.chars().count() < if marker == '-' { 2 } else { 1 }
        || !trimmed.chars().all(|c| c == marker)
    {
        return None;
    }
    if previous_blank {
        return None;
    }
    let last = rows.last()?;
    if matches!(last.block, Block::Plain) && !last.spans.is_empty() {
        Some(if marker == '=' { 1 } else { 2 })
    } else {
        None
    }
}

/// marked's indented `code` block: 4+ leading spaces (or a tab) at a block
/// boundary, continuing over deeper-indented and blank lines, emitted
/// verbatim with its indent shaved to zero (`markdown.ts:72-87` with
/// `highlight = null`). The oracle's `tabs_line` cannot distinguish this from
/// a paragraph (both emit the trimmed text), but the block tokenizer order
/// (code before paragraph) means markdown characters inside an indented run
/// never get styled — so this must be checked before the paragraph fallback.
fn is_indented_code(line: &str) -> bool {
    line.starts_with("    ") || line.starts_with('\t')
}

/// Consume every leading `>` marker on one line and return the nesting depth
/// with the remaining content. CommonMark permits up to three spaces before the
/// first marker; a tab or four spaces makes the line indented code instead.
fn quote_body(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if trimmed.is_empty() || line.len() - trimmed.len() > 3 || !trimmed.starts_with('>') {
        return None;
    }
    let mut depth = 0usize;
    let mut rest = trimmed;
    while let Some(after_marker) = rest.strip_prefix('>') {
        depth += 1;
        rest = after_marker.trim_start();
    }
    Some((depth, rest))
}

/// The extra bars for a nested quote. The first bar is supplied by the row's
/// `Block::Quote` chrome; each deeper marker is body content so it still reaches
/// the transcript without changing the block type every caller matches on.
fn nested_quote_bar(depth: usize, theme: Option<&super::theme::Theme>) -> Option<Span<'static>> {
    (depth > 1).then(|| {
        Span::styled(
            format!("{QUOTE_BAR} ").repeat(depth - 1),
            theme.map_or_else(Style::default, quote_bar_style),
        )
    })
}

/// Whether `line` is a LAZY CONTINUATION of an open blockquote: a non-blank
/// line that is not itself a block start, so marked folds it into the quote's
/// own paragraph (see the loop in [`styled_rows`]). Excludes every branch the
/// outer loop owns — a blank line, another `>` marker, a fence, an `hr`, an ATX
/// heading, a list item, and an indented code line — so those end the quote (or
/// start their own block) exactly as marked's block tokenizer does.
fn is_lazy_quote_continuation(line: &str) -> bool {
    if line.trim().is_empty() {
        return false;
    }
    let t = line.trim_start();
    if t.starts_with('>') {
        return false;
    }
    if fence_marker(line).is_some()
        || is_hr(line)
        || atx_heading(line).is_some()
        || html_block_start(line).is_some()
    {
        return false;
    }
    if list_item(line).is_some() || is_indented_code(line) {
        return false;
    }
    true
}

/// The code token's own trimming (`token.text` after the tokenizer shaves 4
/// spaces / expands the tab): legacy hands the text verbatim to the renderer.
fn indented_code_body(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix('\t') {
        return rest;
    }
    line.strip_prefix("    ").unwrap_or(line)
}

/// A `---`/`***`/`___` run of 3+ on its own line (`hr` token; rendered as the
/// literal `---` by `markdown.ts:137-138` — oracle `horizontal_rule`).
fn is_hr(line: &str) -> bool {
    let compact: String = line.trim().chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && matches!(compact.chars().next(), Some('-' | '*' | '_'))
        && compact.chars().all(|c| Some(c) == compact.chars().next())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HtmlBlockEnd {
    BlankLine,
    Marker(&'static str),
    RawTag(&'static str),
}

/// CommonMark's type-6 block tag names. Inline tags (`span`, `b`, …) are not
/// block starts; a line carrying one keeps flowing through the inline scanner.
const HTML_BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "base",
    "basefont",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "iframe",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "menuitem",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "param",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
];

/// The HTML block forms the transcript must not let its inline scanner rewrite.
/// Type 1 raw-text tags and comment/processing/declaration/CDATA blocks run to
/// their terminator; type-6 block tags run to the next blank line. Up to three
/// leading spaces are allowed, exactly like the other block starters.
fn html_block_start(line: &str) -> Option<HtmlBlockEnd> {
    let trimmed = line.trim_start_matches(' ');
    if trimmed.is_empty() || line.len() - trimmed.len() > 3 {
        return None;
    }
    if trimmed.starts_with("<!--") {
        return Some(HtmlBlockEnd::Marker("-->"));
    }
    if trimmed.starts_with("<?") {
        return Some(HtmlBlockEnd::Marker("?>"));
    }
    if trimmed.starts_with("<![CDATA[") {
        return Some(HtmlBlockEnd::Marker("]]>"));
    }
    if trimmed.starts_with("<!")
        && trimmed
            .as_bytes()
            .get(2)
            .is_some_and(u8::is_ascii_uppercase)
    {
        return Some(HtmlBlockEnd::Marker(">"));
    }
    let after = trimmed.strip_prefix('<')?;
    let closing = after.starts_with('/');
    let after = after.strip_prefix('/').unwrap_or(after);
    let name_len = after
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        .count();
    if name_len == 0 {
        return None;
    }
    let name = &after[..name_len];
    let rest = &after[name_len..];
    let boundary = rest.is_empty()
        || rest.chars().next().is_some_and(|character| {
            character.is_ascii_whitespace() || matches!(character, '>' | '/')
        });
    if !boundary {
        return None;
    }
    if !closing {
        for (tag, terminator) in [
            ("script", "</script>"),
            ("pre", "</pre>"),
            ("style", "</style>"),
            ("textarea", "</textarea>"),
        ] {
            if name.eq_ignore_ascii_case(tag) {
                return Some(HtmlBlockEnd::RawTag(terminator));
            }
        }
    }
    HTML_BLOCK_TAGS
        .iter()
        .any(|tag| name.eq_ignore_ascii_case(tag))
        .then_some(HtmlBlockEnd::BlankLine)
}

fn html_block_ends(line: &str, end: HtmlBlockEnd) -> bool {
    match end {
        HtmlBlockEnd::BlankLine => line.trim().is_empty(),
        HtmlBlockEnd::Marker(marker) => line.contains(marker),
        HtmlBlockEnd::RawTag(tag) => contains_ascii_case_insensitive(line, tag),
    }
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    needle.is_empty()
        || (haystack.len() >= needle.len()
            && haystack
                .windows(needle.len())
                .any(|window| window.eq_ignore_ascii_case(needle)))
}

/// Greedy word wrap over styled spans, the same break rule `wrap_words`
/// applies to plain transcript text: whitespace runs are preserved mid-line,
/// the run a line breaks at is consumed, and no line starts with stray
/// spaces.
///
/// A word wider than `room` is BROKEN mid-word, filling the row it lands on and
/// continuing on the next. That is Ink's default text wrap: `ink/dom.ts:370` is
/// `node.style?.textWrap ?? 'wrap'`, and `'wrap'` is
/// `wrapAnsi(text, maxWidth, { trim: false, hard: true })`
/// (`ink/wrap-text.ts:46-49`). The previous model emitted such a word whole on
/// its own line and left `trim_line` to cut it — which is `truncate`, not
/// `wrap`, and is measurably wrong: against the table oracle it produced one
/// 47-character row where legacy's composed screen has rows of 30 and 17.
/// The band uses Ink's ANSI wrapper; table cells use [`TableCell::wrap`].
///
/// A row's LEADING indent (the gap before its first token) is CONTENT, not a
/// separator, and is kept. Legacy proves it: `applyMarkdown` only `.trim()`s the
/// whole block's edges (`markdown.ts:29,47`), so an INTERIOR line's leading
/// spaces reach Ink verbatim, and Ink renders each `\n`-hard-wrapped line where
/// it starts. Measured by `tests/tty_leadprobe.ts`: `line one\n  line two` →
/// `  line two` (prose), `x \`y\`\n\`\`\`\n  a\n    b\n\`\`\`` → `  a` / `    b`
/// (code). Only the component's own single-line `Ansi`/quickmessage `.trim()`
/// drops a block's FIRST line's edge (`leading_indent_only` → `first line here`),
/// which `styled_rows` already applies per block, so it never reaches here as a
/// leading gap. Continuations of a row that WRAPS still start flush (probe
/// `long_indent_after_text`: a too-long indented line opens with its indent and
/// wraps its tail to column 0) — `wrapAnsi`'s `trim: false` rule.
pub(crate) fn wrap_styled(spans: &[Span<'static>], room: usize) -> Vec<Vec<Span<'static>>> {
    if room == 0 || spans.iter().all(|span| span.content.is_empty()) {
        return Vec::new();
    }
    // A span is the renderer's own style carrier; escape bytes in its content
    // are model/tool text, not formatting. Remove them before the ANSI bridge
    // below sees them, otherwise an OSC/CSI sequence would be re-interpreted as
    // styling or measured as visible columns.
    let spans = strip_ansi_spans(spans);
    if spans.iter().all(|span| span.content.is_empty()) {
        return Vec::new();
    }
    // Legacy Ink measures and breaks the *ANSI* string: `render-node-to-output`
    // turns each styled run into SGR-decorated text, then `wrap-text.ts` calls
    // `wrapAnsi(text, width, { trim: false, hard: true })` (Bun 1.4.0's native
    // implementation). Encoding the spans and replaying the oracle-pinned
    // wrapper is what makes the row breaks match, including trim:false's
    // separator-only rows, which the previous hand-rolled packer dropped.
    let ansi = spans_to_ansi(&spans);
    ansi_to_rows(&super::wrap::wrap(&ansi, room))
}

/// Chalk-shaped ANSI for a span list: one escape per attribute, so Bun's
/// single-code style tracker can close and reopen the active code at a break.
fn spans_to_ansi(spans: &[Span<'static>]) -> String {
    let mut out = String::new();
    for span in spans {
        let codes = super::ink::style_codes(super::colour::LEVEL_TRUECOLOR, span.style);
        for code in &codes {
            out.push_str(&code.code);
        }
        out.push_str(span.content.as_ref());
        for code in codes.iter().rev() {
            out.push_str(&code.end_code);
        }
    }
    out
}

/// Parse the wrapped ANSI text back into styled rows.
fn ansi_to_rows(text: &str) -> Vec<Vec<Span<'static>>> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut rows = Vec::new();
    for line in text.split('\n') {
        // Ink's screen trims trailing blanks per row (`line.trimEnd()` in
        // `log-update.ts`), but the row itself still exists: a trim:false
        // separator row becomes a blank row and keeps the break accounting.
        let line = line.trim_end();
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut run = String::new();
        let mut style = Style::default();
        let mut run_style = style;
        let mut chars = line.chars().peekable();
        while let Some(character) = chars.next() {
            if character == '\u{1b}' {
                flush_span(&mut spans, &mut run, run_style);
                if chars.peek() == Some(&'[') {
                    chars.next();
                    let mut body = String::new();
                    for next in chars.by_ref() {
                        if next == 'm' {
                            break;
                        }
                        body.push(next);
                    }
                    let params: Vec<i32> = body
                        .split(';')
                        .filter_map(|part| part.parse::<i32>().ok())
                        .collect();
                    apply_sgr(&mut style, &params);
                } else {
                    chars.next();
                }
                run_style = style;
                continue;
            }
            if style != run_style {
                flush_span(&mut spans, &mut run, run_style);
                run_style = style;
            }
            run.push(character);
        }
        flush_span(&mut spans, &mut run, run_style);
        rows.push(spans);
    }
    rows
}

fn flush_span(spans: &mut Vec<Span<'static>>, run: &mut String, style: Style) {
    if !run.is_empty() {
        spans.push(Span::styled(std::mem::take(run), style));
    }
}

fn apply_sgr(style: &mut Style, params: &[i32]) {
    let mut index = 0usize;
    while index < params.len() {
        let code = params[index];
        match code {
            0 => *style = Style::default(),
            1 => style.add_modifier.insert(Modifier::BOLD),
            2 => style.add_modifier.insert(Modifier::DIM),
            3 => style.add_modifier.insert(Modifier::ITALIC),
            4 => style.add_modifier.insert(Modifier::UNDERLINED),
            7 => style.add_modifier.insert(Modifier::REVERSED),
            9 => style.add_modifier.insert(Modifier::CROSSED_OUT),
            22 => {
                style.add_modifier.remove(Modifier::BOLD | Modifier::DIM);
            }
            23 => style.add_modifier.remove(Modifier::ITALIC),
            24 => style.add_modifier.remove(Modifier::UNDERLINED),
            27 => style.add_modifier.remove(Modifier::REVERSED),
            29 => style.add_modifier.remove(Modifier::CROSSED_OUT),
            30..=37 => style.fg = Some(named_colour(code - 30, false)),
            39 => style.fg = None,
            40..=47 => style.bg = Some(named_colour(code - 40, false)),
            49 => style.bg = None,
            90..=97 => style.fg = Some(named_colour(code - 90, true)),
            100..=107 => style.bg = Some(named_colour(code - 100, true)),
            38 | 48 => {
                let background = code == 48;
                match params.get(index + 1).copied() {
                    Some(5) => {
                        if let Some(value) = params.get(index + 2).copied() {
                            let colour = Color::Indexed(value.clamp(0, 255) as u8);
                            if background {
                                style.bg = Some(colour);
                            } else {
                                style.fg = Some(colour);
                            }
                            index += 2;
                        }
                    }
                    Some(2) => {
                        if let (Some(red), Some(green), Some(blue)) = (
                            params.get(index + 2).copied(),
                            params.get(index + 3).copied(),
                            params.get(index + 4).copied(),
                        ) {
                            let colour = Color::Rgb(
                                red.clamp(0, 255) as u8,
                                green.clamp(0, 255) as u8,
                                blue.clamp(0, 255) as u8,
                            );
                            if background {
                                style.bg = Some(colour);
                            } else {
                                style.fg = Some(colour);
                            }
                            index += 4;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        index += 1;
    }
}

fn named_colour(index: i32, bright: bool) -> Color {
    let base = match index {
        0 => Color::Black,
        1 => Color::Red,
        2 => Color::Green,
        3 => Color::Yellow,
        4 => Color::Blue,
        5 => Color::Magenta,
        6 => Color::Cyan,
        _ => Color::Gray,
    };
    if !bright {
        return base;
    }
    match base {
        Color::Black => Color::DarkGray,
        Color::Red => Color::LightRed,
        Color::Green => Color::LightGreen,
        Color::Yellow => Color::LightYellow,
        Color::Blue => Color::LightBlue,
        Color::Magenta => Color::LightMagenta,
        Color::Cyan => Color::LightCyan,
        _ => Color::White,
    }
}

fn spans_from_flat(flat: &[(char, Style)], runs: &[(usize, usize)]) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (from, to) in runs {
        for (character, style) in &flat[*from..*to] {
            match spans.last_mut() {
                Some(last) if last.style == *style => {
                    last.content.to_mut().push(*character);
                }
                _ => spans.push(Span::styled(character.to_string(), *style)),
            }
        }
    }
    spans
}

// ---------------------------------------------------------------------------
// The live band's styled row type
// ---------------------------------------------------------------------------
//
// `LiveBand` in `tty.rs` renders a streamed answer as plain `String` rows:
// `styled_text_rows` (`tty.rs:9857`) wraps with `wrap_band_text`
// (`tty.rs:10569`), whose width measure is `band_width` (`tty.rs:10556`) =
// `Span::raw(text).width()`. That measure is unicode-width over the WHOLE
// string, so SGR bytes spliced into it are COUNTED — `ESC` is 0 columns but the
// `[1m` tail is 3. A styled answer fed to it therefore measures wider than it
// draws, wraps earlier, and returns MORE rows for the same content; `erase`
// (`tty.rs:10095`) walks back `self.visible = painted.len()` rows, so the extra
// row is scrollback the next paint eats.
//
// The fix is not "pass styled text to `wrap_band_text`" — it is wrap FIRST, on
// the plain characters, then attach styles to the already-wrapped rows. That is
// what [`wrap_styled`] does (it flattens to `(char, Style)` and measures with
// [`char_width`], never over a string), and what the two entry points below
// expose to `tty.rs`. Both guarantee the invariant the band's erase accounting
// depends on:
//
// > every returned row's total display width is `<= room`
//
// measured with `Span::width`, the same cell maths `band_width` uses — so a row
// this returns is a row the terminal does not soft-wrap.

/// A band row's body, styled. The band's `BandRow` cannot hold this today (its
/// `text` is a `String`); this is the type it would grow.
///
/// Kept as a plain `Vec` alias rather than a newtype so the eventual `BandRow`
/// change is `text: String` → `body: BandBody` with no wrapper churn in the
/// paint loops.
///
/// The `dead_code` allowance below is the delivered-but-unapplied window the
/// wiring diff in `NOTES.md` closes: `tty.rs` is out of this lane's write set,
/// so until that diff lands nothing outside the tests calls these functions.
#[allow(dead_code)]
pub(crate) type BandBody = Vec<Span<'static>>;

/// Wrap plain text into band rows: the drop-in replacement for
/// `wrap_band_text` (`tty.rs:10569`), returning styles instead of a flat string.
///
/// Every rule of `wrap_band_text` is reproduced — including its placement of an
/// over-long word — so swapping the callee does not move the row count for
/// plain text (pinned by `band_styled_rows_keeps_the_plain_row_count`):
///
/// - `room` is floored at 2, exactly as `wrap_band_text` does;
/// - all-blank text yields no rows;
/// - `\t` expands to four spaces and `\r` is dropped, the band's own rule (not
///   the table path's [`TAB_SIZE`]);
/// - one paragraph per `\n`; a blank paragraph earns one empty row;
/// - words split on `' '`, empty words dropped, so runs of spaces collapse to
///   one and a new row never starts with whitespace;
/// - a word wider than `room` first flushes the current line, then is cut at
///   the column boundary — never emitted overflowing, which is what keeps the
///   erase count right.
///
/// It does NOT lex markdown: the input is one plain paragraph run, styled
/// uniformly with `base`. A caller that has already lexed passes the
/// [`StyledRow`]s to [`band_styled_rows_from`].
#[allow(dead_code)]
pub(crate) fn band_styled_rows(text: &str, room: usize) -> Vec<BandBody> {
    band_styled_rows_with(text, room, Style::default())
}

/// [`band_styled_rows`] with a base style for the whole body — a thinking
/// answer's dim voice, for instance.
#[allow(dead_code)]
pub(crate) fn band_styled_rows_with(text: &str, room: usize, base: Style) -> Vec<BandBody> {
    let room = room.max(2);
    let normalized = text.replace('\t', "    ").replace('\r', "");
    if normalized.trim().is_empty() {
        return Vec::new();
    }
    // An answer is model output, and a model can emit a literal escape
    // sequence. `char_width` (like `band_width`) gives `ESC` zero columns but
    // gives the `[1m` tail one column each, so an unstripped row would measure
    // three cells wider than it draws — the exact failure this module exists to
    // avoid, arriving through the front door. Stripping here is what makes the
    // width invariant true for ARBITRARY input rather than only for text this
    // port styled itself.
    let mut rows: Vec<BandBody> = Vec::new();
    for paragraph in normalized.split('\n') {
        let paragraph: String = strip_ansi_chars(paragraph.chars().map(|c| (c, base)).collect())
            .into_iter()
            .map(|(c, _)| c)
            .collect();
        if paragraph.trim().is_empty() {
            // A blank line inside a non-blank answer is structure (it separates
            // paragraphs), so it earns a row of its own — `wrap_band_text`'s
            // rule, and what keeps the row count identical.
            rows.push(Vec::new());
            continue;
        }
        // The row under construction, as styled characters, plus its running
        // visible width. `wrap_band_text` tracks the same two things; they are
        // per-character here only because the output carries styles.
        let mut line: Vec<StyledChar> = Vec::new();
        let mut line_width = 0usize;
        for word in paragraph.split(' ').filter(|word| !word.is_empty()) {
            let chars: Vec<StyledChar> = word.chars().map(|c| (c, base)).collect();
            let word_width = styled_width(&chars);
            if word_width > room {
                flush_band_styled_line(&mut line, &mut line_width, &mut rows);
                // `cut_to_columns`'s rule, on characters rather than a string:
                // a piece is pushed even when it does not fit a fresh row, so a
                // character wider than the room still lands (the 2-column floor
                // under an unrepresentable one; matching `cut_to_columns`, which
                // pushes the character regardless).
                for piece in cut_chars_to_columns(&chars, room) {
                    let piece_width = styled_width(&piece);
                    if line_width + piece_width > room && !line.is_empty() {
                        flush_band_styled_line(&mut line, &mut line_width, &mut rows);
                    }
                    line.extend_from_slice(&piece);
                    line_width += piece_width;
                }
                continue;
            }
            if line.is_empty() {
                line.extend_from_slice(&chars);
                line_width = word_width;
            } else if line_width + 1 + word_width <= room {
                line.push((' ', base));
                line.extend_from_slice(&chars);
                line_width += 1 + word_width;
            } else {
                flush_band_styled_line(&mut line, &mut line_width, &mut rows);
                line.extend_from_slice(&chars);
                line_width = word_width;
            }
        }
        flush_band_styled_line(&mut line, &mut line_width, &mut rows);
    }
    rows
}

/// [`flush_band_line`](tty.rs) over styled characters: push the row built so
/// far, if any. An empty row would only ever come from blank words, which the
/// tokeniser already drops, so an empty buffer means nothing to flush.
#[allow(dead_code)]
fn flush_band_styled_line(
    line: &mut Vec<StyledChar>,
    line_width: &mut usize,
    rows: &mut Vec<BandBody>,
) {
    if !line.is_empty() {
        rows.push(styled_spans(line));
        line.clear();
    }
    *line_width = 0;
}

/// [`cut_to_columns`](tty.rs) over styled characters: split a run into
/// consecutive pieces of at most `room` display columns.
#[allow(dead_code)]
fn cut_chars_to_columns(chars: &[StyledChar], room: usize) -> Vec<Vec<StyledChar>> {
    let mut pieces: Vec<Vec<StyledChar>> = Vec::new();
    let mut piece: Vec<StyledChar> = Vec::new();
    let mut width = 0usize;
    for (character, style) in chars {
        let ch_width = char_width(*character);
        if !piece.is_empty() && width + ch_width > room {
            pieces.push(std::mem::take(&mut piece));
            width = 0;
        }
        piece.push((*character, *style));
        width += ch_width;
    }
    if !piece.is_empty() {
        pieces.push(piece);
    }
    pieces
}

/// Wrap already-lexed markdown rows into band rows, preserving every span's
/// style. This is the path `styled_text_rows` (`tty.rs:9857`) would take once
/// the band is ready to render styled answers.
///
/// `limiter` is a per-ROW width budget, mirroring the way the transcript's
/// `styled_markdown_rows` (`tty.rs:7252`) reserves room for its gutter and
/// block chrome: the first line a wrapped row lands on may have less body room
/// than its continuations. `None` means the whole `room` is available. The
/// limiter can only SHRINK a row's budget (it is clamped to `room`), so the
/// erase invariant still holds.
///
/// A row whose spans are empty (a paragraph gap) comes back as one empty row,
/// matching what [`styled_rows`] treats as a blank line. The one thing this
/// does NOT reproduce from `wrap_band_text` is the space-collapse and the
/// long-word placement: markdown's own wrap is `wrap_styled`, whose `trim:
/// false` rule keeps a separator and fills the current row's remainder.
#[allow(dead_code)]
pub(crate) fn band_styled_rows_from(
    rows: &[StyledRow],
    room: usize,
    limiter: Option<&dyn Fn(usize) -> usize>,
) -> Vec<BandBody> {
    let room = room.max(2);
    let mut out: Vec<BandBody> = Vec::new();
    for row in rows {
        if row.spans.is_empty() {
            out.push(Vec::new());
            continue;
        }
        // Same defence as [`band_styled_rows_with`]: an already-lexed row still
        // carries whatever characters the source had, and an escape sequence in
        // it would be measured as visible columns.
        let cleaned: Vec<Span<'static>> = strip_ansi_spans(&row.spans);
        let budget = limiter.map_or(room, |limit| limit(room)).clamp(2, room);
        out.extend(wrap_styled(&cleaned, budget));
    }
    out
}

/// Remove terminal control sequences from a styled run, keeping each surviving
/// character's style.
///
/// Only the sequences `Span::width` would otherwise mis-measure matter, but
/// stripping the whole escape family is simpler and matches
/// `tty::strip_ansi_sequences` (`tty.rs:8644`) in intent. `ESC` alone (a bare
/// 0x1B with no sequence) is dropped too: it draws nothing. This covers CSI,
/// OSC, DCS/SOS/PM/APC string controls (both 7-bit `ESC …` and 8-bit C1 forms),
/// and their `BEL`/`ST` terminators.
fn strip_ansi_chars(flat: Vec<StyledChar>) -> Vec<StyledChar> {
    let mut out: Vec<StyledChar> = Vec::with_capacity(flat.len());
    let mut index = 0usize;
    while index < flat.len() {
        let (character, style) = flat[index];
        match character {
            '\u{1b}' => {
                index += 1;
                match flat.get(index).map(|(c, _)| *c) {
                    // CSI: `ESC [ params… final` where final is 0x40..=0x7E.
                    Some('[') => {
                        index += 1;
                        skip_csi_chars(&flat, &mut index);
                    }
                    // OSC: `ESC ] … BEL` or `… ESC \`.
                    Some(']') => {
                        index += 1;
                        skip_string_control_chars(&flat, &mut index);
                    }
                    // DCS, SOS, PM and APC are string controls too.
                    Some('P' | 'X' | '^' | '_') => {
                        index += 1;
                        skip_string_control_chars(&flat, &mut index);
                    }
                    // Any other two-character escape: drop the introducer's partner.
                    Some('\n' | '\t') => {}
                    Some(_) => index += 1,
                    None => {}
                }
            }
            // 8-bit C1 controls with a 7-bit CSI/OSC/string-control equivalent.
            '\u{9b}' => {
                index += 1;
                skip_csi_chars(&flat, &mut index);
            }
            '\u{9d}' => {
                index += 1;
                skip_string_control_chars(&flat, &mut index);
            }
            '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => {
                index += 1;
                skip_string_control_chars(&flat, &mut index);
            }
            // Keep layout whitespace; drop every other C0/C1 control.
            '\n' | '\t' => {
                out.push((character, style));
                index += 1;
            }
            character if character.is_control() => index += 1,
            _ => {
                out.push((character, style));
                index += 1;
            }
        }
    }
    out
}

fn skip_csi_chars(flat: &[StyledChar], index: &mut usize) {
    while *index < flat.len() {
        let (character, _) = flat[*index];
        if ('\u{20}'..='\u{3f}').contains(&character) {
            *index += 1;
            continue;
        }
        if ('\u{40}'..='\u{7e}').contains(&character) {
            *index += 1;
            break;
        }
        break;
    }
}

fn skip_string_control_chars(flat: &[StyledChar], index: &mut usize) {
    while *index < flat.len() {
        let (character, _) = flat[*index];
        *index += 1;
        if character == '\u{7}' {
            break;
        }
        if character == '\u{1b}' && flat.get(*index).map(|(c, _)| *c) == Some('\\') {
            *index += 1;
            break;
        }
    }
}

/// [`strip_ansi_chars`] over spans, re-grouping runs that share a style.
fn strip_ansi_spans(spans: &[Span<'static>]) -> Vec<Span<'static>> {
    let cleaned = strip_ansi_chars(flatten_spans(spans));
    spans_from_flat(&cleaned, &[(0, cleaned.len())])
}

/// Sanitize model/tool text before it reaches the Markdown scanner.
///
/// The transcript's `display_text` already strips terminal sequences, but
/// `markdown::styled_rows`, direct table parsing and `file_code_line` are also
/// callable on raw tool output. Keeping this at the renderer boundary means an
/// escape cannot become a styled span, a table-width character, or a fence
/// delimiter merely because a caller skipped the UI pre-pass.
fn sanitize_markdown_text(text: &str) -> std::borrow::Cow<'_, str> {
    if !text
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        return std::borrow::Cow::Borrowed(text);
    }
    let flat: Vec<StyledChar> = text
        .chars()
        .map(|character| (character, Style::default()))
        .collect();
    let cleaned: String = strip_ansi_chars(flat)
        .into_iter()
        .map(|(character, _)| character)
        .collect();
    std::borrow::Cow::Owned(cleaned)
}

// ---------------------------------------------------------------------------
// Tables — the port of `src/components/MarkdownTable.tsx`
// ---------------------------------------------------------------------------

/// `SAFETY_MARGIN` (`src/components/MarkdownTable.tsx:15`): subtracted from the
/// terminal width once when sizing columns (`:128`) and again in the
/// post-layout check that falls back to the vertical format (`:315`).
const TABLE_SAFETY_MARGIN: usize = 4;

/// `MIN_COLUMN_WIDTH` (`MarkdownTable.tsx:18`).
const MIN_COLUMN_WIDTH: usize = 3;

/// `MAX_ROW_LINES` (`:25`): a table whose tallest wrapped row would exceed this
/// renders in the vertical key-value format instead of a grid (`:184`).
const TABLE_MAX_ROW_LINES: usize = 4;

/// Default table width for [`styled_rows`] when no viewport is available.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const TABLE_ASSUMED_TERMINAL_WIDTH: usize = 80;

/// `renderBorderLine` (`:227-231`): `(left, mid, cross, right)` per border kind.
const BORDER_TOP: (char, char, char, char) = ('\u{250c}', '\u{2500}', '\u{252c}', '\u{2510}');
const BORDER_MIDDLE: (char, char, char, char) = ('\u{251c}', '\u{2500}', '\u{253c}', '\u{2524}');
const BORDER_BOTTOM: (char, char, char, char) = ('\u{2514}', '\u{2500}', '\u{2534}', '\u{2518}');

/// The vertical cell border `renderRowLines` starts every row with (`:209`) and
/// closes every cell with (`:218`).
const CELL_BORDER: char = '\u{2502}';

/// The rule `renderVerticalFormat` separates data rows with (`:245`).
const VERTICAL_SEPARATOR: char = '\u{2500}';

/// One `mrow` of a table's `align` (`:217`, `token.align?.[colIndex] ?? 'left'`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableAlign {
    Left,
    Center,
    Right,
}

/// The facts of marked's `table` token that `MarkdownTable` reads: the header
/// cell sources, the per-column alignment, and the data rows — each already
/// padded or truncated to the header's cell count, which is what marked's
/// `splitCells(row, header.length)` does (`MarkdownTable.tsx:111` reads
/// `row[colIndex]?.tokens` and treats a missing cell as empty).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TableToken {
    pub header: Vec<String>,
    pub align: Vec<Option<TableAlign>>,
    pub rows: Vec<Vec<String>>,
}

/// marked's `splitCells` helper: every *unescaped* `|` becomes a two-character
/// ` |`, the line then splits on `" |"`, a blank first/last chunk is dropped,
/// and each remaining chunk is trimmed and `\|` unescaped. With `count` (a data
/// row) the result is truncated to, or padded with `""` up to, the header's
/// cell count.
fn split_cells(line: &str, count: Option<usize>) -> Vec<String> {
    let characters: Vec<char> = line.chars().collect();
    let mut text = String::with_capacity(line.len() + 8);
    for (index, character) in characters.iter().enumerate() {
        if *character == '|' {
            let backslashes = characters[..index]
                .iter()
                .rev()
                .take_while(|previous| **previous == '\\')
                .count();
            text.push_str(if backslashes % 2 == 1 { "|" } else { " |" });
        } else {
            text.push(*character);
        }
    }
    let mut cells: Vec<&str> = text.split(" |").collect();
    if cells.first().is_some_and(|cell| cell.trim().is_empty()) {
        cells.remove(0);
    }
    if cells.last().is_some_and(|cell| cell.trim().is_empty()) {
        cells.pop();
    }
    if let Some(count) = count {
        if cells.len() > count {
            cells.truncate(count);
        }
        while cells.len() < count {
            cells.push("");
        }
    }
    cells
        .into_iter()
        .map(|cell| cell.trim().replace("\\|", "|"))
        .collect()
}

/// One delimiter cell. A valid cell is a run of dashes with an optional colon on
/// either end — `-+`, `:-+`, `-+:`, `:-+:` — which is exactly the union of the
/// three tests marked runs (`^ *-+: *$`, `^ *:-+: *$`, `^ *:-+ *$`, in that
/// order). Returns the alignment the cell asks for, `None` for a plain dash
/// run, and `None` as an outer `Option` when the cell is not a delimiter cell at
/// all — the whole table is then refused, which is why `:` and `-:-` are not
/// tables (probe `.tmp-a1-probe/delim-gate2.ts`: `a\n:\nb` and `a\n-:-\nb` are
/// both paragraphs).
fn delimiter_cell(cell: &str) -> Option<Option<TableAlign>> {
    let trimmed = cell.trim();
    let body = trimmed.strip_suffix(':').unwrap_or(trimmed);
    let leading = body.starts_with(':');
    let dashes = if leading { &body[1..] } else { body };
    if dashes.is_empty() || !dashes.chars().all(|character| character == '-') {
        return None;
    }
    Some(match (leading, trimmed.ends_with(':')) {
        (true, true) => Some(TableAlign::Center),
        (false, true) => Some(TableAlign::Right),
        (true, false) => Some(TableAlign::Left),
        (false, false) => None,
    })
}

/// marked's delimiter-row parse, as far as a table token's `align` depends on
/// it. The delimiter line may hold only `-`, `:`, `|` and spaces, it must
/// mention a `|` or a `:` — a dash-only underline is an lheading or a paragraph,
/// never a table, even at four columns of indent (probes 1 and 2:
/// `a\n---\nb`, `   a\n   ---\n   b`, `a\n    ---\nb` and `| a |\n---\n| 1 |`
/// hold no table token) — and every cell must be a [`delimiter_cell`]. The
/// cell list comes from the same `splitCells` the header uses, and its length
/// is the column count the header must match (`if (headers.length !==
/// aligns.length) return`).
fn parse_delimiter(line: &str) -> Option<Vec<Option<TableAlign>>> {
    if line
        .chars()
        .take_while(|character| character.is_whitespace())
        .any(|character| character != ' ')
    {
        // ` *` matches spaces only; a tab can never be consumed.
        return None;
    }
    let rest = line.trim_start_matches(' ');
    let rest = rest.strip_prefix('|').unwrap_or(rest);
    if rest.is_empty()
        || !rest
            .chars()
            .all(|character| matches!(character, '-' | ':' | '|' | ' '))
        || !rest.contains(['|', ':'])
    {
        return None;
    }
    let cells = split_cells(line, None);
    if cells.is_empty() {
        return None;
    }
    cells.iter().map(|cell| delimiter_cell(cell)).collect()
}

/// marked's body-row stoppers: a blank line, an hr, an ATX heading, a
/// blockquote, an indented/tab-indented code line, a fence, a list bullet, or
/// an HTML tag. Every one of these starts its own token instead of extending
/// the table (`MarkdownTable.tsx` never sees them as rows).
fn table_body_stopper(line: &str) -> bool {
    let trimmed = line.trim_start();
    if line.trim().is_empty() {
        return true;
    }
    if is_hr(line) || atx_heading(line).is_some() || fence_marker(line).is_some() {
        return true;
    }
    if trimmed.starts_with('>') || trimmed.starts_with('<') {
        return true;
    }
    // `code`: four columns of indent, or a tab anywhere in the leading run.
    let indent = line.len() - trimmed.len();
    if indent >= 4
        || line
            .chars()
            .take_while(|character| character.is_whitespace())
            .any(|character| character != ' ')
    {
        return true;
    }
    list_item(line).is_some()
}

/// marked's `table` block token, recognised at a block boundary. The header
/// line must be non-blank with fewer than four columns of indent and no leading
/// tab (the `code` and `list` tokenizers are tried first, which the caller's
/// branch order already models), and the following line must be a delimiter row
/// with the same cell count. Returns the token and the index of the first line
/// after it; the blank lines marked folds into the token's `raw` are left for
/// the caller, whose gap handling emits one blank row either way.
pub(crate) fn parse_table(lines: &[&str], start: usize) -> Option<(TableToken, usize)> {
    let header_line = *lines.get(start)?;
    let trimmed = header_line.trim_start();
    let indent = header_line.len() - trimmed.len();
    if trimmed.is_empty()
        || indent >= 4
        || header_line
            .chars()
            .take_while(|character| character.is_whitespace())
            .any(|character| character != ' ')
        || html_block_start(header_line).is_some()
    {
        return None;
    }
    let align = parse_delimiter(*lines.get(start + 1)?)?;
    let header = split_cells(header_line, None);
    if header.len() != align.len() {
        return None;
    }
    let columns = header.len();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut index = start + 2;
    while index < lines.len() {
        if table_body_stopper(lines[index]) {
            break;
        }
        rows.push(split_cells(lines[index], Some(columns)));
        index += 1;
    }
    Some((
        TableToken {
            header,
            align,
            rows,
        },
        index,
    ))
}

/// Flat styled scalars used by the band's character and ANSI helpers.
type StyledChar = (char, Style);

fn flatten_spans(spans: &[Span<'static>]) -> Vec<StyledChar> {
    spans
        .iter()
        .flat_map(|span| {
            let style = span.style;
            span.content
                .chars()
                .map(move |character| (character, style))
        })
        .collect()
}

fn styled_spans(flat: &[StyledChar]) -> Vec<Span<'static>> {
    spans_from_flat(flat, &[(0, flat.len())])
}

/// The band's legacy scalar-by-scalar width; table geometry uses `TableCell`.
fn styled_width(flat: &[StyledChar]) -> usize {
    flat.iter()
        .map(|(character, _)| char_width(*character))
        .sum()
}

fn char_width(character: char) -> usize {
    ratatui::text::Text::from(character.to_string()).width()
}

fn display_width(text: &str) -> usize {
    ratatui::text::Text::from(text.to_string()).width()
}

/// The plain (escape-free) text of a styled run — this port carries no escape
/// bytes, so the concatenated span contents ARE the string `stripAnsi` hands
/// `getMinWidth`/`getIdealWidth`/`padAligned`'s width argument.
fn plain_text(spans: &[Span<'static>]) -> String {
    spans.iter().map(|span| span.content.as_ref()).collect()
}

/// `padAligned` (`src/utils/markdown.ts:366-381`): the center case rounds its
/// left pad DOWN (`Math.floor`), so an odd remainder leaves the extra column on
/// the right; a null alignment pads right.
fn pad_left(padding: usize, align: Option<TableAlign>) -> usize {
    match align {
        Some(TableAlign::Center) => padding / 2,
        Some(TableAlign::Right) => padding,
        _ => 0,
    }
}

/// `expandTabs` (`node_modules/wrap-ansi/index.js:321-342`): each tab becomes
/// `TAB_SIZE - (visible % TAB_SIZE)` spaces, measured from the line start.
const TAB_SIZE: usize = 8;

/// `MarkdownTable`'s column sizing (`:108-156`) plus the hard-wrap flag: the
/// ideal widths when they fit, else each column keeps its longest-word minimum
/// and the remaining room is shared out by overflow share, else every column is
/// scaled down proportionally and words may break. The two divisions are
/// floating point in legacy (`:147`, `:154`), so they are floating point here:
/// integer arithmetic rounds differently whenever the product lands a hair
/// under an integer, which would move a column by a whole character.
fn column_widths(
    min: &[usize],
    ideal: &[usize],
    columns: usize,
    terminal_width: usize,
) -> (Vec<usize>, bool) {
    let border_overhead = 1 + columns * 3;
    let available = terminal_width
        .saturating_sub(border_overhead)
        .saturating_sub(TABLE_SAFETY_MARGIN)
        .max(columns * MIN_COLUMN_WIDTH);
    let total_min: usize = min.iter().sum();
    let total_ideal: usize = ideal.iter().sum();
    if total_ideal <= available {
        return (ideal.to_vec(), false);
    }
    if total_min <= available {
        let extra_space = available - total_min;
        let overflows: Vec<usize> = ideal
            .iter()
            .zip(min)
            .map(|(ideal, min)| ideal - min)
            .collect();
        let total_overflow: usize = overflows.iter().sum();
        let widths = min
            .iter()
            .zip(overflows.iter())
            .map(|(min, overflow)| {
                if total_overflow == 0 {
                    *min
                } else {
                    min + ((*overflow as f64 / total_overflow as f64) * extra_space as f64).floor()
                        as usize
                }
            })
            .collect();
        return (widths, false);
    }
    let scale = available as f64 / total_min as f64;
    let widths = min
        .iter()
        .map(|min| ((*min as f64 * scale).floor() as usize).max(MIN_COLUMN_WIDTH))
        .collect();
    (widths, true)
}

/// `renderBorderLine` (`:226-238`).
fn render_border_line(widths: &[usize], kind: (char, char, char, char)) -> String {
    let (left, mid, cross, right) = kind;
    let mut line = String::new();
    line.push(left);
    for (index, width) in widths.iter().enumerate() {
        for _ in 0..width + 2 {
            line.push(mid);
        }
        line.push(if index + 1 < widths.len() {
            cross
        } else {
            right
        });
    }
    line
}

/// `renderRowLines` (`:188-223`): wrap every cell to its column, stack the row
/// to its tallest cell with each shorter cell centred vertically
/// (`Math.floor((maxLines - lines) / 2)`, `:204`), and lay each line out as
/// `│ <padded> │<padded> │`. Headers are always centred (`:217`); data follows
/// the column's alignment, defaulting to left.
fn render_row_lines(
    wrapped: Vec<Vec<CellLine>>,
    widths: &[usize],
    align: &[Option<TableAlign>],
    is_header: bool,
) -> Vec<Vec<Span<'static>>> {
    let tallest = wrapped.iter().map(Vec::len).max().unwrap_or(1);
    let mut cells: Vec<_> = wrapped
        .into_iter()
        .map(|lines| ((tallest - lines.len()) / 2, lines.into_iter()))
        .collect();
    let mut result: Vec<Vec<Span<'static>>> = Vec::new();
    for line_index in 0..tallest {
        let mut line: Vec<Span<'static>> = vec![Span::raw(CELL_BORDER.to_string())];
        for (column, (offset, lines)) in cells.iter_mut().enumerate() {
            let content = if line_index >= *offset {
                lines.next().unwrap_or_default()
            } else {
                CellLine::default()
            };
            let width = widths[column];
            let alignment = if is_header {
                Some(TableAlign::Center)
            } else {
                align.get(column).copied().flatten()
            };
            let padding = width.saturating_sub(content.width);
            let left = pad_left(padding, alignment);
            line.push(Span::raw(" "));
            if left > 0 {
                line.push(Span::raw(" ".repeat(left)));
            }
            line.extend(content.spans.into_iter().map(|mut span| {
                if is_header {
                    span.style = span.style.add_modifier(Modifier::BOLD);
                }
                span
            }));
            if padding > left {
                line.push(Span::raw(" ".repeat(padding - left)));
            }
            line.push(Span::raw(format!(" {CELL_BORDER}")));
        }
        result.push(line);
    }
    result
}

/// `renderVerticalFormat` (`:241-288`): each data row becomes one
/// `label: value` run per cell, rows separated by a `min(terminal - 1, 40)`
/// rule, and a value that overflows its first line re-wraps to the wider
/// continuation width behind a two-space indent.
fn render_vertical_format(
    header: &[TableCell],
    cells: &[Vec<TableCell>],
    terminal_width: usize,
) -> Vec<Vec<Span<'static>>> {
    let separator_width = terminal_width.saturating_sub(1).min(40);
    let separator: String = std::iter::repeat_n(VERTICAL_SEPARATOR, separator_width).collect();
    let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
    for (row_index, row) in cells.iter().enumerate() {
        if row_index > 0 {
            lines.push(vec![Span::raw(separator.clone())]);
        }
        for (column, cell) in row.iter().enumerate() {
            let label = if header[column].text.is_empty() {
                format!("Column {}", column + 1)
            } else {
                header[column].text.clone()
            };
            let first_line_width = terminal_width.saturating_sub(Span::raw(&label).width() + 3);
            let subsequent_width = terminal_width.saturating_sub(3);
            let value = cell.collapsed();
            let mut first_pass = value.wrap(first_line_width.max(10), false).into_iter();
            let mut line = vec![
                Span::styled(
                    format!("{label}:"),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(" "),
            ];
            line.extend(first_pass.next().unwrap().spans);
            lines.push(line);
            if !first_pass.as_slice().is_empty() && subsequent_width > first_line_width {
                let joined = TableCell::rejoin_trimmed(first_pass.as_slice());
                first_pass = joined.wrap(subsequent_width, false).into_iter();
            }
            for continuation in first_pass {
                if continuation
                    .spans
                    .iter()
                    .all(|span| span.content.trim().is_empty())
                {
                    continue;
                }
                let mut line = vec![Span::raw("  ")];
                line.extend(continuation.spans);
                lines.push(line);
            }
        }
    }
    lines
}

/// `MarkdownTable`'s whole decision (`:106-320`) for one table token at one
/// terminal width: the grid lines, or the vertical key-value lines when a row
/// would wrap past `MAX_ROW_LINES` (`:184`) or the finished grid still reaches
/// within `SAFETY_MARGIN` of the edge (`:315`).
pub(crate) fn table_lines(token: &TableToken, terminal_width: usize) -> Vec<Vec<Span<'static>>> {
    let columns = token.header.len();
    if columns == 0 {
        return Vec::new();
    }
    let cells: Vec<Vec<TableCell>> = std::iter::once(&token.header)
        .chain(&token.rows)
        .map(|row| {
            (0..columns)
                .map(|col| TableCell::new(&style_inline(row.get(col).map_or("", String::as_str))))
                .collect()
        })
        .collect();
    let mut min = vec![MIN_COLUMN_WIDTH; columns];
    let mut ideal = vec![MIN_COLUMN_WIDTH; columns];
    for row in &cells {
        for (column, cell) in row.iter().enumerate() {
            min[column] = min[column].max(cell.min);
            ideal[column] = ideal[column].max(cell.ideal);
        }
    }
    let (widths, hard) = column_widths(&min, &ideal, columns, terminal_width);
    let vertical = || render_vertical_format(&cells[0], &cells[1..], terminal_width);
    let mut lines = vec![vec![Span::raw(render_border_line(&widths, BORDER_TOP))]];
    for (index, row) in cells.iter().enumerate() {
        let wrapped: Vec<_> = row
            .iter()
            .zip(&widths)
            .map(|(cell, &w)| cell.wrap(w, hard))
            .collect();
        if wrapped
            .iter()
            .any(|lines| lines.len() > TABLE_MAX_ROW_LINES)
        {
            return vertical();
        }
        lines.extend(render_row_lines(wrapped, &widths, &token.align, index == 0));
        if index == 0 || index + 1 < cells.len() {
            lines.push(vec![Span::raw(render_border_line(&widths, BORDER_MIDDLE))]);
        }
    }
    lines.push(vec![Span::raw(render_border_line(&widths, BORDER_BOTTOM))]);
    let budget = terminal_width.saturating_sub(TABLE_SAFETY_MARGIN);
    if lines
        .iter()
        .any(|line| line.iter().map(Span::width).sum::<usize>() > budget)
    {
        return vertical();
    }
    lines
}

/// The grid rows for one table token, as transcript rows. `Block::Plain` because
/// `tty.rs`'s match over `Block` is exhaustive and a table row carries no chrome
/// of its own — the borders are the row's own text.
fn table_rows(token: &TableToken, terminal_width: usize) -> Vec<StyledRow> {
    table_lines(token, terminal_width)
        .into_iter()
        .map(|spans| StyledRow {
            block: Block::Plain,
            spans,
        })
        .collect()
}

fn is_blank_row(row: &StyledRow) -> bool {
    row.spans.is_empty() && row.block == Block::Plain
}

/// `formatToken`'s own `table` branch (`markdown.ts:203-257`) — NOT the
/// `<MarkdownTable>` grid that [`table_lines`] ports. Which of the two a table
/// token gets is decided one level up: `Markdown.tsx:143-151` routes only
/// TOP-LEVEL `table` tokens to `<MarkdownTable>`, so a token that `marked`
/// nested inside another block (a blockquote's, a list item's) falls through to
/// this branch instead. Column width is the plain-text maximum over header and
/// every cell, floored at 3; there is no wrapping, no border drawing and no
/// vertical fallback, because this branch never looks at the terminal width.
/// Legacy truth: `tests/golden/markdown_table_oracle2.json` key
/// `md:quote_then_table`, whose rows are `| a   |` / `|-----|` / `| 1   |` behind
/// the quote bar, plus the two-column and alignment shapes pinned by the test
/// `nested_table_columns_use_the_format_token_padding_rule`.
fn format_token_table_lines(token: &TableToken) -> Vec<Vec<Span<'static>>> {
    let columns = token.header.len();
    if columns == 0 {
        return Vec::new();
    }
    let header_cells: Vec<Vec<Span<'static>>> =
        token.header.iter().map(|cell| style_inline(cell)).collect();
    let data_cells: Vec<Vec<Vec<Span<'static>>>> = token
        .rows
        .iter()
        .map(|row| {
            (0..columns)
                .map(|column| {
                    row.get(column)
                        .map_or_else(Vec::new, |cell| style_inline(cell))
                })
                .collect()
        })
        .collect();
    // `columnWidths` (`markdown.ts:206-215`): `stringWidth` of the DISPLAY text
    // (escapes stripped) of each cell, column-max, then `Math.max(…, 3)`.
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            let mut max = display_width(&plain_text(&header_cells[column]));
            for row in &data_cells {
                max = max.max(display_width(&plain_text(&row[column])));
            }
            max.max(3)
        })
        .collect();
    let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
    // Header and each data row: legacy builds `'| '`, then per column
    // `padAligned(cell, width, align) + ' | '`, and `trimEnd()`s the row
    // (`markdown.ts:217-232`, `:244-256`). That `' | '` joiner is what puts
    // exactly one space on each side of every cell — so an interior pipe carries
    // a space before AND after it, and the closing pipe keeps its leading space
    // while losing the trailing one to the trim.
    let row_line = |cells: &[Vec<Span<'static>>]| -> Vec<Span<'static>> {
        let mut line: Vec<Span<'static>> = vec![Span::raw("| ".to_owned())];
        let last = cells.len() - 1;
        for (column, cell) in cells.iter().enumerate() {
            let width = widths[column];
            let padding = width.saturating_sub(display_width(&plain_text(cell)));
            let left = pad_left(padding, token.align.get(column).copied().flatten());
            if left > 0 {
                line.push(Span::raw(" ".repeat(left)));
            }
            line.extend(cell.iter().cloned());
            let right = padding - left;
            if right > 0 {
                line.push(Span::raw(" ".repeat(right)));
            }
            line.push(Span::raw(if column == last {
                " |".to_owned()
            } else {
                " | ".to_owned()
            }));
        }
        line
    };
    lines.push(row_line(&header_cells));
    // Separator: `'|'` then `'-'.repeat(width + 2)` and a `'|'` per column
    // (`:234-242`) — the `+2` is the cell's two spaces, and alignment colons are
    // never shown.
    let mut separator = String::from("|");
    for width in &widths {
        separator.push_str(&"-".repeat(width + 2));
        separator.push('|');
    }
    lines.push(vec![Span::raw(separator)]);
    for row in &data_cells {
        lines.push(row_line(row));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flatten(spans: &[Span<'static>]) -> String {
        spans.iter().map(|span| span.content.as_ref()).collect()
    }

    fn check_cell_grid(md: &str, width: usize, expected: &[&str]) -> Vec<StyledRow> {
        let (token, _) = parse_table(&md.lines().collect::<Vec<_>>(), 0).unwrap();
        let grid = table_lines(&token, width);
        let rows = message_rows(
            md,
            width,
            &super::super::theme::Theme::from_name("dark-ansi"),
        );
        assert_eq!(
            rows.iter().map(|row| &row.spans).collect::<Vec<_>>(),
            grid.iter().collect::<Vec<_>>()
        );
        assert_eq!(
            grid.iter().map(|row| flatten(row)).collect::<Vec<_>>(),
            expected
        );
        for row in &grid {
            assert_eq!(
                row.iter().map(Span::width).sum::<usize>(),
                Span::raw(expected[0]).width()
            );
        }
        rows
    }

    #[test]
    fn table_grapheme_accent_at_the_last_column_inherits_its_base_style() {
        let rows = check_cell_grid(
            "| h |\n|---|\n| abc**e**\u{301}Z |",
            12,
            &[
                "┌──────┐",
                "│  h   │",
                "├──────┤",
                "│ abce\u{301} │",
                "│ Z    │",
                "└──────┘",
            ],
        );
        assert!(
            rows[3]
                .spans
                .iter()
                .any(|s| s.content == "e\u{301}" && s.style.add_modifier.contains(Modifier::BOLD))
        );
        assert!(
            rows[4]
                .spans
                .iter()
                .any(|s| s.content == "Z" && s.style == Style::default())
        );
    }

    #[test]
    fn table_grapheme_zwj_family_fits_at_the_right_edge() {
        let rows = check_cell_grid(
            "| h |\n|---|\n| ab`👨`‍👩‍👧‍👦Z |",
            12,
            &[
                "┌──────┐",
                "│  h   │",
                "├──────┤",
                "│ ab👨‍👩‍👧‍👦 │",
                "│ Z    │",
                "└──────┘",
            ],
        );
        assert!(
            rows[3]
                .spans
                .iter()
                .any(|s| s.content == "👨‍👩‍👧‍👦" && s.style == codespan_style())
        );
    }

    #[test]
    fn table_grapheme_regional_indicator_pair_moves_to_the_next_line_together() {
        check_cell_grid(
            "| h |\n|---|\n| abc🇹🇼Z |",
            12,
            &[
                "┌──────┐",
                "│  h   │",
                "├──────┤",
                "│ abc  │",
                "│ 🇹🇼Z  │",
                "└──────┘",
            ],
        );
    }

    #[test]
    fn table_grapheme_repeated_cells_keep_their_own_padding_and_style() {
        let rows = check_cell_grid(
            "| left | rite |\n|:---|---:|\n| **👨‍👩‍👧‍👦** | `👨‍👩‍👧‍👦` |\n| `👨‍👩‍👧‍👦` | **👨‍👩‍👧‍👦** |",
            40,
            &[
                "┌──────┬──────┐",
                "│ left │ rite │",
                "├──────┼──────┤",
                "│ 👨‍👩‍👧‍👦   │   👨‍👩‍👧‍👦 │",
                "├──────┼──────┤",
                "│ 👨‍👩‍👧‍👦   │   👨‍👩‍👧‍👦 │",
                "└──────┴──────┘",
            ],
        );
        let bold = Style::default().add_modifier(Modifier::BOLD);
        for (index, styles) in [(3, [bold, codespan_style()]), (5, [codespan_style(), bold])] {
            assert_eq!(
                rows[index]
                    .spans
                    .iter()
                    .filter(|s| s.content == "👨‍👩‍👧‍👦")
                    .map(|s| s.style)
                    .collect::<Vec<_>>(),
                styles
            );
        }
    }

    #[test]
    fn table_grapheme_repetitions_in_a_narrow_grid_do_not_force_vertical_layout() {
        check_cell_grid(
            "| a | b |\n|---|---|\n| 👨‍👩‍👧‍👦👨‍👩‍👧‍👦👨‍👩‍👧‍👦 | 🇹🇼🇹🇼🇹🇼 |",
            17,
            &[
                "┌─────┬─────┐",
                "│  a  │  b  │",
                "├─────┼─────┤",
                "│ 👨‍👩‍👧‍👦  │ 🇹🇼  │",
                "│ 👨‍👩‍👧‍👦  │ 🇹🇼  │",
                "│ 👨‍👩‍👧‍👦  │ 🇹🇼  │",
                "└─────┴─────┘",
            ],
        );
    }

    #[test]
    fn table_grapheme_vertical_continuation_keeps_inline_glyphs_and_tab_gap() {
        let rows = message_rows(
            "| long label |\n|---|\n| one    two abc**e**\u{301}\t👨‍👩‍👧‍👦 |",
            12,
            &super::super::theme::Theme::from_name("dark-ansi"),
        );
        assert_eq!(
            rows.iter().map(|r| flatten(&r.spans)).collect::<Vec<_>>(),
            ["long label: one two ", "  abce\u{301} 👨‍👩‍👧‍👦"]
        );
        assert!(
            rows[1]
                .spans
                .iter()
                .any(|s| s.content.starts_with("e\u{301}")
                    && s.style.add_modifier.contains(Modifier::BOLD))
        );
    }

    #[test]
    fn table_grapheme_tab_expands_from_cell_display_columns_before_sizing() {
        check_cell_grid(
            "| h |\n|---|\n| 👨‍👩‍👧‍👦\tZ |\n| 12345678\tZ |",
            40,
            &[
                "┌───────────────────┐",
                "│         h         │",
                "├───────────────────┤",
                "│ 👨‍👩‍👧‍👦      Z         │",
                "├───────────────────┤",
                "│ 12345678        Z │",
                "└───────────────────┘",
            ],
        );
    }

    /// The `{name, width, md}` cases from the oracle driver
    /// (`.tmp-vim-probe/markdown-table-oracle2.ts:144-273`), with its TS string
    /// concatenations already resolved. Kept beside the test rather than read
    /// from the driver so a run needs no TypeScript toolchain; the EXPECTED side
    /// is read from the checked-in baseline, so legacy's values are never
    /// restated here.
    const TABLE_ORACLE_CASES: &[(&str, usize, &str)] = &[
        ("simple_wide", 80, "| a | b |\n|---|---|\n| 1 | 2 |"),
        (
            "align_and_styles",
            80,
            "| tool | notes |\n|:--|:-:|\n| run `cargo test --live` | a\\|b |\n| **bold** cell | plain |",
        ),
        (
            "wrap_in_cell",
            40,
            "| name | description |\n|---|---|\n| alpha | the quick brown fox jumps over the lazy dog again and again |\n| beta | short |",
        ),
        (
            "hard_longword_w30",
            30,
            "| key | value |\n|---|---|\n| a | aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa |\n| b | br bbbbbbbbbbbbbbbbbbbbbbbb |",
        ),
        (
            "hard_longword_w34",
            34,
            "| key | value |\n|---|---|\n| a | aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa |\n| b | br bbbbbbbbbbbbbbbbbbbbbbbb |",
        ),
        (
            "vertical_format_w24",
            24,
            "| key | value |\n|---|---|\n| name | lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore |",
        ),
        (
            "header_center_odd_even",
            80,
            "| ab | cde |\n|---|---|\n| 1 | 2 |",
        ),
        ("empty_cells", 80, "| a | b |\n|---|---|\n|  | x |"),
        (
            "three_rows",
            80,
            "| col1 | col2 |\n|---|---|\n| r1a | r1b |\n| r2a | r2b |\n| r3a | r3b |",
        ),
        (
            "right_align",
            80,
            "| left | right |\n|---|--:|\n| a | 1 |\n| bbb | 22222 |",
        ),
        (
            "multiline_cell_center",
            30,
            "| k | v |\n|---|---|\n| word one two three four five six | z |",
        ),
        (
            "cjk_cells",
            40,
            "| 名称 | desc |\n|---|---|\n| 中文字符 | ascii |",
        ),
        (
            "bold_wrap_run",
            30,
            "| k | v |\n|---|---|\n| a | **bold text here that must wrap across lines** |",
        ),
        (
            "codespan_wrap",
            30,
            "| k | v |\n|---|---|\n| a | x `one two three four five six seven` y |",
        ),
        ("header_only", 40, "| a | b |\n|---|---|"),
        ("single_col", 40, "| a |\n|---|\n| 1 |"),
        ("uneven_more", 40, "| a | b |\n|---|---|\n| 1 | 2 | 3 |"),
        ("uneven_fewer", 40, "| a | b |\n|---|---|\n| 1 |"),
        (
            "link_mailto_image",
            60,
            "| what | value |\n|---|---|\n| link | [t](https://u.example) |\n| mail | [m](mailto:[email protected]) |\n| img | ![a](https://i.png) |",
        ),
        (
            "escape_in_cell",
            40,
            "| k | v |\n|---|---|\n| star | 2 \\* 3 |\n| pipe | x\\|y |",
        ),
        (
            "cell_trailing_spaces",
            40,
            "| a    | b |\n|---|---|\n| 1    | 2 |",
        ),
        ("min_floor_w14", 14, "| aaa | bbb |\n|---|---|\n| 1 | 2 |"),
        ("min_floor_w12", 12, "| aaa | bbb |\n|---|---|\n| 1 | 2 |"),
        (
            "center_odd_pad",
            40,
            "| abcd | e |\n|:-:|:-:|\n| x | 12345 |",
        ),
        (
            "four_rows_w20",
            20,
            "| aa | bb |\n|---|---|\n| one two three four five six seven eight nine ten | x |",
        ),
        (
            "hard_break_inside_bold",
            20,
            "| k | v |\n|---|---|\n| a | **wwwwwwwwwwwwwwwwwwwwwwwwwwwwww** |",
        ),
    ];

    /// Drop SGR sequences. The oracle serialises Screen cells back to ANSI, so
    /// the baseline carries chalk's colour codes; the geometry asserted below is
    /// colour-independent, and the styles themselves are owned by the lexer
    /// paths that `format_token`'s own tests already cover.
    fn strip_ansi(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars();
        while let Some(character) = chars.next() {
            if character == '\u{1b}' {
                // CSI parameter bytes then one final byte; the oracle emits SGR.
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(character);
            }
        }
        out
    }

    /// Names whose geometry does NOT match the baseline. It is EMPTY — all 26
    /// cases match — and it stays as a list rather than being deleted because the
    /// test asserts the divergence set is EXACTLY this set: adding a case that
    /// diverges fails the build, and a stale name here fails it too. That is what
    /// caught `link_mailto_image` being repaired.
    const KNOWN_TABLE_ORACLE_DIVERGENCES: &[&str] = &[];

    /// Every case's GEOMETRY against the checked-in legacy baseline.
    ///
    /// This is what the 882 lines of table code actually decide: column sizing,
    /// where a cell wraps, the borders, the alignment padding, whether the
    /// vertical fallback fires, and tab expansion. The oracle drives the REAL
    /// `<MarkdownTable>` through the repo's in-process Ink pipeline and dumps the
    /// resulting Screen cells, so a divergence here is legacy disagreeing with
    /// this port, not with a hand-written expectation.
    ///
    /// NOT asserted: the ANSI bytes themselves. Reaching byte equality would
    /// mean reproducing chalk's escape nesting order from ratatui `Style`s, and
    /// the geometry is where this module's logic lives. The limitation is stated
    /// rather than implied, here and in the module header.
    #[test]
    fn table_geometry_matches_the_legacy_oracle() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/markdown_table_oracle2.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        let golden: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let mut diverged: Vec<(&str, String)> = Vec::new();
        for (name, width, md) in TABLE_ORACLE_CASES {
            let expected: Vec<String> = golden
                .get(name)
                .and_then(serde_json::Value::as_array)
                .unwrap_or_else(|| panic!("{name} is missing from the oracle baseline"))
                .iter()
                .map(|line| {
                    strip_ansi(line.as_str().expect("the oracle emits string lines"))
                        .trim_end()
                        .to_owned()
                })
                .collect();
            let lines: Vec<&str> = md.lines().collect();
            let (token, _) = parse_table(&lines, 0)
                .unwrap_or_else(|| panic!("{name}: the oracle's own markdown is not a table"));
            // The baseline is the COMPOSED screen: the oracle drives the real
            // component through Ink, so a row the table emits wider than the box
            // has already been wrapped by Ink's own `<Text>` by the time it is
            // captured. `table_lines` returns the row before that, so the same
            // legacy outer wrap (`wrap_styled` with the body room) is applied
            // here -- otherwise the comparison mixes two different layers. This
            // is a no-op for grid rows that fit.
            let actual: Vec<String> = table_lines(&token, *width)
                .iter()
                .flat_map(|row| {
                    // Only a row that actually exceeds the box is wrapped:
                    // Ink's `wrapText` at a width the text already fits is the
                    // identity, and running it anyway would rewrite rows that
                    // are already correct — `wrap_styled` drops the gap a line
                    // breaks at, which would strip the vertical format's own
                    // two-space continuation indent.
                    if display_width(&flatten(row)) <= *width {
                        return vec![row.clone()];
                    }
                    let wrapped = wrap_styled(row, *width);
                    if wrapped.is_empty() {
                        vec![row.clone()]
                    } else {
                        wrapped
                    }
                })
                .map(|row| flatten(&row).trim_end().to_owned())
                .collect();
            if actual != expected {
                diverged.push((
                    *name,
                    format!(
                        "{name} (width {width})\n  port:   {actual:#?}\n  golden: {expected:#?}"
                    ),
                ));
            }
        }
        let found: std::collections::BTreeSet<&str> =
            diverged.iter().map(|(name, _)| *name).collect();
        let known: std::collections::BTreeSet<&str> =
            KNOWN_TABLE_ORACLE_DIVERGENCES.iter().copied().collect();
        assert_eq!(
            found,
            known,
            "the table oracle's divergence set changed — {} of {} cases diverged.\n\
             A name below but not in KNOWN_TABLE_ORACLE_DIVERGENCES is a NEW divergence.\n\
             A name in the list but absent below has been FIXED and must be removed from it.\n\n{}",
            diverged.len(),
            TABLE_ORACLE_CASES.len(),
            diverged
                .iter()
                .map(|(_, detail)| detail.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        );
    }

    /// The `md:*` cases from the same driver (`markdown-table-oracle2.ts:356-394`).
    ///
    /// `renderMarkdown` renders `<Markdown>{md}</Markdown>` inside a
    /// `TerminalSizeContext` of the case's width and NOTHING else — no transcript
    /// marker, no padding — so [`styled_rows_at_width`] is the port-side
    /// counterpart. These cover the TOP-LEVEL token split (`Markdown.tsx:143-151`),
    /// which the table cases do not reach: whether a table is recognised after a
    /// paragraph, a heading, an `hr` or a blockquote, and how blank runs collapse.
    const MD_ORACLE_CASES: &[(&str, usize, &str)] = &[
        (
            "para_blank_table",
            80,
            "para `x`\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nafter",
        ),
        (
            "para_notable",
            80,
            "para `x`\n| a | b |\n|---|---|\n| 1 | 2 |",
        ),
        (
            "table_first",
            80,
            "| a | b |\n|---|---|\n| 1 | 2 |\n\nafter `y`",
        ),
        ("table_only", 80, "| a | b |\n|---|---|\n| 1 | 2 |"),
        (
            "table_then_table",
            80,
            "| a |\n|---|\n| 1 |\n\n| b |\n|---|\n| 2 |",
        ),
        ("hr_then_table", 80, "before\n\n---\n| a |\n|---|\n| 1 |"),
        ("table_then_hr", 80, "| a |\n|---|\n| 1 |\n\n---"),
        ("heading_then_table", 80, "# H\n| a |\n|---|\n| 1 |"),
        ("quote_then_table", 80, "> q `x`\n| a |\n|---|\n| 1 |"),
        (
            "table_many_blanks",
            80,
            "| a |\n|---|\n| 1 |\n\n\n\n\nnext `y`",
        ),
    ];

    /// Names whose top-level split does NOT match. Same contract as
    /// [`KNOWN_TABLE_ORACLE_DIVERGENCES`]: the test asserts this set is EXACTLY
    /// the set that diverges, so a repair fails until the name is removed and a
    /// new divergence fails immediately.
    ///
    /// EMPTY. `quote_then_table` — the last name here — is repaired: the port now
    /// renders a table that `marked` nested inside a blockquote through
    /// [`format_token_table_lines`] (legacy `formatToken`'s own `table` branch)
    /// instead of the `<MarkdownTable>` grid it can only reach at top level. The
    /// list stays rather than being deleted, because that exact-set assertion is
    /// what turns the next divergence into a build failure.
    const KNOWN_MD_ORACLE_DIVERGENCES: &[&str] = &[];

    #[test]
    fn markdown_token_split_matches_the_legacy_oracle() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/markdown_table_oracle2.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        let golden: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let mut diverged: Vec<(&str, String)> = Vec::new();
        for (name, width, md) in MD_ORACLE_CASES {
            let key = format!("md:{name}");
            let expected: Vec<String> = golden
                .get(&key)
                .and_then(serde_json::Value::as_array)
                .unwrap_or_else(|| panic!("{key} is missing from the oracle baseline"))
                .iter()
                .map(|line| {
                    strip_ansi(line.as_str().expect("the oracle emits string lines"))
                        .trim_end()
                        .to_owned()
                })
                .collect();
            let actual: Vec<String> = styled_rows_at_width(md, *width)
                .iter()
                .map(|row| {
                    // The baseline is the COMPOSED screen — `<Markdown>`'s own
                    // output, bar included — and this port keeps a quote's `▎ `
                    // and a list's marker out of the spans, splicing them at
                    // `tty.rs:5705-5716`. So the chrome is composed here the
                    // same way, or the comparison could never see a missing bar.
                    let chrome = match &row.block {
                        Block::Quote { bar: true } => format!("{QUOTE_BAR} "),
                        Block::Item(Some(prefix)) => prefix.clone(),
                        _ => String::new(),
                    };
                    format!("{chrome}{}", flatten(&row.spans))
                        .trim_end()
                        .to_owned()
                })
                .collect();
            if actual != expected {
                diverged.push((
                    *name,
                    format!(
                        "{name} (width {width})\n  port:   {actual:#?}\n  golden: {expected:#?}"
                    ),
                ));
            }
        }
        let found: std::collections::BTreeSet<&str> =
            diverged.iter().map(|(name, _)| *name).collect();
        let known: std::collections::BTreeSet<&str> =
            KNOWN_MD_ORACLE_DIVERGENCES.iter().copied().collect();
        assert_eq!(
            found,
            known,
            "the md:* divergence set changed — {} of {} cases diverged.\n\
             A name below but not in KNOWN_MD_ORACLE_DIVERGENCES is a NEW divergence.\n\
             A name in the list but absent below has been FIXED and must be removed from it.\n\n{}",
            diverged.len(),
            MD_ORACLE_CASES.len(),
            diverged
                .iter()
                .map(|(_, detail)| detail.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        );
    }

    fn bold() -> Style {
        Style::default().add_modifier(Modifier::BOLD)
    }

    fn italic() -> Style {
        Style::default().add_modifier(Modifier::ITALIC)
    }

    /// Every case name below is a key in `.tmp-vim-probe/markdown-ansi-oracle.ts`
    /// (or oracle2/3/4/5), so a future reader can re-run the legacy side with
    /// the same input and diff the bytes.
    #[test]
    fn has_markdown_syntax_matches_legacy_fast_path_class() {
        // `MD_SYNTAX_RE` (`Markdown.tsx:31`): the class is `[#*`|[>-_~]` plus
        // blank lines and `N. ` openers. The oracle's `plain_sentence` emits
        // with zero escapes because the fast path ran.
        assert!(!has_markdown_syntax("plain sentence, no markers."));
        assert!(has_markdown_syntax("snake_case_word stays plain"));
        assert!(has_markdown_syntax("~~x~~"));
        assert!(has_markdown_syntax("para one\n\npara two"));
        assert!(has_markdown_syntax("3. three"));
        assert!(has_markdown_syntax("[label](url)"));
        assert!(has_markdown_syntax("> quoted"));
        assert!(has_markdown_syntax("a - b"));
        // The `N. ` arm needs the dot AND a following space (`\d+\. `). A bare
        // `1)` or `1.` is NOT syntax, so it fast-paths verbatim — legacy's
        // `MD_SYNTAX_RE` says exactly this, and the composed comparison shows
        // `1) paren` on screen unchanged (an earlier version accepted `N)` and
        // rewrote it to `1. paren`).
        assert!(!has_markdown_syntax("1) paren"));
        assert!(!has_markdown_syntax("1."));
        assert!(!has_markdown_syntax("Nope, 1) fine."));
        assert!(has_markdown_syntax("1. paren"));
        assert!(has_markdown_syntax("line\n2. next"));
    }

    #[test]
    fn fast_path_rows_are_one_plain_paragraph_per_source_line() {
        let rows = styled_rows("the answer is 42");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].block, Block::Plain);
        assert_eq!(flatten(&rows[0].spans), "the answer is 42");
        assert!(
            rows[0]
                .spans
                .iter()
                .all(|span| span.style == Style::default()),
            "fast path must not restyle: {rows:?}"
        );
        // The oracle's fast path returns one token; a multi-line no-syntax
        // body renders its lines VERBATIM (the component skips marked
        // entirely, so the paragraph-text trimming the lexer would do never
        // runs), blank rows trimmed at the edges (`.trim()` at
        // `markdown.ts:46`).
        let rows = styled_rows("one\ntwo");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["one", "two"]
        );
        // Trailing spaces survive the fast path for exactly that reason —
        // `ui::lines`' per-row trim_end is what makes them invisible on a
        // terminal either way.
        let rows = styled_rows("one  \ntwo");
        assert_eq!(flatten(&rows[0].spans), "one  ");
    }

    #[test]
    fn strong_and_em_carry_their_modifiers_and_plain_text_survives() {
        // Oracle `bold_italic_mixed`: "**bold** and *em* and _em2_ mixed".
        let spans = style_inline("**bold** and *em* and _em2_ mixed");
        let styled: Vec<(String, Style)> = spans
            .iter()
            .map(|span| (span.content.to_string(), span.style))
            .collect();
        assert_eq!(
            styled,
            vec![
                ("bold".into(), bold()),
                (" and ".into(), Style::default()),
                ("em".into(), italic()),
                (" and ".into(), Style::default()),
                ("em2".into(), italic()),
                (" mixed".into(), Style::default()),
            ]
        );
    }

    #[test]
    fn underscore_intraword_text_stays_plain_like_marked() {
        // Oracle `snake_case_plain` and `em_inside_word`: `_` emphasis is
        // word-boundary-gated, so these emit zero styles.
        assert_eq!(flatten(&style_inline("snake_case_word")), "snake_case_word");
        assert!(
            style_inline("snake_case_word")
                .iter()
                .all(|span| span.style == Style::default())
        );
        assert_eq!(flatten(&style_inline("un_like_this")), "un_like_this");
        // Oracle `strong_underscore`: `__` at a boundary IS strong.
        let spans = style_inline("__bold u__ here");
        assert_eq!(spans[0].style, bold());
        assert_eq!(spans[0].content, "bold u");
    }

    #[test]
    fn triple_star_bold_italic_and_nesting_keep_inner_styles() {
        // Oracle `bold_italic_star3` (chalk emits italic outside, bold
        // inside) and `codespan_in_bold` (chalk: `…` codespan INSIDE the
        // bold run). ratatui styles are a set, so both are one
        // BOLD|ITALIC / BOLD-with-fg run; the inner colour survives the bold
        // patch because codespan sets fg, not modifiers.
        let spans = style_inline("***both***");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].content, "both");
        assert_eq!(
            spans[0].style,
            Style::default()
                .add_modifier(Modifier::ITALIC)
                .add_modifier(Modifier::BOLD)
        );
        let spans = style_inline("**run `thing` now**");
        let flat: Vec<(String, Style)> = spans
            .iter()
            .map(|span| (span.content.to_string(), span.style))
            .collect();
        assert_eq!(
            flat,
            vec![
                ("run ".into(), bold()),
                ("thing".into(), codespan_style().patch(bold())),
                (" now".into(), bold()),
            ],
            "codespan inside bold keeps blue fg AND bold: {flat:?}"
        );
    }

    /// The semantic-token contract: the chat path paints codespans and the quote
    /// bar from the session theme's `permission`/`subtle` values, not from
    /// hardcoded ratatui colours.
    #[test]
    fn themed_rows_resolve_codespan_and_quote_tokens() {
        use crate::tty::theme::Theme;
        for name in ["dark", "light", "solarized-dark"] {
            let theme = Theme::from_name(name);
            let rows = message_rows("`code span` inline", 80, &theme);
            let span = rows[0]
                .spans
                .iter()
                .find(|span| span.content == "code span")
                .unwrap_or_else(|| panic!("{name}: codespan span missing"));
            assert_eq!(
                span.style.fg,
                theme.color("permission"),
                "{name}: codespan must resolve the permission token"
            );
            assert_eq!(
                quote_bar_style(&theme).fg,
                theme.color("subtle"),
                "{name}: quote bar must resolve the subtle token"
            );
        }
        // ...and the colour really differs between palettes, so this is not an
        // accidental match against one hardcoded value.
        assert_ne!(
            Theme::from_name("dark").color("permission"),
            Theme::from_name("light").color("permission")
        );
    }

    #[test]
    fn codespan_is_permission_blue_and_trims_inner_whitespace() {
        // Fallback path (no `Theme`): the `dark-ansi` palette's `permission`
        // token is `ansi:blueBright`, i.e. the SGR 94 the oracle captured.
        let spans = style_inline("`code span` inline");
        assert_eq!(spans[0].style, codespan_style());
        assert_eq!(spans[0].content, "code span");
        assert_eq!(spans[1].content, " inline");
        // Oracle 4 `codespan_inner_backtick`: `` `` a`b `` `` keeps its inner
        // backtick, same colour.
        let spans = style_inline("`` a`b ``");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].content, "a`b");
        assert_eq!(spans[0].style, codespan_style());
    }

    #[test]
    fn links_and_images_render_the_url_no_hyperlink_assumptions() {
        // Oracle `link_label`, `link_bare_url`, `image`, and oracle2's bare
        // URL pass-through: this port pins the no-OSC8 branch of
        // `createHyperlinks` fallback (`hyperlink.ts:30-32`).
        assert_eq!(
            flatten(&style_inline("[label](https://example.com)")),
            "https://example.com"
        );
        assert_eq!(
            flatten(&style_inline("[https://example.com](https://example.com)")),
            "https://example.com"
        );
        assert_eq!(
            flatten(&style_inline("![alt](https://img.png)")),
            "https://img.png"
        );
        // Oracle `link_bare_url` shape with a mailto: — `markdown.ts:143-147`
        // renders the address, not the link.
        //
        // This assertion previously used `[me](mailto:[email protected])`. That is
        // NOT what the oracle contains: the `@` of an address had been replaced by
        // the words "email protected" inside square brackets when the test was
        // written, which puts a SPACE in the destination, and marked does not lex
        // such a construct as a link at all. The assertion was therefore passing
        // because the port's destination rule was too permissive — not because of
        // the mailto rule it cites. Restored to a link, with the over-permissive
        // rule fixed in [`parse_link_destination`].
        assert_eq!(
            flatten(&style_inline("[me](mailto:me@example.test)")),
            "me@example.test"
        );
        // ...and the space-containing form is TEXT, which is what marked measures
        // (`.tmp-r26-probe/link-boundary.ts`). This is the very input the oracle's
        // `link_mailto_image` cell carries.
        assert_eq!(
            flatten(&style_inline("[me](mailto:[email protected])")),
            "[me](mailto:[email protected])"
        );
        // A TITLE is not part of the URL: the destination ends at whitespace and
        // the title follows it. Measured — marked gives href `https://x.test` with
        // title `Title` for all three spellings, and the old rule rendered the
        // whole thing as the URL on ordinary valid markdown.
        assert_eq!(
            flatten(&style_inline("[a](https://x.test \"Title\")")),
            "https://x.test"
        );
        assert_eq!(
            flatten(&style_inline("[a](https://x.test 'Title')")),
            "https://x.test"
        );
        // An angle-bracketed destination MAY contain spaces — the one form where
        // a space is not a terminator.
        assert_eq!(
            flatten(&style_inline("[a](<https://x.test/a b>)")),
            "https://x.test/a b"
        );
        // Text that merely *starts* with `[` and never closes stays literal
        // (marked's link regex requires the `[label](...)` shape).
        assert_eq!(
            flatten(&style_inline("[2 * 3] not a link")),
            "[2 * 3] not a link"
        );
        // And no bare-URL autolinking: oracle2 `text https://…` is plain.
        let spans = style_inline("text https://bare.example.com more");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].style, Style::default());
    }

    #[test]
    fn escapes_unwrap_and_strikethrough_stays_literal() {
        // Oracle `escaped_stars`, `escape_bracket`, `strikethrough_literal`:
        // `\*`→`*` (`markdown.ts:270-272`) and `~~x~~` verbatim (the `del`
        // tokenizer is disabled by `configureMarked`, `markdown.ts:27-33`).
        assert_eq!(
            flatten(&style_inline("2 \\* 3 \\* 5 = 30")),
            "2 * 3 * 5 = 30"
        );
        assert_eq!(flatten(&style_inline("\\[not a link\\]")), "[not a link]");
        let spans = style_inline("~~keep literal~~");
        assert_eq!(flatten(&spans), "~~keep literal~~");
        assert!(spans.iter().all(|span| span.style == Style::default()));
    }

    #[test]
    fn headings_style_by_depth_with_their_trailing_blank_row() {
        // Oracle `h1/h2/h3`: h1 `1;3;4`, h2/h3 `1`; every heading is followed
        // by the token's second EOL (oracle `setext_h1` shows the `\n\n`).
        let rows = styled_rows("# H1 title\nnext");
        assert!(matches!(rows[0].block, Block::Heading(1)));
        assert_eq!(
            rows[0].spans[0].style,
            Style::default()
                .add_modifier(Modifier::BOLD)
                .add_modifier(Modifier::ITALIC)
                .add_modifier(Modifier::UNDERLINED)
        );
        assert_eq!(rows[0].spans[0].content, "H1 title");
        assert!(rows[1].spans.is_empty(), "heading tail row");
        assert_eq!(flatten(&rows[2].spans), "next");
        // The tail blank is `.trim()`-removed at the end of the block, so a
        // trailing heading carries no extra row (`markdown.ts:46`).
        let rows = styled_rows("# H1 title");
        assert_eq!(rows.len(), 1);
        let rows = styled_rows("## H2 title");
        assert!(matches!(rows[0].block, Block::Heading(2)));
        assert_eq!(rows[0].spans[0].style, bold());
        // Oracle `heading_with_em`: the em span keeps italic INSIDE the bold
        // heading patch.
        let rows = styled_rows("## Big *news* today");
        let flat: Vec<(String, Style)> = rows[0]
            .spans
            .iter()
            .map(|span| (span.content.to_string(), span.style))
            .collect();
        assert_eq!(
            flat,
            vec![
                ("Big ".into(), bold()),
                ("news".into(), bold().add_modifier(Modifier::ITALIC)),
                (" today".into(), bold()),
            ]
        );
        // Oracle 2 `heading indented`: up to 3 leading spaces still parse.
        let rows = styled_rows("   # heading indented");
        assert!(matches!(rows[0].block, Block::Heading(1)));
    }

    #[test]
    fn setext_headings_convert_the_paragraph_above() {
        // Oracle6 `setext_plus_syntax`: with real markdown syntax present the
        // component lexes, and the `=` underline converts the paragraph
        // above it into an h1 (`markdown.ts:107-115` styles it). NOTE the
        // gate: a bare `Title\n=====\nnext` contains NO character from
        // `MD_SYNTAX_RE` (no `=`, no blank line before it) and no ordered
        // opener, so the COMPONENT renders it plain — the pinned case below.
        let rows = styled_rows("- item\nTitle\n=====");
        // This port's divergence, recorded in the module header: legacy's
        // list tokenizer swallows the following lines into the item and
        // headings them there (oracle6 `setext_eq_after_list`); the port
        // keeps the `- item` row and converts only a PLAIN paragraph. So the
        // faithful setext case must be lexed with syntax present via a
        // sibling construct instead.
        assert!(matches!(&rows[0].block, Block::Item(Some(marker)) if marker == "- "));
        let rows = styled_rows("text `x`\nTitle\n=====\nnext");
        assert!(matches!(rows[1].block, Block::Heading(1)));
        assert_eq!(flatten(&rows[1].spans), "Title");
        assert!(rows[2].spans.is_empty(), "heading tail row");
        assert_eq!(flatten(&rows[3].spans), "next");
        // Oracle4 `setext_h2`: `-` IS in the syntax class, so even the bare
        // h2 form lexes in the component.
        let rows = styled_rows("Title\n-----\nnext");
        assert!(matches!(rows[0].block, Block::Heading(2)));
        assert_eq!(flatten(&rows[0].spans), "Title");
        // Oracle3 `text_then_hr`: a blank line above a `---` run means it is
        // an hr, not a setext h2.
        let rows = styled_rows("text\n\n---");
        assert_eq!(flatten(&rows[0].spans), "text");
        assert!(matches!(rows[0].block, Block::Plain));
        assert_eq!(flatten(&rows[2].spans), "---");
    }

    #[test]
    fn bare_setext_equals_is_plain_because_the_gate_skips_the_lexer() {
        // `MD_SYNTAX_RE` (`Markdown.tsx:31`) has no `=`, so
        // "Title\n=====\nnext" never reaches marked in the real UI — the
        // oracle (`bare_equals`) styled it only because it calls
        // `applyMarkdown` directly, which always lexes. The transcript shows
        // what the component shows.
        assert!(!has_markdown_syntax("Title\n=====\nnext"));
        let rows = styled_rows("Title\n=====\nnext");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["Title", "=====", "next"]
        );
    }

    #[test]
    fn blockquote_lines_carry_the_dim_bar_and_italic_only_on_content() {
        // Oracle `blockquote`: bar on both content lines; oracle3 `html_inline`
        // is not exercised here. Legacy's blank-inner-line rule
        // (`markdown.ts:68`) keeps `> a\n>\n> b`... the middle row is blank.
        let rows = styled_rows("> quoted\nsecond line of the quote");
        // The second source line is a LAZY CONTINUATION: marked folds it into
        // the quote's own paragraph, and `Markdown.tsx`'s `Ansi` hard-wraps the
        // `\n`, so legacy bars + italicises BOTH rows (composed oracle
        // `blockquote` in `tests/golden/tty_markdown_composed_oracle.json`).
        assert_eq!(rows[0].block, Block::Quote { bar: true });
        assert_eq!(rows[0].spans[0].style, italic());
        assert_eq!(flatten(&rows[0].spans), "quoted");
        assert_eq!(rows[1].block, Block::Quote { bar: true });
        assert_eq!(rows[1].spans[0].style, italic());
        assert_eq!(flatten(&rows[1].spans), "second line of the quote");
        // A blank line ENDS the quote, so the line after it is a plain
        // paragraph with no bar (measured: `tests/tty_residual_bq_probe.ts`
        // `quote_blank_cont` → `▎ quoted line`, ``, `second line`).
        let rows = styled_rows("> quoted line\n\nsecond line");
        assert_eq!(rows[0].block, Block::Quote { bar: true });
        assert!(rows[1].spans.is_empty());
        assert_eq!(rows[2].block, Block::Plain);
        // Oracle `blockquote_markdown`: inner bold survives under the italic.
        let rows = styled_rows("> **bold** in quote");
        let flat: Vec<(String, Style)> = rows[0]
            .spans
            .iter()
            .map(|span| (span.content.to_string(), span.style))
            .collect();
        assert_eq!(
            flat,
            vec![
                ("bold".into(), italic().add_modifier(Modifier::BOLD)),
                (" in quote".into(), italic()),
            ]
        );
        // A blank quoted line loses the bar.
        let rows = styled_rows("> a\n>\n> b");
        assert_eq!(rows[0].block, Block::Quote { bar: true });
        assert_eq!(rows[1].block, Block::Quote { bar: false });
        assert!(rows[1].spans.is_empty());
    }

    /// One rendered row per source row, with the chrome `tty.rs` would splice:
    /// the quote bar is body text for `<Markdown>`, but this port keeps it in
    /// `Block::Quote` and adds it at `tty.rs:5710`, so a test that only flattened
    /// the spans could never notice a missing bar.
    fn render_with_chrome(md: &str) -> Vec<String> {
        styled_rows(md)
            .iter()
            .map(|row| {
                let chrome = match &row.block {
                    Block::Quote { bar: true } => format!("{QUOTE_BAR} "),
                    Block::Item(Some(prefix)) => prefix.clone(),
                    _ => String::new(),
                };
                format!("{chrome}{}", flatten(&row.spans))
            })
            .collect()
    }

    #[test]
    fn a_table_right_after_a_quote_line_is_nested_and_gets_no_grid() {
        // `marked` nests the token (`blockquote > [paragraph, table]`), and
        // `Markdown.tsx:143-151` routes only TOP-LEVEL `table` tokens to
        // `<MarkdownTable>`, so legacy renders this through `formatToken`'s own
        // `table` branch: padded cell text behind the bar, no box drawing.
        // Legacy truth: oracle2 `md:quote_then_table` in
        // `tests/golden/markdown_table_oracle2.json`.
        assert_eq!(
            render_with_chrome("> q `x`\n| a |\n|---|\n| 1 |"),
            ["▎ q x", "▎ | a   |", "▎ |-----|", "▎ | 1   |"]
        );
        // Every nested row is italic, the bar itself is not.
        let rows = styled_rows("> q\n| a |\n|---|\n| 1 |");
        for row in &rows[1..] {
            assert_eq!(row.block, Block::Quote { bar: true });
            assert_eq!(row.spans[0].style, italic());
        }
        // A second quoted marker line keeps the quote open, so the table after
        // it is still nested (probe `after_explicit_quote`).
        assert_eq!(
            render_with_chrome("> q1\n> q2\n| a |\n|---|\n| 1 |"),
            ["▎ q1", "▎ q2", "▎ | a   |", "▎ |-----|", "▎ | 1   |"]
        );
    }

    #[test]
    fn nested_table_columns_use_the_format_token_padding_rule() {
        // Two columns, a right-aligned second, and a cell wider than the floor.
        // `markdown.ts:206-215` sizes each column to the plain-text maximum floored
        // at 3, and the `' | '` joiner puts one space either side of a cell.
        // Legacy truth: probe `wide_align` on `"> q\n| abcdefgh | b: |\n…"` with a
        // `**2**` cell — the bold survives INSIDE the italic.
        assert_eq!(
            render_with_chrome("> q\n| abcdefgh | b: |\n|---|---:|\n| 1 | **2** |"),
            [
                "▎ q",
                "▎ | abcdefgh |  b: |",
                "▎ |----------|-----|",
                "▎ | 1        |   2 |",
            ]
        );
        // A nested table's body keeps extending over plain rows the way marked's
        // own does, and a trailing unmarked line becomes another row of it (probe
        // `H_table_then_lazy_text`, whose widest cell is `lazy`).
        assert_eq!(
            render_with_chrome("> q\n| a |\n|---|\n| 1 |\nlazy"),
            [
                "▎ q",
                "▎ | a    |",
                "▎ |------|",
                "▎ | 1    |",
                "▎ | lazy |"
            ]
        );
    }

    #[test]
    fn a_blank_or_bare_marker_line_makes_the_table_top_level_again() {
        // The nesting the fix depends on needs the header to follow a quote line
        // that has CONTENT, with nothing blank between them. Probes
        // `after_blank`, `quote_marker_only` and `quote_empty_line_then_table` all
        // show `topLevelTable=true`, so those tables DO get the grid.
        for md in [
            "> q\n\n| a |\n|---|\n| 1 |",
            ">\n| a |\n|---|\n| 1 |",
            "> q\n>\n| a |\n|---|\n| 1 |",
        ] {
            let rows = render_with_chrome(md);
            assert!(
                rows.iter().any(|row| row.starts_with('┌')),
                "{md:?} should draw a grid, got {rows:?}"
            );
            assert!(
                !rows.iter().any(|row| row.contains("|-----|")),
                "{md:?} should not use the nested formatToken shape, got {rows:?}"
            );
        }
    }

    #[test]
    fn table_after_a_quote_survives_the_quote_that_follows_it() {
        // The reverse order: a table FOLLOWED by a quote was already right before
        // this fix and must stay right. marked lexes the table first (it is
        // top-level), and `table_body_stopper` ends the grid at the `>` line, so
        // the table gets the grid and the quote keeps its own barred row.
        let rows = render_with_chrome("| a |\n|---|\n| 1 |\n> q");
        assert!(rows[0].starts_with('┌'), "{rows:?}");
        let quote = rows
            .iter()
            .rposition(|row| row.starts_with("▎"))
            .expect("the trailing quote row is missing");
        assert_eq!(rows[quote], "▎ q");
    }

    /// Three nested-table shapes beyond the one the oracle pins, each checked
    /// against verbatim legacy output captured by driving the real
    /// `applyMarkdown`: a CJK column (widths are display widths, so `名称` is 4
    /// and `中文字符` is 8), an EMPTY cell (the column is still floored at 3 and
    /// the row still gets its padding), and a centred column (`padAligned`'s
    /// center case rounds the left pad DOWN, so an odd remainder puts the extra
    /// column on the right).
    #[test]
    fn nested_table_pads_by_display_width_and_alignment() {
        assert_eq!(
            render_with_chrome("> q\n| 名称 | desc |\n|---|---|\n| 中文字符 | ascii |"),
            [
                "▎ q",
                "▎ | 名称     | desc  |",
                "▎ |----------|-------|",
                "▎ | 中文字符 | ascii |",
            ]
        );
        assert_eq!(
            render_with_chrome("> q\n| a | b |\n|---|---|\n|  | x |"),
            [
                "▎ q",
                "▎ | a   | b   |",
                "▎ |-----|-----|",
                "▎ |     | x   |"
            ]
        );
        assert_eq!(
            render_with_chrome("> q\n| abcd | e |\n|:-:|:-:|\n| x | 12345 |"),
            [
                "▎ q",
                "▎ | abcd |   e   |",
                "▎ |------|-------|",
                "▎ |  x   | 12345 |",
            ]
        );
    }

    /// Pins a KNOWN divergence, not parity. Legacy strips each line's `>` before
    /// lexing, so `> | a |`/`> |---|`/`> | 1 |` is a nested table and renders
    /// padded (`▎ | a   |`, `▎ |-----|`, `▎ | 1   |`). This port hands every one
    /// of those lines to the ordinary quote row, so the cells stay verbatim. The
    /// bar and the row count are right; the padding is not. See the module
    /// header's "DIVERGENCE, recorded not fixed" note.
    #[test]
    fn quote_marker_prefixed_table_rows_are_not_padded() {
        assert_eq!(
            render_with_chrome("> q\n> | a |\n> |---|\n> | 1 |"),
            ["▎ q", "▎ | a |", "▎ |---|", "▎ | 1 |"]
        );
    }

    /// Pins the other KNOWN divergence: marked nests a table that follows a list
    /// item inside that item (`list > [text, table]`), so legacy renders it
    /// through `formatToken`'s own table branch — padded, and with no quote bar.
    /// This port still draws the grid. Recorded so the gap cannot widen silently;
    /// closing it belongs with the list scanner, not this lane.
    #[test]
    fn a_table_in_a_list_item_still_draws_a_grid() {
        let rows = render_with_chrome("- item\n| a |\n|---|\n| 1 |");
        assert_eq!(rows[0], "- item");
        assert!(
            rows.iter().any(|row| row.starts_with('┌')),
            "expected the port's CURRENT (diverging) grid, got {rows:?}"
        );
        assert!(
            !rows.iter().any(|row| row == "| a   |"),
            "the nested formatToken shape is what legacy emits; porting it is a \
             separate change — update this assertion and the module header together"
        );
    }

    #[test]
    fn list_markers_and_indent_follow_marked() {
        // Oracle `unordered`, `asterisk_list`, `plus_list` all emit `- `.
        let rows = styled_rows("- a\n* b\n+ c");
        for row in &rows {
            assert!(matches!(&row.block, Block::Item(Some(marker)) if marker == "- "));
        }
        // Oracle `ordered`, `ordered_start_5`, `ordered_close_paren`.
        let rows = styled_rows("3. three\n4. four");
        assert!(matches!(&rows[0].block, Block::Item(Some(marker)) if marker == "3. "));
        assert!(matches!(&rows[1].block, Block::Item(Some(marker)) if marker == "4. "));
        // `1) paren` is NOT markdown syntax (`MD_SYNTAX_RE` needs `\d+\. `), so
        // the component fast-paths it verbatim — legacy's screen shows
        // `1) paren`, not `1. paren` (composed oracle `ordered_paren`, and the
        // `has_markdown_syntax` test above). This used to assert the `1. `
        // marker, which was the port's bug.
        let rows = styled_rows("1) paren");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].block, Block::Plain);
        assert_eq!(flatten(&rows[0].spans), "1) paren");
        // Oracle `nested_list`: depth-2 items get two columns of indent.
        let rows = styled_rows("- a\n  - b\n- c");
        assert!(matches!(&rows[0].block, Block::Item(Some(marker)) if marker == "- "));
        assert!(matches!(&rows[1].block, Block::Item(Some(marker)) if marker == "  - "));
        assert!(matches!(&rows[2].block, Block::Item(Some(marker)) if marker == "- "));
        // Oracle `nested_ordered`: depth 2 renders letters.
        let rows = styled_rows("1. a\n   1. b\n2. c");
        assert!(matches!(&rows[1].block, Block::Item(Some(marker)) if marker == "  a. "));
        assert!(matches!(&rows[2].block, Block::Item(Some(marker)) if marker == "2. "));
        // Oracle `deep_nested`: the indent COMPOUNDS — `2d + 2(d-1)`, i.e.
        // `0,2,6,10`, NOT `2d` (`0,2,4,6`). `formatToken` prefixes each item
        // with `2*listDepth`, then the item's parent prefixes the child's whole
        // result with `2*(parentDepth)` more; only the immediate parent's prefix
        // lands on the first line. Measured against the real `formatToken` at
        // `tests/tty_residual_indent_probe.ts` (`four_deep` = `0,2,6,10,14`).
        let rows = styled_rows("- a\n  - b\n    - c\n      - d");
        assert!(matches!(&rows[0].block, Block::Item(Some(m)) if m == "- "));
        assert!(matches!(&rows[1].block, Block::Item(Some(m)) if m == "  - "));
        assert!(matches!(&rows[2].block, Block::Item(Some(m)) if m == "      - "));
        assert!(matches!(&rows[3].block, Block::Item(Some(m)) if m == "          - "));
        // Oracle `task_list`: marked strips the `[ ]`/`[x]` checkbox
        // (`listReplaceTask`) before the item's inline tokens lex, so the row
        // is `- todo`, not `- [ ] todo`.
        let rows = styled_rows("- [ ] todo\n- [x] done");
        assert!(matches!(&rows[0].block, Block::Item(Some(m)) if m == "- "));
        assert_eq!(flatten(&rows[0].spans), "todo");
        assert_eq!(flatten(&rows[1].spans), "done");
        // A `[ ]` with no following non-space (`\S` in `listIsTask`) is NOT a
        // task and stays literal.
        let rows = styled_rows("- [ ]");
        assert_eq!(flatten(&rows[0].spans), "[ ]");
        // Oracle `list_with_bold`: tight items keep inline styling.
        let rows = styled_rows("- **first**\n- second");
        assert_eq!(rows[0].spans[0].style, bold());
    }

    #[test]
    fn loose_lists_drop_every_marker_but_keep_bodies_styled() {
        // Oracle3 `loose_only_last`: `- a\n- b\n\n- c` → "a\nb\nc".
        let rows = styled_rows("- a\n- b\n\n- c");
        assert_eq!(rows.len(), 3);
        for row in &rows {
            assert!(
                matches!(&row.block, Block::Item(marker) if marker.is_none()),
                "{:?}",
                row.block
            );
        }
        // Oracle5 `loose_with_bold`: bodies keep inline styling (`a\nb`, bold).
        let rows = styled_rows("- a\n\n- **b**");
        assert_eq!(flatten(&rows[1].spans), "b");
        assert_eq!(rows[1].spans[0].style, bold());
        assert!(matches!(rows[1].block, Block::Item(None)));
    }

    #[test]
    fn fenced_code_is_verbatim_until_its_closing_fence() {
        let rows = styled_rows("```js\nconst x = 1;\n```");
        assert_eq!(rows.len(), 1);
        assert_eq!(flatten(&rows[0].spans), "const x = 1;");
        assert_eq!(rows[0].spans[0].style, Style::default());
        let rows = styled_rows("```\n**not bold in code**");
        assert_eq!(flatten(&rows[0].spans), "**not bold in code**");
        assert_eq!(rows[0].spans[0].style, Style::default());
        let rows = styled_rows("```\n\tindented\n```\nafter **x**");
        assert_eq!(flatten(&rows[0].spans), "\tindented");
        assert_eq!(rows[0].block, Block::Code);
        let rows = styled_rows("x `y`\n```\n  a\n    b\n```");
        assert_eq!(flatten(&rows[1].spans), "  a");
        assert_eq!(flatten(&rows[2].spans), "    b");
    }

    #[test]
    fn long_fences_only_close_on_a_matching_run_at_the_block_boundary() {
        for (open, short, other, close) in [
            ("````md", "```", "~~~~", "`````"),
            ("~~~~md", "~~~", "````", "~~~~~"),
        ] {
            let source = format!(
                "{open}\n    第一行\n{short}\n{other}\n    {close}\n{close} extra\n\n**仍是代码**\n  {close}\t\n**正文**"
            );
            let rows = styled_rows(&source);
            let body = [
                "    第一行".to_owned(),
                short.to_owned(),
                other.to_owned(),
                format!("    {close}"),
                format!("{close} extra"),
                String::new(),
                "**仍是代码**".to_owned(),
            ];
            assert_eq!(rows.len(), body.len() + 1);
            for (row, expected) in rows.iter().zip(body) {
                assert_eq!(row.block, Block::Code);
                assert_eq!(flatten(&row.spans), expected);
                assert!(row.spans.iter().all(|span| span.style == Style::default()));
            }
            let prose = rows.last().unwrap();
            assert_eq!(flatten(&prose.spans), "正文");
            assert_eq!(prose.spans[0].style, bold());
        }
    }

    #[test]
    fn indented_code_blocks_beat_paragraph_markup() {
        // Oracle4 `tabs_line`/`html_inline`-style trimming: an indented run
        // is a `code` token, so the markup inside it is literal. (The oracle
        // can't distinguish trimmed-paragraph from code here — both emit the
        // same text — but marked's tokenizer order is code-before-paragraph,
        // and that ordering IS load-bearing: `    **x**` never bolds.)
        let rows = styled_rows("text\n\n    **x**\n");
        assert_eq!(flatten(&rows[0].spans), "text");
        assert_eq!(flatten(&rows[2].spans), "**x**");
        assert_eq!(rows[2].spans[0].style, Style::default());
    }

    #[test]
    fn hr_renders_dashes_and_merges_its_untouched_successor() {
        // Oracle `horizontal_rule` and oracle3 `hr_then_text`: the `hr`
        // literal carries no EOL, so `---\ntext` is ONE line `---text` while
        // a blank line after the hr separates it (`before\n\n---\n\nafter` →
        // `before`, blank, `---`, `after`).
        let rows = styled_rows("---\ntext");
        assert_eq!(rows.len(), 1);
        assert_eq!(flatten(&rows[0].spans), "---text");
        let rows = styled_rows("before\n\n---\n\nafter");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["before", "", "---", "after"]
        );
        // A list directly after an hr opens its own block (recorded
        // simplification, module header).
        let rows = styled_rows("---\n- a");
        assert_eq!(flatten(&rows[0].spans), "---");
        assert!(matches!(&rows[1].block, Block::Item(Some(marker)) if marker == "- "));
    }

    #[test]
    fn blank_runs_collapse_to_one_row_and_edges_trim() {
        // Oracle4 `two_blank_para`: `"a\n\n\n\nb"` → `"a\n\nb"`; oracle2
        // `"\ntext\n"` → `"text"`; oracle3 `empty_text`/`spaces_only` → `""`.
        let rows = styled_rows("a\n\n\n\nb");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["a", "", "b"]
        );
        let rows = styled_rows("\ntext\n");
        assert_eq!(rows.len(), 1);
        assert_eq!(flatten(&rows[0].spans), "text");
        assert!(styled_rows("").is_empty());
        assert!(styled_rows("   ").is_empty());
    }

    #[test]
    fn paragraph_hard_break_and_trailing_spaces_collapse() {
        // Oracle4 `para_hardbreak`: the lexed paragraph token trims trailing
        // whitespace (`marked` paragraph text), so `one␣␣\ntwo` renders as
        // two lines with no trailing run. The input carries a codespan so the
        // component's syntax gate lexes it (a bare `"one  \ntwo"` is
        // fast-pathed verbatim, pinned above).
        let rows = styled_rows("one `x`  \ntwo");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["one x", "two"]
        );
    }

    #[test]
    fn wrap_styled_reopens_the_active_style_after_a_break() {
        // Bun.wrapAnsi("\x1b[1mabcdefgh\x1b[22m", 4, {trim:false, hard:true})
        // closes the bold code before the inserted newline and reopens the same
        // code number on the next row. The bridge must decode that back to bold
        // cells, not default-styled text.
        let spans = vec![Span::styled("abcdefgh", bold())];
        let parts = wrap_styled(&spans, 4);
        assert_eq!(
            parts.iter().map(|row| flatten(row)).collect::<Vec<_>>(),
            ["abcd", "efgh"]
        );
        assert!(
            parts[1][0].style.add_modifier.contains(Modifier::BOLD),
            "the reopened bold code was lost: {:?}",
            parts[1]
        );
        // Bun keeps the separator on the row that fills the width and opens the
        // continuation with it (probed: "alpha beta\n gamma"), which the old
        // packer dropped.
        let spans = style_inline("**alpha** beta gamma");
        let parts = wrap_styled(&spans, 10);
        assert_eq!(flatten(&parts[1]), " gamma");
    }

    #[test]
    fn wrap_styled_breaks_words_not_styles() {
        // A bold run and a plain run sharing one line survive the wrap as
        // separate spans, and the break happens at a space: no word is cut
        // mid-word (`wrap_words` parity, the rule
        // `transcript_rows_wrap_to_the_viewport_and_reindent_continuations`
        // pins for the plain path).
        let spans = style_inline("**alpha** beta gamma");
        let parts = wrap_styled(&spans, 10);
        assert_eq!(parts.len(), 2, "{parts:?}");
        assert_eq!(flatten(&parts[0]), "alpha beta");
        assert_eq!(parts[0][0].style, bold());
        assert_eq!(parts[0][1].style, Style::default());
        // Bun.wrapAnsi("alpha beta gamma", 10, {trim:false, hard:true}) returns
        // "alpha beta\n gamma": the separator cannot fit on the full row, so it
        // opens the continuation row (a visible leading space on the screen).
        assert_eq!(flatten(&parts[1]), " gamma");
        // An over-long unbreakable word is BROKEN, not emitted whole. Ink's
        // default text wrap is `'wrap'` (`ink/dom.ts:370`:
        // `node.style?.textWrap ?? 'wrap'`), which is
        // `wrapAnsi(text, maxWidth, { trim: false, hard: true })`
        // (`ink/wrap-text.ts:46-49`), so there is no width at which a long token
        // survives intact. This assertion used to require the opposite — the
        // whole word on one overflowing row, cut later by `trim_line` — justified
        // as "exactly like the plain path". That justification does not hold:
        // `transcript_rows_wrap_to_the_viewport_and_reindent_continuations`
        // (`tty.rs`) asserts "never mid-word" over a sentence of SHORT words and
        // never exercises an unbreakable one. The table oracle settles it
        // directly: legacy's composed screen breaks a 30-character run at
        // `v: ` + 17, and `trim_line` would have cut it at 20 instead.
        let spans = style_inline("supercalifragilistic");
        let parts = wrap_styled(&spans, 5);
        assert_eq!(
            parts.iter().map(|part| flatten(part)).collect::<Vec<_>>(),
            ["super", "calif", "ragil", "istic"],
            "{parts:?}"
        );
    }

    // -----------------------------------------------------------------------
    // The live band's styled rows — the erase-accounting invariant
    // -----------------------------------------------------------------------

    /// The display width of one band row, measured the same way `band_width`
    /// (`tty.rs:10556`) measures a string: `Span::width`, i.e. unicode-width
    /// over the span's content. This is deliberately NOT a byte count and NOT
    /// the spans' own length — it is the number of terminal cells the row
    /// occupies, and the number the band's erase count has to agree with.
    fn row_width(row: &[Span<'static>]) -> usize {
        row.iter().map(|span| span.width()).sum()
    }

    /// The adversarial corpus: every shape that makes a width measure and a
    /// character count disagree, plus the escape case the styled path has to
    /// survive. Each entry is (name, text).
    const BAND_ADVERSARIAL: &[(&str, &str)] = &[
        ("ascii", "the quick brown fox jumps over the lazy dog"),
        // CJK: two cells per character, one char each.
        ("cjk", "中文测试内容需要在任意宽度下正确换行不能溢出"),
        // Emoji: two cells, and a ZWJ sequence that is several code points.
        ("emoji", "🍣🍣 restaurant 👨‍👩‍👧‍👦 family"),
        // A combining mark rides on the preceding character: one cell total.
        ("combining", "cafe\u{301} con leche"),
        // One word the wrapper can only break mid-word.
        (
            "long_token",
            "supercalifragilisticexpialidociousandthensomemore",
        ),
        // Text that already carries SGR, which is the case that motivated all
        // of this: `band_width` would count the `[1m` tail as three columns.
        (
            "sgr",
            "\u{1b}[1mbold\u{1b}[0m and \u{1b}[94mcode\u{1b}[0m text",
        ),
        // Mixed everything, with blank lines (which earn their own row).
        (
            "mixed",
            "para 中文\n\n\u{1b}[1mbold 🍣\u{1b}[0m\nsupercalifragilistic\ntail",
        ),
    ];

    #[test]
    fn band_styled_rows_never_exceeds_the_room() {
        // The invariant `erase` (`tty.rs:10095`) depends on: `self.visible` is
        // `painted.len()`, so a row wider than the room would be soft-wrapped
        // by the terminal into two screen rows and the next erase would walk
        // back one row too few. Widths 1..=40 exercise the sub-gutter regime
        // (`BAND_MIN_BODY_COLUMNS` is 4, `tty.rs:9437`), and 80 the usual one.
        for &(name, text) in BAND_ADVERSARIAL {
            for room in (1..=40).chain(std::iter::once(80)) {
                let rows = band_styled_rows(text, room);
                for (index, row) in rows.iter().enumerate() {
                    assert!(
                        row_width(row) <= room.max(2),
                        "{name} at room {room}: row {index} is {} cells wide, \
                         which the terminal would soft-wrap into two: {:?}",
                        row_width(row),
                        flatten(row),
                    );
                }
            }
        }
    }

    #[test]
    fn band_styled_rows_from_never_exceeds_the_room() {
        // The same invariant through the path a wired `styled_text_rows` would
        // actually take: lex first, then wrap. `wrap_styled` measures per
        // character (`char_width`, not a string), so the bound holds after
        // wrapping and not merely before it.
        for &(name, text) in BAND_ADVERSARIAL {
            for room in (1..=40).chain(std::iter::once(80)) {
                let lexed = styled_rows_at_width(text, 80);
                let rows = band_styled_rows_from(&lexed, room, None);
                for (index, row) in rows.iter().enumerate() {
                    assert!(
                        row_width(row) <= room.max(2),
                        "{name} at room {room}: row {index} is {} cells wide: {:?}",
                        row_width(row),
                        flatten(row),
                    );
                }
            }
        }
    }

    #[test]
    fn band_styled_rows_from_honours_a_limiter_without_widening() {
        // The transcript path reserves room for its gutter and block chrome
        // (`styled_markdown_rows`, `tty.rs:7252`). A limiter can only take room
        // AWAY; a limiter that asks for more than the room must not be obeyed.
        let lexed = styled_rows("**bold** and `code` and plain text here");
        for room in 2..=40usize {
            let limited = band_styled_rows_from(&lexed, room, Some(&|full| full.saturating_sub(2)));
            for row in &limited {
                assert!(row_width(row) <= room, "{room}: {:?}", flatten(row));
            }
            let greedy = band_styled_rows_from(&lexed, room, Some(&|_| usize::MAX));
            for row in &greedy {
                assert!(
                    row_width(row) <= room,
                    "greedy limiter widened a row: {:?}",
                    flatten(row)
                );
            }
        }
    }

    /// A local model of `wrap_band_text` (`tty.rs:10569`) — the plain,
    /// `width()`-based wrapper the band uses today. It is inlined here rather
    /// than called because it is private to `tty.rs`, and because this test is
    /// ABOUT its measurement: `Span::raw(text).width()` counts every byte the
    /// unicode-width algorithm thinks is visible, and an SGR tail looks visible.
    fn naive_wrap_band_text(text: &str, room: usize) -> Vec<String> {
        let room = room.max(2);
        let mut rows: Vec<String> = Vec::new();
        if text.trim().is_empty() {
            return rows;
        }
        let normalized = text.replace('\t', "    ").replace('\r', "");
        for paragraph in normalized.split('\n') {
            let mut line = String::new();
            let mut line_width = 0usize;
            for word in paragraph.split(' ').filter(|word| !word.is_empty()) {
                let word_width = display_width(word);
                if word_width > room {
                    if !line.is_empty() {
                        rows.push(std::mem::take(&mut line));
                    }
                    line_width = 0;
                    let mut piece = String::new();
                    let mut width = 0usize;
                    for ch in word.chars() {
                        let ch_width = char_width(ch);
                        if !piece.is_empty() && width + ch_width > room {
                            rows.push(std::mem::take(&mut piece));
                            width = 0;
                        }
                        piece.push(ch);
                        width += ch_width;
                    }
                    if !piece.is_empty() {
                        if line_width + width > room {
                            rows.push(std::mem::take(&mut line));
                            line_width = 0;
                        }
                        line.push_str(&piece);
                        line_width += width;
                    }
                    continue;
                }
                if line.is_empty() {
                    line.push_str(word);
                    line_width = word_width;
                } else if line_width + 1 + word_width <= room {
                    line.push(' ');
                    line.push_str(word);
                    line_width += 1 + word_width;
                } else {
                    rows.push(std::mem::take(&mut line));
                    line.push_str(word);
                    line_width = word_width;
                }
            }
            if !line.is_empty() {
                rows.push(line);
            }
            if paragraph.trim().is_empty() {
                rows.push(String::new());
            }
        }
        rows
    }

    #[test]
    fn naive_wrap_of_sgr_text_returns_more_rows_than_the_styled_path() {
        // THE COUNTER-EXAMPLE, and the reason the obvious fix is wrong. The
        // visible content is identical in both arms; the second carries SGR
        // around two words. Feeding the STYLED string to a `width()`-based
        // wrapper — the change a reader is most likely to attempt first —
        // measures `ESC[1m` as four visible cells (`ESC` is 0, `[1m` is 3) and
        // wraps earlier, so it returns MORE rows for the same answer. `erase`
        // would then walk back over rows the previous paint never made.
        let plain = "alpha beta gamma delta epsilon zeta eta theta";
        let styled =
            "\u{1b}[1malpha\u{1b}[0m beta gamma delta \u{1b}[94mepsilon\u{1b}[0m zeta eta theta";
        let room = 24;

        let plain_rows = naive_wrap_band_text(plain, room);
        let styled_naive = naive_wrap_band_text(styled, room);
        assert!(
            styled_naive.len() > plain_rows.len(),
            "the naive wrapper must count the SGR tail and wrap earlier: \
             plain {} rows, styled {} rows\nplain: {plain_rows:?}\nstyled: {styled_naive:?}",
            plain_rows.len(),
            styled_naive.len(),
        );

        // The styled path neither inflates the count nor measures the escapes:
        // its rows agree with the plain arm's row count and stay inside the room.
        let lexed = styled_rows(styled);
        let styled_rows_out = band_styled_rows_from(&lexed, room, None);
        assert_eq!(
            styled_rows_out.len(),
            plain_rows.len(),
            "the styled path must return the plain row count: {:?}",
            styled_rows_out
                .iter()
                .map(|row| flatten(row))
                .collect::<Vec<_>>(),
        );
        for row in &styled_rows_out {
            assert!(
                row_width(row) <= room,
                "{:?} is {} wide",
                flatten(row),
                row_width(row)
            );
        }
        // And the escapes are gone from the cell stream entirely, so `width()`
        // is measuring text and not control bytes.
        for row in &styled_rows_out {
            assert!(
                !flatten(row).contains('\u{1b}'),
                "an escape byte survived into a band row: {:?}",
                flatten(row),
            );
        }
    }

    #[test]
    fn band_styled_rows_keeps_the_plain_row_count() {
        // Swap-safety for the `tty.rs` diff: replacing
        // `wrap_band_text(&self.text, columns)` with
        // `band_styled_rows(&self.text, columns)` must not move the row count
        // for plain text, because `visible = painted.len()` and a different
        // count is a different erase.
        let corpus = [
            "the quick brown fox jumps over the lazy dog",
            "one  two   three    four",
            "a\n\nb",
            "\n\ntext\n\n",
            "  leading and trailing  ",
            "tab\tseparated\tvalues",
            "a\r\nb\r\n",
            "supercalifragilisticexpialidociousandthensomemore",
            "short words in a long line that must wrap several times over",
            "",
            "   ",
            "中文中文中文中文中文中文中文中文",
            "🍣 sushi 🍣 sushi 🍣 sushi 🍣 sushi",
        ];
        for text in corpus {
            for room in (1..=40).chain(std::iter::once(80)) {
                let plain = naive_wrap_band_text(text, room);
                let styled = band_styled_rows(text, room);
                assert_eq!(
                    styled.len(),
                    plain.len(),
                    "row count moved for {text:?} at room {room}: \
                     plain {plain:?}, styled {:?}",
                    styled.iter().map(|row| flatten(row)).collect::<Vec<_>>(),
                );
                // The rows themselves must match too — a same-count-but-
                // different-rows swap would still repaint differently.
                for (index, (plain_row, styled_row)) in plain.iter().zip(&styled).enumerate() {
                    assert_eq!(
                        *plain_row,
                        flatten(styled_row),
                        "row {index} differs for {text:?} at room {room}",
                    );
                }
            }
        }
    }

    #[test]
    fn band_styled_rows_preserves_a_base_style_and_collapses_spaces() {
        let dim = Style::default().add_modifier(Modifier::DIM);
        let rows = band_styled_rows_with("one   two", 40, dim);
        assert_eq!(rows.len(), 1);
        assert_eq!(flatten(&rows[0]), "one two");
        assert!(rows[0].iter().all(|span| span.style == dim));

        // A blank line inside a non-blank answer earns a row of its own, just
        // as `wrap_band_text` gives it one.
        let rows = band_styled_rows("a\n\nb", 40);
        assert_eq!(
            rows.iter().map(|row| flatten(row)).collect::<Vec<_>>(),
            ["a", "", "b"],
        );
        assert!(band_styled_rows("", 40).is_empty());
        assert!(band_styled_rows("   \n\t\n", 40).is_empty());
    }

    #[test]
    fn band_styled_rows_breaks_an_over_long_token_at_the_column_boundary() {
        // A 62-character unbreakable token at rooms 2..=8: every piece is
        // <= the room, and the pieces concatenate back to the original — the
        // band's hard cut (`cut_to_columns`, `tty.rs:10627`), not a truncation.
        let token = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        for room in 2..=8usize {
            let rows = band_styled_rows(token, room);
            let joined: String = rows.iter().map(|row| flatten(row)).collect();
            assert_eq!(joined, token, "room {room}: pieces lost characters");
            for row in &rows {
                assert!(row_width(row) <= room, "room {room}: {:?}", flatten(row));
            }
        }
        // And a word wider than the room on a line with earlier text flushes
        // first rather than filling the remainder — `wrap_band_text`'s shape.
        let rows = band_styled_rows("ab cdefghij", 4);
        assert_eq!(
            rows.iter().map(|row| flatten(row)).collect::<Vec<_>>(),
            ["ab", "cdef", "ghij"],
        );
    }

    #[test]
    fn band_styled_rows_strips_an_escape_before_measuring() {
        // The front door of the same bug: a model can emit a literal escape.
        // Unstripped, `ESC[31m` measures as five cells and the row overflows.
        let rows = band_styled_rows("\u{1b}[31mred\u{1b}[0m and more", 8);
        for row in &rows {
            assert!(
                row_width(row) <= 8,
                "{:?} is {} wide",
                flatten(row),
                row_width(row)
            );
            assert!(!flatten(row).contains('\u{1b}'));
        }
        assert_eq!(
            rows.iter().map(|row| flatten(row)).collect::<Vec<_>>(),
            ["red and", "more"],
        );
    }

    // -----------------------------------------------------------------------
    // r99 lane TTYPARITY — the composed-screen markdown corpus
    // -----------------------------------------------------------------------

    /// Render a body the way the legacy markdown box does: each block row's
    /// chrome (quote bar, list marker) spliced in front of the body, then the
    /// whole row wrapped to the viewport width — the plain rows are `wrapAnsi`
    /// at the box width (`Markdown.tsx:139`), the chrome-inclusive rows wrap
    /// with the chrome already inside the string. This is what reaches the
    /// screen, so a bar or a marker the port forgot shows up here rather than
    /// being hidden in a span.
    fn corpus_rows(md: &str) -> Vec<String> {
        let room = 80usize;
        let mut out: Vec<String> = Vec::new();
        for row in styled_rows_at_width(md, room) {
            let chrome = match &row.block {
                Block::Quote { bar: true } => format!("{QUOTE_BAR} "),
                Block::Item(Some(prefix)) => prefix.clone(),
                _ => String::new(),
            };
            if row.spans.is_empty() {
                // A blank row (paragraph gap, heading tail, unbarred quote).
                out.push(chrome);
                continue;
            }
            let chrome_cols = chrome.chars().count();
            let body_room = room.saturating_sub(chrome_cols).max(1);
            let parts = wrap_styled(&row.spans, body_room);
            for (i, part) in parts.iter().enumerate() {
                if i == 0 {
                    out.push(format!("{chrome}{}", flatten(part)));
                } else {
                    // Legacy's `wrapAnsi` breaks the string at the width and
                    // does not re-indent continuations (the chrome lives inside
                    // the wrapped string, so a continuation starts at column 0).
                    out.push(flatten(part));
                }
            }
        }
        out
    }

    /// Names whose composed rows do NOT match the legacy `<Markdown>` screen.
    /// Same exact-set contract as `KNOWN_MD_ORACLE_DIVERGENCES`: the test
    /// asserts this set is EXACTLY the set that diverges, so a repair fails
    /// until the name is removed and a new divergence fails immediately.
    ///
    /// ONE divergence remains, and it is LAYER-BOUND — the Ink renderer acts on
    /// the screen cells AFTER the per-token string, where a text-in,
    /// styled-rows-out function has nothing left to act on:
    /// * `code_fenced_plain` — a TAB inside a leading fence. `formatToken`'s
    ///   `code` branch (`markdown.ts:72-74`, `highlight = null`) returns
    ///   `token.text + EOL` VERBATIM, tab included; the expansion to 8 columns
    ///   happens later, when the renderer writes the cell —
    ///   `src/ink/output.ts:663-676` (`writeLineToScreen`, `const tabWidth = 8`,
    ///   `spacesToNextStop = tabWidth - (offsetX % tabWidth)`) expands a `\t`
    ///   to the next 8-column stop. That is a SCREEN-WRITE, column-position
    ///   fact (`offsetX` is the current screen column), not a property of the
    ///   text, so no `styled_rows` rows can carry it: the port keeps the tab
    ///   byte (`\tindented`) exactly as `formatToken` emits it. A `styled_rows`
    ///   caller that renders to a terminal screen can expand the tab there with
    ///   the same rule. This is the ONLY tab-expansion site (`output.ts:663`);
    ///   nothing upstream touches `\t`.
    ///
    /// Three names were here and are FIXED this round (r101 lane TTYRESIDUAL),
    /// each proven by the composed corpus plus a direct legacy probe:
    /// * `blockquote` — `> quoted line\nsecond line` is ONE blockquote with a
    ///   two-line paragraph; `marked`'s blockquote tokenizer (`Le`, marked
    ///   17.0.5) folds a following non-blank non-block line in with its `>`
    ///   optional, and `Markdown.tsx`'s `Ansi` renders the `\n` as two rows, so
    ///   legacy bar+italicises BOTH. `styled_rows` now consumes the lazy
    ///   continuation run ([`is_lazy_quote_continuation`]).
    /// * `deep_nested` — legacy's nested indent COMPOUNDS: `formatToken`
    ///   prefixes an item with `2×listDepth`, then its parent item prefixes the
    ///   child's whole result with `2×(listDepth−1)` more, so depth `d` renders
    ///   at `2d + 2(d−1)` = `0,2,6,10,14…` (NOT `2d`). Measured directly against
    ///   the real `formatToken` (`tests/tty_residual_indent_probe.ts`).
    /// * `task_list` — `- [ ] todo` / `- [x] done`: marked strips the
    ///   `[ ]`/`[x]` checkbox (`listReplaceTask`, `[ xX]` + spaces) before its
    ///   inline tokens lex, so the row is `- todo`. [`strip_task_prefix`] does
    ///   the same.
    ///
    /// A fourth, `code_fenced_after_text`, was fixed in r100. `wrap_styled`
    /// dropped the leading whitespace of every row it wrapped, so an indented
    /// code line after a paragraph lost its indent (`x \`y\`\n\`\`\`\n  a` →
    /// `a`, not `  a`). That was wrong for the general rule, not a code-only
    /// quirk: legacy keeps an interior `\n`-line's leading spaces for PROSE too
    /// (`tests/tty_leadprobe.ts` → `line one\n  line two` = `  line two`), and
    /// drops only a block's first-line edge (the component's own single-line
    /// `.trim()`). `wrap_styled` now keeps a row's leading indent and wraps its
    /// tail to column 0, matching `wrapAnsi`'s `trim: false`.
    const KNOWN_TTY_CORPUS_DIVERGENCES: &[&str] = &["code_fenced_plain"];

    /// The whole-path comparison: every corpus item
    /// (`tests/fixtures/tty_markdown_corpus.json`) rendered as plain rows (SGR
    /// stripped) against the legacy `<Markdown>` composed screen
    /// (`tests/golden/tty_markdown_composed_oracle.json`). The golden is written
    /// by `tests/tty_ink_render_probe.ts`, which drives the REAL component
    /// through the repo's own in-process Ink pipeline (reconciler + yoga +
    /// `Output` → `Screen`) — the same mechanism `markdown-table-oracle2.ts`
    /// used for the table geometry — so it is legacy's actual screen, not a
    /// source reading.
    ///
    /// The transcript body IS `<Markdown>{text}</Markdown>`
    /// (`AssistantTextMessage.tsx:241`) at the viewport width, and the port
    /// renders it with `styled_rows_at_width`, so the two sides compose the same
    /// way — quote bar, list marker and table grid included. This catches
    /// geometry and content (a missing bar, a dropped marker, a wrong table
    /// width, a wrong list number, a paragraph that should have wrapped); the
    /// colour bytes are pinned separately by `colour.rs` against
    /// `tests/golden/colour_bytes_oracle.txt`, so they are stripped here.
    #[test]
    fn composed_rows_match_the_legacy_markdown_screen_corpus() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let corpus: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("fixtures/tty_markdown_corpus.json"))
                .expect("the corpus fixture must be present"),
        )
        .expect("the corpus fixture must be valid JSON");
        let golden: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("golden/tty_markdown_composed_oracle.json"))
                .expect("the composed oracle must be present"),
        )
        .expect("the composed oracle must be valid JSON");

        let corpus = corpus.as_object().expect("the corpus is an object");
        let mut diverged: Vec<(String, String)> = Vec::new();
        for (name, md) in corpus {
            let md = md.as_str().expect("corpus values are strings");
            let expected: Vec<String> = golden
                .get(name)
                .and_then(serde_json::Value::as_array)
                .unwrap_or_else(|| panic!("{name} is missing from the composed oracle"))
                .iter()
                .map(|line| {
                    strip_ansi(line.as_str().expect("the oracle emits string lines"))
                        .trim_end()
                        .to_owned()
                })
                .collect();
            let actual = corpus_rows(md);
            if actual != expected {
                diverged.push((
                    name.clone(),
                    format!("{name} (width 80)\n  port:   {actual:#?}\n  golden: {expected:#?}"),
                ));
            }
        }
        // Every oracle key must be exercised by the corpus (no stale baseline).
        assert_eq!(
            corpus.len(),
            golden.as_object().expect("oracle is an object").len(),
            "the corpus and the composed oracle have different key counts"
        );

        let found: std::collections::BTreeSet<String> =
            diverged.iter().map(|(name, _)| name.clone()).collect();
        let known: std::collections::BTreeSet<String> = KNOWN_TTY_CORPUS_DIVERGENCES
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            found,
            known,
            "the composed-screen divergence set changed — {} of {} cases diverged.\n\
             A name below but not in KNOWN_TTY_CORPUS_DIVERGENCES is a NEW divergence.\n\
             A name in the list but absent below has been FIXED and must be removed from it.\n\n{}",
            diverged.len(),
            corpus.len(),
            diverged
                .iter()
                .map(|(_, detail)| detail.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        );
    }

    /// r100 — the leading-whitespace rule `wrap_styled` implements, pinned
    /// against legacy's own composed screen (`tests/tty_leadprobe.ts` →
    /// `tests/golden/tty_lead_whitespace_oracle.json`). These are the cases
    /// that separate "keep a line's indent" from "drop it": an interior `\n`
    /// line keeps its leading spaces (code AND prose — so the rule is not
    /// code-specific), a block's FIRST line is trimmed (the component's own
    /// single-line `.trim()`), and an indented line that WRAPS opens with its
    /// indent and wraps its tail to column 0.
    #[test]
    fn wrap_styled_keeps_a_rows_leading_indent_like_the_legacy_screen() {
        let long = "aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll mmmm nnnn oooo pppp qqqq rrrr";
        let cases: [(&str, String); 5] = [
            (
                "code_fenced_after_text",
                "x `y`\n```\n  a\n    b\n```".to_owned(),
            ),
            (
                "prose_continuation_indent",
                "line one\n  line two".to_owned(),
            ),
            ("leading_indent_only", "  first line here".to_owned()),
            ("long_indent_after_text", format!("intro\n  {long}")),
            ("fence_long_indented", format!("x\n```\n    {long}\n```")),
        ];
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let golden: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("golden/tty_lead_whitespace_oracle.json"))
                .expect("the lead-whitespace oracle must be present"),
        )
        .expect("the lead-whitespace oracle must be valid JSON");
        for (name, md) in &cases {
            let expected: Vec<String> = golden
                .get(name)
                .and_then(serde_json::Value::as_array)
                .unwrap_or_else(|| panic!("{name} is missing from the oracle"))
                .iter()
                .map(|line| {
                    strip_ansi(line.as_str().expect("string lines"))
                        .trim_end()
                        .to_owned()
                })
                .collect();
            let actual = corpus_rows(md);
            assert_eq!(
                actual, expected,
                "leading-whitespace divergence in `{name}`"
            );
        }
    }

    fn assert_no_terminal_controls(text: &str) {
        assert!(
            !text
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\n' | '\t')),
            "terminal control survived: {text:?}"
        );
    }

    #[test]
    fn terminal_control_sequences_are_stripped_at_every_markdown_boundary() {
        for attack in [
            "\u{1b}]0;owned\u{7}",
            "\u{1b}Pownership\u{1b}\\",
            "\u{1b}_owned\u{1b}\\",
            "\u{1b}Xowned\u{1b}\\",
            "\u{1b}^owned\u{1b}\\",
            "\u{9b}31m",
            "\u{9d}0;owned\u{7}",
            "\u{0}\u{8}\u{c}",
        ] {
            let inline = flatten(&style_inline(&format!("before {attack} after")));
            assert_no_terminal_controls(&inline);
            assert!(
                inline.contains("before") && inline.contains("after"),
                "{inline:?}"
            );
            assert!(!inline.contains("owned"), "{inline:?}");

            let source =
                format!("```rust\nlet s = \"{attack}\";\n```\n\n| h |\n|---|\n| {attack} |");
            for row in styled_rows(&source) {
                let text = flatten(&row.spans);
                assert_no_terminal_controls(&text);
                assert!(!text.contains("owned"), "{text:?}");
            }

            let wrapped = wrap_styled(&[Span::raw(format!("a{attack}b"))], 80);
            assert_eq!(wrapped.len(), 1);
            assert_no_terminal_controls(&flatten(&wrapped[0]));
            assert_eq!(flatten(&wrapped[0]), "ab");

            let theme = super::super::theme::Theme::from_name("dark");
            let code = file_code_line("rs", &format!("let s = \"{attack}\";"), &theme);
            assert_no_terminal_controls(&flatten(&code));
            assert!(!flatten(&code).contains("owned"));
        }

        for truncated in ["\u{1b}", "\u{1b}[31"] {
            let source = format!("```\n{truncated}\n**line**\n```");
            let rows = styled_rows(&source);
            assert_eq!(
                rows.iter()
                    .map(|row| flatten(&row.spans))
                    .collect::<Vec<_>>(),
                ["", "**line**"]
            );
            assert!(rows.iter().all(|row| row.block == Block::Code));
        }
    }

    #[test]
    fn html_blocks_are_raw_and_do_not_parse_markdown_inside_them() {
        let rows = styled_rows("<div>\n# raw\n**raw**\n\n# styled `x`");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["<div>", "# raw", "**raw**", "", "styled x"]
        );
        assert_eq!(rows[0].block, Block::Plain);
        assert_eq!(rows[1].block, Block::Plain);
        assert_eq!(rows[2].block, Block::Plain);
        assert!(matches!(rows[4].block, Block::Heading(1)));

        let rows = styled_rows("<!--\n# hidden\n-->\n# shown `x`");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["<!--", "# hidden", "-->", "shown x"]
        );
        assert!(matches!(rows[3].block, Block::Heading(1)));

        let rows = styled_rows("<script>\n# hidden\n\n**hidden**\n</script>\n**shown**");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            [
                "<script>",
                "# hidden",
                "",
                "**hidden**",
                "</script>",
                "shown"
            ]
        );
        assert!(rows[5].spans.iter().any(|span| span.style == bold()));

        // An HTML block ends a paragraph context: a following underline is an
        // hr, not a setext heading that restyles the raw HTML line above it.
        let rows = styled_rows("<!-- raw -->\n---");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["<!-- raw -->", "---"]
        );
        assert!(rows.iter().all(|row| row.block == Block::Plain));
    }

    #[test]
    fn four_space_indented_html_and_quotes_stay_literal_code() {
        let rows = styled_rows("text\n\n    <div>\n    **literal**");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["text", "", "<div>", "**literal**"]
        );
        assert!(rows[2..].iter().all(|row| row.block == Block::Plain));
        assert!(
            rows[2..]
                .iter()
                .flat_map(|row| &row.spans)
                .all(|span| span.style == Style::default())
        );

        let rows = styled_rows("text\n\n    > literal");
        assert_eq!(flatten(&rows[2].spans), "> literal");
        assert_eq!(rows[2].block, Block::Plain);
    }

    #[test]
    fn nested_quote_markers_keep_every_bar_and_the_same_inline_styles() {
        assert_eq!(render_with_chrome("> > deep"), ["▎ ▎ deep"]);
        assert_eq!(
            render_with_chrome("> > first\nsecond"),
            ["▎ ▎ first", "▎ ▎ second"]
        );
        let rows = styled_rows("> > **bold**");
        assert_eq!(rows[0].block, Block::Quote { bar: true });
        assert_eq!(flatten(&rows[0].spans), "▎ bold");
        assert_eq!(
            rows[0].spans[1].style,
            italic().add_modifier(Modifier::BOLD)
        );
    }

    #[test]
    fn setext_underlines_accept_two_dashes_but_not_the_list_marker() {
        let rows = styled_rows("text `x`\nTitle\n--\nnext");
        assert!(matches!(rows[1].block, Block::Heading(2)));
        assert_eq!(flatten(&rows[1].spans), "Title");

        let rows = styled_rows("text `x`\nTitle\n-\nnext");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["text x", "Title", "-", "next"]
        );
        assert!(matches!(rows[1].block, Block::Plain));
    }

    #[test]
    fn malformed_table_rows_pad_truncate_and_keep_escaped_wide_cells_safe() {
        let lines = ["| a | b |", "|---|:-:|", "| 1 | 2 | 3 |", "| only |"];
        let (token, next) = parse_table(&lines, 0).expect("two-column table");
        assert_eq!(next, lines.len());
        assert_eq!(token.header, ["a", "b"]);
        assert_eq!(token.align, [None, Some(TableAlign::Center)]);
        assert_eq!(
            token.rows,
            [
                vec!["1".to_owned(), "2".to_owned()],
                vec!["only".to_owned(), String::new()]
            ]
        );

        let escaped = ["| a | b |", "|---|---|", "| x\\|y | z |"];
        let (token, _) = parse_table(&escaped, 0).expect("escaped pipe table");
        assert_eq!(token.rows[0], ["x|y", "z"]);

        assert!(parse_table(&["| a | b |", "|---|"], 0).is_none());
        assert!(parse_table(&["<div>", "|---|---|"], 0).is_none());

        let md = "| h |\n|---|\n| 中🙂\u{1b}]0;owned\u{7} |";
        let rows = message_rows(md, 12, &super::super::theme::Theme::from_name("dark"));
        assert!(!rows.is_empty());
        for row in &rows {
            let text = flatten(&row.spans);
            assert_no_terminal_controls(&text);
            assert!(!text.contains("owned"));
        }
        assert!(rows.iter().any(|row| flatten(&row.spans).contains("中🙂")));

        for width in 1..=24 {
            let _ = table_lines(&token, width);
        }
    }

    #[test]
    fn fenced_code_keeps_tabs_wide_glyphs_and_three_space_fences_but_not_four() {
        let source = "   ```rust\n\tlet s = \"\u{1b}]0;owned\u{7}中🙂\";\n   ```\n**after**";
        let rows = styled_rows(source);
        assert_eq!(rows[0].block, Block::Code);
        let code = flatten(&rows[0].spans);
        assert_eq!(code, "\tlet s = \"中🙂\";");
        assert_no_terminal_controls(&code);
        assert_eq!(rows[1].block, Block::Plain);
        assert_eq!(flatten(&rows[1].spans), "after");
        assert!(rows[1].spans.iter().any(|span| span.style == bold()));

        let rows = styled_rows("    ```rust\n    let x = 1;\n    ```");
        assert_eq!(
            rows.iter()
                .map(|row| flatten(&row.spans))
                .collect::<Vec<_>>(),
            ["```rust", "let x = 1;", "```"]
        );
        assert!(rows.iter().all(|row| row.block == Block::Plain));

        let long = format!("```\n{}\n```", "中🙂".repeat(10_000));
        let rows = styled_rows(&long);
        assert_eq!(flatten(&rows[0].spans).chars().count(), 20_000);
    }
}
